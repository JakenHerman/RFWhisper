//! Adaptive narrowband notch — pre-NN birdie killer (#58, ADR 0002).
//!
//! Spectral peak tracker + second-order IIR notches. A carrier must exceed the
//! noise floor by `detect_snr_db` and remain stable for `hold_ms` before a slot
//! engages, so CW keying and FT8 tone hops do not instantly lock.

use std::f32::consts::PI;

use realfft::RealFftPlanner;

/// Tunables (also driven by mode profiles).
#[derive(Debug, Clone, PartialEq)]
pub struct AdaptiveNotchConfig {
    pub enable: bool,
    pub sample_rate: u32,
    /// -3 dB bandwidth of each engaged notch, Hz.
    pub bandwidth_hz: f32,
    /// Maximum simultaneous notches.
    pub max_carriers: usize,
    /// Peak must exceed the spectral noise floor by this many dB.
    pub detect_snr_db: f32,
    /// Peak must stay in the same bin this long before engaging.
    pub hold_ms: f32,
    /// Analysis FFT size (power of two).
    pub n_fft: usize,
    /// Hop between analysis frames.
    pub hop: usize,
}

impl Default for AdaptiveNotchConfig {
    fn default() -> Self {
        Self {
            enable: true,
            sample_rate: 48_000,
            bandwidth_hz: 30.0,
            max_carriers: 4,
            detect_snr_db: 18.0,
            hold_ms: 80.0,
            n_fft: 2048,
            hop: 512,
        }
    }
}

/// One engaged (or pending) tracker slot.
#[derive(Debug, Clone)]
pub struct NotchSlot {
    pub freq_hz: f32,
    pub active: bool,
    /// Rough attenuation estimate in dB (positive = removed power).
    pub atten_db: f32,
    bin: usize,
    hold_frames: u32,
    biquad: Option<NotchBiquad>,
}

#[derive(Debug, Clone, Copy)]
struct NotchBiquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    s1: f32,
    s2: f32,
}

impl NotchBiquad {
    /// Audio EQ Cookbook notch at `freq_hz` with -3 dB bandwidth `bw_hz`.
    fn design(freq_hz: f32, bw_hz: f32, sr: f32) -> Self {
        let f0 = freq_hz.clamp(1.0, sr * 0.49);
        let bw = bw_hz.clamp(1.0, f0.max(2.0));
        let w0 = 2.0 * PI * f0 / sr;
        let q = (f0 / bw).max(0.5);
        let alpha = (w0.sin()) / (2.0 * q);
        let cos_w0 = w0.cos();
        let a0 = 1.0 + alpha;
        Self {
            b0: 1.0 / a0,
            b1: (-2.0 * cos_w0) / a0,
            b2: 1.0 / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            s1: 0.0,
            s2: 0.0,
        }
    }

    fn process_sample(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.s1;
        self.s1 = self.b1 * x - self.a1 * y + self.s2;
        self.s2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Gated multi-slot adaptive notch.
pub struct AdaptiveNotch {
    cfg: AdaptiveNotchConfig,
    /// Newest-at-end analysis window (length `n_fft`).
    history: Vec<f32>,
    history_filled: usize,
    hop_pending: Vec<f32>,
    slots: Vec<NotchSlot>,
    hold_need: u32,
    // FFT scratch (preallocated).
    r2c: std::sync::Arc<dyn realfft::RealToComplex<f32>>,
    time_buf: Vec<f32>,
    spec_buf: Vec<realfft::num_complex::Complex<f32>>,
    window: Vec<f32>,
    mag: Vec<f32>,
    frames: u64,
}

impl AdaptiveNotch {
    pub fn new(cfg: AdaptiveNotchConfig) -> Self {
        let n_fft = cfg.n_fft.max(64).next_power_of_two();
        let mut planner = RealFftPlanner::<f32>::new();
        let r2c = planner.plan_fft_forward(n_fft);
        let spec_buf = r2c.make_output_vec();
        let hold_need = ((cfg.hold_ms / 1000.0) * (cfg.sample_rate as f32) / cfg.hop as f32)
            .ceil()
            .max(1.0) as u32;
        let window: Vec<f32> = (0..n_fft)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / n_fft as f32).cos())
            .collect();
        Self {
            history: vec![0.0; n_fft],
            history_filled: 0,
            hop_pending: Vec::with_capacity(cfg.hop * 2),
            slots: Vec::with_capacity(cfg.max_carriers),
            hold_need,
            r2c,
            time_buf: vec![0.0; n_fft],
            spec_buf,
            window,
            mag: vec![0.0; n_fft / 2 + 1],
            frames: 0,
            cfg: AdaptiveNotchConfig { n_fft, ..cfg },
        }
    }

    pub fn config(&self) -> &AdaptiveNotchConfig {
        &self.cfg
    }

    pub fn slots(&self) -> &[NotchSlot] {
        &self.slots
    }

    pub fn is_bypassed(&self) -> bool {
        !self.cfg.enable
    }

    /// Process mono PCM at `sample_rate`. When disabled, copies `x` → `out`.
    ///
    /// **Sample-accurate:** `out.len() == x.len()` always. Analysis runs every
    /// `hop` samples; the IIR notches apply immediately (no hop buffering
    /// delay) so this is safe in [`crate::realtime::pipeline::StreamPipeline`].
    pub fn process(&mut self, x: &[f32], out: &mut Vec<f32>) {
        out.clear();
        if !self.cfg.enable {
            out.extend_from_slice(x);
            return;
        }
        out.reserve(x.len());
        let hop = self.cfg.hop;
        let n_fft = self.cfg.n_fft;
        for &s in x {
            // Apply currently engaged notches first (zero algorithmic delay).
            let mut y = s;
            for slot in &mut self.slots {
                if let Some(bq) = slot.biquad.as_mut() {
                    let before = y;
                    y = bq.process_sample(y);
                    let ratio = before.abs() / y.abs().max(1e-9);
                    if ratio > 1.0 {
                        let db = 20.0 * ratio.log10();
                        slot.atten_db = slot.atten_db * 0.99 + db * 0.01;
                    }
                }
            }
            out.push(y);

            // Accumulate for spectral analysis.
            self.hop_pending.push(s);
            if self.hop_pending.len() < hop {
                continue;
            }
            let hop_samples: Vec<f32> = self.hop_pending.drain(..hop).collect();
            if self.history_filled >= n_fft {
                self.history.copy_within(hop.., 0);
                self.history[n_fft - hop..].copy_from_slice(&hop_samples);
            } else {
                let room = n_fft - self.history_filled;
                let take = hop.min(room);
                self.history[self.history_filled..self.history_filled + take]
                    .copy_from_slice(&hop_samples[..take]);
                self.history_filled += take;
                if take < hop {
                    let rest = &hop_samples[take..];
                    self.history.copy_within(rest.len().., 0);
                    let start = n_fft - rest.len();
                    self.history[start..].copy_from_slice(rest);
                    self.history_filled = n_fft;
                }
            }
            if self.history_filled >= n_fft {
                let frame = self.history.clone();
                self.analyze_and_update(&frame);
            }
            self.frames += 1;
        }
    }
}

/// Maximize Goertzel magnitude around `f0` within ±bin_hz/2.
fn refine_freq(x: &[f32], sr: f32, f0: f32, bin_hz: f32) -> f32 {
    let mut best_f = f0;
    let mut best_m = 0.0f32;
    // 11 probes across one bin.
    for i in 0..11 {
        let f = f0 + (i as f32 / 10.0 - 0.5) * bin_hz;
        if f <= 0.0 || f >= sr * 0.5 {
            continue;
        }
        let m = goertzel_mag(x, sr, f);
        if m > best_m {
            best_m = m;
            best_f = f;
        }
    }
    // Second pass, finer.
    let span = bin_hz * 0.2;
    let center = best_f;
    for i in 0..11 {
        let f = center + (i as f32 / 10.0 - 0.5) * span;
        if f <= 0.0 || f >= sr * 0.5 {
            continue;
        }
        let m = goertzel_mag(x, sr, f);
        if m > best_m {
            best_m = m;
            best_f = f;
        }
    }
    best_f
}

fn goertzel_mag(x: &[f32], sr: f32, freq: f32) -> f32 {
    let w = 2.0 * PI * freq / sr;
    let coeff = 2.0 * w.cos();
    let mut s1 = 0.0f32;
    let mut s2 = 0.0f32;
    for &v in x {
        let s0 = v + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let re = s1 - s2 * w.cos();
    let im = s2 * w.sin();
    (re * re + im * im).sqrt()
}

/// Peak must stand out vs a ±`half_w` neighborhood (excludes ±1 bins).
/// Pure tones score high; dense speech mush scores low.
fn peak_prominence(mag: &[f32], bin: usize, half_w: usize) -> f32 {
    let lo = bin.saturating_sub(half_w);
    let hi = (bin + half_w).min(mag.len().saturating_sub(1));
    let peak = mag[bin];
    let mut sum = 0.0f32;
    let mut n = 0usize;
    for (i, &m) in mag[lo..=hi].iter().enumerate() {
        let b = lo + i;
        if b.abs_diff(bin) <= 1 {
            continue;
        }
        sum += m;
        n += 1;
    }
    if n == 0 {
        return 0.0;
    }
    peak / (sum / n as f32).max(1e-12)
}

impl AdaptiveNotch {
    fn analyze_and_update(&mut self, frame: &[f32]) {
        debug_assert_eq!(frame.len(), self.cfg.n_fft);
        for (b, (&s, &w)) in self
            .time_buf
            .iter_mut()
            .zip(frame.iter().zip(self.window.iter()))
        {
            *b = s * w;
        }
        self.r2c
            .process(&mut self.time_buf, &mut self.spec_buf)
            .expect("fft forward");
        for (m, c) in self.mag.iter_mut().zip(self.spec_buf.iter()) {
            *m = c.norm();
        }
        // Ignore DC + very low bins; focus on audio birdies (≈ 80 Hz … Nyquist-200).
        let sr = self.cfg.sample_rate as f32;
        let bin_hz = sr / self.cfg.n_fft as f32;
        let lo = (80.0 / bin_hz).ceil() as usize;
        let hi = ((sr * 0.5 - 200.0) / bin_hz).floor() as usize;
        let hi = hi.min(self.mag.len().saturating_sub(1)).max(lo + 1);

        // Noise floor ≈ median of magnitudes in-band (approx via partial select).
        let mut scratch: Vec<f32> = self.mag[lo..=hi].to_vec();
        let mid = scratch.len() / 2;
        let (_, med, _) = scratch.select_nth_unstable_by(mid, |a, b| a.partial_cmp(b).unwrap());
        let floor = (*med).max(1e-12);
        let thresh = floor * 10f32.powf(self.cfg.detect_snr_db / 20.0);

        // Candidate peaks: local maxima above thresh + prominence (tone-like).
        // Prominence ≥ ~8 (≈ 18 dB vs neighborhood) rejects speech mush while
        // keeping birdies. Profiles tighten detect_snr_db / hold_ms further.
        const MIN_PROMINENCE: f32 = 8.0;
        let mut candidates: Vec<(usize, f32, f32)> = Vec::new(); // bin, mag, freq_hz
        for b in (lo + 1)..hi {
            let m = self.mag[b];
            if m >= thresh && m >= self.mag[b - 1] && m >= self.mag[b + 1] {
                if peak_prominence(&self.mag, b, 8) < MIN_PROMINENCE {
                    continue;
                }
                let yp = self.mag[b - 1];
                let yn = self.mag[b + 1];
                let denom = yp - 2.0 * m + yn;
                let delta = if denom.abs() > 1e-12 {
                    (0.5 * (yp - yn) / denom).clamp(-0.5, 0.5)
                } else {
                    0.0
                };
                let freq = (b as f32 + delta) * bin_hz;
                candidates.push((b, m, freq));
            }
        }
        candidates.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
        // Birdie-like: keep peaks within 12 dB of the strongest.
        if let Some(top) = candidates.first().map(|c| c.1) {
            candidates.retain(|c| c.1 >= top * 10f32.powf(-12.0 / 20.0));
        }
        // Fine-tune each candidate frequency with a 3-point Goertzel sweep so the
        // IIR null lands on the tone (bin center alone leaves ~0.5–1 Hz error →
        // only ~28 dB deep at BW=40 Hz).
        for c in &mut candidates {
            c.2 = refine_freq(frame, self.cfg.sample_rate as f32, c.2, bin_hz);
        }
        candidates.truncate(self.cfg.max_carriers);

        // Update existing slots / promote holds.
        let mut still_active = vec![false; self.slots.len()];
        for &(bin, _mag, freq) in &candidates {
            // Match only the same analysis bin for hold accrual — ±1 bin would
            // let slowly wobbling formants accumulate hold_ms and lock.
            // Active slots may retune ±1 bin after engagement.
            if let Some((idx, slot)) = self.slots.iter_mut().enumerate().find(|(_, s)| {
                if s.active {
                    s.bin.abs_diff(bin) <= 1
                } else {
                    s.bin == bin
                }
            }) {
                still_active[idx] = true;
                slot.bin = bin;
                slot.freq_hz = freq;
                slot.hold_frames = slot.hold_frames.saturating_add(1);
                if !slot.active && slot.hold_frames >= self.hold_need {
                    slot.active = true;
                    slot.biquad = Some(NotchBiquad::design(freq, self.cfg.bandwidth_hz, sr));
                } else if slot.active {
                    // Slow retune.
                    if let Some(bq) = slot.biquad.as_mut() {
                        let redesigned = NotchBiquad::design(freq, self.cfg.bandwidth_hz, sr);
                        let (s1, s2) = (bq.s1, bq.s2);
                        *bq = redesigned;
                        bq.s1 = s1;
                        bq.s2 = s2;
                    }
                }
            } else if self.slots.len() < self.cfg.max_carriers {
                self.slots.push(NotchSlot {
                    freq_hz: freq,
                    active: false,
                    atten_db: 0.0,
                    bin,
                    hold_frames: 1,
                    biquad: None,
                });
                still_active.push(true);
            }
        }
        // Drop slots that lost their peak.
        let mut i = 0;
        while i < self.slots.len() {
            if i < still_active.len() && still_active[i] {
                i += 1;
                continue;
            }
            // Allow a short miss before dropping an active notch.
            let slot = &mut self.slots[i];
            if slot.active && slot.hold_frames > 0 {
                slot.hold_frames = slot.hold_frames.saturating_sub(1);
                i += 1;
            } else {
                self.slots.remove(i);
                if i < still_active.len() {
                    still_active.remove(i);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(sr: u32, hz: f32, seconds: f32, amp: f32) -> Vec<f32> {
        let n = (sr as f32 * seconds) as usize;
        (0..n)
            .map(|i| amp * (2.0 * PI * hz * i as f32 / sr as f32).sin())
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        if x.is_empty() {
            return 0.0;
        }
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    fn band_rms(x: &[f32], sr: u32, hz: f32, bw: f32) -> f32 {
        // Goertzel-ish: correlate against cos/sin at hz (narrow).
        let w = 2.0 * PI * hz / sr as f32;
        let mut c = 0.0f64;
        let mut s = 0.0f64;
        let n = x.len() as f64;
        for (i, &v) in x.iter().enumerate() {
            let t = i as f32;
            c += v as f64 * (w * t).cos() as f64;
            s += v as f64 * (w * t).sin() as f64;
        }
        let _ = bw;
        (((c * c + s * s) / (n * n / 4.0)).sqrt()) as f32
    }

    #[test]
    fn bypass_copies_input() {
        let cfg = AdaptiveNotchConfig {
            enable: false,
            ..AdaptiveNotchConfig::default()
        };
        let mut n = AdaptiveNotch::new(cfg);
        let x = tone(48_000, 700.0, 0.2, 0.1);
        let mut y = Vec::new();
        n.process(&x, &mut y);
        assert_eq!(x, y);
        assert!(n.is_bypassed());
    }

    #[test]
    fn c4_birdie_attenuation_at_least_30_db() {
        // Synth: 700 Hz carrier @ -20 dBFS + weaker 1 kHz "speech" tone.
        let sr = 48_000u32;
        let birdie = tone(sr, 700.0, 1.0, 0.1); // -20 dBFS
        let speech = tone(sr, 1000.0, 1.0, 0.02);
        let x: Vec<f32> = birdie.iter().zip(&speech).map(|(a, b)| a + b).collect();
        let mut notch = AdaptiveNotch::new(AdaptiveNotchConfig {
            enable: true,
            sample_rate: sr,
            bandwidth_hz: 40.0,
            detect_snr_db: 12.0,
            hold_ms: 40.0,
            max_carriers: 2,
            ..AdaptiveNotchConfig::default()
        });
        let mut y = Vec::new();
        // Feed in blocks like the realtime path.
        for chunk in x.chunks(480) {
            let mut out = Vec::new();
            notch.process(chunk, &mut out);
            y.extend_from_slice(&out);
        }
        // Measure steady-state (drop first 0.4 s of convergence).
        let skip = (sr as f32 * 0.4) as usize;
        let xin = &x[skip..y.len().min(x.len())];
        let yin = &y[skip..y.len().min(x.len())];
        // Measure at the locked notch frequency (bin-center refine ≈ 700 Hz).
        let f_meas = notch
            .slots()
            .iter()
            .filter(|s| s.active)
            .min_by(|a, b| {
                (a.freq_hz - 700.0)
                    .abs()
                    .partial_cmp(&(b.freq_hz - 700.0).abs())
                    .unwrap()
            })
            .map(|s| s.freq_hz)
            .unwrap_or(700.0);
        let before = band_rms(xin, sr, f_meas, 40.0);
        let after = band_rms(yin, sr, f_meas, 40.0);
        let atten_db = 20.0 * (before / after.max(1e-12)).log10();
        eprintln!(
            "C4 birdie atten={atten_db:.1} dB (before={before:.6} after={after:.6}); slots={:?}",
            notch
                .slots()
                .iter()
                .map(|s| (s.freq_hz, s.active, s.atten_db))
                .collect::<Vec<_>>()
        );
        assert!(
            atten_db >= 30.0,
            "expected ≥ 30 dB birdie attenuation, got {atten_db:.1} dB"
        );
    }

    #[test]
    fn speech_only_barely_changes_rms() {
        let sr = 48_000u32;
        // Real formant-model SSB (seeded) — not a stack of stable tones.
        let speech_f64 = crate::samples::SignalKind::Ssb
            .render(sr, 0.8, 42)
            .expect("ssb fixture");
        let x: Vec<f32> = speech_f64.iter().map(|v| *v as f32).collect();
        // SSB profile gate: high detect + long hold so formants don't lock.
        let mut notch = AdaptiveNotch::new(AdaptiveNotchConfig {
            detect_snr_db: 22.0,
            hold_ms: 150.0,
            max_carriers: 2,
            bandwidth_hz: 30.0,
            ..AdaptiveNotchConfig::default()
        });
        let mut y = Vec::new();
        for chunk in x.chunks(480) {
            let mut out = Vec::new();
            notch.process(chunk, &mut out);
            y.extend_from_slice(&out);
        }
        let n = y.len().min(x.len());
        let r0 = rms(&x[..n]);
        let r1 = rms(&y[..n]);
        let delta_db = 20.0 * (r1 / r0.max(1e-12)).log10().abs();
        let active = notch.slots().iter().filter(|s| s.active).count();
        eprintln!("speech-only |ΔRMS|={delta_db:.3} dB active_slots={active}");
        assert!(
            active == 0,
            "speech-like input engaged {active} notch slot(s)"
        );
        assert!(
            delta_db < 0.5,
            "speech content damaged: |ΔRMS|={delta_db:.3} dB"
        );
    }

    #[test]
    fn slowly_moving_carrier_keeps_lock() {
        let sr = 48_000u32;
        let seconds = 1.2f32;
        let n = (sr as f32 * seconds) as usize;
        let mut x = vec![0.0f32; n];
        let mut ph = 0.0f32;
        for (i, s) in x.iter_mut().enumerate() {
            let t = i as f32 / sr as f32;
            // Drift ~5 Hz/s around 800 Hz — still within a bin neighborhood.
            let f = 800.0 + 5.0 * t;
            ph += 2.0 * PI * f / sr as f32;
            *s = 0.1 * ph.sin();
        }
        let mut notch = AdaptiveNotch::new(AdaptiveNotchConfig {
            detect_snr_db: 12.0,
            hold_ms: 40.0,
            bandwidth_hz: 40.0,
            max_carriers: 1,
            ..AdaptiveNotchConfig::default()
        });
        let mut y = Vec::new();
        for chunk in x.chunks(480) {
            let mut out = Vec::new();
            notch.process(chunk, &mut out);
            y.extend_from_slice(&out);
        }
        assert!(
            notch.slots().iter().any(|s| s.active),
            "expected an active slot on a slowly drifting birdie"
        );
        let skip = (sr as f32 * 0.5) as usize;
        let before = band_rms(&x[skip..], sr, 803.0, 40.0);
        let after = band_rms(&y[skip..y.len().min(x.len())], sr, 803.0, 40.0);
        let atten_db = 20.0 * (before / after.max(1e-12)).log10();
        eprintln!("drifting birdie atten={atten_db:.1} dB");
        assert!(
            atten_db >= 20.0,
            "lost lock on slow drift: atten={atten_db:.1} dB"
        );
    }
}
