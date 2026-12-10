//! Scrolling spectrogram widget (#71) — egui painter / `ColorImage` (ADR 0003).
//!
//! Preallocated STFT ring (2× visible height), pluggable colormap hook for #73,
//! mouse-wheel dynamic range, and click-drag time scroll.

use std::f32::consts::PI;
use std::sync::Arc;

use eframe::egui::{
    self, Color32, ColorImage, Image, Response, Sense, TextureHandle, TextureOptions, Ui, Vec2,
};
use realfft::num_complex::Complex;
use realfft::RealFftPlanner;

use crate::constants::NATIVE_DFN_SR_HZ;

/// Default analysis FFT size @ 48 kHz (issue #71 / report STFT).
pub const DEFAULT_N_FFT: usize = 2048;
/// Default hop between frames.
pub const DEFAULT_HOP: usize = 512;
/// Displayed band top (SSB/CW/FT8 energy lives here).
pub const DEFAULT_F_MAX_HZ: f32 = 4_000.0;
/// Default visible time rows (texture height). Ring holds `2 * visible_rows`.
pub const DEFAULT_VISIBLE_ROWS: usize = 256;
/// Default dynamic range below peak, dB.
pub const DEFAULT_DYNAMIC_RANGE_DB: f32 = 80.0;

/// Maps a normalized magnitude `t ∈ [0, 1]` to an RGBA color (#73 will add more).
pub trait ColorMap: Send + Sync {
    fn map(&self, t: f32) -> Color32;
}

/// Simple dark→blue→cyan→yellow→white ramp (good enough until #73).
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultColorMap;

impl ColorMap for DefaultColorMap {
    fn map(&self, t: f32) -> Color32 {
        let t = t.clamp(0.0, 1.0);
        // Piecewise linear stops.
        let (r, g, b) = if t < 0.25 {
            let u = t / 0.25;
            (0.0, 0.0, 0.15 + 0.55 * u)
        } else if t < 0.5 {
            let u = (t - 0.25) / 0.25;
            (0.0, 0.4 * u, 0.7 + 0.3 * u)
        } else if t < 0.75 {
            let u = (t - 0.5) / 0.25;
            (u, 0.4 + 0.6 * u, 1.0 - u)
        } else {
            let u = (t - 0.75) / 0.25;
            (1.0, 1.0, u)
        };
        Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
    }
}

/// Deterministic grayscale for snapshot tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct GrayColorMap;

impl ColorMap for GrayColorMap {
    fn map(&self, t: f32) -> Color32 {
        let v = (t.clamp(0.0, 1.0) * 255.0) as u8;
        Color32::from_rgb(v, v, v)
    }
}

/// STFT / ring configuration (renderer-agnostic; ADR 0003).
#[derive(Debug, Clone)]
pub struct WaterfallConfig {
    pub n_fft: usize,
    pub hop: usize,
    pub sample_rate: u32,
    pub f_max_hz: f32,
    pub visible_rows: usize,
    pub dynamic_range_db: f32,
}

impl Default for WaterfallConfig {
    fn default() -> Self {
        Self {
            n_fft: DEFAULT_N_FFT,
            hop: DEFAULT_HOP,
            sample_rate: NATIVE_DFN_SR_HZ,
            f_max_hz: DEFAULT_F_MAX_HZ,
            visible_rows: DEFAULT_VISIBLE_ROWS,
            dynamic_range_db: DEFAULT_DYNAMIC_RANGE_DB,
        }
    }
}

impl WaterfallConfig {
    pub fn n_freq(&self) -> usize {
        let bin_hz = self.sample_rate as f32 / self.n_fft as f32;
        let nyquist = self.n_fft / 2 + 1;
        ((self.f_max_hz / bin_hz).floor() as usize + 1).clamp(1, nyquist)
    }

    pub fn ring_rows(&self) -> usize {
        self.visible_rows.saturating_mul(2).max(self.visible_rows)
    }
}

/// Preallocated magnitude ring + streaming STFT (no per-frame allocation).
pub struct FftRing {
    cfg: WaterfallConfig,
    n_freq: usize,
    ring_rows: usize,
    /// Row-major dB magnitudes: `ring_rows * n_freq`, written circularly.
    mags: Vec<f32>,
    write_row: usize,
    /// Total frames ever written (for scroll math).
    frames_written: u64,
    /// How many rows back from the newest visible edge (drag scroll).
    scroll_back: usize,
    window: Vec<f32>,
    /// Accumulator for incoming samples until we have a hop-aligned window.
    pending: Vec<f32>,
    fft_in: Vec<f32>,
    fft_out: Vec<Complex<f32>>,
    r2c: std::sync::Arc<dyn realfft::RealToComplex<f32>>,
    win_norm: f32,
    peak_db: f32,
}

impl FftRing {
    pub fn new(cfg: WaterfallConfig) -> Self {
        let n_fft = cfg.n_fft.max(16);
        let hop = cfg.hop.clamp(1, n_fft);
        let cfg = WaterfallConfig { n_fft, hop, ..cfg };
        let n_freq = cfg.n_freq();
        let ring_rows = cfg.ring_rows();
        let window: Vec<f32> = (0..n_fft)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / n_fft as f32).cos()))
            .collect();
        let win_sum: f32 = window.iter().sum();
        let win_norm = 2.0 / win_sum.max(1e-6);

        let mut planner = RealFftPlanner::<f32>::new();
        let r2c = planner.plan_fft_forward(n_fft);
        let fft_in = r2c.make_input_vec();
        let fft_out = r2c.make_output_vec();

        Self {
            mags: vec![f32::NEG_INFINITY; ring_rows * n_freq],
            write_row: 0,
            frames_written: 0,
            scroll_back: 0,
            pending: Vec::with_capacity(n_fft + hop),
            window,
            fft_in,
            fft_out,
            r2c,
            win_norm,
            peak_db: -40.0,
            n_freq,
            ring_rows,
            cfg,
        }
    }

    pub fn config(&self) -> &WaterfallConfig {
        &self.cfg
    }

    pub fn n_freq(&self) -> usize {
        self.n_freq
    }

    pub fn frames_written(&self) -> u64 {
        self.frames_written
    }

    pub fn scroll_back(&self) -> usize {
        self.scroll_back
    }

    pub fn peak_db(&self) -> f32 {
        self.peak_db
    }

    /// Force the display peak used for colormap scaling (shared dual scale).
    pub fn set_display_peak_db(&mut self, peak: f32) {
        self.peak_db = peak;
    }

    pub fn set_dynamic_range_db(&mut self, db: f32) {
        self.cfg.dynamic_range_db = db.clamp(20.0, 120.0);
    }

    pub fn adjust_dynamic_range_db(&mut self, delta: f32) {
        self.set_dynamic_range_db(self.cfg.dynamic_range_db + delta);
    }

    pub fn set_scroll_back(&mut self, rows: usize) {
        let max_back = self
            .frames_written
            .min(self.ring_rows as u64)
            .saturating_sub(self.cfg.visible_rows as u64) as usize;
        self.scroll_back = rows.min(max_back);
    }

    pub fn nudge_scroll(&mut self, delta_rows: i32) {
        let cur = self.scroll_back as i32;
        self.set_scroll_back((cur + delta_rows).max(0) as usize);
    }

    /// Push mono PCM at [`WaterfallConfig::sample_rate`]. Emits zero or more STFT rows.
    pub fn push_samples(&mut self, samples: &[f32]) {
        self.pending.extend_from_slice(samples);
        while self.pending.len() >= self.cfg.n_fft {
            self.emit_frame();
            // Advance by hop: drop hop samples from the front.
            self.pending.drain(..self.cfg.hop);
        }
    }

    fn emit_frame(&mut self) {
        let n_fft = self.cfg.n_fft;
        debug_assert!(self.pending.len() >= n_fft);
        for i in 0..n_fft {
            self.fft_in[i] = self.pending[i] * self.window[i];
        }
        self.r2c
            .process(&mut self.fft_in, &mut self.fft_out)
            .expect("realfft forward");

        let row = self.write_row;
        let base = row * self.n_freq;
        let mut frame_peak = f32::NEG_INFINITY;
        for f in 0..self.n_freq {
            let mag = self.fft_out[f].norm() * self.win_norm;
            let db = 20.0 * (mag + 1e-12).log10();
            self.mags[base + f] = db;
            if db > frame_peak {
                frame_peak = db;
            }
        }
        // Peak hold with gentle decay so clicks don't pin the scale forever.
        if frame_peak > self.peak_db {
            self.peak_db = frame_peak;
        } else {
            self.peak_db = self.peak_db * 0.998 + frame_peak * 0.002;
        }

        self.write_row = (self.write_row + 1) % self.ring_rows;
        self.frames_written = self.frames_written.saturating_add(1);
        if self.scroll_back > 0 {
            // Keep the user's scroll locked to history as new rows arrive.
            let max_back = self
                .frames_written
                .min(self.ring_rows as u64)
                .saturating_sub(self.cfg.visible_rows as u64) as usize;
            self.scroll_back = self.scroll_back.min(max_back);
        }
    }

    /// Fill `out` (len = visible_rows * n_freq) with dB rows, oldest→newest.
    pub fn copy_visible_db(&self, out: &mut [f32]) {
        let h = self.cfg.visible_rows;
        let w = self.n_freq;
        assert_eq!(out.len(), h * w);
        let available = self.frames_written.min(self.ring_rows as u64) as usize;
        let newest = if self.write_row == 0 {
            self.ring_rows.saturating_sub(1)
        } else {
            self.write_row - 1
        };
        // Index of the newest visible row after scroll_back.
        let newest_vis = if available == 0 {
            newest
        } else {
            let back = self.scroll_back.min(available.saturating_sub(1));
            (newest + self.ring_rows - back) % self.ring_rows
        };
        for row in 0..h {
            let age = h - 1 - row; // row 0 = oldest on screen
            let src = if available == 0 {
                // Empty: leave as silence floor.
                for x in out[row * w..(row + 1) * w].iter_mut() {
                    *x = f32::NEG_INFINITY;
                }
                continue;
            } else if age >= available {
                for x in out[row * w..(row + 1) * w].iter_mut() {
                    *x = f32::NEG_INFINITY;
                }
                continue;
            } else {
                (newest_vis + self.ring_rows - age) % self.ring_rows
            };
            let s = src * w;
            out[row * w..(row + 1) * w].copy_from_slice(&self.mags[s..s + w]);
        }
    }

    /// Render visible window to RGBA bytes (row-major, oldest at top).
    pub fn render_rgba(&self, colormap: &dyn ColorMap, pixels: &mut [u8]) {
        let h = self.cfg.visible_rows;
        let w = self.n_freq;
        assert_eq!(pixels.len(), h * w * 4);
        let mut db = vec![0.0_f32; h * w];
        self.copy_visible_db(&mut db);
        let peak = self.peak_db.max(-20.0);
        let floor = peak - self.cfg.dynamic_range_db;
        let span = (peak - floor).max(1.0);
        for (i, cell) in db.iter().enumerate() {
            let t = ((cell - floor) / span).clamp(0.0, 1.0);
            let c = colormap.map(t);
            let o = i * 4;
            pixels[o] = c.r();
            pixels[o + 1] = c.g();
            pixels[o + 2] = c.b();
            pixels[o + 3] = 255;
        }
    }

    /// Stable bitmap for tests: grayscale ColorImage of the current view.
    pub fn snapshot_gray(&self) -> ColorImage {
        let h = self.cfg.visible_rows;
        let w = self.n_freq;
        let mut pixels = vec![0_u8; h * w * 4];
        self.render_rgba(&GrayColorMap, &mut pixels);
        ColorImage::from_rgba_unmultiplied([w, h], &pixels)
    }
}

/// egui painter widget wrapping [`FftRing`].
pub struct WaterfallWidget {
    ring: FftRing,
    colormap: Arc<dyn ColorMap>,
    texture: Option<TextureHandle>,
    texture_id: String,
    rgba: Vec<u8>,
    demo_phase: f32,
    /// When true and no live audio, synthesize a chirp so the dock isn't blank.
    pub demo_when_idle: bool,
    /// When false, parent (dual pane) owns wheel/drag handling.
    pub handle_input: bool,
}

impl WaterfallWidget {
    pub fn new(cfg: WaterfallConfig) -> Self {
        Self::with_texture_id(cfg, "rfwhisper-waterfall")
    }

    pub fn with_texture_id(cfg: WaterfallConfig, texture_id: impl Into<String>) -> Self {
        let ring = FftRing::new(cfg);
        let n = ring.config().visible_rows * ring.n_freq() * 4;
        Self {
            rgba: vec![0; n],
            ring,
            colormap: Arc::new(DefaultColorMap),
            texture: None,
            texture_id: texture_id.into(),
            demo_phase: 0.0,
            demo_when_idle: true,
            handle_input: true,
        }
    }

    pub fn ring(&self) -> &FftRing {
        &self.ring
    }

    pub fn ring_mut(&mut self) -> &mut FftRing {
        &mut self.ring
    }

    pub fn set_colormap(&mut self, map: Arc<dyn ColorMap>) {
        self.colormap = map;
    }

    pub fn push_samples(&mut self, samples: &[f32]) {
        self.ring.push_samples(samples);
    }

    fn push_demo_block(&mut self) {
        // ~one hop of a slow chirp in the SSB band so idle UI still moves.
        let hop = self.ring.config().hop;
        let sr = self.ring.config().sample_rate as f32;
        let mut buf = vec![0.0_f32; hop];
        for (i, s) in buf.iter_mut().enumerate() {
            let t = (self.demo_phase + i as f32) / sr;
            let f = 600.0 + 400.0 * (0.25 * t * 2.0 * PI).sin();
            *s = 0.2 * (2.0 * PI * f * t).sin();
        }
        self.demo_phase += hop as f32;
        self.ring.push_samples(&buf);
    }

    /// Draw the waterfall; returns the image response.
    pub fn ui(&mut self, ui: &mut Ui) -> Response {
        let sense = if self.handle_input {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        };
        let (response, painter) = ui.allocate_painter(
            Vec2::new(ui.available_width(), ui.available_height().max(120.0)),
            sense,
        );

        if self.handle_input {
            if response.hovered() {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll.abs() > 0.1 {
                    // Wheel up → more range (see quieter), wheel down → less.
                    self.ring.adjust_dynamic_range_db(scroll.signum() * -3.0);
                }
            }
            if response.dragged() {
                let delta = response.drag_delta();
                // Drag down → look further back in time.
                let rows = (delta.y / 4.0).round() as i32;
                if rows != 0 {
                    self.ring.nudge_scroll(rows);
                }
            }
        }

        if self.demo_when_idle {
            // One hop per frame keeps the idle dock alive without allocating.
            self.push_demo_block();
        }

        self.ring
            .render_rgba(self.colormap.as_ref(), &mut self.rgba);
        let size = [self.ring.n_freq(), self.ring.config().visible_rows];
        let image = ColorImage::from_rgba_unmultiplied(size, &self.rgba);
        let tex_name = self.texture_id.clone();
        let tex = self.texture.get_or_insert_with(|| {
            ui.ctx()
                .load_texture(tex_name, image.clone(), TextureOptions::NEAREST)
        });
        tex.set(image, TextureOptions::NEAREST);

        let rect = response.rect;
        painter.image(
            tex.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );

        // Keep Image in the tree for AccessKit / hit testing.
        ui.put(
            rect,
            Image::new(egui::load::SizedTexture::new(tex.id(), rect.size())).sense(Sense::hover()),
        );

        // Animation / live refresh is requested by MainWindow (so egui_kittest
        // `Harness::run` is not stuck in an infinite repaint loop).
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(sr: u32, hz: f32, seconds: f32) -> Vec<f32> {
        let n = (sr as f32 * seconds) as usize;
        (0..n)
            .map(|i| (2.0 * PI * hz * (i as f32) / sr as f32).sin() * 0.5)
            .collect()
    }

    #[test]
    fn ring_is_preallocated_and_bounded() {
        let cfg = WaterfallConfig {
            visible_rows: 64,
            ..WaterfallConfig::default()
        };
        let mut ring = FftRing::new(cfg.clone());
        let cap = ring.mags.len();
        ring.push_samples(&tone(cfg.sample_rate, 1000.0, 2.0));
        assert_eq!(ring.mags.len(), cap, "ring must not grow");
        assert_eq!(ring.ring_rows, cfg.ring_rows());
        assert!(ring.frames_written() > 0);
    }

    #[test]
    fn synthetic_tone_produces_stable_snapshot() {
        let cfg = WaterfallConfig {
            visible_rows: 32,
            n_fft: 512,
            hop: 128,
            f_max_hz: 4_000.0,
            sample_rate: 16_000,
            dynamic_range_db: 60.0,
        };
        let mut a = FftRing::new(cfg.clone());
        let mut b = FftRing::new(cfg);
        let x = tone(16_000, 1000.0, 0.5);
        a.push_samples(&x);
        b.push_samples(&x);
        let sa = a.snapshot_gray();
        let sb = b.snapshot_gray();
        assert_eq!(sa.size, sb.size);
        assert_eq!(
            sa.as_raw(),
            sb.as_raw(),
            "deterministic STFT → stable bitmap"
        );
        // Not all black: a 1 kHz tone should light some bins.
        assert!(
            sa.as_raw().iter().any(|&p| p > 32),
            "expected visible energy in snapshot"
        );
    }

    #[test]
    fn scroll_wheel_dynamic_range_clamps() {
        let mut ring = FftRing::new(WaterfallConfig::default());
        ring.set_dynamic_range_db(200.0);
        assert!((ring.config().dynamic_range_db - 120.0).abs() < f32::EPSILON);
        ring.set_dynamic_range_db(5.0);
        assert!((ring.config().dynamic_range_db - 20.0).abs() < f32::EPSILON);
    }

    #[test]
    fn time_scroll_does_not_exceed_history() {
        let cfg = WaterfallConfig {
            visible_rows: 16,
            n_fft: 256,
            hop: 64,
            sample_rate: 8_000,
            f_max_hz: 3_000.0,
            ..WaterfallConfig::default()
        };
        let mut ring = FftRing::new(cfg.clone());
        ring.push_samples(&tone(cfg.sample_rate, 800.0, 1.0));
        ring.set_scroll_back(10_000);
        assert!(ring.scroll_back() <= ring.ring_rows - cfg.visible_rows);
    }
}
