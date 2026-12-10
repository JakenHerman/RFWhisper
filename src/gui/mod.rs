//! Native GUI (`rfwhisper gui`, feature `gui`).
//!
//! - [#18](https://github.com/JakenHerman/RFWhisper/issues/18) — live controls
//! - [#70](https://github.com/JakenHerman/RFWhisper/issues/70) — v0.4 app shell
//!   (menu / status / named docks). Waterfall content lands in #71+.

pub mod colormaps;
pub mod dual_waterfall;
mod main_window;
pub mod waterfall;

pub use main_window::{DockVisibility, MainWindow, ThemeKind};

use eframe::egui;
use main_window::MainWindow as App;

/// Launch the native window. Blocks until the window closes.
pub fn run() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 640.0])
            .with_min_inner_size([640.0, 420.0])
            .with_title("RFWhisper"),
        ..Default::default()
    };
    eframe::run_native(
        "RFWhisper",
        options,
        Box::new(|cc| {
            // Dark by default (AGENTS.md UI / UX); high-contrast lands in #78.
            ThemeKind::Dark.apply(&cc.egui_ctx);
            Ok(Box::new(App::new()))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::realtime::{recording_dir, session_recording_paths};
    use egui_kittest::{kittest::Queryable, Harness};
    use main_window::GUI_MODELS;

    #[test]
    fn gui_models_are_selectable_engines() {
        for m in GUI_MODELS {
            assert!(
                crate::denoise::select_engine(m).is_ok(),
                "GUI model {m} must construct"
            );
        }
    }

    #[test]
    fn recording_paths_are_under_rfwhisper_recordings() {
        let (raw, den) = session_recording_paths();
        let dir = recording_dir();
        assert!(raw.starts_with(&dir));
        assert!(den.starts_with(&dir));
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
    fn app_constructs_without_panic() {
        let _app = MainWindow::new();
    }

    #[test]
    fn harness_launches_with_named_docks() {
        let mut harness = Harness::new_eframe(|cc| {
            ThemeKind::Dark.apply(&cc.egui_ctx);
            MainWindow::new()
        });
        // Waterfall dock requests continuous repaint while idle; step instead of run.
        harness.run_steps(3);

        // Headings / labels from each named dock (#70 / #72 acceptance).
        let _ = harness.get_by_label("Waterfall");
        let _ = harness.get_by_label("Dock: waterfall");
        let _ = harness.get_by_label("Dock: waterfall-raw");
        let _ = harness.get_by_label("Dock: waterfall-denoised");
        let _ = harness.get_by_label("Palette");
        let _ = harness.get_by_label("Range (dB)");
        let _ = harness.get_by_label("Viridis");
        let _ = harness.get_by_label("Telemetry");
        let _ = harness.get_by_label("Dock: telemetry");
        let _ = harness.get_by_label("Controls");
        let _ = harness.get_by_label("Dock: controls");
        let _ = harness.get_by_label("Telemetry status bar (placeholder)");
    }

    #[test]
    fn theme_toggle_switches_visuals() {
        let mut harness = Harness::new_eframe(|cc| {
            ThemeKind::Dark.apply(&cc.egui_ctx);
            MainWindow::new()
        });
        harness.run_steps(2);
        assert!(
            harness.ctx.style().visuals.dark_mode,
            "default theme should be dark"
        );

        harness.state_mut().set_theme(ThemeKind::Light);
        harness.run_steps(2);
        assert!(
            !harness.ctx.style().visuals.dark_mode,
            "Light theme should clear dark_mode"
        );

        harness.state_mut().set_theme(ThemeKind::Dark);
        harness.run_steps(2);
        assert!(harness.ctx.style().visuals.dark_mode);
    }

    #[test]
    fn view_menu_can_hide_waterfall_dock() {
        let mut harness = Harness::new_eframe(|cc| {
            ThemeKind::Dark.apply(&cc.egui_ctx);
            MainWindow::new()
        });
        harness.run_steps(2);
        let _ = harness.get_by_label("Dock: waterfall");

        harness.state_mut().docks.waterfall = false;
        harness.run_steps(2);
        assert!(
            harness.query_by_label("Dock: waterfall").is_none(),
            "hiding the waterfall dock should remove its AccessKit node"
        );
    }
}
