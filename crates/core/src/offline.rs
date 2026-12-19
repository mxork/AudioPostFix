//! Whole-file cleanup.
use crate::level::{Compressor, Expander};
use crate::analysis::*;
use crate::denoise::{lasting, DenoiseStyle, Suppressor, SuppressorParams};
use crate::filters::{butterworth_highpass, Biquad, DeEsser};
use crate::stft::{frame_len, Stft};
use crate::mix::{MusicBed, MusicMix};
use crate::tone::{suggest_eq, EqStyle};
use crate::{level, repair, tone, wpe, Audio};
use rayon::prelude::*;
use std::ops::Range;

/// Integrated loudness of the result.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Loudness {
    /// As loud as the recording was.
    Input,
    /// In LUFS for stereo. Mono files get 3 less.
    Lufs(f64),
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub declip: bool,
    /// Music from another file, mixed in under the voice.
    pub bed: Option<MusicBed>,
    /// Repair desk thumps and plosive pops.
    pub dethump: bool,
    /// 0..1
    pub dethump_sensitivity: f32,
    /// 0..1, 0.5 brings a thump down to its surroundings.
    pub dethump_strength: f32,
    /// Puffs of air on a "p" or a hard "s".
    pub deplosive: bool,
    /// 0..1, as for thumps.
    pub deplosive_strength: f32,
    pub highpass_hz: Option<f32>,
    /// dB per octave: 12, 24, 36 or 48.
    pub highpass_slope: u32,
    pub dehum: bool,
    /// Click sensitivity, 0..1.
    pub declick: Option<f32>,
    /// How hard found clicks are repaired, 0..1.
    pub declick_strength: f32,
    /// Sensitivity to clusters of ticks from a mouth or a chair, 0..1.
    pub demouth: Option<f32>,
    pub demouth_strength: f32,
    /// Noise attenuation in dB.
    pub denoise_db: Option<f32>,
    pub denoise_style: DenoiseStyle,
    /// Linear prediction over the whole file, then tail suppression.
    pub deverb: bool,
    /// 0..1
    pub deverb_strength: f32,
    /// Reverb time in seconds. `None` measures it.
    pub deverb_t60: Option<f32>,
    pub auto_eq: Option<EqStyle>,
    /// 0..1
    pub deess: Option<f32>,
    pub compress: Option<Compressor>,
    pub expand: Option<Expander>,
    /// Room added around the cleaned voice.
    pub room: Option<crate::Room>,
    /// `None` leaves the level where the stages before put it.
    pub loudness: Option<Loudness>,
    pub ceiling_db: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            declip: true,
            bed: None,
            dethump: false,
            dethump_sensitivity: Sensitivity::default().thump,
            dethump_strength: 0.8,
            deplosive: false,
            deplosive_strength: 0.8,
            highpass_hz: Some(80.0),
            highpass_slope: 24,
            dehum: true,
            declick: None,
            declick_strength: 0.8,
            demouth: None,
            demouth_strength: 0.8,
            denoise_db: Some(15.0),
            denoise_style: DenoiseStyle::default(),
            deverb: true,
            deverb_strength: 0.7,
            deverb_t60: None,
            auto_eq: Some(EqStyle::Gentle),
            deess: Some(0.3),
            compress: Some(Compressor::default()),
            expand: Some(Expander::default()),
            room: None,
            loudness: Some(Loudness::Input),
            ceiling_db: -1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Declip,
    Dethump,
    Deplosive,
    Highpass,
    Dehum,
    Declick,
    Demouth,
    Denoise,
    Deverb,
    Eq,
    Deess,
    Compress,
    Expand,
    Room,
    Music,
    /// Turns the music down while someone speaks.
    Duck,
    Loudness,
}

impl Stage {
    /// Every stage in the order `process` runs them.
    pub const ALL: [Stage; 17] = {
        use Stage::*;
        [Declip, Dethump, Deplosive, Highpass, Dehum, Declick, Demouth, Deverb, Denoise, Deess, Expand, Compress, Eq, Room, Music, Duck, Loudness]
    };

    fn position(self) -> usize {
        Stage::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }
}

impl Settings {
    /// These settings with every other stage off. The stage itself is on even
    /// when the original has it off, using the default amount.
    pub fn only(&self, stage: Stage) -> Self {
        self.with(stage).keep(|s| s == stage)
    }

    /// The enabled stages that run before `stage`, and the same plus `stage`.
    pub fn before_and_after(&self, stage: Stage) -> (Self, Self) {
        let on = self.with(stage);
        let at = stage.position();
        (on.keep(|s| s.position() < at), on.keep(|s| s.position() <= at))
    }

    /// Turns `stage` on at its default amount if it is off.
    fn with(&self, stage: Stage) -> Self {
        let d = Self::default();
        let mut s = self.clone();
        match stage {
            Stage::Declip => s.declip = true,
            // There is no default track.
            Stage::Music => {}
            Stage::Duck => {
                if let Some(b) = s.bed.as_mut().filter(|b| !b.mix.ducks()) {
                    let d = MusicMix::default();
                    b.mix = MusicMix { duck_db: d.duck_db, carve_db: d.carve_db, ..b.mix };
                }
            }
            Stage::Dethump => s.dethump = true,
            Stage::Deplosive => s.deplosive = true,
            Stage::Highpass => s.highpass_hz = s.highpass_hz.or(d.highpass_hz),
            Stage::Dehum => s.dehum = true,
            Stage::Declick => s.declick = s.declick.or(Some(Sensitivity::default().click)),
            Stage::Demouth => s.demouth = s.demouth.or(Some(Sensitivity::default().mouth)),
            Stage::Denoise => s.denoise_db = s.denoise_db.or(d.denoise_db),
            Stage::Deverb => s.deverb = true,
            Stage::Eq => s.auto_eq = s.auto_eq.or(d.auto_eq),
            Stage::Deess => s.deess = s.deess.or(d.deess),
            Stage::Compress => s.compress = s.compress.or(d.compress),
            Stage::Expand => s.expand = s.expand.or(d.expand),
            Stage::Room => s.room = s.room.or(Some(crate::Room::default())),
            Stage::Loudness => s.loudness = s.loudness.or(d.loudness),
        }
        s
    }

    /// Turns off every stage that `on` rejects.
    fn keep(&self, on: impl Fn(Stage) -> bool) -> Self {
        Self {
            declip: self.declip && on(Stage::Declip),
            bed: self.bed.clone().filter(|_| on(Stage::Music)).map(|mut b| {
                if !on(Stage::Duck) {
                    b.mix = b.mix.flat();
                }
                b
            }),
            dethump: self.dethump && on(Stage::Dethump),
            highpass_hz: self.highpass_hz.filter(|_| on(Stage::Highpass)),
            highpass_slope: self.highpass_slope,
            dehum: self.dehum && on(Stage::Dehum),
            dethump_sensitivity: self.dethump_sensitivity,
            dethump_strength: self.dethump_strength,
            deplosive: self.deplosive && on(Stage::Deplosive),
            deplosive_strength: self.deplosive_strength,
            demouth: self.demouth.filter(|_| on(Stage::Demouth)),
            demouth_strength: self.demouth_strength,
            declick_strength: self.declick_strength,
            declick: self.declick.filter(|_| on(Stage::Declick)),
            denoise_db: self.denoise_db.filter(|_| on(Stage::Denoise)),
            denoise_style: self.denoise_style,
            deverb: self.deverb && on(Stage::Deverb),
            deverb_strength: self.deverb_strength,
            deverb_t60: self.deverb_t60,
            auto_eq: self.auto_eq.filter(|_| on(Stage::Eq)),
            deess: self.deess.filter(|_| on(Stage::Deess)),
            compress: self.compress.filter(|_| on(Stage::Compress)),
            expand: self.expand.filter(|_| on(Stage::Expand)),
            room: self.room.filter(|_| on(Stage::Room)),
            loudness: self.loudness.filter(|_| on(Stage::Loudness)),
            // Only the loudness stage may touch peaks.
            ceiling_db: if on(Stage::Loudness) { self.ceiling_db } else { 60.0 },
        }
    }
}

/// What the noise stage heard.
pub(crate) struct Heard {
    pub audio: Audio,
    pub pauses: Vec<Range<usize>>,
    /// False when there were none and the quiet moments were used.
    pub used: bool,
}

/// What the recording contains, measured before any processing.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub seconds: f32,
    pub clipped: bool,
    pub hum_hz: Vec<f32>,
    pub noise_db: f32,
    pub speech_db: f32,
    pub gap_seconds: f32,
    pub reverb: Reverb,
    pub echoes: Vec<(f32, f32)>,
    /// Positions in samples, for display and listening.
    pub pauses: Vec<Range<usize>>,
    pub clicks: Vec<Range<usize>>,
    pub mouth: Vec<Range<usize>>,
    pub thumps: Vec<Range<usize>>,
    pub plosives: Vec<Range<usize>>,
    pub esses: Vec<Range<usize>>,
    pub eq: Vec<EqCut>,
    pub loudness: Option<f64>,
    pub true_peak_db: f64,
}

/// Rooms below this decay time need no treatment.
pub const DRY_T60: f32 = 0.25;
/// Used when a file has too few clean decays to time.
pub const ASSUMED_T60: f32 = 0.5;

impl Report {
    /// Distance between the loud words and the noise in dB, if it can be told.
    pub fn voice_over_noise(&self) -> Option<f32> {
        distance(self.speech_db, self.noise_db)
    }
    pub fn is_reverberant(&self) -> bool {
        self.reverb.t60() > DRY_T60 || !self.echoes.is_empty()
    }
}

/// Speech without a break hides its noise.
fn distance(speech_db: f32, noise_db: f32) -> Option<f32> {
    Some(speech_db - noise_db).filter(|d| *d >= 8.0)
}

/// The same as `Report::voice_over_noise`, without the rest of the analysis.
pub fn voice_over_noise(a: &Audio) -> Option<f32> {
    let gain = working_gain(level::loudness(&a.channels, a.sample_rate));
    let mut x = mixdown(&a.channels);
    x.iter_mut().for_each(|v| *v *= gain);
    butterworth_highpass(a.sample_rate as f64, 80.0, 24).into_iter().for_each(|f| f.run(&mut x));
    let l = find_gaps(&x, a.sample_rate);
    distance(l.speech_db, l.noise_db)
}

/// The stages work at this loudness, so that their thresholds fit any recording.
const WORKING_LUFS: f64 = -20.0;

/// Gain that brings a recording of this loudness to the working level.
pub fn working_gain(loudness: Option<f64>) -> f32 {
    loudness.map_or(1.0, |l| 10f64.powf((WORKING_LUFS - l).clamp(-40.0, 40.0) / 20.0) as f32)
}

/// How easily the detectors report a sound, 0..1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sensitivity {
    pub click: f32,
    pub mouth: f32,
    pub thump: f32,
}

impl Default for Sensitivity {
    fn default() -> Self {
        Self { click: 0.5, mouth: 0.3, thump: 0.35 }
    }
}

pub fn analyze(a: &Audio, sensitivity: Sensitivity) -> Report {
    let sr = a.sample_rate;
    let loudness = level::loudness(&a.channels, sr);
    let gain = working_gain(loudness);
    let mut raw = mixdown(&a.channels);
    raw.iter_mut().for_each(|v| *v *= gain);
    let gain_db = 20.0 * gain.log10();
    let mut x = raw.clone();
    butterworth_highpass(sr as f64, 80.0, 24).into_iter().for_each(|f| f.run(&mut x));
    let levels = find_gaps(&x, sr);
    let pauses = clean_pauses(&x, sr);
    let ((hum_hz, reverb), ((echoes, clicks), eq)) = rayon::join(
        || rayon::join(|| find_hum(&raw, sr), || estimate_reverb(&x, sr)),
        || {
            rayon::join(
                || rayon::join(|| find_echoes(&x, sr), || repair::find_clicks_and_taps(&x, sr, sensitivity.click)),
                || suggest_eq(&x, sr, &levels),
            )
        },
    );
    let ((low, mouth), esses) = rayon::join(
        || rayon::join(|| repair::find_low_bursts(&raw, sr, sensitivity.thump), || repair::find_mouth_sounds(&x, sr, sensitivity.mouth)),
        || crate::ticks::find_esses(&x, sr),
    );
    Report {
        seconds: a.len() as f32 / sr as f32,
        clipped: a.channels.iter().any(|c| repair::clip_level(c).is_some()),
        hum_hz,
        noise_db: levels.noise_db - gain_db,
        speech_db: levels.speech_db - gain_db,
        gap_seconds: pauses.iter().map(|p| p.len()).sum::<usize>() as f32 / sr as f32,
        pauses,
        reverb,
        echoes,
        clicks,
        mouth,
        thumps: low.thumps.at,
        plosives: low.plosives.at,
        esses,
        eq,
        loudness,
        true_peak_db: level::true_peak_db(&a.channels, sr),
    }
}

/// Runs the enabled stages. `progress` receives the stage name and 0..1, and
/// the returned notes say what each automatic stage decided.
pub fn process(
    input: &Audio,
    s: &Settings,
    progress: &mut dyn FnMut(&str, f32),
) -> Result<(Audio, Vec<String>), String> {
    let gain = working_gain(level::loudness(&input.channels, input.sample_rate));
    run(input, s, gain, progress, None)
}

/// `gain` brings the recording to the working level. It is undone at the end
/// unless a loudness is set.
pub(crate) fn run(
    input: &Audio,
    s: &Settings,
    gain: f32,
    progress: &mut dyn FnMut(&str, f32),
    heard: Option<&mut Option<Heard>>,
) -> Result<(Audio, Vec<String>), String> {
    let sr = input.sample_rate;
    let mut notes = vec![];
    if input.channels.is_empty() || input.len() == 0 {
        return Err("the file holds no audio".into());
    }
    let mut ch = input.channels.clone();
    ch.iter_mut().flatten().for_each(|v| *v = if v.is_finite() { *v * gain } else { 0.0 });
    // Two identical channels are one microphone: clean it once.
    let dual_mono = ch.len() == 2 && ch[0] == ch[1];
    if dual_mono {
        ch.truncate(1);
    }

    if s.declip {
        progress("Repairing clipped peaks", 0.0);
        for c in &mut ch {
            if let Some(l) = repair::clip_level(c) {
                repair::declip(c, l);
                notes.push(format!("clipping at {:.1} dBFS repaired", 20.0 * (l / gain).log10()));
            }
        }
    }
    // Clicks and thumps ring in the room too, so its decay is read before they go.
    let room = s.deverb.then(|| {
        let mut x = mixdown(&ch);
        butterworth_highpass(sr as f64, 80.0, 24).into_iter().for_each(|f| f.run(&mut x));
        estimate_reverb(&x, sr)
    });
    if s.dethump || s.deplosive {
        progress("Repairing thumps and plosives", 0.05);
        let low = repair::find_low_bursts(&mixdown(&ch), sr, s.dethump_sensitivity);
        for (on, t, strength, name) in [
            (s.dethump, &low.thumps, s.dethump_strength, "thumps"),
            (s.deplosive, &low.plosives, s.deplosive_strength, "plosives"),
        ] {
            if on && !t.at.is_empty() {
                ch.par_iter_mut().for_each(|c| repair::repair_thumps(c, sr, t, strength));
                notes.push(format!("{} {name} softened", t.at.len()));
            }
        }
    }
    if let Some(hz) = s.highpass_hz {
        progress("High-pass filter", 0.08);
        for f in butterworth_highpass(sr as f64, hz as f64, s.highpass_slope) {
            ch.par_iter_mut().for_each(|c| f.run(c));
        }
    }
    if s.dehum {
        progress("Removing hum", 0.1);
        let hum = find_hum(&mixdown(&ch), sr);
        for &f in &hum {
            let q = (f as f64 / 3.0).min(60.0);
            ch.par_iter_mut().for_each(|c| Biquad::notch(sr as f64, f as f64, q).run(c));
        }
        if !hum.is_empty() {
            notes.push(format!("hum notched at {}", list_hz(&hum)));
        }
    }
    type Find = fn(&[f32], u32, f32) -> Vec<Range<usize>>;
    for (sensitivity, find, strength, name) in [
        (s.declick, repair::find_clicks as Find, s.declick_strength, "clicks"),
        (s.demouth, repair::find_mouth_sounds as Find, s.demouth_strength, "ticks of mouth sounds"),
    ] {
        let Some(sensitivity) = sensitivity else { continue };
        progress("Softening clicks and mouth sounds", 0.15);
        let n: usize = ch
            .par_iter_mut()
            .map(|c| {
                let found = find(c, sr, sensitivity);
                let taps = if name == "clicks" { crate::ticks::find_taps(c, sr, sensitivity) } else { vec![] };
                repair::repair_clicks(c, sr, &found, strength);
                repair::repair_taps(c, sr, &taps, strength);
                found.len() + taps.len()
            })
            .sum();
        notes.push(format!("{n} {name} repaired"));
    }

    let mut reverb = Reverb::default();
    if s.deverb {
        progress("Estimating the room", 0.2);
        let mono = mixdown(&ch);
        reverb = room.unwrap_or_default();
        if !reverb.is_known() {
            // Strong reverb in a short file never falls far enough to be timed.
            reverb.bands.push((1000.0, ASSUMED_T60));
            if s.deverb_t60.is_none() {
                notes.push(format!("no clean decays to time, T60 {ASSUMED_T60} s assumed"));
            }
        }
        if let Some(t) = s.deverb_t60 {
            // The measured differences between bands stay.
            let k = t / reverb.t60();
            reverb.bands.iter_mut().for_each(|b| b.1 *= k);
        }
        let echoes = find_echoes(&mono, sr);
        let t60 = reverb.t60();
        if t60 > DRY_T60 || !echoes.is_empty() {
            progress("Removing reverb and echo", 0.25);
            for (t, a) in &echoes {
                ch.par_iter_mut().for_each(|c| wpe::cancel_echo(c, sr, *t));
                notes.push(format!("echo reduced at {:.0} ms, {:.0} dB", t * 1e3, 20.0 * a.log10()));
            }
            if t60 > DRY_T60 {
                // The linear filter is nearly free of artefacts, so it runs close to full.
                let strength = (s.deverb_strength * 1.4).min(1.0);
                wpe::dereverb(&mut ch, sr, &wpe::WpeParams { t60, strength });
                notes.push(format!("reverb reduced, T60 {t60:.2} s"));
            }
        } else {
            reverb = Reverb::default();
            notes.push("reverb stage skipped, the room is already dry".into());
        }
    }

    let tail = t60_or_none(&reverb);
    if s.denoise_db.is_some() || tail.is_some() {
        progress("Removing noise", 0.6);
        let source = suppress(&mut ch, sr, s, &reverb, heard);
        if s.denoise_db.is_some() {
            notes.push(source);
        }
    }

    progress("Tone and level", 0.88);
    let mono = mixdown(&ch);
    let levels = find_gaps(&mono, sr);
    if let Some(a) = s.deess {
        let mut fitted = DeEsser::new(sr as f64, a);
        fitted.fit(&mixdown(&ch), levels.speech_threshold_db, a);
        ch.par_iter_mut().for_each(|c| {
            let mut d = fitted.clone();
            c.iter_mut().for_each(|v| *v = d.tick(*v));
        });
    }
    if let Some(p) = &s.expand {
        // Before the compressor, which brings words and noise closer together.
        level::expand(&mut ch, sr, levels.speech_db, p);
    }
    if let Some(p) = &s.compress {
        level::compress(&mut ch, sr, levels.speech_db, p);
    }
    if let Some(style) = s.auto_eq {
        let levels = find_gaps(&mixdown(&ch), sr);
        notes.extend(tone::apply(&mut ch, sr, &levels, style));
    }
    if dual_mono {
        ch.push(ch[0].clone());
    }
    if let Some(room) = s.room {
        progress("Adding the room", 0.95);
        let wet = crate::room::wet(&mixdown(&ch), sr, room, ch.len())?;
        for (c, w) in ch.iter_mut().zip(wet) {
            c.iter_mut().zip(w).for_each(|(c, w)| *c += w);
        }
    }
    // The music does not stand in the voice's room, so it joins after it.
    if let Some(bed) = &s.bed {
        progress("Mixing in the music track", 0.97);
        let track = bed.fit(&mut ch, sr)?;
        crate::mix::mix_back(&mut ch, &track, sr, &bed.mix);
        let m = &bed.mix;
        let mut note = format!("music track mixed in {:+.0} dB from the voice", m.level_db);
        if m.duck_db > 0.0 {
            note += &format!(", ducked {:.0} dB under speech", m.duck_db);
        }
        if m.carve_db > 0.0 {
            note += &format!(", up to {:.0} dB more per band", m.carve_db);
        }
        notes.push(note);
    }
    if let Some(target) = s.loudness {
        // A mono file plays from two speakers, 3 dB louder than it measures.
        let mono = |channels: usize| if channels == 1 { 3.0 } else { 0.0 };
        let target = match target {
            Loudness::Lufs(l) => Some(l),
            Loudness::Input => level::loudness(&input.channels, sr).map(|l| l + mono(input.channels.len())),
        };
        for _ in 0..2 {
            if let (Some(target), Some(l)) = (target.map(|t| t - mono(ch.len())), level::loudness(&ch, sr)) {
                level::gain(&mut ch, (target - l).min(40.0));
                level::limit(&mut ch, sr, s.ceiling_db);
            }
        }
        if let Some(l) = level::loudness(&ch, sr) {
            notes.push(format!("loudness {l:.1} LUFS, true peak {:.1} dBTP", level::true_peak_db(&ch, sr)));
        }
    } else {
        ch.iter_mut().flatten().for_each(|v| *v /= gain);
        level::limit(&mut ch, sr, s.ceiling_db);
    }
    progress("Done", 1.0);
    Ok((Audio { sample_rate: sr, channels: ch }, notes))
}

fn t60_or_none(r: &Reverb) -> Option<f32> {
    (r.t60() > DRY_T60).then(|| r.t60())
}

/// Noise and leftover reverb share one gain. Returns where the noise floor came from.
fn suppress(ch: &mut [Vec<f32>], sr: u32, s: &Settings, reverb: &Reverb, heard: Option<&mut Option<Heard>>) -> String {
    let stft = Stft::new(frame_len(sr));
    let mono = mixdown(ch);
    let pauses = clean_pauses(&mono, sr);
    let mut specs: Vec<_> = ch.iter().map(|c| stft.forward(c)).collect();
    let bins = specs[0].bins;
    let k = 1.0 / specs.len() as f32;
    let mut power = vec![0f32; specs[0].data.len()];
    for sp in &specs {
        power.par_iter_mut().zip(&sp.data).for_each(|(p, c)| *p += c.norm_sqr() * k);
    }
    let map = NoiseMap::new(&power, bins, &stft, &pauses, sr);
    let used = map.is_some();
    let mut profile = if used { Some(vec![0f32; bins]) } else { quiet_floor(&power, bins) };
    if let (Some(m), Some(p)) = (&map, &mut profile) {
        m.at(0, p);
    }
    // Audacity's rule then runs on the result. This pass still lowers the reverb tail.
    let audacity = s.denoise_style == DenoiseStyle::Audacity;
    let mut sup = Suppressor::new(
        bins,
        stft.hop as f32 / sr as f32,
        SuppressorParams {
            noise_db: if audacity { 0.0 } else { s.denoise_db.unwrap_or(0.0) },
            reverb_db: if t60_or_none(reverb).is_some() { 14.0 * s.deverb_strength } else { 0.0 },
            reverb_feed: 0.25,
        },
    );
    let note = match &profile {
        Some(_) if used => format!(
            "noise profile from {} clean pauses, {:.1} s",
            pauses.len(),
            pauses.iter().map(|p| p.len()).sum::<usize>() as f32 / sr as f32
        ),
        Some(_) => "no clean pause, noise read from the quietest moments at each frequency".into(),
        None => "no clean pause, noise floor tracked during speech".into(),
    };
    if let (Some(h), true) = (heard, s.denoise_db.is_some()) {
        *h = Some(Heard { audio: Audio { sample_rate: sr, channels: ch.to_vec() }, pauses: pauses.clone(), used });
    }
    sup.style = s.denoise_style;
    sup.set_profile(profile.as_deref());
    let hz = sr as f32 / stft.n as f32;
    sup.set_t60(|b| reverb.at(b as f32 * hz));
    let (mut g, mut held) = (vec![1f32; bins], vec![0f32; bins]);
    let every = sr as usize / stft.hop;
    for (f, row) in power.chunks(bins).enumerate() {
        if let (Some(m), Some(p), true) = (&map, &mut profile, f > 0 && f % every == 0) {
            m.at(f, p);
            sup.follow_profile(p);
        }
        lasting(&power, bins, f, &mut held);
        let strict = matches!(sup.style, DenoiseStyle::Strict | DenoiseStyle::Audacity);
        sup.gains_if_lasting(row, strict.then_some(&held), &mut g);
        for sp in &mut specs {
            sp.data[f * bins..][..bins].iter_mut().zip(&g).for_each(|(c, g)| *c *= *g);
        }
    }
    for (c, sp) in ch.iter_mut().zip(&specs) {
        *c = stft.inverse(sp, c.len());
    }
    if let (true, Some(db)) = (audacity, s.denoise_db) {
        drop(specs);
        crate::audacity::reduce(ch, sr, db, &pauses);
    }
    note
}

pub fn list_hz(v: &[f32]) -> String {
    v.iter().map(|f| format!("{f:.0}")).collect::<Vec<_>>().join(", ") + " Hz"
}
