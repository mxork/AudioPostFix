mod bank;
mod editor;

use bank::{empty_profile, Bank};
use nice_plug::prelude::*;
use nice_plug_egui::{create_egui_editor, EguiEditor, EguiEditorState, EguiNiceSettings, RepaintNotifier};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use voiceclean_core::realtime::{Profile, RealtimeParams, FFT_SIZES};

pub const STATUS_AUTO: u8 = 0;
pub const STATUS_LEARNING: u8 = 1;
pub const STATUS_LEARNED: u8 = 2;

#[derive(Enum, PartialEq, Clone, Copy)]
pub enum Slope {
    #[id = "off"]
    Off,
    #[id = "12"]
    #[name = "12 dB/oct"]
    S12,
    #[id = "24"]
    #[name = "24 dB/oct"]
    S24,
    #[id = "36"]
    #[name = "36 dB/oct"]
    S36,
    #[id = "48"]
    #[name = "48 dB/oct"]
    S48,
}

#[derive(Enum, PartialEq, Clone, Copy)]
pub enum Fft {
    #[id = "512"]
    #[name = "512 (10.7 ms)"]
    F512,
    #[id = "1024"]
    #[name = "1024 (21.3 ms)"]
    F1024,
    #[id = "2048"]
    #[name = "2048 (42.7 ms)"]
    F2048,
    #[id = "4096"]
    #[name = "4096 (85.3 ms)"]
    F4096,
}

/// Serialised form of the learned noise profile.
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Stored {
    pub sample_rate: f32,
    pub power: Vec<f32>,
}

#[derive(Params)]
pub struct VoiceParams {
    #[id = "hp"]
    pub highpass: FloatParam,
    #[id = "slope"]
    pub slope: EnumParam<Slope>,
    #[id = "noise"]
    pub noise: FloatParam,
    #[id = "reverb"]
    pub reverb: FloatParam,
    #[id = "decay"]
    pub decay: FloatParam,
    #[id = "deess"]
    pub deess: FloatParam,
    #[id = "fft"]
    pub fft: EnumParam<Fft>,
    #[id = "learn"]
    pub learn: BoolParam,
    #[persist = "profile"]
    pub profile: Arc<Mutex<Stored>>,
}

impl Default for VoiceParams {
    fn default() -> Self {
        let d = RealtimeParams::default();
        Self {
            highpass: FloatParam::new(
                "High-pass",
                d.highpass_hz,
                FloatRange::Skewed { min: 20.0, max: 300.0, factor: FloatRange::skew_factor(-1.0) },
            )
            .with_unit(" Hz")
            .with_step_size(1.0),
            slope: EnumParam::new("Slope", Slope::S24),
            noise: FloatParam::new("Noise reduction", d.denoise_db, FloatRange::Linear { min: 0.0, max: 40.0 })
                .with_unit(" dB")
                .with_step_size(0.5),
            reverb: FloatParam::new("Reverb reduction", d.deverb_db, FloatRange::Linear { min: 0.0, max: 24.0 })
                .with_unit(" dB")
                .with_step_size(0.5),
            decay: FloatParam::new("Room decay", d.t60, FloatRange::Linear { min: 0.1, max: 2.0 })
                .with_unit(" s")
                .with_step_size(0.05),
            deess: FloatParam::new("De-esser", d.deess * 100.0, FloatRange::Linear { min: 0.0, max: 100.0 })
                .with_unit(" %")
                .with_step_size(1.0),
            fft: EnumParam::new("Latency", Fft::F2048),
            learn: BoolParam::new("Learn noise", false),
            profile: Arc::new(Mutex::new(Stored::default())),
        }
    }
}

impl VoiceParams {
    fn realtime(&self) -> RealtimeParams {
        RealtimeParams {
            highpass_hz: self.highpass.value(),
            highpass_slope: self.slope.value() as u32 * 12,
            denoise_db: self.noise.value(),
            deverb_db: self.reverb.value(),
            t60: self.decay.value(),
            deess: self.deess.value() / 100.0,
        }
    }

    fn stored_profile(&self) -> Option<Profile> {
        let s = self.profile.lock().ok()?;
        (s.power.len() > 1).then(|| Profile { sample_rate: s.sample_rate, power: s.power.clone() })
    }
}

/// State shared between the audio thread and the editor.
#[derive(Default)]
pub struct Shared {
    /// Set by the editor's Clear button, consumed by process().
    pub clear: AtomicBool,
    pub status: AtomicU8,
}

pub struct VoiceClean {
    params: Arc<VoiceParams>,
    shared: Arc<Shared>,
    editor_state: Arc<EguiEditorState>,
    repaint: RepaintNotifier,
    initial_editor: Option<editor::VoiceEditor>,
    bank: Option<Bank>,
    scratch: Profile,
    /// A learned profile waits here until the persist mutex is free.
    unpublished: bool,
}

impl Default for VoiceClean {
    fn default() -> Self {
        let params = Arc::new(VoiceParams::default());
        let shared = Arc::new(Shared::default());
        Self {
            initial_editor: Some(editor::VoiceEditor::new(params.clone(), shared.clone())),
            editor_state: EguiEditorState::from_size(editor::SIZE, 1.0),
            repaint: RepaintNotifier::new(),
            params,
            shared,
            bank: None,
            scratch: empty_profile(),
            unpublished: false,
        }
    }
}

impl VoiceClean {
    /// Makes the bank follow the persisted profile without allocating. Skips on contention.
    fn reload_stored(&mut self) {
        let Some(bank) = self.bank.as_mut() else { return };
        let Ok(s) = self.params.profile.try_lock() else { return };
        if s.power.len() < 2 {
            bank.clear_profile();
        } else if s.power.len() <= self.scratch.power.capacity() {
            self.scratch.sample_rate = s.sample_rate;
            self.scratch.power.clear();
            self.scratch.power.extend_from_slice(&s.power);
            bank.load_profile(&self.scratch);
        }
    }

    fn publish(&mut self) {
        let Some(bank) = self.bank.as_ref() else { return };
        let Ok(mut s) = self.params.profile.try_lock() else { return };
        // A freshly deserialised Vec may be too small. activate() reserves, so retry later.
        if bank.profile().power.len() > s.power.capacity() {
            return;
        }
        s.sample_rate = bank.profile().sample_rate;
        s.power.clear();
        s.power.extend_from_slice(&bank.profile().power);
        self.unpublished = false;
    }
}

impl Plugin for VoiceClean {
    const NAME: &'static str = "AudioPostFix";
    const VENDOR: &'static str = "AudioPostFix";
    const URL: &'static str = "";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(1),
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
    ];

    type SysExMessage = ();
    type BackgroundTask = ();
    type Editor = EguiEditor<editor::VoiceEditor>;

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _executor: AsyncExecutor<Self>) -> Option<Self::Editor> {
        create_egui_editor(
            self.editor_state.clone(),
            self.repaint.clone(),
            EguiNiceSettings::new(),
            self.initial_editor.take()?,
        )
    }

    fn activate(
        &mut self,
        layout: &AudioIOLayout,
        config: &BufferConfig,
        context: &mut impl ActivateContext<Self>,
    ) -> bool {
        let channels = layout.main_input_channels.map_or(2, |c| c.get() as usize).min(2);
        let stored = self.params.stored_profile();
        if let Ok(mut s) = self.params.profile.lock() {
            let want = FFT_SIZES[FFT_SIZES.len() - 1] / 2 + 1;
            let have = s.power.len();
            s.power.reserve(want.saturating_sub(have));
        }
        let bank = Bank::new(
            config.sample_rate,
            channels,
            self.params.realtime(),
            self.params.fft.value() as usize,
            stored.as_ref(),
        );
        context.set_latency_samples(bank.latency() as u32);
        self.bank = Some(bank);
        self.unpublished = false;
        true
    }

    fn deactivate(&mut self) {
        self.bank = None;
    }

    fn reset(&mut self) {
        // Hosts may load state between activate() and processing.
        if !self.unpublished {
            self.reload_stored();
        }
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let Some(bank) = self.bank.as_mut() else { return ProcessStatus::Normal };
        if self.shared.clear.swap(false, Relaxed) {
            bank.clear_profile();
            self.unpublished = false;
        }
        if bank.select(self.params.fft.value() as usize) {
            context.set_latency_samples(bank.latency() as u32);
        }
        if bank.set_learning(self.params.learn.value()) {
            self.unpublished = true;
        }
        bank.process(self.params.realtime(), buffer.as_slice());
        let status = match (bank.learning(), bank.has_profile()) {
            (true, _) => STATUS_LEARNING,
            (_, true) => STATUS_LEARNED,
            _ => STATUS_AUTO,
        };
        if self.unpublished {
            self.publish();
        }
        if self.shared.status.swap(status, Relaxed) != status {
            self.repaint.request_repaint();
        }
        ProcessStatus::Normal
    }
}

impl ClapPlugin for VoiceClean {
    const CLAP_ID: &'static str = "org.audiopostfix.audiopostfix";
    const CLAP_DESCRIPTION: Option<&'static str> = Some("Voice cleanup: high-pass, denoise, dereverb, de-ess");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] =
        &[ClapFeature::AudioEffect, ClapFeature::Restoration, ClapFeature::Stereo, ClapFeature::Mono];
}

impl Vst3Plugin for VoiceClean {
    const VST3_CLASS_ID: [u8; 16] = *b"AudioPostFixPlug";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx, Vst3SubCategory::Restoration];
}

nice_export_clap!(VoiceClean);
nice_export_vst3!(VoiceClean);
