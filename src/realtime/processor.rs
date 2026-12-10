//! Real-time duplex audio (`rfwhisper denoise-live`, #13 / #14 / #17).
//!
//! Thread topology:
//!
//! ```text
//! input callback ──SPSC ring──▶ worker thread ──SPSC ring──▶ output callback
//!  (channel pick,                 StreamPipeline:              (mono fan-out
//!   no allocation)                resample → engine →           to every channel,
//!                                 A/B mix → resample            no allocation)
//!                                 + recording + telemetry
//! ```
//!
//! The audio callbacks only copy samples into / out of lock-free rings
//! (`rtrb`) and bump atomic counters — no allocation, no locks, no I/O, per
//! AGENTS.md § Hard Rules. All heavy work (inference, resampling, WAV writes,
//! telemetry) lives on the worker thread.
//!
//! Input and output are opened in each device's own default format (rate,
//! channel count, sample type), because real hardware pairs rarely agree — a
//! 44.1 kHz rig codec feeding a 48 kHz virtual cable is normal. The pipeline's
//! stateful resamplers bridge the rates without block-edge clicks.

use std::io::BufRead;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};

use crate::constants::DEFAULT_BLOCKSIZE;
use crate::denoise::{select_engine, EngineError};
use crate::realtime::pipeline::StreamPipeline;

#[derive(Debug, thiserror::Error)]
pub enum RealtimeError {
    #[error("audio device error: {0}")]
    Device(String),
    #[error(transparent)]
    Engine(#[from] EngineError),
    #[error("recording error: {0}")]
    Record(String),
}

fn dev_err(e: impl std::fmt::Display) -> RealtimeError {
    RealtimeError::Device(e.to_string())
}

/// Options for [`stream_denoise`] (one per `denoise-live` flag).
#[derive(Debug, Clone)]
pub struct LiveOptions {
    /// Input device: index from `rfwhisper audio list`, or part of its name.
    pub input: Option<String>,
    /// Output device: index or part of its name (e.g. "CABLE", "BlackHole").
    pub output: Option<String>,
    pub model: String,
    /// Mode profile name (`default`, `ssb`, `cw`, …). Drives the live
    /// adaptive notch (#59) and appears in telemetry (#53).
    pub profile: String,
    /// Processing block in input-rate samples (the worker waits for this much).
    pub blocksize: usize,
    /// Which input channel carries the receive audio (0 = left / first).
    pub in_channel: usize,
    /// Start with the denoiser bypassed (A/B "raw" side).
    pub bypass: bool,
    /// Record the raw input (48 kHz float WAV, aligned with `record_denoised`).
    pub record_raw: Option<PathBuf>,
    /// Record the denoised output (48 kHz float WAV, aligned with `record_raw`).
    pub record_denoised: Option<PathBuf>,
    /// Stop automatically after this many seconds.
    pub duration: Option<f64>,
    /// Suppress the once-per-second telemetry line.
    pub quiet: bool,
}

impl Default for LiveOptions {
    fn default() -> Self {
        Self {
            input: None,
            output: None,
            model: "deepfilternet3".into(),
            profile: "default".into(),
            blocksize: DEFAULT_BLOCKSIZE,
            in_channel: 0,
            bypass: false,
            record_raw: None,
            record_denoised: None,
            duration: None,
            quiet: false,
        }
    }
}

fn device_name(dev: &cpal::Device) -> String {
    dev.name().unwrap_or_else(|_| "<unknown>".into())
}

fn supports(dev: &cpal::Device, want_input: bool) -> bool {
    if want_input {
        dev.default_input_config().is_ok()
    } else {
        dev.default_output_config().is_ok()
    }
}

/// Pick the device for a `--in` / `--out` spec. `devices` is the
/// `rfwhisper audio list` table in order: each device's name and whether it
/// supports the wanted direction (`dir` is "input" or "output", for messages).
///
/// A number is the list index when a device has that index. Otherwise the spec
/// is matched against names: the first device with the right direction whose
/// name contains it, case-insensitively. A number that isn't a valid index is
/// matched as a name too, because hosts do report numeric names (Windows calls
/// one NVIDIA HDMI output "2779 (NVIDIA High Definition Audio)").
///
/// Returns the chosen index, or an error message for the operator.
fn pick_device(spec: &str, dir: &str, devices: &[(String, bool)]) -> Result<usize, String> {
    let find_by_name = |needle: &str| {
        let needle = needle.to_lowercase();
        devices
            .iter()
            .position(|(name, ok)| *ok && name.to_lowercase().contains(&needle))
    };
    let Ok(i) = spec.trim().parse::<usize>() else {
        return find_by_name(spec).ok_or_else(|| {
            format!("no {dir} device whose name contains {spec:?}; run `rfwhisper audio list`")
        });
    };
    if let Some((name, ok)) = devices.get(i) {
        return if *ok {
            Ok(i)
        } else {
            Err(format!(
                "device {i} ({name}) has no {dir} channels; run `rfwhisper audio list`"
            ))
        };
    }
    let digits = spec.trim();
    find_by_name(digits).ok_or_else(|| {
        format!(
            "no device with index {i} and no {dir} device whose name contains {digits:?}; \
             run `rfwhisper audio list`"
        )
    })
}

/// Resolve `--in` / `--out`: absent → system default; otherwise an index or
/// part of a device name, as [`pick_device`] describes.
fn resolve_device(
    host: &cpal::Host,
    spec: Option<&str>,
    want_input: bool,
) -> Result<cpal::Device, RealtimeError> {
    let dir = if want_input { "input" } else { "output" };
    let Some(spec) = spec else {
        let dev = if want_input {
            host.default_input_device()
        } else {
            host.default_output_device()
        };
        return dev.ok_or_else(|| {
            RealtimeError::Device(format!(
                "no default {dir} device; pick one with --{} (see `rfwhisper audio list`)",
                if want_input { "in" } else { "out" }
            ))
        });
    };
    let mut devices: Vec<cpal::Device> = host.devices().map_err(dev_err)?.collect();
    let table: Vec<(String, bool)> = devices
        .iter()
        .map(|d| (device_name(d), supports(d, want_input)))
        .collect();
    let i = pick_device(spec, dir, &table).map_err(RealtimeError::Device)?;
    // `pick_device` only returns indices into `table`, which mirrors `devices`.
    Ok(devices.swap_remove(i))
}

/// Print the device table (`rfwhisper audio list`).
pub fn list_devices() -> Result<(), RealtimeError> {
    let host = cpal::default_host();
    println!("audio host: {}", host.id().name());
    let devices = enumerate_devices()?;
    if devices.is_empty() {
        println!("(no audio devices found)");
        return Ok(());
    }
    for d in &devices {
        let fmt = |ch: u16, sr: Option<u32>| {
            if ch == 0 {
                "-".to_string()
            } else if let Some(sr) = sr {
                format!("{ch} ch @ {sr} Hz")
            } else {
                format!("{ch} ch")
            }
        };
        let in_s = fmt(d.max_input_channels, d.input_sample_rate);
        let out_s = fmt(d.max_output_channels, d.output_sample_rate);
        let mut tags = Vec::new();
        if d.is_default_input {
            tags.push("default in");
        }
        if d.is_default_output {
            tags.push("default out");
        }
        let tags = if tags.is_empty() {
            String::new()
        } else {
            format!("  [{}]", tags.join(", "))
        };
        println!(
            "{:>3}  {}\n       in: {}   out: {}{tags}",
            d.index, d.name, in_s, out_s
        );
    }
    Ok(())
}

/// Preallocated mono PCM tap for the GUI waterfall (#71). Written on the
/// worker thread (never the audio callback); drained by the UI.
struct MonitorRing {
    data: Vec<f32>,
    cap: usize,
    head: usize,
    len: usize,
}

impl MonitorRing {
    fn with_capacity(cap: usize) -> Self {
        Self {
            data: vec![0.0; cap.max(1)],
            cap: cap.max(1),
            head: 0,
            len: 0,
        }
    }

    fn push(&mut self, samples: &[f32]) {
        for &s in samples {
            let i = (self.head + self.len) % self.cap;
            if self.len < self.cap {
                self.data[i] = s;
                self.len += 1;
            } else {
                // Overwrite oldest.
                self.data[self.head] = s;
                self.head = (self.head + 1) % self.cap;
            }
        }
    }

    fn drain_to(&mut self, out: &mut Vec<f32>) {
        out.clear();
        out.reserve(self.len);
        for n in 0..self.len {
            out.push(self.data[(self.head + n) % self.cap]);
        }
        self.head = 0;
        self.len = 0;
    }
}

/// Counters shared between the callbacks, the worker, and the main / GUI thread.
struct Shared {
    stop: AtomicBool,
    bypass: AtomicBool,
    /// Input samples dropped because the worker fell behind.
    in_overflow: AtomicU64,
    /// Output callbacks that ran dry and played (partial) silence.
    out_underruns: AtomicU64,
    /// Output samples dropped to stop latency creeping up (clock drift).
    drift_drops: AtomicU64,
    /// Device-reported buffering, microseconds.
    in_dev_latency_us: AtomicU64,
    out_dev_latency_us: AtomicU64,
    /// Live telemetry for the GUI / external observers (updated ~1 Hz).
    tel_proc_p99_x100: AtomicU64,
    tel_load_x1000: AtomicU64,
    tel_latency_x10: AtomicU64,
    tel_running: AtomicBool,
    /// Actual running engine: 0 unknown, 1 dfn3, 2 stub, 3 passthrough.
    engine_id: AtomicU8,
    /// RMS(|raw−den|) / RMS(raw) × 1000 over the last monitor push (0 = identical).
    monitor_delta_x1000: AtomicU64,
    /// ~0.5 s of model-rate mono for dual waterfalls (#71 / #72).
    monitor_raw: Mutex<MonitorRing>,
    monitor_den: Mutex<MonitorRing>,
}

fn engine_id_from_name(name: &str) -> u8 {
    match name {
        "deepfilternet3" => 1,
        "spectral_stub" => 2,
        "passthrough" => 3,
        _ => 0,
    }
}

fn engine_name_from_id(id: u8) -> &'static str {
    match id {
        1 => "deepfilternet3",
        2 => "spectral_stub",
        3 => "passthrough",
        _ => "unknown",
    }
}

impl Default for Shared {
    fn default() -> Self {
        let cap = crate::constants::NATIVE_DFN_SR_HZ as usize / 2;
        Self {
            stop: AtomicBool::new(false),
            bypass: AtomicBool::new(false),
            in_overflow: AtomicU64::new(0),
            out_underruns: AtomicU64::new(0),
            drift_drops: AtomicU64::new(0),
            in_dev_latency_us: AtomicU64::new(0),
            out_dev_latency_us: AtomicU64::new(0),
            tel_proc_p99_x100: AtomicU64::new(0),
            tel_load_x1000: AtomicU64::new(0),
            tel_latency_x10: AtomicU64::new(0),
            tel_running: AtomicBool::new(false),
            engine_id: AtomicU8::new(0),
            monitor_delta_x1000: AtomicU64::new(0),
            monitor_raw: Mutex::new(MonitorRing::with_capacity(cap)),
            monitor_den: Mutex::new(MonitorRing::with_capacity(cap)),
        }
    }
}

/// Snapshot of live-session telemetry (refs #18).
#[derive(Debug, Clone, Copy, Default)]
pub struct LiveTelemetry {
    /// Processing-time p99 over the last ~1 s window, milliseconds.
    pub proc_p99_ms: f64,
    /// Worker wall-time / audio-time over the last window (`1.0` = 100 % of one core).
    pub rtf: f64,
    /// Same as [`Self::rtf`] × 100 — convenient for a "CPU %" label.
    pub cpu_pct: f64,
    /// End-to-end latency estimate (devices + queues + DSP), milliseconds.
    pub latency_ms: f64,
    /// Input overflows + output underruns since settle.
    pub xruns: u64,
    pub bypass: bool,
    pub running: bool,
    /// Actual engine behind the session (`deepfilternet3` / `spectral_stub` / …).
    pub engine_name: &'static str,
    /// RMS(|raw−den|)/RMS(raw) on the last monitor chunk; 0 means identical PCM.
    pub monitor_delta: f64,
}

/// One row of `rfwhisper audio list` / the GUI device dropdowns (#13 / #18).
#[derive(Debug, Clone)]
pub struct AudioDevice {
    pub index: usize,
    pub name: String,
    pub max_input_channels: u16,
    pub max_output_channels: u16,
    pub input_sample_rate: Option<u32>,
    pub output_sample_rate: Option<u32>,
    pub is_default_input: bool,
    pub is_default_output: bool,
}

impl AudioDevice {
    pub fn has_input(&self) -> bool {
        self.max_input_channels > 0
    }
    pub fn has_output(&self) -> bool {
        self.max_output_channels > 0
    }
}

/// Enumerate host devices as typed rows (GUI + tests). [`list_devices`] prints them.
pub fn enumerate_devices() -> Result<Vec<AudioDevice>, RealtimeError> {
    let host = cpal::default_host();
    let def_in = host.default_input_device().map(|d| device_name(&d));
    let def_out = host.default_output_device().map(|d| device_name(&d));
    let mut out = Vec::new();
    for (index, dev) in host.devices().map_err(dev_err)?.enumerate() {
        let name = device_name(&dev);
        let inp = dev.default_input_config().ok();
        let ocfg = dev.default_output_config().ok();
        out.push(AudioDevice {
            index,
            is_default_input: def_in.as_deref() == Some(name.as_str()) && inp.is_some(),
            is_default_output: def_out.as_deref() == Some(name.as_str()) && ocfg.is_some(),
            name,
            max_input_channels: inp.as_ref().map(|c| c.channels()).unwrap_or(0),
            max_output_channels: ocfg.as_ref().map(|c| c.channels()).unwrap_or(0),
            input_sample_rate: inp.as_ref().map(|c| c.sample_rate().0),
            output_sample_rate: ocfg.as_ref().map(|c| c.sample_rate().0),
        });
    }
    Ok(out)
}

/// `~/rfwhisper-recordings` (or `.` if `$HOME` / `%USERPROFILE%` is unset).
pub fn recording_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("rfwhisper-recordings")
}

/// Session-timestamped raw + denoised paths under [`recording_dir`].
pub fn session_recording_paths() -> (PathBuf, PathBuf) {
    let stamp = {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // Local-ish stamp without pulling chrono: YYYYMMDD-HHMMSS via UTC.
        let days = secs / 86_400;
        let tod = secs % 86_400;
        let (y, m, d) = civil_from_days(days as i64);
        let hh = tod / 3600;
        let mm = (tod % 3600) / 60;
        let ss = tod % 60;
        format!("{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}")
    };
    let dir = recording_dir();
    (
        dir.join(format!("{stamp}-raw.wav")),
        dir.join(format!("{stamp}-denoised.wav")),
    )
}

/// Howard Hinnant civil-from-days (UTC Gregorian), days since 1970-01-01.
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y as i32, m as u32, d as u32)
}

/// Try the requested fixed block size first, fall back to the device default —
/// WASAPI/CoreAudio frequently reject `Fixed` sizes the device didn't advertise.
fn with_buffer_fallback<T>(
    config: &cpal::StreamConfig,
    blocksize: usize,
    mut build: impl FnMut(&cpal::StreamConfig) -> Result<T, cpal::BuildStreamError>,
) -> Result<T, cpal::BuildStreamError> {
    let mut fixed = config.clone();
    fixed.buffer_size = cpal::BufferSize::Fixed(blocksize as u32);
    build(&fixed).or_else(|_| {
        let mut def = config.clone();
        def.buffer_size = cpal::BufferSize::Default;
        build(&def)
    })
}

/// Build the capture stream. Each attempt (fixed block size, then device
/// default) gets its own ring, because a failed build consumes the producer.
fn build_input_typed<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    blocksize: usize,
    channel: usize,
    ring_capacity: usize,
    shared: Arc<Shared>,
    debug: bool,
) -> Result<(cpal::Stream, rtrb::Consumer<f32>), cpal::BuildStreamError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    with_buffer_fallback(config, blocksize, |cfg| {
        let (mut prod, cons) = rtrb::RingBuffer::<f32>::new(ring_capacity);
        let sh = shared.clone();
        let stream = device.build_input_stream(
            cfg,
            move |data: &[T], info: &cpal::InputCallbackInfo| {
                let mut dropped = 0u64;
                for frame in data.chunks(channels) {
                    let v = f32::from_sample(frame[channel]);
                    if prod.push(v).is_err() {
                        dropped += 1;
                    }
                }
                if dropped > 0 {
                    sh.in_overflow.fetch_add(dropped, Ordering::Relaxed);
                }
                let ts = info.timestamp();
                if let Some(d) = ts.callback.duration_since(&ts.capture) {
                    sh.in_dev_latency_us
                        .store(d.as_micros() as u64, Ordering::Relaxed);
                }
            },
            move |err| {
                if debug {
                    eprintln!("input stream error: {err}");
                }
            },
            None,
        )?;
        Ok((stream, cons))
    })
}

fn build_output_typed<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut cons: rtrb::Consumer<f32>,
    shared: Arc<Shared>,
    debug: bool,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    device.build_output_stream(
        config,
        move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
            let mut dry = false;
            for frame in data.chunks_mut(channels) {
                let v = match cons.pop() {
                    Ok(v) => v.clamp(-1.0, 1.0),
                    Err(_) => {
                        dry = true;
                        0.0
                    }
                };
                frame.fill(T::from_sample(v));
            }
            if dry {
                shared.out_underruns.fetch_add(1, Ordering::Relaxed);
            }
            let ts = info.timestamp();
            if let Some(d) = ts.playback.duration_since(&ts.callback) {
                shared
                    .out_dev_latency_us
                    .store(d.as_micros() as u64, Ordering::Relaxed);
            }
        },
        move |err| {
            if debug {
                eprintln!("output stream error: {err}");
            }
        },
        None,
    )
}

/// Open the capture stream: returns the stream, the consumer end of its ring,
/// and the device's rate and channel count.
fn open_input(
    device: &cpal::Device,
    blocksize: usize,
    channel: usize,
    shared: Arc<Shared>,
    debug: bool,
) -> Result<(cpal::Stream, rtrb::Consumer<f32>, u32, u16), RealtimeError> {
    let name = device_name(device);
    let supported = device
        .default_input_config()
        .map_err(|e| RealtimeError::Device(format!("cannot query input device {name:?}: {e}")))?;
    let config: cpal::StreamConfig = supported.config();
    if channel >= config.channels as usize {
        return Err(RealtimeError::Device(format!(
            "--in-channel {channel} but {name:?} has only {} channel(s) (counting from 0)",
            config.channels
        )));
    }
    // 250 ms of headroom; far more than any callback delivers at once.
    let cap = config.sample_rate.0 as usize / 4;
    let args = (device, &config, blocksize, channel, cap, shared, debug);
    let (stream, cons) = match supported.sample_format() {
        SampleFormat::F32 => {
            build_input_typed::<f32>(args.0, args.1, args.2, args.3, args.4, args.5, args.6)
        }
        SampleFormat::I16 => {
            build_input_typed::<i16>(args.0, args.1, args.2, args.3, args.4, args.5, args.6)
        }
        SampleFormat::U16 => {
            build_input_typed::<u16>(args.0, args.1, args.2, args.3, args.4, args.5, args.6)
        }
        SampleFormat::I32 => {
            build_input_typed::<i32>(args.0, args.1, args.2, args.3, args.4, args.5, args.6)
        }
        SampleFormat::I8 => {
            build_input_typed::<i8>(args.0, args.1, args.2, args.3, args.4, args.5, args.6)
        }
        SampleFormat::U8 => {
            build_input_typed::<u8>(args.0, args.1, args.2, args.3, args.4, args.5, args.6)
        }
        SampleFormat::F64 => {
            build_input_typed::<f64>(args.0, args.1, args.2, args.3, args.4, args.5, args.6)
        }
        other => {
            return Err(RealtimeError::Device(format!(
                "input device {name:?} uses unsupported sample format {other:?}"
            )))
        }
    }
    .map_err(|e| {
        RealtimeError::Device(format!(
            "could not open input device {name:?}: {e}. Another program may be using it, \
             or the OS may be blocking microphone access (macOS: System Settings → \
             Privacy & Security → Microphone)."
        ))
    })?;
    Ok((stream, cons, config.sample_rate.0, config.channels))
}

fn open_output(
    device: &cpal::Device,
    cons: rtrb::Consumer<f32>,
    shared: Arc<Shared>,
    debug: bool,
) -> Result<(cpal::Stream, u32, u16), RealtimeError> {
    let name = device_name(device);
    let supported = device
        .default_output_config()
        .map_err(|e| RealtimeError::Device(format!("cannot query output device {name:?}: {e}")))?;
    // Always the device-default buffer size: the ring decouples the output
    // block size from the processing block size, and WASAPI often rejects
    // `Fixed` sizes on output.
    let config: cpal::StreamConfig = supported.config();
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build_output_typed::<f32>(device, &config, cons, shared, debug),
        SampleFormat::I16 => build_output_typed::<i16>(device, &config, cons, shared, debug),
        SampleFormat::U16 => build_output_typed::<u16>(device, &config, cons, shared, debug),
        SampleFormat::I32 => build_output_typed::<i32>(device, &config, cons, shared, debug),
        SampleFormat::I8 => build_output_typed::<i8>(device, &config, cons, shared, debug),
        SampleFormat::U8 => build_output_typed::<u8>(device, &config, cons, shared, debug),
        SampleFormat::F64 => build_output_typed::<f64>(device, &config, cons, shared, debug),
        other => {
            return Err(RealtimeError::Device(format!(
                "output device {name:?} uses unsupported sample format {other:?}"
            )))
        }
    }
    .map_err(|e| {
        RealtimeError::Device(format!(
            "could not open output device {name:?}: {e}. Another program may have it in \
             exclusive mode."
        ))
    })?;
    Ok((stream, config.sample_rate.0, config.channels))
}

type WavWriter = hound::WavWriter<std::io::BufWriter<std::fs::File>>;

fn create_wav(path: &PathBuf, sr: u32) -> Result<WavWriter, RealtimeError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            RealtimeError::Record(format!("cannot create {}: {e}", parent.display()))
        })?;
    }
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: sr,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    hound::WavWriter::create(path, spec)
        .map_err(|e| RealtimeError::Record(format!("cannot create {}: {e}", path.display())))
}

/// Per-second processing-time stats, plus a coarse all-session histogram.
struct ProcStats {
    window: Vec<f64>,
    window_audio_s: f64,
    window_wall_s: f64,
    /// 0.1 ms buckets up to 200 ms; last bucket is overflow.
    hist: Vec<u64>,
}

impl ProcStats {
    fn new() -> Self {
        Self {
            window: Vec::with_capacity(4096),
            window_audio_s: 0.0,
            window_wall_s: 0.0,
            hist: vec![0; 2001],
        }
    }

    fn record(&mut self, wall_ms: f64, audio_s: f64) {
        self.window.push(wall_ms);
        self.window_wall_s += wall_ms / 1000.0;
        self.window_audio_s += audio_s;
        let b = ((wall_ms * 10.0) as usize).min(self.hist.len() - 1);
        self.hist[b] += 1;
    }

    fn pct(sorted: &[f64], q: f64) -> f64 {
        if sorted.is_empty() {
            return 0.0;
        }
        sorted[((q * (sorted.len() - 1) as f64).round() as usize).min(sorted.len() - 1)]
    }

    /// (p50 ms, p99 ms, load fraction) for the window, then reset it.
    fn take_window(&mut self) -> (f64, f64, f64) {
        self.window.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let out = (
            Self::pct(&self.window, 0.5),
            Self::pct(&self.window, 0.99),
            if self.window_audio_s > 0.0 {
                self.window_wall_s / self.window_audio_s
            } else {
                0.0
            },
        );
        self.window.clear();
        self.window_audio_s = 0.0;
        self.window_wall_s = 0.0;
        out
    }

    fn session_pct(&self, q: f64) -> f64 {
        let total: u64 = self.hist.iter().sum();
        if total == 0 {
            return 0.0;
        }
        let want = (q * total as f64).ceil() as u64;
        let mut acc = 0;
        for (i, c) in self.hist.iter().enumerate() {
            acc += c;
            if acc >= want {
                return (i as f64 + 1.0) / 10.0;
            }
        }
        200.0
    }
}

/// Counters reset this long after the streams start (see `settled`).
const SETTLE_MS: u64 = 500;

/// What the worker reports back when it exits.
struct WorkerSummary {
    seconds: f64,
    proc_p50_ms: f64,
    proc_p99_ms: f64,
    latency_ms: f64,
}

/// Controllable duplex session for the GUI (#18) and `denoise-live`.
///
/// Dropping the handle requests a stop and joins the audio thread.
pub struct LiveHandle {
    shared: Arc<Shared>,
    join: Option<std::thread::JoinHandle<Result<(), RealtimeError>>>,
}

impl LiveHandle {
    /// Start capture → denoise → playback on a background thread.
    ///
    /// Returns once the engine is warm and the streams are playing (or with an
    /// error if devices / model fail). Call [`Self::stop`] or drop to end.
    pub fn start(opts: LiveOptions) -> Result<Self, RealtimeError> {
        let shared = Arc::new(Shared::default());
        shared.bypass.store(opts.bypass, Ordering::Relaxed);
        let (ready_tx, ready_rx) = sync_channel::<Result<(), RealtimeError>>(1);
        let shared_t = shared.clone();
        let join = std::thread::Builder::new()
            .name("rfwhisper-live".into())
            .spawn(move || {
                shared_t.tel_running.store(true, Ordering::Relaxed);
                let result = run_duplex(opts, shared_t.clone(), ready_tx, false);
                shared_t.tel_running.store(false, Ordering::Relaxed);
                result
            })
            .map_err(|e| RealtimeError::Device(format!("spawn live thread: {e}")))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                shared,
                join: Some(join),
            }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                let _ = join.join();
                Err(RealtimeError::Device(
                    "live session failed before becoming ready".into(),
                ))
            }
        }
    }

    pub fn set_bypass(&self, bypass: bool) {
        self.shared.bypass.store(bypass, Ordering::Relaxed);
    }

    pub fn toggle_bypass(&self) -> bool {
        let now = !self.shared.bypass.load(Ordering::Relaxed);
        self.shared.bypass.store(now, Ordering::Relaxed);
        now
    }

    pub fn bypass(&self) -> bool {
        self.shared.bypass.load(Ordering::Relaxed)
    }

    pub fn telemetry(&self) -> LiveTelemetry {
        let rtf = self.shared.tel_load_x1000.load(Ordering::Relaxed) as f64 / 1000.0;
        LiveTelemetry {
            proc_p99_ms: self.shared.tel_proc_p99_x100.load(Ordering::Relaxed) as f64 / 100.0,
            rtf,
            cpu_pct: rtf * 100.0,
            latency_ms: self.shared.tel_latency_x10.load(Ordering::Relaxed) as f64 / 10.0,
            xruns: self.shared.in_overflow.load(Ordering::Relaxed)
                + self.shared.out_underruns.load(Ordering::Relaxed),
            bypass: self.bypass(),
            running: self.shared.tel_running.load(Ordering::Relaxed),
            engine_name: engine_name_from_id(self.shared.engine_id.load(Ordering::Relaxed)),
            monitor_delta: self.shared.monitor_delta_x1000.load(Ordering::Relaxed) as f64 / 1000.0,
        }
    }

    /// Drain model-rate raw + denoised PCM for dual waterfalls (#72).
    pub fn drain_monitor_pair(&self, raw: &mut Vec<f32>, den: &mut Vec<f32>) {
        if let Ok(mut ring) = self.shared.monitor_raw.lock() {
            ring.drain_to(raw);
        } else {
            raw.clear();
        }
        if let Ok(mut ring) = self.shared.monitor_den.lock() {
            ring.drain_to(den);
        } else {
            den.clear();
        }
    }

    /// Drain denoised (or mixed legacy) mono for a single waterfall.
    pub fn drain_monitor(&self, out: &mut Vec<f32>) {
        if let Ok(mut ring) = self.shared.monitor_den.lock() {
            ring.drain_to(out);
        } else {
            out.clear();
        }
    }

    pub fn stop(mut self) -> Result<(), RealtimeError> {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            join.join()
                .map_err(|_| RealtimeError::Device("live session panicked".into()))?
        } else {
            Ok(())
        }
    }
}

impl Drop for LiveHandle {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Duplex stream: capture → [`StreamPipeline`] → playback, until Ctrl-C,
/// `q` + Enter, or `--duration` elapses.
pub fn stream_denoise(opts: &LiveOptions) -> Result<(), RealtimeError> {
    let shared = Arc::new(Shared::default());
    shared.bypass.store(opts.bypass, Ordering::Relaxed);
    let (ready_tx, _ready_rx) = sync_channel::<Result<(), RealtimeError>>(1);
    // CLI path signals ready internally and blocks until stop; the receiver is unused.
    run_duplex(opts.clone(), shared, ready_tx, true)
}

/// Shared duplex implementation for CLI and [`LiveHandle`].
fn run_duplex(
    opts: LiveOptions,
    shared: Arc<Shared>,
    session_ready_tx: std::sync::mpsc::SyncSender<Result<(), RealtimeError>>,
    cli_controls: bool,
) -> Result<(), RealtimeError> {
    let fail = |e: RealtimeError,
                tx: &std::sync::mpsc::SyncSender<Result<(), RealtimeError>>|
     -> Result<(), RealtimeError> {
        let _ = tx.send(Err(RealtimeError::Device(e.to_string())));
        Err(e)
    };

    let blocksize = if opts.blocksize == 0 {
        DEFAULT_BLOCKSIZE
    } else {
        opts.blocksize
    };
    let profile_name = opts.profile.clone();
    let debug = std::env::var("RFWHISPER_DEBUG").is_ok();

    let host = cpal::default_host();
    let input = match resolve_device(&host, opts.input.as_deref(), true) {
        Ok(d) => d,
        Err(e) => return fail(e, &session_ready_tx),
    };
    let output = match resolve_device(&host, opts.output.as_deref(), false) {
        Ok(d) => d,
        Err(e) => return fail(e, &session_ready_tx),
    };
    let in_name = device_name(&input);
    let out_name = device_name(&output);

    // Ring sizes: 250 ms of headroom at either end is far more than any
    // callback delivers; latency is bounded separately by the drift guard.
    let in_sr_guess = input
        .default_input_config()
        .map(|c| c.sample_rate().0)
        .unwrap_or(48_000);
    let out_sr_guess = output
        .default_output_config()
        .map(|c| c.sample_rate().0)
        .unwrap_or(48_000);
    let (mut out_prod, out_cons) = rtrb::RingBuffer::<f32>::new(out_sr_guess as usize / 4);

    let (in_stream, mut in_cons, sr_in, in_channels) =
        match open_input(&input, blocksize, opts.in_channel, shared.clone(), debug) {
            Ok(v) => v,
            Err(e) => return fail(e, &session_ready_tx),
        };
    let (out_stream, sr_out, out_channels) =
        match open_output(&output, out_cons, shared.clone(), debug) {
            Ok(v) => v,
            Err(e) => return fail(e, &session_ready_tx),
        };

    // Recorders are created here so a bad path fails before audio starts.
    let mut rec_raw = match opts
        .record_raw
        .as_ref()
        .map(|p| create_wav(p, crate::constants::NATIVE_DFN_SR_HZ))
        .transpose()
    {
        Ok(v) => v,
        Err(e) => return fail(e, &session_ready_tx),
    };
    let mut rec_den = match opts
        .record_denoised
        .as_ref()
        .map(|p| create_wav(p, crate::constants::NATIVE_DFN_SR_HZ))
        .transpose()
    {
        Ok(v) => v,
        Err(e) => return fail(e, &session_ready_tx),
    };

    // Output priming / drift guard, in output samples.
    let prime = (sr_out as usize / 100).max(blocksize); // ~10 ms
    let high_water = prime + sr_out as usize * 40 / 1000; // +40 ms

    let model = opts.model.clone();
    let quiet = opts.quiet;
    let worker_shared = shared.clone();
    // The engine is built inside the worker: the DeepFilterNet3 backend is
    // `!Send` (tract's `Rc` state), so it cannot cross the spawn boundary.
    let (ready_tx, ready_rx) = sync_channel::<Result<(&'static str, f64), EngineError>>(1);
    let worker = std::thread::Builder::new()
        .name("rfwhisper-denoise".into())
        .spawn(move || -> Result<WorkerSummary, RealtimeError> {
            let engine = match select_engine(&model) {
                Ok(e) => e,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return Ok(WorkerSummary {
                        seconds: 0.0,
                        proc_p50_ms: 0.0,
                        proc_p99_ms: 0.0,
                        latency_ms: 0.0,
                    });
                }
            };
            // Profile → notch config at the engine's native rate (#59).
            let notch_cfg = match crate::profiles::load(&profile_name) {
                Ok(p) => p.notch_config(engine.native_sr()),
                Err(e) => {
                    eprintln!("warning: profile {profile_name:?} for notch: {e}; notch off");
                    crate::dsp::notch::AdaptiveNotchConfig {
                        enable: false,
                        sample_rate: engine.native_sr(),
                        ..crate::dsp::notch::AdaptiveNotchConfig::default()
                    }
                }
            };
            let mut pipe = StreamPipeline::with_notch(engine, sr_in, sr_out, notch_cfg);
            // Warm-up: the first inferences are slow (graph planning, caches).
            // Pay that before the streams start, not as an audible dropout.
            let mut scratch = Vec::with_capacity(sr_out as usize);
            pipe.process(&vec![0.0; sr_in as usize / 5], &mut scratch);
            scratch.clear();
            let _ = ready_tx.send(Ok((pipe.engine_name(), pipe.latency_ms())));

            for _ in 0..prime {
                let _ = out_prod.push(0.0);
            }

            let mut inbuf: Vec<f32> = Vec::with_capacity(in_sr_guess as usize / 4);
            let mut outbuf: Vec<f32> = Vec::with_capacity(out_sr_guess as usize / 4);
            let mut stats = ProcStats::new();
            let started = Instant::now();
            let mut last_report = Instant::now();
            let mut audio_s = 0.0f64;
            let mut lat_ms = pipe.latency_ms();
            // Startup transients (the output device starting a few ms after the
            // input, the drift guard trimming that initial backlog) are not
            // steady-state faults; counters restart once the stream settles.
            let mut settled = false;

            while !worker_shared.stop.load(Ordering::Relaxed) {
                let avail = in_cons.slots();
                if avail < blocksize {
                    std::thread::sleep(Duration::from_micros(500));
                } else {
                    inbuf.clear();
                    if let Ok(chunk) = in_cons.read_chunk(avail) {
                        let (a, b) = chunk.as_slices();
                        inbuf.extend_from_slice(a);
                        inbuf.extend_from_slice(b);
                        chunk.commit_all();
                    }
                    pipe.set_bypass(worker_shared.bypass.load(Ordering::Relaxed));
                    outbuf.clear();
                    let t0 = Instant::now();
                    pipe.process(&inbuf, &mut outbuf);
                    let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    let chunk_s = inbuf.len() as f64 / sr_in as f64;
                    stats.record(wall_ms, chunk_s);
                    audio_s += chunk_s;

                    if let Some(w) = rec_raw.as_mut() {
                        for v in pipe.last_raw() {
                            w.write_sample(*v)
                                .map_err(|e| RealtimeError::Record(e.to_string()))?;
                        }
                    }
                    if let Some(w) = rec_den.as_mut() {
                        for v in pipe.last_denoised() {
                            w.write_sample(*v)
                                .map_err(|e| RealtimeError::Record(e.to_string()))?;
                        }
                    }
                    // Dual waterfall taps (#72): raw + denoised at model rate.
                    // Overflow drops oldest when the UI is behind.
                    let raw_tap = pipe.last_raw();
                    let den_tap = pipe.last_denoised();
                    if !raw_tap.is_empty() && raw_tap.len() == den_tap.len() {
                        let mut sum_sq_diff = 0.0f64;
                        let mut sum_sq_raw = 0.0f64;
                        for (&r, &d) in raw_tap.iter().zip(den_tap) {
                            let diff = (r - d) as f64;
                            sum_sq_diff += diff * diff;
                            sum_sq_raw += (r as f64) * (r as f64);
                        }
                        let ratio = (sum_sq_diff / raw_tap.len() as f64).sqrt()
                            / (sum_sq_raw / raw_tap.len() as f64).sqrt().max(1e-9);
                        worker_shared.monitor_delta_x1000.store(
                            (ratio * 1000.0).round().clamp(0.0, 1_000_000.0) as u64,
                            Ordering::Relaxed,
                        );
                    }
                    if let Ok(mut mon) = worker_shared.monitor_raw.lock() {
                        mon.push(raw_tap);
                    }
                    if let Ok(mut mon) = worker_shared.monitor_den.lock() {
                        mon.push(den_tap);
                    }

                    // Drift guard: if the output ring is past the high-water
                    // mark (input clock faster than output clock), drop the
                    // excess so latency cannot creep up over a long session.
                    let fill = out_prod.buffer().capacity() - out_prod.slots();
                    let keep = if fill + outbuf.len() > high_water {
                        let excess = fill + outbuf.len() - prime;
                        let keep = outbuf.len().saturating_sub(excess);
                        worker_shared
                            .drift_drops
                            .fetch_add((outbuf.len() - keep) as u64, Ordering::Relaxed);
                        keep
                    } else {
                        outbuf.len()
                    };
                    for v in &outbuf[..keep] {
                        if out_prod.push(*v).is_err() {
                            break;
                        }
                    }
                }

                if !settled && started.elapsed() >= Duration::from_millis(SETTLE_MS) {
                    settled = true;
                    worker_shared.in_overflow.store(0, Ordering::Relaxed);
                    worker_shared.out_underruns.store(0, Ordering::Relaxed);
                    worker_shared.drift_drops.store(0, Ordering::Relaxed);
                }

                if last_report.elapsed() >= Duration::from_secs(1) {
                    last_report = Instant::now();
                    let (p50, p99, load) = stats.take_window();
                    let in_fill = in_cons.slots() as f64 / sr_in as f64;
                    let out_fill =
                        (out_prod.buffer().capacity() - out_prod.slots()) as f64 / sr_out as f64;
                    let dev_ms = (worker_shared.in_dev_latency_us.load(Ordering::Relaxed)
                        + worker_shared.out_dev_latency_us.load(Ordering::Relaxed))
                        as f64
                        / 1000.0;
                    let queue_ms = 1000.0 * (in_fill + out_fill + blocksize as f64 / sr_in as f64);
                    let dsp_ms = pipe.latency_ms() + p50;
                    lat_ms = dev_ms + queue_ms + dsp_ms;
                    worker_shared
                        .tel_proc_p99_x100
                        .store((p99 * 100.0).round() as u64, Ordering::Relaxed);
                    worker_shared
                        .tel_load_x1000
                        .store((load * 1000.0).round() as u64, Ordering::Relaxed);
                    worker_shared
                        .tel_latency_x10
                        .store((lat_ms * 10.0).round() as u64, Ordering::Relaxed);
                    if !quiet {
                        let mode = if pipe.bypass() { "BYPASS " } else { "DENOISE" };
                        let notch_txt = if pipe.notch_enabled() {
                            let slots: Vec<String> = pipe
                                .notch_slots()
                                .iter()
                                .filter(|s| s.active)
                                .map(|s| format!("{:.0}Hz/{:.0}dB", s.freq_hz, s.atten_db))
                                .collect();
                            if slots.is_empty() {
                                "notch=on".to_string()
                            } else {
                                format!("notch=[{}]", slots.join(" "))
                            }
                        } else {
                            "notch=off".to_string()
                        };
                        eprintln!(
                            "[{:>5.0}s] {mode} {} | profile={profile_name} {notch_txt} | \
                             latency ~{lat_ms:.0} ms (devices {dev_ms:.0} + buffers {queue_ms:.0} \
                             + dsp {dsp_ms:.0}) | proc p50 {p50:.1} ms p99 {p99:.1} ms | \
                             load {:.0}% | in-drops {} underruns {} drift-drops {}",
                            started.elapsed().as_secs_f64(),
                            pipe.engine_name(),
                            load * 100.0,
                            worker_shared.in_overflow.load(Ordering::Relaxed),
                            worker_shared.out_underruns.load(Ordering::Relaxed),
                            worker_shared.drift_drops.load(Ordering::Relaxed),
                        );
                    }
                }
            }

            if let Some(w) = rec_raw.take() {
                w.finalize()
                    .map_err(|e| RealtimeError::Record(e.to_string()))?;
            }
            if let Some(w) = rec_den.take() {
                w.finalize()
                    .map_err(|e| RealtimeError::Record(e.to_string()))?;
            }
            Ok(WorkerSummary {
                seconds: audio_s,
                proc_p50_ms: stats.session_pct(0.5),
                proc_p99_ms: stats.session_pct(0.99),
                latency_ms: lat_ms,
            })
        })
        .expect("spawn worker thread");

    // Block until the worker has built its engine, so a bad model fails fast
    // here (streams never start) rather than silently playing through.
    let (engine_name, chain_ms) = match ready_rx.recv() {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            let _ = worker.join();
            let err = RealtimeError::Engine(e);
            let _ = session_ready_tx.send(Err(RealtimeError::Device(err.to_string())));
            return Err(err);
        }
        Err(_) => {
            let _ = worker.join();
            let err = RealtimeError::Device("denoise worker failed to start".into());
            let _ = session_ready_tx.send(Err(RealtimeError::Device(err.to_string())));
            return Err(err);
        }
    };
    shared
        .engine_id
        .store(engine_id_from_name(engine_name), Ordering::Relaxed);
    if opts.model == "deepfilternet3" && engine_name != "deepfilternet3" {
        eprintln!(
            "warning: requested deepfilternet3 but running {engine_name} \
             (rebuild with default features / `dfn` for the real denoiser)"
        );
    }

    if let Err(e) = in_stream.play().map_err(dev_err) {
        let _ = session_ready_tx.send(Err(RealtimeError::Device(e.to_string())));
        shared.stop.store(true, Ordering::Relaxed);
        let _ = worker.join();
        return Err(e);
    }
    if let Err(e) = out_stream.play().map_err(dev_err) {
        let _ = session_ready_tx.send(Err(RealtimeError::Device(e.to_string())));
        shared.stop.store(true, Ordering::Relaxed);
        let _ = worker.join();
        return Err(e);
    }

    // Session is live — GUI `LiveHandle::start` can return; CLI keeps going.
    let _ = session_ready_tx.send(Ok(()));

    if cli_controls {
        eprintln!("rfwhisper denoise-live");
        eprintln!(
            "  input : {in_name}  ({sr_in} Hz, {in_channels} ch, using channel {})",
            opts.in_channel
        );
        eprintln!("  output: {out_name}  ({sr_out} Hz, {out_channels} ch)");
        eprintln!("  model : {engine_name}  (algorithmic latency {chain_ms:.1} ms)");
        let notch_state = crate::profiles::load(&opts.profile)
            .map(|p| {
                if p.notch_enable {
                    format!(
                        "on (bw={:.0} Hz, hold={:.0} ms, gate={:.0} dB)",
                        p.notch_bandwidth_hz, p.notch_hold_ms, p.notch_detect_snr_db
                    )
                } else {
                    "off".into()
                }
            })
            .unwrap_or_else(|_| "off (profile missing)".into());
        eprintln!("  profile: {}  notch={notch_state}", opts.profile);
        if let Some(p) = &opts.record_raw {
            eprintln!("  record raw      → {}", p.display());
        }
        if let Some(p) = &opts.record_denoised {
            eprintln!("  record denoised → {}", p.display());
        }
        eprintln!("  controls: b + Enter = A/B bypass toggle · q + Enter or Ctrl-C = stop");

        // Ctrl-C / SIGTERM → stop. `set_handler` can only be installed once per
        // process; a second `denoise-live` in the same process (tests) just keeps
        // the first handler, which sets the same kind of flag.
        {
            let sh = shared.clone();
            let _ = ctrlc::set_handler(move || sh.stop.store(true, Ordering::Relaxed));
        }
        // Keyboard controls. EOF on stdin (running under a service manager with
        // stdin = /dev/null) just disables them; it does not stop the stream.
        {
            let sh = shared.clone();
            std::thread::Builder::new()
                .name("rfwhisper-keys".into())
                .spawn(move || {
                    let stdin = std::io::stdin();
                    for line in stdin.lock().lines() {
                        let Ok(line) = line else { break };
                        match line.trim().to_lowercase().as_str() {
                            "b" | "a" | "ab" => {
                                let now = !sh.bypass.load(Ordering::Relaxed);
                                sh.bypass.store(now, Ordering::Relaxed);
                                eprintln!(
                                    "  → {}",
                                    if now { "BYPASS (raw audio)" } else { "DENOISE" }
                                );
                            }
                            "q" | "quit" | "exit" => {
                                sh.stop.store(true, Ordering::Relaxed);
                                break;
                            }
                            "" => {}
                            other => {
                                eprintln!("  (unknown command {other:?}; b = A/B, q = quit)")
                            }
                        }
                    }
                })
                .expect("spawn key thread");
        }
    }

    let headless = std::env::var("CI").is_ok() || std::env::var("RFWHISPER_HEADLESS").is_ok();
    let duration = opts
        .duration
        .or(if headless && cli_controls {
            Some(0.2)
        } else {
            None
        })
        .map(Duration::from_secs_f64);
    let t0 = Instant::now();
    while !shared.stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
        if duration.is_some_and(|d| t0.elapsed() >= d) {
            shared.stop.store(true, Ordering::Relaxed);
        }
    }

    drop(in_stream);
    drop(out_stream);
    let summary = worker
        .join()
        .map_err(|_| RealtimeError::Device("denoise worker panicked".into()))??;
    if cli_controls {
        eprintln!(
            "stopped after {:.1} s of audio · proc p50 {:.1} ms p99 {:.1} ms · last latency \
             estimate ~{:.0} ms · in-drops {} · underruns {} · drift-drops {}",
            summary.seconds,
            summary.proc_p50_ms,
            summary.proc_p99_ms,
            summary.latency_ms,
            shared.in_overflow.load(Ordering::Relaxed),
            shared.out_underruns.load(Ordering::Relaxed),
            shared.drift_drops.load(Ordering::Relaxed),
        );
        if let Some(p) = &opts.record_raw {
            eprintln!("wrote {}", p.display());
        }
        if let Some(p) = &opts.record_denoised {
            eprintln!("wrote {}", p.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! `--in` / `--out` device selection (refs A8: routing audio to a named
    //! device or virtual cable has to work with the names hosts really report).

    use super::pick_device;

    /// `rfwhisper audio list` from a Windows 11 (WASAPI) report on PR #126:
    /// (name, has input, has output).
    const WASAPI: [(&str, bool, bool); 3] = [
        ("Realtek Digital Output (Realtek(R) Audio)", false, true),
        ("2779 (NVIDIA High Definition Audio)", false, true),
        ("Elgato 4K Pro Audio (2- Elgato 4K Pro)", true, false),
    ];

    /// The table `resolve_device` would build for one direction.
    fn table(want_input: bool) -> Vec<(String, bool)> {
        WASAPI
            .iter()
            .map(|&(name, has_in, has_out)| {
                (name.to_string(), if want_input { has_in } else { has_out })
            })
            .collect()
    }

    #[test]
    fn number_that_is_not_an_index_matches_a_name() {
        // `denoise-live --in "Elgato" --out "2779"`
        assert_eq!(pick_device("Elgato", "input", &table(true)), Ok(2));
        assert_eq!(pick_device("2779", "output", &table(false)), Ok(1));
    }

    #[test]
    fn valid_index_wins_over_a_name_match() {
        let outs = vec![
            ("Speakers 1".to_string(), true),
            ("Headphones".to_string(), true),
        ];
        assert_eq!(pick_device("1", "output", &outs), Ok(1));
        assert_eq!(pick_device(" 0 ", "output", &table(false)), Ok(0));
    }

    #[test]
    fn valid_index_without_the_direction_is_an_error() {
        assert_eq!(
            pick_device("2", "output", &table(false)),
            Err(
                "device 2 (Elgato 4K Pro Audio (2- Elgato 4K Pro)) has no output channels; \
                 run `rfwhisper audio list`"
                    .to_string()
            )
        );
    }

    #[test]
    fn number_matching_neither_names_both_attempts() {
        assert_eq!(
            pick_device("9999", "output", &table(false)),
            Err(
                "no device with index 9999 and no output device whose name contains \"9999\"; \
                 run `rfwhisper audio list`"
                    .to_string()
            )
        );
        // A name match on a device without the wanted direction doesn't count.
        assert_eq!(
            pick_device("2779", "input", &table(true)),
            Err(
                "no device with index 2779 and no input device whose name contains \"2779\"; \
                 run `rfwhisper audio list`"
                    .to_string()
            )
        );
    }

    #[test]
    fn name_match_needs_the_direction() {
        assert_eq!(pick_device("Realtek", "output", &table(false)), Ok(0));
        assert_eq!(
            pick_device("Elgato", "output", &table(false)),
            Err(
                "no output device whose name contains \"Elgato\"; run `rfwhisper audio list`"
                    .to_string()
            )
        );
    }

    #[test]
    fn name_match_ignores_case() {
        assert_eq!(pick_device("nvidia", "output", &table(false)), Ok(1));
        assert_eq!(pick_device("ELGATO 4K", "input", &table(true)), Ok(2));
    }

    #[test]
    fn session_recording_paths_live_under_recording_dir() {
        let (raw, den) = super::session_recording_paths();
        let dir = super::recording_dir();
        assert!(raw.starts_with(&dir), "{raw:?} not under {dir:?}");
        assert!(den.starts_with(&dir), "{den:?} not under {dir:?}");
        assert!(raw
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("-raw.wav"));
        assert!(den
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("-denoised.wav"));
    }

    #[test]
    fn civil_from_days_unix_epoch() {
        assert_eq!(super::civil_from_days(0), (1970, 1, 1));
        assert_eq!(super::civil_from_days(1), (1970, 1, 2));
        // 2000-01-01 = 10957 days after epoch.
        assert_eq!(super::civil_from_days(10_957), (2000, 1, 1));
    }
}
