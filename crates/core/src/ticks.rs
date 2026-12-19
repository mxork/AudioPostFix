//! Finds short sounds above 3 kHz: mouse clicks, and the clusters of small
//! ticks that a mouth or a chair makes. Also finds the esses.
use crate::analysis::{db, percentile};
use crate::filters::{butterworth_highpass, Biquad};
use std::ops::Range;

/// Most ticks of one sound follow each other within this time, in ms.
const GAP: usize = 60;

#[derive(Default)]
pub struct Ticks {
    pub clicks: Vec<Range<usize>>,
    /// Every tick of a mouth sound, one range each.
    pub mouth: Vec<Range<usize>>,
}

struct Tick {
    /// Peak, in ms.
    at: usize,
    from: usize,
    to: usize,
    /// dB over the surroundings.
    rise: f32,
    /// The same below 12 kHz, where a button and a mouth differ.
    body: f32,
    /// dB over what sensitivity 0 asks for.
    margin: f32,
    seed: bool,
}

fn levels(x: &[f32], n: usize) -> Vec<f32> {
    x.chunks(n).map(|c| db(c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32)).collect()
}

fn band(x: &[f32], sr: u32, lo: f64, hi: Option<f64>) -> Vec<f32> {
    let mut y = x.to_vec();
    butterworth_highpass(sr as f64, lo, 24).into_iter().for_each(|f| f.run(&mut y));
    if let Some(hi) = hi.filter(|h| *h < sr as f64 * 0.45) {
        for q in [0.541, 1.307] {
            Biquad::lowpass(sr as f64, hi, q).run(&mut y);
        }
    }
    y
}

/// Voice level per 10 ms, the level of a usual vowel, and the esses as 10 ms frames.
struct Voice {
    mid: Vec<f32>,
    /// 4 to 10 kHz per 10 ms.
    high: Vec<f32>,
    usual: f32,
    esses: Vec<Range<usize>>,
}

impl Voice {
    fn new(x: &[f32], sr: u32) -> Self {
        let n = sr as usize / 100;
        let mid = levels(&band(x, sr, 400.0, Some(2000.0)), n);
        let live: Vec<f32> = mid.iter().copied().filter(|&v| v > -100.0).collect();
        let usual = if live.is_empty() { 0.0 } else { percentile(&live, 0.75) };
        let mut esses = vec![];
        let mut high = vec![];
        if sr >= 12_000 {
            high = levels(&band(x, sr, 4000.0, Some(10_000.0)), n);
            let mut f = 0;
            while f < high.len() {
                let from = f;
                while f < high.len() && high[f] > usual - 12.0 && high[f] > mid[f] - 3.0 {
                    f += 1;
                }
                // Shorter ones are clicks or the burst of a "t".
                if f - from >= 4 {
                    esses.push(from..f);
                }
                f += 1;
            }
        }
        Self { mid, high, usual, esses }
    }

    /// How loud the voice gets in the 120 ms after frame `f`. The third loudest
    /// frame counts, because a second hit of the same sound fills one or two.
    fn next(&self, f: usize) -> f32 {
        let n = self.mid.len();
        let mut v = self.mid[(f + 2).min(n)..(f + 14).min(n)].to_vec();
        v.sort_by(|a, b| b.total_cmp(a));
        v.get(2).copied().unwrap_or(-120.0)
    }

    fn loudest(&self, r: Range<usize>) -> f32 {
        self.mid[r.start.min(self.mid.len())..r.end.min(self.mid.len())].iter().copied().fold(-120.0, f32::max)
    }
}

/// Hissing sounds of 40 ms and more.
pub fn find_esses(x: &[f32], sr: u32) -> Vec<Range<usize>> {
    let n = sr as usize / 100;
    Voice::new(x, sr).esses.into_iter().map(|r| r.start * n..(r.end * n).min(x.len())).collect()
}

pub fn find_ticks(x: &[f32], sr: u32, click_sensitivity: f32, mouth_sensitivity: f32) -> Ticks {
    let mut out = Ticks::default();
    let ms = sr as usize / 1000;
    if sr < 12_000 || x.len() < 300 * ms {
        return out;
    }
    let voice = Voice::new(x, sr);
    let mut bands = vec![levels(&band(x, sr, 3000.0, Some(8000.0)), ms)];
    if sr >= 32_000 {
        // The noise of a room is weakest here, so a faint click stands out most.
        bands.push(levels(&band(x, sr, 8000.0, None), ms));
    }
    if sr >= 44_100 {
        // A vowel has next to nothing here, so a hit shows even under a loud voice.
        bands.push(levels(&band(x, sr, 12_000.0, None), ms));
    }
    let n = bands[0].len();
    let found: Vec<Tick> = (62..n - 62).filter_map(|p| tick(&bands, &voice, p)).collect();

    let mut i = 0;
    while i < found.len() {
        let mut j = i + 1;
        while j < found.len() && found[j].at - found[j - 1].at <= GAP {
            j += 1;
        }
        let group = &found[i..j];
        i = j;
        let best = group.iter().filter(|t| t.seed).map(|t| t.margin).fold(f32::MIN, f32::max);
        let body = group.iter().map(|t| t.body).fold(0.0, f32::max);
        let span = group[group.len() - 1].at - group[0].at;
        // A button is loud and hits once or twice. A mouth or a chair ticks on.
        let is_mouth = group.len() >= 3 && span >= 15 && body < 22.0;
        let sensitivity = if is_mouth { mouth_sensitivity } else { click_sensitivity };
        if best < -6.0 * sensitivity.clamp(0.0, 1.0) {
            continue;
        }
        let to = if is_mouth { &mut out.mouth } else { &mut out.clicks };
        for t in group {
            let r = (t.from * ms).saturating_sub(ms / 2)..((t.to + 1) * ms + ms / 2).min(x.len());
            match to.last_mut() {
                Some(l) if l.end >= r.start => l.end = l.end.max(r.end),
                _ => to.push(r),
            }
        }
    }
    out
}

/// A sudden peak at `p` (ms) that is over again within 10 ms or so.
fn tick(bands: &[Vec<f32>], voice: &Voice, p: usize) -> Option<Tick> {
    if bands.iter().all(|e| e[p] < -85.0 || e[p - 3..p + 4].iter().any(|&v| v > e[p])) {
        return None;
    }
    let f = p / 10;
    // The tick itself fills a frame or two, which the median ignores.
    let around: Vec<f32> =
        (f.saturating_sub(4)..(f + 5).min(voice.mid.len())).map(|i| voice.mid[i]).collect();
    let speech = percentile(&around, 0.5) > voice.usual - 12.0;
    let sounds = |r: Range<usize>| {
        let n = voice.mid.len();
        percentile(&voice.mid[r.start.min(n - 1)..r.end.min(n)], 0.5) > voice.usual - 10.0
    };
    // A vowel on both sides leaves no room for a "t" or a "k".
    let in_vowel = speech && sounds(f.saturating_sub(4)..f.max(1)) && sounds(f + 1..f + 5);
    let least = if speech && !in_vowel { 14.0 } else { 11.0 };
    let mut best: Option<Tick> = None;
    let mut body = 0f32;
    for (b, e) in bands.iter().enumerate() {
        if e[p] < -85.0 || e[p - 3..p + 4].iter().any(|&v| v > e[p]) {
            continue;
        }
        let mut side: Vec<f32> = e[p - 60..p - 5].iter().chain(&e[p + 6..p + 61]).copied().collect();
        // In a voice the pitch pulses are the measure. In a pause a few loud
        // neighbours are other ticks of the same sound.
        let reference = if speech {
            side.sort_by(|a, b| b.total_cmp(a));
            side[2]
        } else {
            percentile(&side, 0.8)
        };
        let rise = e[p] - reference;
        let attack = e[p] - e[p - 6..p - 3].iter().copied().fold(f32::MIN, f32::max);
        let fall = e[p] - percentile(&e[p + 8..p + 22], 0.5);
        let need = if speech { least - 6.0 } else { 5.0 };
        if rise < need || attack < 0.7 * need.max(0.6 * rise) || fall < 0.6 * rise {
            continue;
        }
        if b < 2 {
            body = body.max(rise);
        }
        if best.as_ref().is_some_and(|b| b.rise >= rise) {
            continue;
        }
        let edge = reference.max(e[p] - 22.0) + 3.0;
        let from = (p - 4..p).rev().take_while(|&i| e[i] > edge).last().unwrap_or(p);
        let to = (p + 1..p + 6).take_while(|&i| e[i] > edge).last().unwrap_or(p);
        let margin = rise - least;
        best = Some(Tick { at: p, from, to, rise, body, margin, seed: margin >= -6.0 });
    }
    let t = Tick { body, ..best? };
    // "t", "k" and "p" open with a tick too, and then the voice comes up.
    let after = voice.next(f);
    let before = voice.loudest(f.saturating_sub(5)..f.saturating_sub(1));
    let opens_a_word = after > voice.usual - 10.0 && after > before + 6.0;
    // Their breath hisses on for 20 ms and more.
    let high = |f: usize| voice.high.get(f).copied().unwrap_or(-120.0);
    let calm = percentile(&voice.high[f.saturating_sub(9)..f.saturating_sub(1).max(1)], 0.5);
    let hiss = (high(f + 1) + high(f + 2)) / 2.0 - calm;
    let breathes = hiss > 0.6 * (high(f) - calm).max(high(f + 1) - calm).max(6.0);
    let in_ess = voice.esses.iter().any(|r| r.start <= f + 1 && f < r.end + 1);
    (!opens_a_word && !breathes && !in_ess).then_some(t)
}

/// Short hits at 500 to 2500 Hz, such as a key or a fingertip. A voice fills this
/// range, so they count only in pauses and during an "s", which has little here.
/// Each range covers the hit and up to 30 ms of ringing.
pub fn find_taps(x: &[f32], sr: u32, sensitivity: f32) -> Vec<Range<usize>> {
    let ms = sr as usize / 1000;
    if sr < 12_000 || x.len() < 300 * ms {
        return vec![];
    }
    let voice = Voice::new(x, sr);
    let e = levels(&band(x, sr, 500.0, Some(2500.0)), ms);
    let need = 11.0 - 6.0 * sensitivity.clamp(0.0, 1.0);
    let frames = voice.mid.len();
    let mut out: Vec<Range<usize>> = vec![];
    for p in 62..e.len().saturating_sub(62) {
        if e[p] < -70.0 || e[p - 3..p + 4].iter().any(|&v| v > e[p]) {
            continue;
        }
        let f = p / 10;
        // No consonant closes the mouth in the middle of an "s", so a hit there is not speech.
        let ess = voice.esses.iter().find(|r| r.start + 2 <= f && f + 3 <= r.end);
        let in_ess = ess.is_some();
        let around = &voice.mid[f.saturating_sub(4)..(f + 5).min(frames)];
        if !in_ess && percentile(around, 0.5) > voice.usual - 12.0 {
            continue;
        }
        let side: Vec<f32> = e[p - 60..p - 5].iter().chain(&e[p + 6..p + 61]).copied().collect();
        // Half of the time is quiet even with a word close by.
        let rise = e[p] - percentile(&side, 0.6);
        let attack = e[p] - percentile(&e[p - 12..p - 3], 0.5);
        let fall = e[p] - percentile(&e[p + 8..p + 22], 0.5);
        if rise < need + 2.0 || attack < 0.7 * rise || fall < 0.6 * rise {
            continue;
        }
        let fades = voice.loudest(f.saturating_sub(8)..f.saturating_sub(1)) > voice.usual - 12.0;
        let starts = voice.next(f) > voice.usual - 10.0;
        if !in_ess && (fades || starts) {
            continue;
        }
        let to = match ess {
            Some(r) => r.end.min(f + 4),
            None => (f + 1..(f + 4).min(frames)).find(|&i| voice.mid[i] > voice.usual - 12.0).unwrap_or(f + 4),
        };
        let r = (p - 3) * ms..(to * 10 * ms).max((p + 5) * ms).min(x.len());
        match out.last_mut() {
            Some(l) if l.end >= r.start => l.end = l.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}
