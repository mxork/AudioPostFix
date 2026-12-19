use crate::{Shared, VoiceParams, STATUS_LEARNED, STATUS_LEARNING};
use nice_plug::{context::gui::GuiContext, editor::dpi::LogicalSize};
use nice_plug_egui::{widgets::ParamSlider, NiceEguiApp};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;

pub const SIZE: LogicalSize<f32> = LogicalSize::new(380.0, 560.0);

pub struct VoiceEditor {
    params: Arc<VoiceParams>,
    shared: Arc<Shared>,
    open: Option<(egui::Context, GuiContext)>,
}

impl VoiceEditor {
    pub fn new(params: Arc<VoiceParams>, shared: Arc<Shared>) -> Self {
        Self { params, shared, open: None }
    }
}

impl NiceEguiApp for VoiceEditor {
    fn build(
        &mut self,
        egui_ctx: egui::Context,
        gui: GuiContext,
        _frame: &mut nice_plug_egui::Frame,
    ) -> Result<(), nice_plug_egui::baseview::HandlerError> {
        self.open = Some((egui_ctx, gui));
        Ok(())
    }

    fn editor_closed(&mut self) {
        self.open = None;
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut nice_plug_egui::Frame) {
        let Some((_, gui)) = self.open.as_ref() else { return };
        let setter = gui.param_setter();
        let p = &self.params;
        // The audio thread cannot wake the editor for every status change on all hosts.
        ui.ctx().request_repaint_after(Duration::from_millis(250));

        egui::Frame::new().inner_margin(egui::Margin::same(8)).show(ui, |ui| {
            ui.heading("AudioPostFix");
            let group = |ui: &mut egui::Ui, title: &str, f: &mut dyn FnMut(&mut egui::Ui)| {
                ui.add_space(6.0);
                ui.group(|ui| {
                    ui.set_width(ui.available_width());
                    ui.strong(title);
                    f(ui);
                });
            };
            group(ui, "High-pass", &mut |ui| {
                ui.add(ParamSlider::for_param(&p.highpass, &setter));
                ui.add(ParamSlider::for_param(&p.slope, &setter));
            });
            group(ui, "Noise", &mut |ui| {
                ui.add(ParamSlider::for_param(&p.noise, &setter));
                let mut on = p.learn.value();
                if ui.checkbox(&mut on, "Learn noise").changed() {
                    setter.begin_set_parameter(&p.learn);
                    setter.set_parameter(&p.learn, on);
                    setter.end_set_parameter(&p.learn);
                }
                ui.small("Play only room noise, then switch off");
                ui.horizontal(|ui| {
                    ui.label(match self.shared.status.load(Relaxed) {
                        STATUS_LEARNING => "Profile: learning...",
                        STATUS_LEARNED => "Profile: learned",
                        _ => "Profile: automatic tracking",
                    });
                    if ui.button("Clear").clicked() {
                        if let Ok(mut s) = p.profile.lock() {
                            s.power.clear();
                        }
                        self.shared.clear.store(true, Relaxed);
                    }
                });
            });
            group(ui, "Reverb", &mut |ui| {
                ui.add(ParamSlider::for_param(&p.reverb, &setter));
                ui.add(ParamSlider::for_param(&p.decay, &setter));
            });
            group(ui, "Sibilance", &mut |ui| {
                ui.add(ParamSlider::for_param(&p.deess, &setter));
            });
            group(ui, "Latency", &mut |ui| {
                ui.add(ParamSlider::for_param(&p.fft, &setter));
                ui.small("Larger sizes sound cleaner but delay the audio.");
            });
        });
    }
}
