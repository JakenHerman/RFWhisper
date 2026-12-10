//! Dual raw / denoised waterfalls with locked scroll + shared dB scale (#72).
//!
//! Notch-peak markers from v0.3 (#59) are stubbed here with an accessible
//! label list so D5 has somewhere to hang once the notch lands.

use std::f32::consts::PI;

use std::sync::Arc;

use eframe::egui::{self, Align, Color32, Layout, RichText, Sense, Slider, Ui, Vec2};

use crate::gui::colormaps::PaletteKind;
use crate::gui::waterfall::{WaterfallConfig, WaterfallWidget};

/// How the two panes are arranged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DualLayout {
    #[default]
    SideBySide,
    Stacked,
    /// |raw − den| magnitude difference (shared time/freq axes).
    Diff,
}

impl DualLayout {
    pub fn label(self) -> &'static str {
        match self {
            Self::SideBySide => "Side by side",
            Self::Stacked => "Stacked",
            Self::Diff => "Diff",
        }
    }
}

/// Carrier / notch marker (filled by #59 later).
#[derive(Debug, Clone)]
pub struct NotchMarker {
    pub hz: f32,
    /// Accessible text alternative (D5).
    pub label: String,
    /// True when the notch is engaged on this carrier.
    pub active: bool,
}

/// Synchronized before/after spectrogram pair.
pub struct DualWaterfall {
    raw: WaterfallWidget,
    den: WaterfallWidget,
    pub layout: DualLayout,
    pub markers: Vec<NotchMarker>,
    /// Shared scroll / range applied to both panes each frame.
    scroll_back: usize,
    dynamic_range_db: f32,
    pub palette: PaletteKind,
    demo_phase: f32,
    pub demo_when_idle: bool,
    db_scratch_a: Vec<f32>,
    db_scratch_b: Vec<f32>,
    diff_rgba: Vec<u8>,
    diff_texture: Option<egui::TextureHandle>,
}

impl DualWaterfall {
    pub fn new(cfg: WaterfallConfig) -> Self {
        let dynamic_range_db = cfg.dynamic_range_db;
        let mut raw = WaterfallWidget::with_texture_id(cfg.clone(), "rfwhisper-wf-raw");
        let mut den = WaterfallWidget::with_texture_id(cfg, "rfwhisper-wf-den");
        raw.handle_input = false;
        den.handle_input = false;
        raw.demo_when_idle = false;
        den.demo_when_idle = false;
        let n = raw.ring().config().visible_rows * raw.ring().n_freq();
        Self {
            raw,
            den,
            layout: DualLayout::default(),
            markers: Vec::new(),
            scroll_back: 0,
            dynamic_range_db,
            palette: PaletteKind::default(),
            demo_phase: 0.0,
            demo_when_idle: true,
            db_scratch_a: vec![0.0; n],
            db_scratch_b: vec![0.0; n],
            diff_rgba: vec![0; n * 4],
            diff_texture: None,
        }
    }

    pub fn push_pair(&mut self, raw: &[f32], den: &[f32]) {
        self.raw.push_samples(raw);
        self.den.push_samples(den);
    }

    pub fn set_palette(&mut self, kind: PaletteKind) {
        if self.palette == kind {
            return;
        }
        self.palette = kind;
        let map: Arc<dyn crate::gui::waterfall::ColorMap> = Arc::from(kind.as_map());
        self.raw.set_colormap(Arc::clone(&map));
        self.den.set_colormap(map);
    }

    pub fn set_dynamic_range_db(&mut self, db: f32) {
        self.dynamic_range_db = db.clamp(20.0, 120.0);
    }

    pub fn dynamic_range_db(&self) -> f32 {
        self.dynamic_range_db
    }

    fn push_demo_pair(&mut self) {
        let hop = self.raw.ring().config().hop;
        let sr = self.raw.ring().config().sample_rate as f32;
        let mut clean = vec![0.0_f32; hop];
        let mut noisy = vec![0.0_f32; hop];
        for (i, (c, n)) in clean.iter_mut().zip(noisy.iter_mut()).enumerate() {
            let t = (self.demo_phase + i as f32) / sr;
            let f = 700.0 + 250.0 * (0.2 * t * 2.0 * PI).sin();
            let tone = 0.22 * (2.0 * PI * f * t).sin();
            // Broadband-ish hash on the raw side so idle dual shows a clear delta.
            let hash = 0.08
                * ((self.demo_phase as u32)
                    .wrapping_mul(1103515245)
                    .wrapping_add(i as u32)
                    % 1000) as f32
                / 1000.0
                - 0.04;
            *c = tone;
            *n = tone + hash + 0.05 * (2.0 * PI * 120.0 * t).sin();
        }
        self.demo_phase += hop as f32;
        self.push_pair(&noisy, &clean);
    }

    fn sync_views(&mut self) {
        // Shared dB peak so before/after are comparable by eye (report HTML does this).
        let peak = self.raw.ring().peak_db().max(self.den.ring().peak_db());
        for w in [&mut self.raw, &mut self.den] {
            w.ring_mut().set_display_peak_db(peak);
            w.ring_mut().set_dynamic_range_db(self.dynamic_range_db);
            w.ring_mut().set_scroll_back(self.scroll_back);
        }
        // Keep shared scroll within the shorter history.
        let max_back =
            self.raw
                .ring()
                .frames_written()
                .min(self.den.ring().frames_written())
                .min(self.raw.ring().config().ring_rows() as u64)
                .saturating_sub(self.raw.ring().config().visible_rows as u64) as usize;
        self.scroll_back = self.scroll_back.min(max_back);
        self.raw.ring_mut().set_scroll_back(self.scroll_back);
        self.den.ring_mut().set_scroll_back(self.scroll_back);
    }

    fn handle_shared_input(&mut self, response: &egui::Response, ui: &Ui) {
        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 0.1 {
                self.dynamic_range_db =
                    (self.dynamic_range_db + scroll.signum() * -3.0).clamp(20.0, 120.0);
            }
        }
        if response.dragged() {
            let rows = (response.drag_delta().y / 4.0).round() as i32;
            if rows != 0 {
                let next = (self.scroll_back as i32 + rows).max(0) as usize;
                self.scroll_back = next;
            }
        }
    }

    fn paint_freq_axis(&self, ui: &mut Ui, width: f32) {
        let f_max = self.raw.ring().config().f_max_hz;
        let ticks = [0.0_f32, 500.0, 1000.0, 2000.0, 3000.0, f_max];
        ui.allocate_ui_with_layout(
            Vec2::new(width, 18.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.label(RichText::new("0").small().weak());
                ui.add_space(width * 0.2);
                for &hz in &ticks[1..ticks.len().saturating_sub(1)] {
                    if hz >= f_max {
                        break;
                    }
                    ui.label(RichText::new(format!("{hz:.0}")).small().weak());
                    ui.add_space(width * 0.08);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(format!("{f_max:.0} Hz")).small().weak());
                });
            },
        );
    }

    fn paint_markers_legend(&self, ui: &mut Ui) {
        if self.markers.is_empty() {
            ui.weak("Notch markers: waiting on v0.3 #59");
            return;
        }
        ui.horizontal_wrapped(|ui| {
            for m in &self.markers {
                let state = if m.active { "notched" } else { "detected" };
                // Accessible text alternative for D5.
                ui.label(format!("Marker {} Hz ({state}): {}", m.hz.round(), m.label));
            }
        });
    }

    fn draw_pane(ui: &mut Ui, title: &str, access: &str, widget: &mut WaterfallWidget) {
        ui.label(RichText::new(title).strong());
        ui.label(access);
        widget.ui(ui);
    }

    fn draw_diff(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Diff (|raw − den|)").strong());
        ui.label("Dock: waterfall-diff");
        let h = self.raw.ring().config().visible_rows;
        let w = self.raw.ring().n_freq();
        self.raw.ring().copy_visible_db(&mut self.db_scratch_a);
        self.den.ring().copy_visible_db(&mut self.db_scratch_b);
        // Autoscale to the frame's own peak |ΔdB| (floor 6 dB). Using the
        // waterfall's 60–80 dB shared range made real denoise deltas look black.
        let mut max_abs = 0.0f32;
        for i in 0..h * w {
            let a = self.db_scratch_a[i];
            let b = self.db_scratch_b[i];
            if a.is_finite() && b.is_finite() {
                max_abs = max_abs.max((a - b).abs());
            }
        }
        let peak = max_abs.max(6.0);
        for i in 0..h * w {
            let a = self.db_scratch_a[i];
            let b = self.db_scratch_b[i];
            let d = if a.is_finite() && b.is_finite() {
                (a - b).abs()
            } else {
                0.0
            };
            let t = (d / peak).clamp(0.0, 1.0);
            // Magenta hot = large difference.
            let o = i * 4;
            self.diff_rgba[o] = (t * 255.0) as u8;
            self.diff_rgba[o + 1] = 0;
            self.diff_rgba[o + 2] = (t * 200.0) as u8;
            self.diff_rgba[o + 3] = 255;
        }
        let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &self.diff_rgba);
        let tex_id = {
            let tex = self.diff_texture.get_or_insert_with(|| {
                ui.ctx().load_texture(
                    "rfwhisper-wf-diff",
                    image.clone(),
                    egui::TextureOptions::NEAREST,
                )
            });
            tex.set(image, egui::TextureOptions::NEAREST);
            tex.id()
        };
        let (response, painter) = ui.allocate_painter(
            Vec2::new(ui.available_width(), ui.available_height().max(120.0)),
            Sense::click_and_drag(),
        );
        self.handle_shared_input(&response, ui);
        painter.image(
            tex_id,
            response.rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    }

    pub fn ui(&mut self, ui: &mut Ui) {
        if self.demo_when_idle {
            self.push_demo_pair();
        }
        self.sync_views();

        ui.horizontal(|ui| {
            ui.label("Layout");
            for layout in [
                DualLayout::SideBySide,
                DualLayout::Stacked,
                DualLayout::Diff,
            ] {
                if ui
                    .selectable_label(self.layout == layout, layout.label())
                    .clicked()
                {
                    self.layout = layout;
                }
            }
            ui.separator();
            ui.label("Palette");
            // Diff paints its own magenta |ΔdB| ramp — palette does not apply.
            let palette_enabled = self.layout != DualLayout::Diff;
            ui.add_enabled_ui(palette_enabled, |ui| {
                for kind in PaletteKind::ALL {
                    let tip = if palette_enabled {
                        kind.id()
                    } else {
                        "Palette applies to Side by side / Stacked only"
                    };
                    if ui
                        .selectable_label(self.palette == kind, kind.label())
                        .on_hover_text(tip)
                        .clicked()
                    {
                        self.set_palette(kind);
                    }
                }
            });
        });
        ui.horizontal(|ui| {
            ui.label("Range (dB)");
            let mut db = self.dynamic_range_db;
            if ui
                .add(Slider::new(&mut db, 20.0..=120.0).suffix(" dB"))
                .changed()
            {
                self.set_dynamic_range_db(db);
            }
            ui.separator();
            let palette_note = if self.layout == DualLayout::Diff {
                "diff magenta"
            } else {
                self.palette.label()
            };
            ui.weak(format!(
                "{palette_note} · scroll {} · wheel/drag sync both · #73",
                self.scroll_back
            ));
        });
        self.paint_markers_legend(ui);
        ui.separator();

        let avail = ui.available_size();
        match self.layout {
            DualLayout::SideBySide => {
                let half = (avail.x - 8.0).max(80.0) * 0.5;
                ui.horizontal(|ui| {
                    ui.allocate_ui(Vec2::new(half, avail.y - 40.0), |ui| {
                        Self::draw_pane(ui, "Raw", "Dock: waterfall-raw", &mut self.raw);
                    });
                    ui.allocate_ui(Vec2::new(half, avail.y - 40.0), |ui| {
                        Self::draw_pane(ui, "Denoised", "Dock: waterfall-denoised", &mut self.den);
                    });
                });
                // Shared interaction over the whole dual area via a transparent sense on the axis row.
                // egui 0.31: allocate_exact_size → (Rect, Response).
                let (_rect, resp) =
                    ui.allocate_exact_size(Vec2::new(avail.x, 4.0), Sense::click_and_drag());
                self.handle_shared_input(&resp, ui);
                // Also pick up wheel anywhere in the dual dock when hovering children:
                if ui.ui_contains_pointer() {
                    let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                    if scroll.abs() > 0.1 {
                        self.dynamic_range_db =
                            (self.dynamic_range_db + scroll.signum() * -3.0).clamp(20.0, 120.0);
                    }
                }
                self.paint_freq_axis(ui, avail.x);
            }
            DualLayout::Stacked => {
                let half_h = (avail.y - 60.0).max(80.0) * 0.5;
                ui.allocate_ui(Vec2::new(avail.x, half_h), |ui| {
                    Self::draw_pane(ui, "Raw", "Dock: waterfall-raw", &mut self.raw);
                });
                ui.allocate_ui(Vec2::new(avail.x, half_h), |ui| {
                    Self::draw_pane(ui, "Denoised", "Dock: waterfall-denoised", &mut self.den);
                });
                if ui.ui_contains_pointer() {
                    let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                    if scroll.abs() > 0.1 {
                        self.dynamic_range_db =
                            (self.dynamic_range_db + scroll.signum() * -3.0).clamp(20.0, 120.0);
                    }
                    // Drag: use primary pointer delta while down.
                    if ui.input(|i| i.pointer.primary_down()) {
                        let rows = (ui.input(|i| i.pointer.delta().y) / 4.0).round() as i32;
                        if rows != 0 {
                            self.scroll_back = (self.scroll_back as i32 + rows).max(0) as usize;
                        }
                    }
                }
                self.paint_freq_axis(ui, avail.x);
            }
            DualLayout::Diff => {
                ui.allocate_ui(Vec2::new(avail.x, (avail.y - 40.0).max(120.0)), |ui| {
                    self.draw_diff(ui);
                });
                self.paint_freq_axis(ui, avail.x);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::waterfall::WaterfallConfig;

    #[test]
    fn dual_keeps_scroll_in_sync() {
        let cfg = WaterfallConfig {
            visible_rows: 32,
            n_fft: 256,
            hop: 64,
            sample_rate: 8_000,
            f_max_hz: 3_000.0,
            ..WaterfallConfig::default()
        };
        let mut dual = DualWaterfall::new(cfg);
        dual.demo_when_idle = false;
        let n = 8_000;
        let mut raw = vec![0.0_f32; n];
        let mut den = vec![0.0_f32; n];
        for i in 0..n {
            let t = i as f32 / 8_000.0;
            raw[i] = 0.3 * (2.0 * PI * 800.0 * t).sin() + 0.1 * (2.0 * PI * 60.0 * t).sin();
            den[i] = 0.3 * (2.0 * PI * 800.0 * t).sin();
        }
        dual.push_pair(&raw, &den);
        dual.scroll_back = 5;
        dual.dynamic_range_db = 50.0;
        dual.sync_views();
        assert_eq!(dual.raw.ring().scroll_back(), dual.den.ring().scroll_back());
        assert!(
            (dual.raw.ring().config().dynamic_range_db - dual.den.ring().config().dynamic_range_db)
                .abs()
                < f32::EPSILON
        );
        // Shared peak scale.
        assert_eq!(dual.raw.ring().peak_db(), dual.den.ring().peak_db());
    }

    #[test]
    fn notch_markers_expose_accessible_labels() {
        let mut dual = DualWaterfall::new(WaterfallConfig::default());
        dual.markers.push(NotchMarker {
            hz: 120.0,
            label: "powerline harmonic".to_string(),
            active: true,
        });
        assert!(dual.markers[0].label.contains("powerline"));
    }
}
