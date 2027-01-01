//! `rfwhisper` CLI entrypoint (clap).

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

use rfwhisper::bench;
use rfwhisper::constants::DEFAULT_BLOCKSIZE;
use rfwhisper::denoise::select_engine;
use rfwhisper::models::fetch;
use rfwhisper::profiles;
use rfwhisper::realtime;
use rfwhisper::samples;

#[derive(Parser)]
#[command(
    name = "rfwhisper",
    about = "Real-time AI denoising for ham radio (local-first, GPLv3+)",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Offline WAV denoise (float PCM; resamples to model rate internally).
    Denoise(DenoiseArgs),
    /// Real-time: input device index -> output device (virtual cable).
    DenoiseLive(DenoiseLiveArgs),
    /// PortAudio-style device helpers.
    Audio {
        #[command(subcommand)]
        command: AudioCommand,
    },
    /// Native GUI (device picker, A/B, record, telemetry). Requires `--features gui`.
    Gui,
    /// Mode profiles (SSB/CW/FT8/… YAML tunables).
    Profiles {
        #[command(subcommand)]
        command: ProfilesCommand,
    },
    /// Model download and verification.
    Models {
        #[command(subcommand)]
        command: ModelsCommand,
    },
    /// Benchmark helpers (A4/A5).
    Bench {
        #[command(subcommand)]
        command: BenchCommand,
    },
    /// Deterministic synthetic test signals (refs #19).
    Samples {
        #[command(subcommand)]
        command: SamplesCommand,
    },
}

#[derive(Subcommand)]
enum SamplesCommand {
    /// Generate a test WAV (seeded — same flags always produce the same file).
    Synth(SynthArgs),
    /// List available signal kinds, noise kinds, and named presets.
    List,
}

/// Every generator `samples synth` can emit, clean and noise in one namespace.
///
/// `Speech` and `Impulses` are the pre-reconciliation names for `Ssb` and `Qrn`.
/// CONTRIBUTING tells contributors to paste `samples synth` invocations into PR
/// testing criteria, so those spellings stay valid rather than silently failing
/// in an already-written PR.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum SignalKind {
    /// Formant-model voice band-limited to the 300 Hz-2.7 kHz SSB passband.
    Ssb,
    /// Alias for `ssb`.
    Speech,
    /// Keyed 600 Hz CW ("CQ", 20 WPM, 5 ms raised-cosine edges).
    Cw,
    /// FT8-shaped 8-GFSK: 6.25 Hz tone spacing, 0.16 s symbols.
    Ft8,
    /// Recovered narrowband-FM audio (wider passband than SSB).
    VhfFm,
    /// Gaussian white noise.
    White,
    /// 60 Hz powerline buzz: 30 harmonics with per-harmonic wobble.
    Powerline,
    /// Solar/MPPT inverter switching: a ringing impulse train.
    Inverter,
    /// VDSL / PLC hash: band-limited noise plus residual carriers.
    Vdsl,
    /// Atmospheric-QRN static crashes (Poisson-timed).
    Qrn,
    /// Alias for `qrn`.
    Impulses,
    /// clean + noise mixed at --snr-db (see --clean / --noise / --preset).
    Mix,
}

impl SignalKind {
    /// The clean-signal generator this kind maps to, if it is one.
    fn as_signal(self) -> Option<samples::SignalKind> {
        match self {
            Self::Ssb | Self::Speech => Some(samples::SignalKind::Ssb),
            Self::Cw => Some(samples::SignalKind::Cw),
            Self::Ft8 => Some(samples::SignalKind::Ft8),
            Self::VhfFm => Some(samples::SignalKind::VhfFm),
            _ => None,
        }
    }

    /// The noise generator this kind maps to, if it is one.
    fn as_noise(self) -> Option<samples::NoiseKind> {
        match self {
            Self::White => Some(samples::NoiseKind::White),
            Self::Powerline => Some(samples::NoiseKind::Powerline),
            Self::Inverter => Some(samples::NoiseKind::Inverter),
            Self::Vdsl => Some(samples::NoiseKind::Vdsl),
            Self::Qrn | Self::Impulses => Some(samples::NoiseKind::Qrn),
            _ => None,
        }
    }
}

#[derive(Args)]
struct SynthArgs {
    /// What to generate. Optional with --preset (which implies `mix`).
    #[arg(long, value_enum, required_unless_present = "preset")]
    kind: Option<SignalKind>,
    #[arg(long, short)]
    out: PathBuf,
    #[arg(long, default_value_t = 5.0)]
    seconds: f64,
    #[arg(long, default_value_t = 48_000)]
    sr: u32,
    #[arg(long, default_value_t = 7)]
    seed: u64,
    /// For --kind mix: the clean component.
    #[arg(long, value_enum, default_value = "speech")]
    clean: SignalKind,
    /// For --kind mix: the noise component.
    #[arg(long, value_enum, default_value = "powerline")]
    noise: SignalKind,
    /// For --kind mix: target SNR of clean vs noise, in dB.
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    snr_db: f64,
    /// For --kind mix: also write the clean reference here (for denoise --reference).
    #[arg(long)]
    clean_out: Option<PathBuf>,
    /// A named clean/noise/SNR combination (implies --kind mix, overrides
    /// --clean / --noise / --snr-db). See `rfwhisper samples list`.
    #[arg(long)]
    preset: Option<String>,
}

fn cmd_samples_list() {
    println!("signals:  ssb (speech)  cw  ft8  vhf-fm");
    println!("noise:    powerline  inverter  vdsl  qrn (impulses)  white");
    println!(
        "
presets (--preset <name>, implies --kind mix):"
    );
    for p in &samples::PRESETS {
        println!(
            "  {:<22} {} + {} @ {:+.0} dB SNR",
            p.name,
            p.signal.as_str(),
            p.noise.as_str(),
            p.snr_db
        );
    }
}

fn cmd_samples_synth(args: SynthArgs) -> Result<(), String> {
    // A preset names the whole triple, so it implies mix and wins over the flags.
    let resolved = match &args.preset {
        Some(name) => Some(
            *samples::preset(name)
                .ok_or_else(|| format!("unknown preset {name:?}; run `rfwhisper samples list`"))?,
        ),
        None => None,
    };

    let kind = args.kind.unwrap_or(SignalKind::Mix);
    if resolved.is_some() || kind == SignalKind::Mix {
        let (sig, noise, snr) = match resolved {
            Some(p) => (p.signal, p.noise, p.snr_db),
            None => (
                args.clean
                    .as_signal()
                    .ok_or_else(|| format!("--clean {:?} is a noise kind", args.clean))?,
                args.noise
                    .as_noise()
                    .ok_or_else(|| format!("--noise {:?} is a signal kind", args.noise))?,
                args.snr_db,
            ),
        };
        let fx = samples::render_mix(sig, noise, snr, args.sr, args.seconds, args.seed)
            .map_err(|e| e.to_string())?;
        samples::write_wav(&args.out, &fx.noisy, fx.sr).map_err(|e| e.to_string())?;
        if let Some(clean_out) = &args.clean_out {
            samples::write_wav(clean_out, &fx.clean, fx.sr).map_err(|e| e.to_string())?;
            println!("wrote clean reference {}", clean_out.display());
        }
        println!(
            "wrote {} (mix: {} + {} @ {:+.1} dB, {:.1}s @ {} Hz, seed {})",
            args.out.display(),
            sig.as_str(),
            noise.as_str(),
            snr,
            args.seconds,
            args.sr,
            args.seed
        );
        if fx.headroom_scale < 1.0 {
            // Deeply negative SNRs push the mix well above full scale; both
            // channels are scaled together so the ratio is untouched.
            println!(
                "note: scaled both channels by {:.4} to fit headroom (SNR unchanged)",
                fx.headroom_scale
            );
        }
        return Ok(());
    }

    let signal = if let Some(sig) = kind.as_signal() {
        sig.render(args.sr, args.seconds, args.seed)
    } else if let Some(noise) = kind.as_noise() {
        noise.render(args.sr, args.seconds, args.seed)
    } else {
        return Err(format!("{kind:?} cannot be generated on its own"));
    }
    .map_err(|e| e.to_string())?;

    samples::write_wav(&args.out, &signal, args.sr).map_err(|e| e.to_string())?;
    println!(
        "wrote {} ({:?}, {:.1}s @ {} Hz, seed {})",
        args.out.display(),
        kind,
        args.seconds,
        args.sr,
        args.seed
    );
    Ok(())
}
#[derive(Args)]
struct DenoiseArgs {
    #[arg(long, short)]
    input: PathBuf,
    #[arg(long, short)]
    output: PathBuf,
    /// deepfilternet3 (voice) | passthrough (no processing) | spectral_stub.
    #[arg(long, short, default_value = "deepfilternet3")]
    model: String,
    /// Mode profile (`default`, `ssb`, `cw`, `ft8`, …). See `rfwhisper profiles list`.
    #[arg(long, default_value = "default")]
    profile: String,
    /// Clean reference WAV; when given, the report includes snr_gain_db (A1).
    #[arg(long)]
    reference: Option<PathBuf>,
    #[arg(long)]
    report: Option<PathBuf>,
    /// Write a self-contained before/after HTML report to this path (#115).
    /// `report.json`'s `spectrogram_path` then points at it.
    #[arg(long)]
    spectrogram: Option<PathBuf>,
}

#[derive(Args)]
struct DenoiseLiveArgs {
    /// Input device: index from `rfwhisper audio list`, or part of its name
    /// (e.g. "USB Audio CODEC"); a number that isn't a valid index is matched
    /// as a name. System default when omitted.
    #[arg(long = "in")]
    in_dev: Option<String>,
    /// Output device: index or part of its name (e.g. "CABLE Input",
    /// "BlackHole"); a number that isn't a valid index is matched as a name.
    /// System default when omitted.
    #[arg(long = "out")]
    out_dev: Option<String>,
    /// deepfilternet3 (voice) | passthrough (no processing; digital modes) |
    /// spectral_stub (classical test path).
    #[arg(long, short, default_value = "deepfilternet3")]
    model: String,
    /// Mode profile (`default`, `ssb`, `cw`, `ft8`, …). See `rfwhisper profiles list`.
    #[arg(long, default_value = "default")]
    profile: String,
    /// Processing block in input-rate samples.
    #[arg(long, default_value_t = DEFAULT_BLOCKSIZE)]
    blocksize: usize,
    /// Input channel carrying receive audio (0 = left/first, 1 = right).
    #[arg(long, default_value_t = 0)]
    in_channel: usize,
    /// Start with the denoiser bypassed (raw audio); toggle with b + Enter.
    #[arg(long)]
    bypass: bool,
    /// Record the raw input to this WAV (48 kHz float, aligned with --record-denoised).
    #[arg(long)]
    record_raw: Option<PathBuf>,
    /// Record the denoised audio to this WAV (48 kHz float, aligned with --record-raw).
    #[arg(long)]
    record_denoised: Option<PathBuf>,
    /// Stop automatically after this many seconds.
    #[arg(long)]
    duration: Option<f64>,
    /// No once-per-second telemetry line.
    #[arg(long, short)]
    quiet: bool,
}

#[derive(Subcommand)]
enum AudioCommand {
    /// List audio devices.
    List,
}

#[derive(Subcommand)]
enum ProfilesCommand {
    /// List packaged + user (`~/.config/rfwhisper/profiles/`) profiles.
    List,
    /// Print one profile as JSON (after load + validation).
    Show { name: String },
}

#[derive(Subcommand)]
enum ModelsCommand {
    /// Download pre-converted models with optional SHA-256 verification.
    Fetch {
        /// Do not download.
        #[arg(long)]
        no_network: bool,
        /// Verify on-disk SHAs only.
        #[arg(long)]
        verify_only: bool,
    },
}

#[derive(Subcommand)]
enum BenchCommand {
    /// Streaming latency probe on a WAV: per-block processing time (p50/p99)
    /// plus the chain's algorithmic latency, through the same pipeline
    /// `denoise-live` uses. Excludes sound-card buffers.
    Latency {
        path: PathBuf,
        #[arg(long, default_value = "deepfilternet3")]
        model: String,
        #[arg(long, default_value_t = 480)]
        block: usize,
    },
    /// RTF (wall/audio) on a WAV file.
    Rtf {
        path: PathBuf,
        #[arg(long, default_value = "deepfilternet3")]
        model: String,
    },
}

fn resolve_model(name: &str) -> String {
    if std::env::var("RFWHISPER_FORCE_STUB").as_deref() == Ok("1") {
        "spectral_stub".to_string()
    } else {
        name.to_string()
    }
}

/// Exit codes per issue #16: 0 success, 2 unsupported input, 3 model load failure.
/// Unknown `--profile` also uses 2 (#53).
const EXIT_BAD_INPUT: u8 = 2;
const EXIT_MODEL_FAILURE: u8 = 3;

fn read_mono_strict(path: &std::path::Path) -> Result<(Vec<f32>, u32), (u8, String)> {
    let reader = hound::WavReader::open(path).map_err(|e| {
        (
            EXIT_BAD_INPUT,
            format!("cannot read {}: {e}", path.display()),
        )
    })?;
    if reader.spec().channels != 1 {
        return Err((
            EXIT_BAD_INPUT,
            format!(
                "{} has {} channels; rfwhisper denoise expects mono — split channels first",
                path.display(),
                reader.spec().channels
            ),
        ));
    }
    drop(reader);
    bench::read_wav_mono(path).map_err(|e| (EXIT_BAD_INPUT, e.to_string()))
}

fn cmd_denoise(args: DenoiseArgs) -> Result<(), (u8, String)> {
    let profile = profiles::load(&args.profile).map_err(|e| (EXIT_BAD_INPUT, e.to_string()))?;
    eprintln!(
        "profile={} notch_enable={} nn_aggressiveness={:.2}",
        profile.name, profile.notch_enable, profile.nn_aggressiveness
    );
    let (raw, sr) = read_mono_strict(&args.input)?;
    // Pre-NN adaptive notch (#58). Live path uses the same stage inside
    // StreamPipeline (#59); offline applies it here before process_file.
    let notched = profiles::apply_notch(&profile, &raw, sr);
    let model = resolve_model(&args.model);
    let mut eng = select_engine(&model).map_err(|e| (EXIT_MODEL_FAILURE, e.to_string()))?;
    let (y, stats) = eng.process_file(&notched, sr);

    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: sr,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let io_err = |e: String| (1u8, e);
    let mut writer =
        hound::WavWriter::create(&args.output, spec).map_err(|e| io_err(e.to_string()))?;
    for v in &y {
        writer.write_sample(*v).map_err(|e| io_err(e.to_string()))?;
    }
    writer.finalize().map_err(|e| io_err(e.to_string()))?;

    let f64s = |v: &[f32]| v.iter().map(|x| *x as f64).collect::<Vec<f64>>();

    // Read the clean reference once; it feeds both the A1 gain and the HTML report.
    let clean = match &args.reference {
        None => None,
        Some(ref_path) => {
            let (clean, ref_sr) = read_mono_strict(ref_path)?;
            if ref_sr != sr {
                return Err((
                    EXIT_BAD_INPUT,
                    format!("reference sample rate {ref_sr} != input sample rate {sr}"),
                ));
            }
            Some(f64s(&clean))
        }
    };

    // snr_gain_db (A1): matched-filter gain of denoised vs noisy against the clean ref.
    // "noisy" is the on-disk input (pre-notch) so A1 stays comparable across profiles.
    let (noisy_f64, denoised_f64) = (f64s(&raw), f64s(&y));
    let snr_gain_db = match &clean {
        None => serde_json::Value::Null,
        Some(clean) => {
            let gain =
                rfwhisper::dsp::metrics::effective_snr_gain(clean, &noisy_f64, &denoised_f64, sr)
                    .map_err(|e| (EXIT_BAD_INPUT, e.to_string()))?;
            // JSON has no inf/nan; the sentinels degrade to null with a note on stdout.
            if gain.is_finite() {
                serde_json::json!(gain)
            } else {
                eprintln!("note: snr gain sentinel ({gain}); reported as null");
                serde_json::Value::Null
            }
        }
    };

    let actual_model = eng.name();
    // Self-contained before/after HTML report (#115).
    let spectrogram_path = match &args.spectrogram {
        None => serde_json::Value::Null,
        Some(html_path) => {
            let data = rfwhisper::report::build_report(
                actual_model,
                &noisy_f64,
                &denoised_f64,
                clean.as_deref(),
                sr,
            )
            .map_err(|e| (EXIT_BAD_INPUT, e.to_string()))?;
            rfwhisper::report::write_html(html_path, &data).map_err(|e| io_err(e.to_string()))?;
            serde_json::json!(html_path.display().to_string())
        }
    };

    let rep = serde_json::json!({
        "model": actual_model,
        "profile": profile.name,
        "notch_enable": profile.notch_enable,
        "input": args.input.display().to_string(),
        "output": args.output.display().to_string(),
        "sr": sr,
        "duration_s": stats.seconds_audio,
        "inference_time_ms": stats.wall_seconds * 1000.0,
        "rtf": stats.rtf(),
        "snr_gain_db": snr_gain_db,
        "spectrogram_path": spectrogram_path,
    });
    let rendered = serde_json::to_string_pretty(&rep).expect("serialize report");
    println!("{rendered}");
    if let Some(report) = args.report {
        std::fs::write(&report, &rendered).map_err(|e| io_err(e.to_string()))?;
    }
    Ok(())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Command::Denoise(args) = cli.command {
        return match cmd_denoise(args) {
            Ok(()) => ExitCode::SUCCESS,
            Err((code, msg)) => {
                eprintln!("error: {msg}");
                ExitCode::from(code)
            }
        };
    }
    let result: Result<i32, String> = match cli.command {
        Command::Denoise(_) => unreachable!("handled above"),
        Command::DenoiseLive(args) => match profiles::load(&args.profile) {
            Err(e) => Err(e.to_string()),
            Ok(profile) => {
                let blocksize = match profile.blocksize_override {
                    Some(bs) if args.blocksize == DEFAULT_BLOCKSIZE => bs,
                    _ => args.blocksize,
                };
                realtime::stream_denoise(&realtime::LiveOptions {
                    input: args.in_dev,
                    output: args.out_dev,
                    model: resolve_model(&args.model),
                    profile: profile.name.clone(),
                    blocksize,
                    in_channel: args.in_channel,
                    bypass: args.bypass,
                    record_raw: args.record_raw,
                    record_denoised: args.record_denoised,
                    duration: args.duration,
                    quiet: args.quiet,
                })
                .map(|()| 0)
                .map_err(|e| e.to_string())
            }
        },
        Command::Profiles {
            command: ProfilesCommand::List,
        } => {
            for name in profiles::list_available() {
                match profiles::load(&name) {
                    Ok(p) => println!(
                        "{:<12} notch={}  nn={:.2}  band={:?} Hz",
                        p.name,
                        if p.notch_enable { "on " } else { "off" },
                        p.nn_aggressiveness,
                        p.audio_bandpass_hz
                    ),
                    Err(e) => println!("{name:<12} (error: {e})"),
                }
            }
            Ok(0)
        }
        Command::Profiles {
            command: ProfilesCommand::Show { name },
        } => match profiles::load(&name) {
            Ok(p) => {
                println!("{}", serde_json::to_string_pretty(&p).unwrap());
                Ok(0)
            }
            Err(e) => Err(e.to_string()),
        },
        Command::Audio {
            command: AudioCommand::List,
        } => realtime::list_devices()
            .map(|()| 0)
            .map_err(|e| e.to_string()),
        Command::Gui => {
            #[cfg(feature = "gui")]
            {
                rfwhisper::gui::run().map(|()| 0).map_err(|e| e.to_string())
            }
            #[cfg(not(feature = "gui"))]
            {
                eprintln!(
                    "GUI support is not in this binary. Rebuild with:\n  \
                     cargo install --path . --features gui\n\
                     or: cargo run --features gui -- gui\n\
                     Meanwhile use `rfwhisper denoise-live` (same controls on the CLI)."
                );
                Ok(2)
            }
        }
        Command::Models {
            command:
                ModelsCommand::Fetch {
                    no_network,
                    verify_only,
                },
        } => Ok(fetch::run(no_network, verify_only)),
        Command::Bench { command } => match command {
            BenchCommand::Latency { path, model, block } => {
                bench::measure_file_latency(&path, &model, block)
                    .map(|r| {
                        println!(
                            "model={} block={block} n={}\n\
                             processing per block: p50={:.2} ms p99={:.2} ms max={:.2} ms\n\
                             algorithmic latency (resample + model): {:.1} ms\n\
                             block buffering: {:.1} ms\n\
                             pipeline total (excl. sound-card buffers): ~{:.1} ms p99",
                            r.engine,
                            r.n_chunks,
                            r.p50_ms,
                            r.p99_ms,
                            r.max_ms,
                            r.algorithmic_ms,
                            r.block_ms,
                            r.algorithmic_ms + r.block_ms + r.p99_ms
                        );
                        println!(
                            "A4 budget is < 100 ms p99 end to end; add your sound card's \
                             input + output buffering (typically 10-40 ms) — \
                             `rfwhisper denoise-live` prints the live estimate."
                        );
                        0
                    })
                    .map_err(|e| e.to_string())
            }
            BenchCommand::Rtf { path, model } => bench::measure_file_rtf(&path, &model)
                .map(|(rtf, seconds)| {
                    println!("RTF={rtf:.4} (A5: < 0.5 on reference CPU) seconds={seconds:.2}");
                    0
                })
                .map_err(|e| e.to_string()),
        },
        Command::Samples {
            command: SamplesCommand::Synth(args),
        } => cmd_samples_synth(args).map(|()| 0),
        Command::Samples {
            command: SamplesCommand::List,
        } => {
            cmd_samples_list();
            Ok(0)
        }
    };
    match result {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(msg) => {
            eprintln!("error: {msg}");
            // Unknown / malformed --profile → exit 2 (#53), same as bad input.
            if msg.contains("unknown profile") || msg.contains("malformed profile") {
                ExitCode::from(EXIT_BAD_INPUT)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
