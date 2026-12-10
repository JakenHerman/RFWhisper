//! Minimal v0.1 GUI (`rfwhisper gui`, refs #18).
//!
//! egui / eframe shell with device + model pickers, A/B bypass (Space), dual-stream
//! recording into `~/rfwhisper-recordings/`, and live telemetry. Waterfalls are
//! v0.4 (#71+); this window is the foundation those docks grow into (#70).

use eframe::egui;

use crate::constants::DEFAULT_BLOCKSIZE;
use crate::denoise::MODEL_NAMES;
use crate::realtime::{
    enumerate_devices, recording_dir, session_recording_paths, AudioDevice, LiveHandle,
    LiveOptions, LiveTelemetry,
};

/// Models shown in the dropdown. RNNoise is roadmap (#11) — not wired yet.
const GUI_MODELS: &[&str] = &[
    "deepfilternet3",
    "passthrough", // issue #18 "null" / no processing
    "spectral_stub",
];

/// Launch the native window. Blocks until the window closes.
pub fn run() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([520.0, 420.0])
            .with_min_inner_size([400.0, 320.0])
            .with_title("RFWhisper"),
        ..Default::default()
    };
    eframe::run_native(
        "RFWhisper",
        options,
        Box::new(|cc| {
            // Dark by default (AGENTS.md UI / UX); high-contrast lands in #78.
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(GuiApp::new()))
        }),
    )
}

struct GuiApp {
    devices: Vec<AudioDevice>,
    device_error: Option<String>,
    /// Index into [`Self::input_choices`].
    input_sel: usize,
    /// Index into [`Self::output_choices`].
    output_sel: usize,
    model_sel: usize,
    record_on_start: bool,
    session: Option<LiveHandle>,
    last_record_paths: Option<(String, String)>,
    status: String,
    telemetry: LiveTelemetry,
}

impl GuiApp {
    fn new() -> Self {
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
            devices,
            device_error,
            input_sel,
            output_sel,
            model_sel,
            record_on_start: false,
            session: None,
            last_record_paths: None,
            status: "Idle — pick devices and press Start.".into(),
            telemetry: LiveTelemetry::default(),
        }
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
        // Sanity: keep the dropdown in sync with the engine selector.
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
                        Some((raw, den)) => {
                            format!("Stopped. Wrote:\n  {raw}\n  {den}")
                        }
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
}

impl eframe::App for GuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
            self.toggle_bypass();
        }

        if let Some(s) = self.session.as_ref() {
            self.telemetry = s.telemetry();
            if !self.telemetry.running {
                // Worker exited on its own (device unplug, etc.).
                self.stop_session();
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
            }
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("RFWhisper");
            ui.label("Local-first receive denoiser — v0.1 minimal GUI (#18).");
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
                ui.weak("RNNoise fallback is planned (#11) — not in this build.");

                ui.checkbox(
                    &mut self.record_on_start,
                    format!(
                        "Record raw + denoised WAVs to {}",
                        recording_dir().display()
                    ),
                );
            });

            if let Some(err) = &self.device_error {
                ui.colored_label(egui::Color32::LIGHT_RED, format!("Device list: {err}"));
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
                let bypass_label = if bypass {
                    "BYPASS (raw)"
                } else {
                    "DENOISE"
                };
                let bypass_btn = egui::Button::new(egui::RichText::new(bypass_label).strong())
                    .min_size(egui::vec2(160.0, 36.0));
                if ui
                    .add_enabled(running, bypass_btn)
                    .on_hover_text("Space toggles A/B")
                    .clicked()
                {
                    self.toggle_bypass();
                }
            });

            ui.add_space(8.0);
            ui.group(|ui| {
                ui.label(egui::RichText::new("Telemetry").strong());
                let t = &self.telemetry;
                ui.monospace(format!(
                    "latency ~{:.0} ms   |   proc p99 {:.1} ms   |   RTF {:.2}   |   CPU {:.0}%   |   xruns {}",
                    t.latency_ms, t.proc_p99_ms, t.rtf, t.cpu_pct, t.xruns
                ));
            });

            ui.add_space(8.0);
            ui.label(&self.status);
            if let Some((raw, den)) = &self.last_record_paths {
                if running {
                    ui.weak(format!("Recording:\n  {raw}\n  {den}"));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let _app = GuiApp::new();
    }
}
