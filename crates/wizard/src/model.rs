//! Wizard logic with no GUI or audio device, so it can be tested.
use eframe::egui::{Color32, ColorImage};
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use voiceclean_core::{Audio, DenoiseStyle, Loudness, MusicBed, MusicMix, Report, Sensitivity, Settings, Stage};

#[derive(Clone, Debug)]
pub struct Bed {
    pub path: PathBuf,
    pub audio: Arc<Audio>,
    /// Counts loaded files, so a new file changes the preview key.
    pub id: u32,
}

impl Bed {
    pub fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Open,
    Review,
    Compare,
    Export,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Next,
    Processed,
    Back,
    Export,
    Another,
}

impl Step {
    pub fn after(self, e: Event) -> Step {
        match (self, e) {
            (Step::Open, Event::Next) => Step::Review,
            (Step::Review, Event::Processed) => Step::Compare,
            (Step::Review, Event::Back) => Step::Open,
            (Step::Compare, Event::Back) => Step::Review,
            (Step::Compare, Event::Export) => Step::Export,
            (Step::Export, Event::Back) => Step::Compare,
            (_, Event::Another) => Step::Open,
            (s, _) => s,
        }
    }
}

/// Everything the Review step edits. Each stage keeps its value while switched off.
#[derive(Clone, Debug)]
pub struct Opts {
    /// Where the previews begin, in seconds.
    pub start_s: f32,
    pub music: bool,
    /// A music file mixed in under the voice.
    pub bed: Option<Bed>,
    /// Gain, strength and shape. `autoduck` and `multiband` switch parts of it off.
    pub mix: MusicMix,
    /// Turn the music down under speech.
    pub autoduck: bool,
    /// Also make room in the bands the voice uses.
    pub multiband: bool,
    pub declip: bool,
    pub dethump: bool,
    pub thump_sens: f32,
    pub thump_strength: f32,
    pub deplosive: bool,
    pub plosive_strength: f32,
    pub highpass: bool,
    pub highpass_hz: f32,
    pub slope: u32,
    pub dehum: bool,
    pub declick: bool,
    pub click_strength: f32,
    pub demouth: bool,
    pub mouth_sens: f32,
    pub mouth_strength: f32,
    pub click_sens: f32,
    pub denoise: bool,
    pub denoise_db: f32,
    pub denoise_style: DenoiseStyle,
    pub deverb: bool,
    pub deverb_strength: f32,
    /// Reverb time in seconds, the measured one until the user moves it. `None` before a file is open.
    pub t60: Option<f32>,
    pub auto_eq: bool,
    pub deess: bool,
    pub deess_amount: f32,
    pub compress: bool,
    pub compress_is: voiceclean_core::Compressor,
    pub expand: bool,
    pub expand_is: voiceclean_core::Expander,
    /// The expander's threshold follows the estimate until the user moves it.
    pub expand_fits: bool,
    /// Distance between the loud words and the noise in dB, if known.
    pub over_noise: Option<f32>,
    pub room: bool,
    pub room_is: voiceclean_core::Room,
    pub loudness: bool,
    /// Match the recording's loudness instead of `lufs`.
    pub as_input: bool,
    pub lufs: f64,
}

impl Default for Opts {
    fn default() -> Self {
        let d = Settings::default();
        let mix = MusicMix::default();
        Opts {
            start_s: 0.0,
            t60: None,
            music: false,
            bed: None,
            mix,
            autoduck: true,
            multiband: true,
            declip: d.declip,
            dethump: d.dethump,
            thump_sens: d.dethump_sensitivity,
            thump_strength: d.dethump_strength,
            deplosive: d.deplosive,
            plosive_strength: d.deplosive_strength,
            highpass: d.highpass_hz.is_some(),
            highpass_hz: d.highpass_hz.unwrap_or(80.0),
            slope: d.highpass_slope,
            dehum: d.dehum,
            declick: d.declick.is_some(),
            click_strength: d.declick_strength,
            demouth: d.demouth.is_some(),
            mouth_sens: d.demouth.unwrap_or(Sensitivity::default().mouth),
            mouth_strength: d.demouth_strength,
            click_sens: d.declick.unwrap_or(Sensitivity::default().click),
            denoise: d.denoise_db.is_some(),
            denoise_db: d.denoise_db.unwrap_or(15.0),
            denoise_style: d.denoise_style,
            deverb: d.deverb,
            deverb_strength: d.deverb_strength,
            auto_eq: d.auto_eq.is_some(),
            deess: d.deess.is_some(),
            deess_amount: d.deess.unwrap_or(0.3),
            compress: d.compress.is_some(),
            compress_is: d.compress.unwrap_or_default(),
            expand: d.expand.is_some(),
            expand_is: d.expand.unwrap_or_default(),
            expand_fits: true,
            over_noise: None,
            room: d.room.is_some(),
            room_is: d.room.unwrap_or_default(),
            loudness: d.loudness.is_some(),
            as_input: d.loudness == Some(Loudness::Input),
            lufs: -16.0,
        }
    }
}

impl Opts {
    pub fn sensitivity(&self) -> Sensitivity {
        Sensitivity { click: self.click_sens, mouth: self.mouth_sens, thump: self.thump_sens }
    }

    pub fn for_report(r: &Report) -> Opts {
        let mut o = Opts { t60: Some(detected_t60(r)), over_noise: r.voice_over_noise(), ..Opts::default() };
        o.denoise_db = o.fitting_denoise_db().unwrap_or(o.denoise_db);
        o
    }

    pub fn fitting_denoise_db(&self) -> Option<f32> {
        self.over_noise.map(voiceclean_core::level::fitting_denoise_db)
    }

    /// Depends on the noise reduction and on the expander's own strength and ratio.
    pub fn fitting_threshold_db(&self) -> Option<f32> {
        let denoise = if self.denoise { self.denoise_db } else { 0.0 };
        self.over_noise.map(|o| self.expand_is.fitting_threshold_db(o, denoise))
    }

    fn expander(&self) -> voiceclean_core::Expander {
        let fit = self.fitting_threshold_db().filter(|_| self.expand_fits);
        voiceclean_core::Expander { threshold_db: fit.unwrap_or(self.expand_is.threshold_db), ..self.expand_is }
    }

    pub fn settings(&self) -> Settings {
        let mix = MusicMix {
            duck_db: if self.autoduck { self.mix.duck_db } else { 0.0 },
            carve_db: if self.autoduck && self.multiband { self.mix.carve_db } else { 0.0 },
            ..self.mix
        };
        Settings {
            bed: self.bed.as_ref().filter(|_| self.music).map(|b| MusicBed { track: b.audio.clone(), mix, offset_s: 0.0 }),
            declip: self.declip,
            dethump: self.dethump,
            dethump_sensitivity: self.thump_sens,
            dethump_strength: self.thump_strength,
            deplosive: self.deplosive,
            deplosive_strength: self.plosive_strength,
            highpass_hz: self.highpass.then_some(self.highpass_hz),
            highpass_slope: self.slope,
            dehum: self.dehum,
            declick: self.declick.then_some(self.click_sens),
            declick_strength: self.click_strength,
            demouth: self.demouth.then_some(self.mouth_sens),
            demouth_strength: self.mouth_strength,
            denoise_db: self.denoise.then_some(self.denoise_db),
            denoise_style: self.denoise_style,
            deverb: self.deverb,
            deverb_strength: self.deverb_strength,
            deverb_t60: self.t60,
            auto_eq: self.auto_eq.then_some(voiceclean_core::EqStyle::Gentle),
            deess: self.deess.then_some(self.deess_amount),
            compress: self.compress.then_some(self.compress_is),
            expand: self.expand.then_some(self.expander()),
            room: self.room.then_some(self.room_is),
            loudness: self.loudness.then_some(if self.as_input { Loudness::Input } else { Loudness::Lufs(self.lufs) }),
            ..Settings::default()
        }
    }
}

const COLS: usize = 2048;
const ROWS: usize = 240;

/// Picture of the whole file. Brightness is relative to the file's own loud
/// parts, so a level change alone does not alter it.
pub fn spectrogram(a: &Audio) -> ColorImage {
    let db = voiceclean_core::analysis::spectrogram(&a.channels, a.sample_rate, COLS, ROWS);
    let mut sorted = db.clone();
    let at = sorted.len() * 995 / 1000;
    let top = *sorted.select_nth_unstable_by(at, f32::total_cmp).1;
    ColorImage::new([COLS, ROWS], db.iter().map(|v| heat((v - top) / 75.0 + 1.0)).collect())
}

/// Black through purple and orange to pale yellow.
fn heat(t: f32) -> Color32 {
    const STOPS: [[f32; 3]; 5] =
        [[0.0, 0.0, 4.0], [81.0, 18.0, 124.0], [183.0, 55.0, 121.0], [252.0, 137.0, 97.0], [252.0, 253.0, 191.0]];
    let x = t.clamp(0.0, 1.0) * 4.0;
    let i = (x as usize).min(3);
    let c = |k: usize| (STOPS[i][k] + (STOPS[i + 1][k] - STOPS[i][k]) * (x - i as f32)) as u8;
    Color32::from_rgb(c(0), c(1), c(2))
}

/// Height of a frequency in the picture, 0 at the top. `None` when off the scale.
pub fn frequency_y(hz: f32, sample_rate: u32) -> Option<f32> {
    let top = voiceclean_core::analysis::spectrogram_top(sample_rate);
    let y = 1.0 - (hz / 60.0).ln() / (top / 60.0).ln();
    (0.0..=1.0).contains(&y).then_some(y)
}

/// Screen x to a frame index, clamped to the file.
pub fn frame_at(x: f32, left: f32, width: f32, len: usize) -> f64 {
    (((x - left) / width).clamp(0.0, 1.0) as f64) * len as f64
}

/// Playback gains (original, cleaned) that bring both to the quieter loudness.
pub fn match_gains(a: Option<f64>, b: Option<f64>) -> (f32, f32) {
    match (a, b) {
        (Some(a), Some(b)) => {
            let m = a.min(b);
            (10f64.powf((m - a) / 20.0) as f32, 10f64.powf((m - b) / 20.0) as f32)
        }
        _ => (1.0, 1.0),
    }
}

/// The suggested file name, with the ending of the original.
pub fn clean_name(input: &Path) -> String {
    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("recording");
    let ext = input.extension().and_then(|s| s.to_str()).unwrap_or("wav");
    format!("{stem}-clean.{ext}")
}

/// One plain-language line per stage.
pub struct Findings {
    pub clip: String,
    pub plosives: String,
    pub hum: String,
    pub noise: String,
    pub reverb: String,
    pub eq: String,
    pub level: String,
}

/// The reverb time the detector read, or the one assumed without clean fades.
pub fn detected_t60(r: &Report) -> f32 {
    if r.reverb.is_known() { r.reverb.t60() } else { voiceclean_core::ASSUMED_T60 }
}

pub fn findings(r: &Report) -> Findings {
    let hz = |v: &[f32]| v.iter().map(|f| format!("{f:.0}")).collect::<Vec<_>>().join(", ");
    let mins = r.seconds / 60.0;
    let mut reverb = if !r.reverb.is_known() {
        format!("Too few clean fades after words to measure the room. {} s is assumed.", voiceclean_core::ASSUMED_T60)
    } else if r.is_reverberant() {
        format!("The room rings for about {:.2} s (T60), which makes speech sound distant.", r.reverb.t60())
    } else {
        format!("The room is dry (T60 {:.2} s). Nothing to remove.", r.reverb.t60())
    };
    for (t, a) in &r.echoes {
        reverb += &format!(" Echo at {:.0} ms, {:.0} dB.", t * 1e3, 20.0 * a.log10());
    }
    Findings {
        clip: if r.clipped { "Loud peaks are cut flat (clipped).".into() } else { "No clipping found.".into() },
        plosives: match r.plosives.len() {
            0 => "No pops found.".into(),
            n => format!("{n} found: puffs of air into the microphone."),
        },
        hum: if r.hum_hz.is_empty() {
            "No mains hum found.".into()
        } else {
            format!("Mains hum at {} Hz.", hz(&r.hum_hz))
        },
        noise: if r.gap_seconds > 0.0 {
            format!(
                "Background noise {:.0} dB, speech {:.0} dB, {:.0} dB apart. Measured in {:.1} s of pauses.",
                r.noise_db, r.speech_db, r.speech_db - r.noise_db, r.gap_seconds
            )
        } else {
            format!("Background noise {:.0} dB, speech {:.0} dB. No clean pause found, so noise is tracked during speech.", r.noise_db, r.speech_db)
        },
        reverb,
        eq: if r.eq.is_empty() {
            "Follows the microphone and the room slowly. Nothing to correct in the recording as a whole.".into()
        } else {
            let cuts: Vec<_> = r.eq.iter().map(|c| format!("{:+.1} dB at {:.0} Hz", c.db, c.hz)).collect();
            format!("Follows the microphone and the room slowly. For the whole recording: {}.", cuts.join(", "))
        },
        level: match r.loudness {
            Some(l) => format!("{mins:.1} min, loudness {l:.1} LUFS, true peak {:.1} dBTP.", r.true_peak_db),
            None => format!("{mins:.1} min. Too quiet to measure."),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_opts_match_core_defaults() {
        let o = Opts::default().settings();
        let d = Settings::default();
        assert_eq!(format!("{o:?}"), format!("{d:?}"));
        assert!(!o.deplosive && o.bed.is_none() && o.loudness == Some(Loudness::Input));
    }

    #[test]
    fn steps() {
        let s = Step::Open.after(Event::Next).after(Event::Processed);
        assert_eq!(s, Step::Compare);
        assert_eq!(s.after(Event::Back), Step::Review);
        assert_eq!(Step::Review.after(Event::Back), Step::Open);
        assert_eq!(s.after(Event::Export).after(Event::Another), Step::Open);
        assert_eq!(Step::Open.after(Event::Export), Step::Open);
    }

    #[test]
    fn spectrogram_shows_a_tone_at_its_frequency() {
        let tone = (0..48_000).map(|i| (i as f32 * 1000.0 * std::f32::consts::TAU / 48_000.0).sin()).collect();
        let p = spectrogram(&Audio { sample_rate: 48_000, channels: vec![tone] });
        let level = |row: usize| p.pixels()[row * COLS + COLS / 2].r() as u32;
        let brightest = (0..ROWS).max_by_key(|&r| level(r)).unwrap() as f32 / ROWS as f32;
        assert!((brightest - frequency_y(1000.0, 48_000).unwrap()).abs() < 0.03);
        assert!(frequency_y(10_000.0, 8_000).is_none());
    }

    #[test]
    fn seek_and_gains() {
        assert_eq!(frame_at(150.0, 100.0, 100.0, 1000), 500.0);
        assert_eq!(frame_at(0.0, 100.0, 100.0, 1000), 0.0);
        assert_eq!(frame_at(999.0, 100.0, 100.0, 1000), 1000.0);
        let (a, b) = match_gains(Some(-20.0), Some(-14.0));
        assert_eq!(a, 1.0);
        assert!((b - 0.5012).abs() < 1e-3);
        assert_eq!(match_gains(None, Some(-14.0)), (1.0, 1.0));
        assert_eq!(clean_name(Path::new("/x/talk.v2.opus")), "talk.v2-clean.opus");
    }
}

pub fn clicks_text(n: usize, what: &str, near: bool) -> String {
    let place = if near { " in the 30 s around the preview" } else { "" };
    match n {
        0 => format!("No {what} found{place} at this sensitivity."),
        n => format!("{n} {what} found{place} at this sensitivity."),
    }
}

impl Opts {
    pub fn is_on(&self, stage: Stage) -> bool {
        match stage {
            Stage::Music => self.music && self.bed.is_some(),
            Stage::Duck => self.autoduck && self.is_on(Stage::Music),
            Stage::Declip => self.declip,
            Stage::Dethump => self.dethump,
            Stage::Deplosive => self.deplosive,
            Stage::Highpass => self.highpass,
            Stage::Dehum => self.dehum,
            Stage::Declick => self.declick,
            Stage::Demouth => self.demouth,
            Stage::Denoise => self.denoise,
            Stage::Deverb => self.deverb,
            Stage::Eq => self.auto_eq,
            Stage::Deess => self.deess,
            Stage::Compress => self.compress,
            Stage::Expand => self.expand,
            Stage::Room => self.room,
            Stage::Loudness => self.loudness,
        }
    }

    /// The settings with `stage` switched on, keeping its slider values, so a
    /// stage can be previewed while its checkbox is off.
    pub fn settings_for(&self, stage: Stage) -> Settings {
        let mut o = self.clone();
        match stage {
            Stage::Music => o.music = true,
            Stage::Duck => o.autoduck = true,
            Stage::Declip => o.declip = true,
            Stage::Dethump => o.dethump = true,
            Stage::Deplosive => o.deplosive = true,
            Stage::Highpass => o.highpass = true,
            Stage::Dehum => o.dehum = true,
            Stage::Declick => o.declick = true,
            Stage::Demouth => o.demouth = true,
            Stage::Denoise => o.denoise = true,
            Stage::Deverb => o.deverb = true,
            Stage::Eq => o.auto_eq = true,
            Stage::Deess => o.deess = true,
            Stage::Compress => o.compress = true,
            Stage::Expand => o.expand = true,
            Stage::Room => o.room = true,
            Stage::Loudness => o.loudness = true,
        }
        o.settings()
    }
}

/// An excerpt is valid while this text stays equal: the stage's settings and
/// those of the enabled stages that run before it.
pub fn stage_key(stage: Stage, o: &Opts) -> String {
    let mut a = o.settings_for(stage).before_and_after(stage).1;
    // A stage that is off keeps its slider values in Settings.
    if a.highpass_hz.is_none() {
        a.highpass_slope = 0;
    }
    if !a.dethump {
        a.dethump_strength = 0.0;
        a.dethump_sensitivity = 0.0;
    }
    if !a.deplosive {
        a.deplosive_strength = 0.0;
    }
    if a.demouth.is_none() {
        a.demouth_strength = 0.0;
    }
    if a.declick.is_none() {
        a.declick_strength = 0.0;
    }
    if !a.deverb {
        a.deverb_strength = 0.0;
        a.deverb_t60 = None;
    }
    // The version also shapes the reverb tail.
    if a.denoise_db.is_none() && !a.deverb {
        a.denoise_style = DenoiseStyle::default();
    }
    // The bed's Debug text lists every sample.
    let bed = a.bed.take().and_then(|b| o.bed.as_ref().map(|f| (f.id, b.mix)));
    format!("{} {a:?} {bed:?}", o.start_s)
}

/// Gain in dB that brings a quiet signal toward -30 dBFS RMS: at most 30 dB,
/// and never past a -3 dBFS peak.
pub fn boost_db(a: &Audio) -> f32 {
    let (mut sum, mut n, mut peak) = (0f64, 0usize, 0f32);
    for &v in a.channels.iter().flatten() {
        sum += (v as f64).powi(2);
        n += 1;
        peak = peak.max(v.abs());
    }
    if n == 0 || peak <= 0.0 {
        return 0.0;
    }
    let rms_db = 10.0 * (sum / n as f64).max(1e-20).log10() as f32;
    (-30.0 - rms_db).min(-3.0 - 20.0 * peak.log10()).clamp(0.0, 30.0)
}

/// 327.8 as 5:27.8.
pub fn minutes(s: f64) -> String {
    let tenths = (s * 10.0).round() as u64;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}

/// Reads 5:27.8 or 327.8.
pub fn seconds(t: &str) -> Option<f64> {
    t.trim().split(':').try_fold(0.0, |sum, part| Some(sum * 60.0 + part.parse::<f64>().ok()?))
}

pub fn clock(samples: usize, sr: u32) -> String {
    let s = samples as u32 / sr;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Clicks, mouth sounds and thumps with the sensitivities they were found at.
#[derive(Clone)]
pub struct Found {
    /// Where the preview began, when only the clip around it was searched.
    pub near_s: Option<f32>,
    pub sensitivity: Sensitivity,
    pub clicks: Vec<std::ops::Range<usize>>,
    pub mouth: Vec<std::ops::Range<usize>>,
    pub thumps: Vec<std::ops::Range<usize>>,
}

impl Found {
    /// What `analyze` found in the whole recording.
    pub fn in_report(r: &Report) -> Found {
        Found { near_s: None, sensitivity: Sensitivity::default(), clicks: r.clicks.clone(), mouth: r.mouth.clone(), thumps: r.thumps.clone() }
    }

    /// Whether this still answers for these options.
    pub fn fits(&self, o: &Opts) -> bool {
        self.sensitivity == o.sensitivity() && self.near_s.is_none_or(|s| s == o.start_s)
    }
}

/// Searches the clip around the preview the way `analyze` does. A long
/// recording would take half a minute.
pub fn find_ticks(a: &Audio, loudness: Option<f64>, start_s: f32, sensitivity: Sensitivity) -> Found {
    use voiceclean_core::{preview, repair};
    let clip = preview::clip_around(a, start_s).1;
    let mut x = voiceclean_core::analysis::mixdown(&preview::cut(a, clip.clone()).channels);
    let placed = |v: Vec<std::ops::Range<usize>>| v.into_iter().map(|r| r.start + clip.start..r.end + clip.start).collect();
    let gain = voiceclean_core::working_gain(loudness);
    x.iter_mut().for_each(|v| *v *= gain);
    let thumps = repair::find_low_bursts(&x, a.sample_rate, sensitivity.thump).thumps.at;
    voiceclean_core::filters::butterworth_highpass(a.sample_rate as f64, 80.0, 24).into_iter().for_each(|f| f.run(&mut x));
    Found {
        near_s: Some(start_s),
        sensitivity,
        clicks: placed(repair::find_clicks_and_taps(&x, a.sample_rate, sensitivity.click)),
        mouth: placed(repair::find_mouth_sounds(&x, a.sample_rate, sensitivity.mouth)),
        thumps: placed(thumps),
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn keys_follow_only_the_stage_settings() {
        let o = Opts::default();
        let other = Opts { denoise_style: DenoiseStyle::Audacity, ..o.clone() };
        assert_ne!(stage_key(Stage::Denoise, &o), stage_key(Stage::Denoise, &other));
        assert_eq!(stage_key(Stage::Highpass, &o), stage_key(Stage::Highpass, &other));
        let moved = Opts { denoise_db: 20.0, ..o.clone() };
        assert_ne!(stage_key(Stage::Denoise, &o), stage_key(Stage::Denoise, &moved));
        // Highpass runs before the noise stage, so the noise slider is not part of its key.
        assert_eq!(stage_key(Stage::Highpass, &o), stage_key(Stage::Highpass, &moved));
        assert_ne!(stage_key(Stage::Declick, &o), stage_key(Stage::Declick, &Opts { click_sens: 0.9, ..o.clone() }));
    }

    #[test]
    fn keys_cover_earlier_stages_only() {
        let o = Opts::default();
        let key = |o: &Opts| stage_key(Stage::Denoise, o);
        // An enabled earlier stage invalidates.
        assert_ne!(key(&o), key(&Opts { highpass_hz: 120.0, ..o.clone() }));
        assert_ne!(key(&o), key(&Opts { dethump: true, ..o.clone() }));
        // Later stages do not.
        assert_eq!(key(&o), key(&Opts { deess_amount: 0.9, compress: false, lufs: -20.0, auto_eq: false, ..o.clone() }));
        // A disabled earlier stage's slider does not.
        let off = Opts { highpass: false, declick: false, ..o.clone() };
        assert_eq!(key(&off), key(&Opts { highpass_hz: 150.0, slope: 48, click_sens: 0.9, ..off.clone() }));
        // The stage itself follows its slider with its checkbox off.
        let denoise_off = Opts { denoise: false, ..o.clone() };
        assert_ne!(key(&denoise_off), key(&Opts { denoise_db: 25.0, ..denoise_off.clone() }));
        // Deverb strength matters to later stages only while deverb is on.
        let dv = |on: bool, s: f32| Opts { deverb: on, deverb_strength: s, ..o.clone() };
        assert_ne!(key(&dv(true, 0.2)), key(&dv(true, 0.8)));
        assert_eq!(key(&dv(false, 0.2)), key(&dv(false, 0.8)));
    }

    #[test]
    fn boost_is_capped_by_gain_and_peak() {
        let quiet = |v: f32| Audio { sample_rate: 1, channels: vec![vec![v, -v]] };
        // -50 dBFS RMS: 20 dB to reach -30.
        assert!((boost_db(&quiet(0.00316)) - 20.0).abs() < 0.1);
        // -80 dBFS wants 50 dB, capped at 30.
        assert_eq!(boost_db(&quiet(0.0001)), 30.0);
        // A -40 dBFS RMS signal with a 0.5 peak may only rise 3 dB less than full scale: 6 - 3.
        let a = Audio { sample_rate: 1, channels: vec![vec![0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]] };
        assert!(boost_db(&a) <= -3.0 - 20.0 * 0.5f32.log10() + 1e-4);
        assert_eq!(boost_db(&quiet(0.0)), 0.0);
        // Already loud: no cut.
        assert_eq!(boost_db(&quiet(0.5)), 0.0);
    }

    #[test]
    fn keys_follow_the_start_and_the_reverb_time() {
        let o = Opts { t60: Some(0.4), ..Opts::default() };
        for s in [Stage::Declip, Stage::Dethump, Stage::Loudness] {
            assert_ne!(stage_key(s, &o), stage_key(s, &Opts { start_s: 7.0, ..o.clone() }));
        }
        let longer = Opts { t60: Some(0.8), ..o.clone() };
        assert_ne!(stage_key(Stage::Deverb, &o), stage_key(Stage::Deverb, &longer));
        assert_eq!(stage_key(Stage::Declick, &o), stage_key(Stage::Declick, &longer));
    }

    #[test]
    fn reverb_time_starts_at_the_detected_one() {
        let mut r = Report::default();
        assert_eq!(Opts::for_report(&r).t60, Some(voiceclean_core::ASSUMED_T60));
        r.reverb.bands = vec![(1000.0, 0.37)];
        assert_eq!(Opts::for_report(&r).settings().deverb_t60, Some(0.37));
    }

    #[test]
    fn noise_reduction_and_threshold_fit_the_recording() {
        let r = |noise_db| Report { speech_db: -24.0, noise_db, ..Report::default() };
        let noisy = Opts::for_report(&r(-49.0));
        assert_eq!(noisy.denoise_db, 15.0);
        assert_eq!(noisy.settings().expand.unwrap().threshold_db, 29.0);
        // A clean recording needs little, and has room for a lower threshold.
        let clean = Opts::for_report(&r(-66.0));
        assert_eq!((clean.denoise_db, clean.settings().expand.unwrap().threshold_db), (3.0, 34.0));
        // Less noise reduction leaves louder pauses, so the threshold rises with them.
        let less = Opts { denoise_db: 10.0, ..noisy.clone() };
        assert_eq!(less.settings().expand.unwrap().threshold_db, 24.0);
        let mut moved = Opts { expand_fits: false, ..less };
        moved.expand_is.threshold_db = 20.0;
        assert_eq!(moved.settings().expand.unwrap().threshold_db, 20.0);
        // Nothing to go by: the fixed defaults.
        assert_eq!(Opts::for_report(&r(-30.0)).denoise_db, 15.0);
    }

    #[test]
    fn a_recount_searches_the_clip_around_the_preview() {
        let sr = 48_000;
        let mut x: Vec<f32> = (0..60 * sr).map(|i| ((i * 7919) % 1000) as f32 * 1e-6).collect();
        for at in [5 * sr, 45 * sr] {
            (0..60).for_each(|i| x[at + i] += if i % 4 < 2 { 0.5 } else { -0.5 });
        }
        let a = Audio { sample_rate: sr as u32, channels: vec![x] };
        let o = Opts { start_s: 42.0, ..Opts::default() };
        let f = find_ticks(&a, None, o.start_s, o.sensitivity());
        assert!(!f.clicks.is_empty() && f.clicks.iter().all(|r| r.start.abs_diff(45 * sr) < sr / 10), "{:?}", f.clicks);
        assert!(f.fits(&o) && !f.fits(&Opts { start_s: 10.0, ..o.clone() }) && !f.fits(&Opts { click_sens: 0.9, ..o }));
    }

    #[test]
    fn clock_text() {
        assert_eq!(clock(307 * 48_000, 48_000), "5:07");
        assert_eq!(minutes(327.79), "5:27.8");
        assert_eq!((seconds("5:27.8"), seconds("12.5"), seconds("x")), (Some(327.8), Some(12.5), None));
    }
}

/// Loudness as heard: a mono file plays from both speakers.
pub fn heard_loudness(a: &Audio) -> Option<f64> {
    match a.channels.len() {
        1 => voiceclean_core::level::loudness(&[a.channels[0].clone(), a.channels[0].clone()], a.sample_rate),
        _ => voiceclean_core::level::loudness(&a.channels, a.sample_rate),
    }
}

#[cfg(test)]
mod music_tests {
    use super::*;

    fn bed() -> Bed {
        Bed { path: "/x/bed.mp3".into(), audio: Arc::new(Audio { sample_rate: 8000, channels: vec![vec![0.1; 80]] }), id: 1 }
    }

    #[test]
    fn music_row_maps_to_settings() {
        let o = Opts { music: true, ..Opts::default() };
        assert!(o.settings().bed.is_none());
        let o = Opts { bed: Some(bed()), ..o };
        assert_eq!(o.settings().bed.unwrap().mix.level_db, -9.0);
        assert!(Opts { music: false, ..o }.settings().bed.is_none());
    }

    #[test]
    fn stage_key_covers_the_file() {
        let o = Opts::default();
        let p = Opts { bed: Some(bed()), ..o.clone() };
        assert_ne!(stage_key(Stage::Music, &o), stage_key(Stage::Music, &p));
        let mut q = p.clone();
        q.bed.as_mut().unwrap().id = 2;
        assert_ne!(stage_key(Stage::Music, &p), stage_key(Stage::Music, &q));
        // The ducking has its own row, so it does not touch the music's.
        let quieter = Opts { mix: MusicMix { level_db: -15.0, ..p.mix }, ..p.clone() };
        let deeper = Opts { mix: MusicMix { duck_db: 12.0, release_ms: 300.0, ..p.mix }, music: true, ..p.clone() };
        let on = Opts { music: true, ..p.clone() };
        assert_ne!(stage_key(Stage::Music, &p), stage_key(Stage::Music, &quieter));
        assert_eq!(stage_key(Stage::Music, &on), stage_key(Stage::Music, &deeper));
        assert_ne!(stage_key(Stage::Duck, &on), stage_key(Stage::Duck, &deeper));
        assert_ne!(stage_key(Stage::Duck, &on), stage_key(Stage::Duck, &Opts { multiband: false, ..on.clone() }));
        assert!(on.is_on(Stage::Duck) && !p.is_on(Stage::Duck) && !Opts { bed: None, ..on }.is_on(Stage::Music));
        // The music comes in after the stages that work on the voice.
        assert_eq!(stage_key(Stage::Compress, &o), stage_key(Stage::Compress, &Opts { music: true, ..p }));
    }

    #[test]
    fn mono_input_and_its_stereo_copy_sound_equally_loud() {
        let tone: Vec<f32> = (0..48_000).map(|i| 0.2 * (i as f32 * 0.1).sin()).collect();
        let mono = Audio { sample_rate: 48_000, channels: vec![tone.clone()] };
        let stereo = Audio { sample_rate: 48_000, channels: vec![tone.clone(), tone] };
        let (a, b) = (heard_loudness(&mono).unwrap(), heard_loudness(&stereo).unwrap());
        assert!((a - b).abs() < 0.05);
    }
}
