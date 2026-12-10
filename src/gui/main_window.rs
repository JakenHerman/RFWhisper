//! v0.4 app shell (`eframe::App`) — menu bar, status bar, named docks (#70).
//!
//! Keeps the v0.1 live controls from #18 inside the `controls` dock so
//! `rfwhisper gui` stays useful while waterfall (#71) and telemetry polish
//! (#74) land.

use eframe::egui::{self, Color32, RichText, Vec2};

use crate::constants::DEFAULT_BLOCKSIZE;
use crate::denoise::MODEL_NAMES;
use crate::gui::dual_waterfall::DualWaterfall;
use crate::gui::waterfall::WaterfallConfig;
use crate::realtime::{
    enumerate_devices, recording_dir, session_recording_paths, AudioDevice, LiveHandle,
    LiveOptions, LiveTelemetry,
};

/// Models shown in the dropdown / Model menu. RNNoise is roadmap (#11).
pub(crate) const GUI_MODELS: &[&str] = &[
    "deepfilternet3",
    "passthrough", // issue #18 "null" / no processing
    "spectral_stub",
];

/// Dark (default) or light visuals. High-contrast lands in #78.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeKind {
    Dark,
    Light,
}

impl ThemeKind {
    pub fn apply(self, ctx: &egui::Context) {
        match self {
            Self::Dark => ctx.set_visuals(egui::Visuals::dark()),
            Self::Light => ctx.set_visuals(egui::Visuals::light()),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }
}

/// Which named docks are visible (View menu).
#[derive(Debug, Clone, Copy)]
pub struct DockVisibility {
    pub waterfall: bool,
    pub telemetry: bool,
    pub controls: bool,
}

impl Default for DockVisibility {
    fn default() -> Self {
        Self {
            waterfall: true,
            telemetry: true,
            controls: true,
        }
    }
}

/// The v0.4 main window. Also the type `egui_kittest::Harness::new_eframe` owns.
pub struct MainWindow {
    pub theme: ThemeKind,
    pub docks: DockVisibility,
    devices: Vec<AudioDevice>,
    device_error: Option<String>,
    input_sel: usize,
    output_sel: usize,
    model_sel: usize,
    record_on_start: bool,
    session: Option<LiveHandle>,
    last_record_paths: Option<(String, String)>,
    status: String,
    telemetry: LiveTelemetry,
    show_about: bool,
    /// Pending theme applied on the next frame (menus mutate state mid-frame).
    pending_theme: Option<ThemeKind>,
    /// Dual raw/denoised spectrograms (#72).
    waterfall: DualWaterfall,
    /// Scratch buffers for [`LiveHandle::drain_monitor_pair`].
    monitor_raw: Vec<f32>,
    monitor_den: Vec<f32>,
}

impl MainWindow {
    pub fn new() -> Self {
        let (devices, device_error) = match enumerate_devices() {
            Ok(d) => (d, None),
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
        let input_sel = devices
            .iter()
            .position(|d| d.is_default_input)
            .or_else(|| devices.iter().position(|d| d.has_input()))
            .unwrap_or(0);
        let output_sel = devices
            .iter()
            .position(|d| d.is_default_output)
            .or_else(|| devices.iter().position(|d| d.has_output()))
            .unwrap_or(0);
        let model_sel = GUI_MODELS
            .iter()
            .position(|m| *m == "deepfilternet3")
            .unwrap_or(0);
        Self {
            theme: ThemeKind::Dark,
            docks: DockVisibility::default(),
            devices,
            device_error,
            input_sel,
            output_sel,
            model_sel,
            record_on_start: false,
            session: None,
            last_record_paths: None,
            status: "Idle — pick devices in Controls and press Start.".into(),
            telemetry: LiveTelemetry::default(),
            show_about: false,
            pending_theme: None,
            waterfall: DualWaterfall::new(WaterfallConfig {
                // Slightly shorter history for dual panes (D1 headroom on RPi).
                visible_rows: 192,
                ..WaterfallConfig::default()
            }),
            monitor_raw: Vec::new(),
            monitor_den: Vec::new(),
        }
    }

    /// Apply a theme immediately (tests) or queue for next frame (menus).
    pub fn set_theme(&mut self, theme: ThemeKind) {
        self.theme = theme;
        self.pending_theme = Some(theme);
    }

    fn input_choices(&self) -> Vec<(usize, String)> {
        self.devices
            .iter()
            .filter(|d| d.has_input())
            .map(|d| {
                let tag = if d.is_default_input { " (default)" } else { "" };
                (d.index, format!("{}{tag}", d.name))
            })
            .collect()
    }

    fn output_choices(&self) -> Vec<(usize, String)> {
        self.devices
            .iter()
            .filter(|d| d.has_output())
            .map(|d| {
                let tag = if d.is_default_output {
                    " (default)"
                } else {
                    ""
                };
                (d.index, format!("{}{tag}", d.name))
            })
            .collect()
    }

    fn selected_input_spec(&self) -> Option<String> {
        let choices = self.input_choices();
        choices
            .get(self.input_sel.min(choices.len().saturating_sub(1)))
            .map(|(i, _)| i.to_string())
    }

    fn selected_output_spec(&self) -> Option<String> {
        let choices = self.output_choices();
        choices
            .get(self.output_sel.min(choices.len().saturating_sub(1)))
            .map(|(i, _)| i.to_string())
    }

    fn selected_model(&self) -> &'static str {
        GUI_MODELS
            .get(self.model_sel)
            .copied()
            .unwrap_or("deepfilternet3")
    }

    fn start_session(&mut self) {
        if self.session.is_some() {
            return;
        }
        let model = self.selected_model().to_string();
        debug_assert!(
            MODEL_NAMES.contains(&model.as_str()) || model == "passthrough",
            "GUI model {model} not in MODEL_NAMES"
        );
        let mut opts = LiveOptions {
            input: self.selected_input_spec(),
            output: self.selected_output_spec(),
            model,
            blocksize: DEFAULT_BLOCKSIZE,
            quiet: true,
            ..LiveOptions::default()
        };
        if self.record_on_start {
            let dir = recording_dir();
            if let Err(e) = std::fs::create_dir_all(&dir) {
                self.status = format!("Cannot create {}: {e}", dir.display());
                return;
            }
            let (raw, den) = session_recording_paths();
            self.last_record_paths = Some((raw.display().to_string(), den.display().to_string()));
            opts.record_raw = Some(raw);
            opts.record_denoised = Some(den);
        } else {
            self.last_record_paths = None;
        }
        match LiveHandle::start(opts) {
            Ok(handle) => {
                self.status = if self.record_on_start {
                    format!(
                        "Running (recording → {}). Space = A/B.",
                        recording_dir().display()
                    )
                } else {
                    "Running. Space = A/B bypass.".into()
                };
                self.session = Some(handle);
            }
            Err(e) => {
                self.status = format!("Start failed: {e}");
            }
        }
    }

    fn stop_session(&mut self) {
        if let Some(handle) = self.session.take() {
            match handle.stop() {
                Ok(()) => {
                    self.status = match &self.last_record_paths {
                        Some((raw, den)) => format!("Stopped. Wrote:\n  {raw}\n  {den}"),
                        None => "Stopped.".into(),
                    };
                }
                Err(e) => {
                    self.status = format!("Stop error: {e}");
                }
            }
        }
        self.telemetry = LiveTelemetry::default();
    }

    fn toggle_bypass(&mut self) {
        if let Some(s) = self.session.as_ref() {
            let now = s.toggle_bypass();
            self.status = if now {
                "BYPASS (raw audio) — Space to denoise".into()
            } else {
                "DENOISE — Space to bypass".into()
            };
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::menu::bar(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("Quit").clicked() {
                    ui.close_menu();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Audio", |ui| {
                let running = self.session.is_some();
                if ui
                    .add_enabled(!running, egui::Button::new("Start session"))
                    .clicked()
                {
                    ui.close_menu();
                    self.start_session();
                }
                if ui
                    .add_enabled(running, egui::Button::new("Stop session"))
                    .clicked()
                {
                    ui.close_menu();
                    self.stop_session();
                }
                ui.separator();
                if ui
                    .add_enabled(running, egui::Button::new("Toggle A/B bypass"))
                    .clicked()
                {
                    ui.close_menu();
                    self.toggle_bypass();
                }
            });
            ui.menu_button("Model", |ui| {
                let running = self.session.is_some();
                ui.add_enabled_ui(!running, |ui| {
                    for (i, name) in GUI_MODELS.iter().enumerate() {
                        let label = if *name == "passthrough" {
                            "passthrough (null)"
                        } else {
                            *name
                        };
                        if ui.selectable_label(self.model_sel == i, label).clicked() {
                            self.model_sel = i;
                            ui.close_menu();
                        }
                    }
                });
                ui.separator();
                ui.weak("RNNoise planned (#11)");
            });
            ui.menu_button("Profile", |ui| {
                ui.weak("Mode profiles land in v0.3.");
                let _ = ui.add_enabled(false, egui::Button::new("SSB (soon)"));
                let _ = ui.add_enabled(false, egui::Button::new("CW (soon)"));
                let _ = ui.add_enabled(false, egui::Button::new("FT8 (soon)"));
            });
            ui.menu_button("View", |ui| {
                ui.checkbox(&mut self.docks.waterfall, "Waterfall dock");
                ui.checkbox(&mut self.docks.telemetry, "Telemetry dock");
                ui.checkbox(&mut self.docks.controls, "Controls dock");
                ui.separator();
                ui.label("Theme");
                for theme in [ThemeKind::Dark, ThemeKind::Light] {
                    if ui
                        .selectable_label(self.theme == theme, theme.label())
                        .clicked()
                    {
                        self.set_theme(theme);
                        ui.close_menu();
                    }
                }
                ui.separator();
                ui.weak("High-contrast mode: #78");
            });
            ui.menu_button("Help", |ui| {
                if ui.button("About RFWhisper").clicked() {
                    self.show_about = true;
                    ui.close_menu();
                }
            });
        });
    }

    fn status_bar(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Status").strong());
            ui.separator();
            let running = self.session.is_some();
            let mode = if !running {
                "idle"
            } else if self.telemetry.bypass {
                "BYPASS"
            } else {
                "DENOISE"
            };
            let eng = if running {
                self.telemetry.engine_name
            } else {
                self.selected_model()
            };
            ui.monospace(format!(
                "{mode}  ·  {eng}  ·  Δ {:.2}  ·  lat ~{:.0} ms  ·  p99 {:.1} ms  ·  CPU {:.0}%  ·  xruns {}",
                self.telemetry.monitor_delta,
                self.telemetry.latency_ms,
                self.telemetry.proc_p99_ms,
                self.telemetry.cpu_pct,
                self.telemetry.xruns
            ));
        });
        // AccessKit-visible placeholder label for tests / #74.
        ui.label("Telemetry status bar (placeholder)");
    }

    fn waterfall_dock(&mut self, ui: &mut egui::Ui) {
        // Named heading is the AccessKit label egui_kittest looks up.
        ui.heading("Waterfall");
        ui.label("Dock: waterfall");
        ui.separator();
        if self.session.is_some() {
            let eng = self.telemetry.engine_name;
            let delta = self.telemetry.monitor_delta;
            let warn = if self.selected_model() == "deepfilternet3" && eng != "deepfilternet3" {
                " ⚠ not DFN3"
            } else if delta < 0.01 {
                " ⚠ raw≈den"
            } else {
                ""
            };
            ui.weak(format!(
                "live raw | denoised · engine {eng} · ΔRMS {delta:.2}{warn} · #72"
            ));
        } else {
            ui.weak("idle demo (noisy | clean) · STFT dual panes · ADR 0003 · #72");
        }
        ui.add_space(4.0);
        egui::Frame::NONE
            .fill(ui.visuals().extreme_bg_color)
            .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
            .inner_margin(4.0)
            .show(ui, |ui| {
                ui.set_min_size(Vec2::new(
                    ui.available_width(),
                    ui.available_height().max(220.0),
                ));
                self.waterfall.ui(ui);
            });
    }

    fn telemetry_dock(&self, ui: &mut egui::Ui) {
        ui.heading("Telemetry");
        ui.label("Dock: telemetry");
        ui.separator();
        let t = &self.telemetry;
        ui.monospace(format!("latency     ~{:.0} ms", t.latency_ms));
        ui.monospace(format!("proc p99     {:.1} ms", t.proc_p99_ms));
        ui.monospace(format!("RTF          {:.2}", t.rtf));
        ui.monospace(format!("CPU          {:.0} %", t.cpu_pct));
        ui.monospace(format!("xruns        {}", t.xruns));
        ui.add_space(6.0);
        ui.weak("Live SNR / SINAD / agreement gates: #74 / D3–D4.");
    }

    fn controls_dock(&mut self, ui: &mut egui::Ui) {
        ui.heading("Controls");
        ui.label("Dock: controls");
        ui.separator();

        let running = self.session.is_some();
        ui.add_enabled_ui(!running, |ui| {
            let inputs = self.input_choices();
            egui::ComboBox::from_label("Input device")
                .selected_text(
                    inputs
                        .get(self.input_sel)
                        .map(|(_, n)| n.as_str())
                        .unwrap_or("(none)"),
                )
                .show_ui(ui, |ui| {
                    for (i, (_, name)) in inputs.iter().enumerate() {
                        ui.selectable_value(&mut self.input_sel, i, name);
                    }
                });

            let outputs = self.output_choices();
            egui::ComboBox::from_label("Output device")
                .selected_text(
                    outputs
                        .get(self.output_sel)
                        .map(|(_, n)| n.as_str())
                        .unwrap_or("(none)"),
                )
                .show_ui(ui, |ui| {
                    for (i, (_, name)) in outputs.iter().enumerate() {
                        ui.selectable_value(&mut self.output_sel, i, name);
                    }
                });

            egui::ComboBox::from_label("Model")
                .selected_text(self.selected_model())
                .show_ui(ui, |ui| {
                    for (i, name) in GUI_MODELS.iter().enumerate() {
                        let label = if *name == "passthrough" {
                            "passthrough (null / no denoise)"
                        } else {
                            name
                        };
                        ui.selectable_value(&mut self.model_sel, i, label);
                    }
                });

            ui.checkbox(
                &mut self.record_on_start,
                format!("Record WAVs to {}", recording_dir().display()),
            );
        });

        if let Some(err) = &self.device_error {
            ui.colored_label(Color32::LIGHT_RED, format!("Device list: {err}"));
        }

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if running {
                if ui.button("Stop").clicked() {
                    self.stop_session();
                }
            } else if ui
                .add_sized([100.0, 28.0], egui::Button::new("Start"))
                .clicked()
            {
                self.start_session();
            }

            let bypass = self.telemetry.bypass || self.session.as_ref().is_some_and(|s| s.bypass());
            let bypass_label = if bypass { "BYPASS (raw)" } else { "DENOISE" };
            let bypass_btn = egui::Button::new(RichText::new(bypass_label).strong())
                .min_size(Vec2::new(140.0, 32.0));
            if ui
                .add_enabled(running, bypass_btn)
                .on_hover_text("Space toggles A/B")
                .clicked()
            {
                self.toggle_bypass();
            }
        });

        ui.add_space(6.0);
        ui.label(&self.status);
        if let Some((raw, den)) = &self.last_record_paths {
            if running {
                ui.weak(format!("Recording:\n  {raw}\n  {den}"));
            }
        }
    }
}

impl Default for MainWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl eframe::App for MainWindow {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(theme) = self.pending_theme.take() {
            theme.apply(ctx);
        }

        if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
            self.toggle_bypass();
        }

        if let Some(s) = self.session.as_ref() {
            self.waterfall.demo_when_idle = false;
            self.telemetry = s.telemetry();
            s.drain_monitor_pair(&mut self.monitor_raw, &mut self.monitor_den);
            if !self.monitor_raw.is_empty() || !self.monitor_den.is_empty() {
                // Keep panes time-aligned if one tap briefly lags.
                let n = self.monitor_raw.len().min(self.monitor_den.len());
                if n > 0 {
                    self.waterfall
                        .push_pair(&self.monitor_raw[..n], &self.monitor_den[..n]);
                }
            }
            if !self.telemetry.running {
                self.stop_session();
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(16));
            }
        } else {
            self.waterfall.demo_when_idle = true;
            if self.docks.waterfall {
                ctx.request_repaint_after(std::time::Duration::from_millis(33));
            }
        }

        egui::TopBottomPanel::top("menu_bar").show(ctx, |ui| {
            self.menu_bar(ui, ctx);
        });

        egui::TopBottomPanel::bottom("status_bar")
            .exact_height(40.0)
            .show(ctx, |ui| {
                self.status_bar(ui);
            });

        if self.docks.controls {
            egui::SidePanel::left("controls")
                .default_width(280.0)
                .min_width(220.0)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        self.controls_dock(ui);
                    });
                });
        }

        if self.docks.telemetry {
            egui::SidePanel::right("telemetry")
                .default_width(220.0)
                .min_width(180.0)
                .show(ctx, |ui| {
                    self.telemetry_dock(ui);
                });
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            if self.docks.waterfall {
                self.waterfall_dock(ui);
            } else {
                ui.heading("RFWhisper");
                ui.weak("Enable View → Waterfall dock to show the spectrogram.");
            }
        });

        if self.show_about {
            egui::Window::new("About RFWhisper")
                .collapsible(false)
                .resizable(false)
                .open(&mut self.show_about)
                .show(ctx, |ui| {
                    ui.label("RFWhisper — local-first AI denoising for ham radio.");
                    ui.label("GPLv3-or-later · rfwhisper.org");
                    ui.separator();
                    ui.label("Author: Jaken Herman");
                    ui.hyperlink_to("jakenherman7@gmail.com", "mailto:jakenherman7@gmail.com");
                    ui.hyperlink_to(
                        "github.com/JakenHerman/RFWhisper",
                        "https://github.com/JakenHerman/RFWhisper",
                    );
                    ui.separator();
                    ui.label("v0.4 shell (#70) on the v0.1 live path (#18).");
                });
        }
    }
}
