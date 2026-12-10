//! Device-independent realtime signal chain (#14).
//!
//! `device rate → StreamResampler → [AdaptiveNotch] → engine.process_stream →
//! A/B mix → StreamResampler → device rate`.
//!
//! Everything here is stateful and chunking-invariant, so the cpal callbacks can
//! deliver audio in whatever block size the OS picks. Nothing touches an audio
//! device, which is what makes the realtime path unit-testable on headless CI.
//!
//! **A/B bypass.** The engine keeps running while bypassed, and the "raw" side
//! is delayed to line up sample-for-sample with the denoised side. Flipping the
//! toggle therefore never jumps in time, and a 5 ms crossfade keeps it click-free
//! — what you hear is the same moment of audio, with and without the denoiser.
//!
//! **Adaptive notch (#59).** When configured, runs at the native rate *before*
//! the NN. `last_raw` stays pre-notch (dual-waterfall "raw"); the engine sees
//! the notched stream. Bypass still returns pre-notch raw.

use std::collections::VecDeque;

use crate::denoise::DenoiseEngine;
use crate::dsp::notch::{AdaptiveNotch, AdaptiveNotchConfig, NotchSlot};
use crate::dsp::resample::StreamResampler;

/// Crossfade length for the A/B toggle, in milliseconds.
pub const BYPASS_FADE_MS: f32 = 5.0;

pub struct StreamPipeline {
    engine: Box<dyn DenoiseEngine>,
    sr_in: u32,
    sr_out: u32,
    native_sr: u32,
    rs_in: StreamResampler,
    rs_out: StreamResampler,
    native_in: Vec<f32>,
    notched: Vec<f32>,
    enhanced: Vec<f32>,
    raw_fifo: VecDeque<f32>,
    raw_aligned: Vec<f32>,
    mixed: Vec<f32>,
    notch: AdaptiveNotch,
    bypass: bool,
    /// 1.0 = fully denoised, 0.0 = fully raw.
    wet: f32,
    fade_step: f32,
}

impl StreamPipeline {
    /// Wrap `engine` for a stream arriving at `sr_in` and leaving at `sr_out`.
    /// Notch starts bypassed (`enable: false`); call [`Self::set_notch`] to arm.
    pub fn new(engine: Box<dyn DenoiseEngine>, sr_in: u32, sr_out: u32) -> Self {
        Self::with_notch(
            engine,
            sr_in,
            sr_out,
            AdaptiveNotchConfig {
                enable: false,
                sample_rate: 48_000, // overwritten below to native_sr
                ..AdaptiveNotchConfig::default()
            },
        )
    }

    /// Like [`Self::new`], but installs a notch config up front (#59).
    pub fn with_notch(
        engine: Box<dyn DenoiseEngine>,
        sr_in: u32,
        sr_out: u32,
        mut notch_cfg: AdaptiveNotchConfig,
    ) -> Self {
        let native_sr = engine.native_sr();
        notch_cfg.sample_rate = native_sr;
        let offset = engine.stream_offset();
        let mut raw_fifo = VecDeque::with_capacity(offset + 8192);
        raw_fifo.extend(std::iter::repeat(0.0).take(offset));
        Self {
            engine,
            sr_in,
            sr_out,
            native_sr,
            rs_in: StreamResampler::new(sr_in, native_sr),
            rs_out: StreamResampler::new(native_sr, sr_out),
            native_in: Vec::with_capacity(8192),
            notched: Vec::with_capacity(8192),
            enhanced: Vec::with_capacity(8192),
            raw_fifo,
            raw_aligned: Vec::with_capacity(8192),
            mixed: Vec::with_capacity(8192),
            notch: AdaptiveNotch::new(notch_cfg),
            bypass: false,
            wet: 1.0,
            fade_step: 1.0 / (BYPASS_FADE_MS / 1000.0 * native_sr as f32).max(1.0),
        }
    }

    /// Replace the adaptive-notch config (e.g. after loading a mode profile).
    /// Resets notch state; safe between sessions, not mid-callback.
    pub fn set_notch(&mut self, mut cfg: AdaptiveNotchConfig) {
        cfg.sample_rate = self.native_sr;
        self.notch = AdaptiveNotch::new(cfg);
    }

    pub fn notch_enabled(&self) -> bool {
        !self.notch.is_bypassed()
    }

    /// Active / pending tracker slots for GUI markers + telemetry (#59 / #73).
    pub fn notch_slots(&self) -> &[NotchSlot] {
        self.notch.slots()
    }

    /// Route the raw (aligned) signal to the output instead of the denoised one.
    pub fn set_bypass(&mut self, bypass: bool) {
        self.bypass = bypass;
    }

    pub fn bypass(&self) -> bool {
        self.bypass
    }

    pub fn engine_name(&self) -> &'static str {
        self.engine.name()
    }

    pub fn sr_in(&self) -> u32 {
        self.sr_in
    }

    pub fn sr_out(&self) -> u32 {
        self.sr_out
    }

    /// Sample rate of [`Self::last_raw`] / [`Self::last_denoised`].
    pub fn native_sr(&self) -> u32 {
        self.native_sr
    }

    /// Algorithmic latency of the chain (resamplers + engine), in milliseconds.
    /// The adaptive notch is sample-accurate (no hop delay), so it does not add
    /// to this figure. Device buffers and queueing come on top.
    pub fn latency_ms(&self) -> f64 {
        let n = self.native_sr as f64;
        1000.0
            * (self.rs_in.delay_out() / n
                + self.engine.stream_latency() as f64 / n
                + self.rs_out.delay_out() / self.sr_out as f64)
    }

    /// Process one chunk at `sr_in`; append output at `sr_out` to `out`.
    pub fn process(&mut self, x: &[f32], out: &mut Vec<f32>) {
        self.native_in.clear();
        self.rs_in.process(x, &mut self.native_in);
        // Pre-notch raw for A/B + dual waterfall.
        self.raw_fifo.extend(self.native_in.iter().copied());

        self.notch.process(&self.native_in, &mut self.notched);

        self.enhanced.clear();
        self.engine
            .process_stream(&self.notched, &mut self.enhanced);

        self.raw_aligned.clear();
        self.mixed.clear();
        let target = if self.bypass { 0.0 } else { 1.0 };
        for &e in &self.enhanced {
            let r = self.raw_fifo.pop_front().unwrap_or(0.0);
            self.raw_aligned.push(r);
            if self.wet < target {
                self.wet = (self.wet + self.fade_step).min(target);
            } else if self.wet > target {
                self.wet = (self.wet - self.fade_step).max(target);
            }
            self.mixed.push(self.wet * e + (1.0 - self.wet) * r);
        }
        self.rs_out.process(&self.mixed, out);
    }

    /// Raw input from the last [`Self::process`] call at the native rate,
    /// time-aligned sample-for-sample with [`Self::last_denoised`].
    /// Pre-notch (antenna-side).
    pub fn last_raw(&self) -> &[f32] {
        &self.raw_aligned
    }

    /// Engine output from the last [`Self::process`] call at the native rate
    /// (independent of the A/B state). Engine saw the notched stream.
    pub fn last_denoised(&self) -> &[f32] {
        &self.enhanced
    }

    /// A/B-mixed output from the last [`Self::process`] call at the native rate
    /// — what the operator hears (before the device-rate resampler). Used by
    /// the single waterfall tap (#71); dual raw/denoised docks are #72.
    pub fn last_mixed(&self) -> &[f32] {
        &self.mixed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::denoise::select_engine;
    use crate::dsp::notch::AdaptiveNotchConfig;
    use std::f32::consts::PI;
    use std::time::Instant;

    #[test]
    fn stub_diverges_after_silence_warmup_like_worker() {
        let engine = select_engine("spectral_stub").unwrap();
        let mut pipe = StreamPipeline::new(engine, 48_000, 48_000);
        let mut out = Vec::new();
        // Worker warm-up: ~200 ms of silence (previously zeroed the noise floor).
        pipe.process(&vec![0.0f32; 48_000 / 5], &mut out);
        out.clear();
        let mut max_diff = 0.0f32;
        let mut n = 0usize;
        for i in 0..100 {
            let mut chunk = vec![0.0f32; 480];
            for (j, s) in chunk.iter_mut().enumerate() {
                let t = (i * 480 + j) as f32 / 48_000.0;
                *s = 0.3 * (2.0 * PI * 800.0 * t).sin()
                    + 0.25 * (((i * 480 + j) * 1103515245 % 2000) as f32 / 1000.0 - 1.0);
            }
            pipe.process(&chunk, &mut out);
            for (&r, &d) in pipe.last_raw().iter().zip(pipe.last_denoised()) {
                max_diff = max_diff.max((r - d).abs());
                n += 1;
            }
            out.clear();
        }
        assert!(n > 0);
        assert!(
            max_diff > 1e-3,
            "stub still identity after silence warmup (max_diff={max_diff})"
        );
    }

    fn tone(sr: u32, hz: f32, seconds: f32, amp: f32) -> Vec<f32> {
        let n = (sr as f32 * seconds) as usize;
        (0..n)
            .map(|i| amp * (2.0 * PI * hz * i as f32 / sr as f32).sin())
            .collect()
    }

    fn band_rms(x: &[f32], sr: u32, hz: f32) -> f32 {
        let w = 2.0 * PI * hz / sr as f32;
        let mut c = 0.0f64;
        let mut s = 0.0f64;
        let n = x.len() as f64;
        for (i, &v) in x.iter().enumerate() {
            let t = i as f32;
            c += v as f64 * (w * t).cos() as f64;
            s += v as f64 * (w * t).sin() as f64;
        }
        (((c * c + s * s) / (n * n / 4.0)).sqrt()) as f32
    }

    #[test]
    fn notch_in_pipeline_kills_birdie_with_passthrough() {
        let sr = 48_000u32;
        let birdie = tone(sr, 700.0, 1.0, 0.1);
        let speech = tone(sr, 1000.0, 1.0, 0.02);
        let x: Vec<f32> = birdie.iter().zip(&speech).map(|(a, b)| a + b).collect();
        let engine = select_engine("passthrough").unwrap();
        let mut pipe = StreamPipeline::with_notch(
            engine,
            sr,
            sr,
            AdaptiveNotchConfig {
                enable: true,
                sample_rate: sr,
                bandwidth_hz: 40.0,
                detect_snr_db: 12.0,
                hold_ms: 40.0,
                max_carriers: 2,
                ..AdaptiveNotchConfig::default()
            },
        );
        let mut y = Vec::new();
        let mut out = Vec::new();
        for chunk in x.chunks(480) {
            out.clear(); // process() appends; callers must clear between hops
            pipe.process(chunk, &mut out);
            y.extend_from_slice(&out);
        }
        let skip = (sr as f32 * 0.4) as usize;
        let f = pipe
            .notch_slots()
            .iter()
            .filter(|s| s.active)
            .map(|s| s.freq_hz)
            .next()
            .unwrap_or(700.0);
        let xin = &x[skip..y.len().min(x.len())];
        let yin = &y[skip..y.len().min(x.len())];
        let atten = 20.0 * (band_rms(xin, sr, f) / band_rms(yin, sr, f).max(1e-12)).log10();
        eprintln!(
            "pipeline notch atten={atten:.1} dB @ {f:.1} Hz (y={})",
            y.len()
        );
        assert!(
            atten >= 30.0,
            "pipeline notch expected ≥ 30 dB, got {atten:.1}"
        );
        assert!(pipe.notch_enabled());
    }

    #[test]
    fn notch_adds_under_5ms_proc_budget_vs_baseline() {
        // #59: notch-stage budget ≤ +5 ms vs the same passthrough chain.
        let sr = 48_000u32;
        let x = tone(sr, 700.0, 2.0, 0.1);
        let block = 480usize;

        let time_pipe = |notch_on: bool| -> (f64, f64) {
            let engine = select_engine("passthrough").unwrap();
            let mut pipe = if notch_on {
                StreamPipeline::with_notch(
                    engine,
                    sr,
                    sr,
                    AdaptiveNotchConfig {
                        enable: true,
                        sample_rate: sr,
                        detect_snr_db: 12.0,
                        hold_ms: 40.0,
                        ..AdaptiveNotchConfig::default()
                    },
                )
            } else {
                StreamPipeline::new(engine, sr, sr)
            };
            let mut out = Vec::new();
            // Warm-up.
            pipe.process(&x[..block], &mut out);
            let mut times = Vec::new();
            let mut i = block;
            while i + block <= x.len() {
                out.clear();
                let t0 = Instant::now();
                pipe.process(&x[i..i + block], &mut out);
                times.push(t0.elapsed().as_secs_f64() * 1000.0);
                i += block;
            }
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let idx = ((times.len() as f64) * 0.99) as usize;
            let p99 = times[idx.min(times.len() - 1)];
            (p99, pipe.latency_ms())
        };

        let (base, lat0) = time_pipe(false);
        let (with, lat1) = time_pipe(true);
        let delta = with - base;
        eprintln!(
            "notch proc p99 delta={delta:.3} ms (base={base:.3} with={with:.3}); \
             algorithmic {lat0:.3} → {lat1:.3} ms"
        );
        assert!(
            (lat1 - lat0).abs() < 1e-6,
            "sample-accurate notch must not change algorithmic latency"
        );
        assert!(
            delta <= 5.0,
            "notch stage exceeded +5 ms budget: delta={delta:.3} ms"
        );
    }
}
