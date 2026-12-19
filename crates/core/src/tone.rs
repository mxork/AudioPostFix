//! Automatic EQ. Gentle: broad moves that follow the microphone and the room.
//! Full: a curve for the whole file, then bands that duck only while they are
//! unusually loud for this voice.
use crate::analysis::{db, mixdown, percentile, EqCut, Levels};
use crate::filters::Biquad;
use crate::stft::{frame_len, Stft};
use rayon::prelude::*;
use std::ops::Range;

/// Long-term average speech spectrum, Byrne et al. 1994, third octaves in dB.
const LTASS: [(f32, f32); 20] = [
    (125.0, 57.7), (160.0, 56.8), (200.0, 60.2), (250.0, 60.3), (315.0, 59.0),
    (400.0, 62.1), (500.0, 62.1), (630.0, 60.5), (800.0, 56.8), (1000.0, 53.7),
    (1250.0, 53.0), (1600.0, 52.0), (2000.0, 48.7), (2500.0, 48.1), (3150.0, 46.8),
    (4000.0, 45.6), (5000.0, 44.5), (6300.0, 44.3), (8000.0, 43.7), (10000.0, 43.4),
];

/// Median pitch in Hz. `None` when too little of the file is voiced.
pub fn median_pitch(x: &[f32], sr: u32, levels: &Levels) -> Option<f32> {
    let step = (sr / 8000).max(1) as usize;
    let rate = sr as f32 / step as f32;
    let mut y = x.to_vec();
    for q in [0.541, 1.307] {
        Biquad::lowpass(sr as f64, 900.0, q).run(&mut y);
    }
    let y: Vec<f32> = y.into_iter().step_by(step).collect();
    let n = (rate * 0.05) as usize;
    let (short, long) = ((rate / 400.0) as usize, (rate / 60.0) as usize);
    let frames = y.len().saturating_sub(n + long) / (n / 2);
    let every = frames.div_ceil(3000).max(1);
    let pitches: Vec<f32> = (0..frames / every)
        .into_par_iter()
        .filter_map(|f| {
            let s = &y[f * every * (n / 2)..][..n + long];
            let e0: f32 = s[..n].iter().map(|v| v * v).sum();
            if db(e0 / n as f32) < levels.speech_threshold_db {
                return None;
            }
            let score = |lag: usize| {
                let (mut c, mut e) = (0.0, 0.0);
                for i in 0..n {
                    c += s[i] * s[i + lag];
                    e += s[i + lag] * s[i + lag];
                }
                c / (e0 * e).sqrt().max(1e-12)
            };
            let r: Vec<f32> = (short..=long).map(score).collect();
            let best = r.iter().copied().fold(0.0, f32::max);
            // The first strong peak: later ones are multiples of the period.
            let i = (1..r.len() - 1).find(|&i| r[i] > 0.9 * best && r[i] >= r[i - 1] && r[i] >= r[i + 1])?;
            (best > 0.6).then(|| rate / (short + i) as f32)
        })
        .collect();
    (pitches.len() >= 10).then(|| percentile(&pitches, 0.5))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EqStyle {
    /// Small broad moves that follow the microphone and the room slowly.
    Gentle,
    /// Stronger curve toward an average voice, and bands that duck while loud.
    Full,
}

/// Power per third octave of `LTASS`, for every frame that holds speech.
struct Speech {
    /// Middle of each frame in seconds.
    at: Vec<f32>,
    power: Vec<[f64; LTASS.len()]>,
    /// Bands below the Nyquist frequency.
    bands: usize,
    hop_s: f32,
}

impl Speech {
    fn new(x: &[f32], sr: u32, levels: &Levels) -> Speech {
        let stft = Stft::new(frame_len(sr) * 2);
        let spec = stft.forward(x);
        let hz = sr as f32 / stft.n as f32;
        let norm = 4.0 / (stft.n * stft.n) as f32;
        let bands = LTASS.iter().filter(|b| b.0 * 1.2 < sr as f32 / 2.0).count();
        let hop_s = stft.hop as f32 / sr as f32;
        let (at, power) = spec
            .data
            .par_chunks(spec.bins)
            .enumerate()
            .filter(|(_, r)| db(r.iter().map(|c| c.norm_sqr()).sum::<f32>() * norm) > levels.speech_threshold_db)
            .map(|(f, r)| {
                let power = std::array::from_fn(|i| {
                    let a = ((LTASS[i].0 / 1.1225 / hz).round() as usize).min(spec.bins - 1);
                    let b = ((LTASS[i].0 * 1.1225 / hz).round() as usize).max(a + 1).min(spec.bins);
                    r[a..b].iter().map(|c| c.norm_sqr() as f64).sum()
                });
                (f as f32 * hop_s, power)
            })
            .unzip();
        Speech { at, power, bands, hop_s }
    }

    fn seconds(&self) -> f32 {
        self.at.len() as f32 * self.hop_s
    }

    /// How far each third octave from `first` on strays from an average voice, in dB.
    /// With `level_tilt` the overall slope is left out.
    fn deviation(&self, first: usize, level_tilt: bool) -> Vec<f32> {
        let range = first..self.bands;
        if self.seconds() < 3.0 || range.len() < 8 {
            return vec![];
        }
        let level = range.clone().map(|i| {
            10.0 * self.power.iter().map(|p| p[i]).sum::<f64>().max(1e-12).log10() as f32 - LTASS[i].1
        });
        let level: Vec<f32> = level.collect();
        let xs: Vec<f32> = range.map(|i| LTASS[i].0.log2()).collect();
        // Medians keep the line off the fault being looked for (Theil and Sen).
        let mut slopes = vec![];
        for i in 0..xs.len() {
            for j in 0..i {
                slopes.push((level[i] - level[j]) / (xs[i] - xs[j]));
            }
        }
        let slope = if level_tilt { percentile(&slopes, 0.5) } else { 0.0 };
        let offsets: Vec<f32> = xs.iter().zip(&level).map(|(x, l)| l - slope * x).collect();
        let offset = percentile(&offsets, 0.5);
        offsets.iter().map(|o| o - offset).collect()
    }
}

/// The first band above the pitch. Harmonics this low are the speaker and not the room.
fn above_pitch(x: &[f32], sr: u32, levels: &Levels) -> usize {
    let lowest = median_pitch(x, sr, levels).map_or(160.0, |p| p * 1.5).max(125.0);
    LTASS.iter().position(|b| b.0 >= lowest).unwrap_or(LTASS.len())
}

/// Correction of the `Full` style in dB at third-octave centres, between -5 and +2.
fn tone_curve(x: &[f32], sr: u32, levels: &Levels) -> Vec<(f32, f32)> {
    let first = above_pitch(x, sr, levels);
    let dev = Speech::new(x, sr, levels).deviation(first, true);
    (0..dev.len())
        .map(|i| {
            let r = i.saturating_sub(1)..(i + 2).min(dev.len());
            let smooth = dev[r.clone()].iter().sum::<f32>() / r.len() as f32;
            // Healthy voices stray 1.5 dB from the average one. A missing band may
            // hold only noise, so lifts are gentler than cuts.
            let beyond = (smooth.abs() - 1.5).max(0.0) * smooth.signum();
            (LTASS[first + i].0, if beyond > 0.0 { (-0.75 * beyond).max(-5.0) } else { (-0.4 * beyond).min(2.0) })
        })
        .collect()
}

/// A part of the voice that engineers name and treat as one, with broad moves.
struct Region {
    name: &'static str,
    /// Third octaves of `LTASS`.
    thirds: Range<usize>,
    hz: f32,
    /// Most it may be lifted when the whole recording lacks it, in dB.
    lift: f32,
}

/// Usual advice for speech: cut first and by 2 to 4 dB, lift only a dull voice's
/// presence and air, by 1 to 3 dB.
const REGIONS: [Region; 7] = [
    Region { name: "boom", thirds: 0..3, hz: 160.0, lift: 0.0 },
    Region { name: "mud", thirds: 3..6, hz: 315.0, lift: 1.0 },
    Region { name: "box", thirds: 6..9, hz: 630.0, lift: 0.0 },
    Region { name: "nasal", thirds: 9..12, hz: 1250.0, lift: 0.0 },
    Region { name: "presence", thirds: 12..17, hz: 3150.0, lift: 2.0 },
    Region { name: "sharp", thirds: 17..19, hz: 7100.0, lift: 0.0 },
    Region { name: "air", thirds: 19..20, hz: 10_000.0, lift: 2.0 },
];
type Moves = [f32; REGIONS.len()];
const MOST_CUT: f32 = 3.0;
const MOST_LIFT: f32 = 2.0;
/// Speech the slow part averages over. A steady voice then stays within 2 dB of
/// its own average, whatever it says.
const WINDOW_S: usize = 20;

/// Correction for the whole recording, against an average voice.
fn steady_moves(speech: &Speech, first: usize) -> Moves {
    // The slope stays in, because a dull or bright microphone is mostly that.
    let dev = speech.deviation(first, false);
    std::array::from_fn(|k| {
        let r = &REGIONS[k];
        let part: Vec<f32> = r.thirds.clone().filter_map(|i| dev.get(i.checked_sub(first)?).copied()).collect();
        // Half a region does not stand for all of it.
        if part.len() * 2 <= r.thirds.len() {
            return 0.0;
        }
        let d = part.iter().sum::<f32>() / part.len() as f32;
        // Single voices differ by about this much. A region that is almost empty was
        // cut off by a filter, and a lift would bring up only noise.
        let beyond = (d.abs() - 2.0).max(0.0) * 0.5;
        if d > 0.0 { -beyond.min(MOST_CUT) } else if d < -12.0 { 0.0 } else { beyond.min(r.lift) }
    })
}

/// Correction over time, against the recording's own average: what changes over 20 s
/// of speech is mostly the distance and the angle to the microphone. Seconds and dB.
fn slow_moves(speech: &Speech) -> Vec<(f32, Moves)> {
    let per = (1.0 / speech.hop_s).round().max(1.0) as usize;
    // Every frame counts the same, so loud vowels do not decide alone.
    let seconds: Vec<(f32, [f64; LTASS.len()])> = speech
        .power
        .chunks_exact(per)
        .zip(speech.at.chunks_exact(per))
        .map(|(p, at)| {
            let mut sum = [0f64; LTASS.len()];
            for frame in p {
                let all: f64 = frame[..speech.bands].iter().sum::<f64>().max(1e-30);
                sum.iter_mut().zip(frame).for_each(|(s, v)| *s += v / all);
            }
            (at[per / 2], sum)
        })
        .collect();
    if seconds.len() <= WINDOW_S {
        return vec![];
    }
    let local: Vec<Vec<f32>> = (0..seconds.len())
        .into_par_iter()
        .map(|t| {
            // Near the ends the window stays whole and stops moving.
            let from = t.saturating_sub(WINDOW_S / 2).min(seconds.len() - WINDOW_S);
            let level = |i: usize| {
                let sum: f64 = (0..WINDOW_S)
                    .map(|w| seconds[from + w].1[i] * (std::f64::consts::PI * (w as f64 + 0.5) / WINDOW_S as f64).sin().powi(2))
                    .sum();
                10.0 * sum.max(1e-12).log10() as f32
            };
            (0..speech.bands).map(level).collect()
        })
        .collect();
    let own: Vec<f32> =
        (0..speech.bands).map(|i| percentile(&local.iter().map(|l| l[i]).collect::<Vec<_>>(), 0.5)).collect();
    seconds
        .iter()
        .zip(&local)
        .map(|(s, l)| {
            let change: Vec<f32> = l.iter().zip(&own).map(|(l, o)| l - o).collect();
            // A band that rises alone must not move the level it is compared with.
            let level = percentile(&change, 0.5);
            let moves = std::array::from_fn(|k| {
                let thirds = &REGIONS[k].thirds;
                let d = change.get(thirds.clone()).map_or(0.0, |c| c.iter().sum::<f32>() / c.len() as f32 - level);
                // The mean of several third octaves wanders less than a single one.
                let wander = if thirds.len() == 1 { 2.5 } else { 1.5 };
                (-0.7 * (d.abs() - wander).max(0.0) * d.signum()).clamp(-MOST_CUT, MOST_LIFT)
            });
            (s.0, moves)
        })
        .collect()
}

fn gentle(ch: &mut [Vec<f32>], mono: &[f32], sr: u32, levels: &Levels) -> Vec<String> {
    let speech = Speech::new(mono, sr, levels);
    let steady = steady_moves(&speech, above_pitch(mono, sr, levels));
    let slow = slow_moves(&speech);
    let mut notes: Vec<String> =
        named(&steady).map(|(r, db)| format!("tone: {} {db:+.1} dB around {:.0} Hz", r.name, r.hz)).collect();
    for (k, r) in REGIONS.iter().enumerate() {
        let active: Vec<f32> = slow.iter().map(|s| s.1[k]).filter(|v| v.abs() >= 0.5).collect();
        if active.len() * 50 > slow.len() {
            let (low, high) = active.iter().fold((0f32, 0f32), |(a, b), v| (a.min(*v), b.max(*v)));
            let range = match (low < 0.0, high > 0.0) {
                (true, true) => format!("{low:+.1} to {high:+.1}"),
                (true, _) => format!("up to {low:+.1}"),
                _ => format!("up to {high:+.1}"),
            };
            notes.push(format!("tone: {} follows the microphone, {range} dB in {}% of speech", r.name, 100 * active.len() / slow.len()));
        }
    }
    if notes.is_empty() {
        return vec!["tone left alone".into()];
    }
    let stft = Stft::new(frame_len(sr));
    let hop_s = stft.hop as f32 / sr as f32;
    let hz = sr as f32 / stft.n as f32;
    let bins = stft.n / 2 + 1;
    // Where each bin lies between two region centres. Beyond the outer ones the move
    // stays the same, as with a shelf.
    let places: Vec<(usize, f32)> = (0..bins)
        .map(|b| {
            let f = (b as f32 * hz).clamp(REGIONS[0].hz, REGIONS[REGIONS.len() - 1].hz);
            let i = REGIONS.partition_point(|r| r.hz <= f).clamp(1, REGIONS.len() - 1);
            let t = (f / REGIONS[i - 1].hz).ln() / (REGIONS[i].hz / REGIONS[i - 1].hz).ln();
            (i, 0.5 - 0.5 * (std::f32::consts::PI * t).cos())
        })
        .collect();
    let row = |f: usize, out: &mut [f32]| {
        let now = f as f32 * hop_s;
        let i = slow.partition_point(|s| s.0 < now);
        let moves: Moves = std::array::from_fn(|k| {
            let drift = match (i.checked_sub(1).map(|i| slow[i]), slow.get(i)) {
                (Some(a), Some(b)) => a.1[k] + (b.1[k] - a.1[k]) * (now - a.0) / (b.0 - a.0).max(1e-3),
                (Some(a), None) => a.1[k],
                (None, Some(b)) => b.1[k],
                _ => 0.0,
            };
            (steady[k] + drift).clamp(-MOST_CUT, MOST_LIFT)
        });
        out.iter_mut().zip(&places).for_each(|(g, &(i, t))| *g = moves[i - 1] * (1.0 - t) + moves[i] * t);
    };
    ch.par_iter_mut().for_each(|c| {
        let mut s = stft.forward(c);
        let mut gain = vec![0f32; bins];
        for (f, r) in s.data.chunks_mut(bins).enumerate() {
            row(f, &mut gain);
            r.iter_mut().zip(&gain).for_each(|(v, g)| *v *= 10f32.powf(g / 20.0));
        }
        *c = stft.inverse(&s, c.len());
    });
    notes
}

fn named(m: &Moves) -> impl Iterator<Item = (&'static Region, f32)> + '_ {
    REGIONS.iter().zip(m).filter(|(_, db)| db.abs() >= 0.5).map(|(r, db)| (r, *db))
}

/// What the gentle style does to the whole recording.
pub fn suggest_eq(x: &[f32], sr: u32, levels: &Levels) -> Vec<EqCut> {
    let m = steady_moves(&Speech::new(x, sr, levels), above_pitch(x, sr, levels));
    named(&m).map(|(r, db)| EqCut { hz: r.hz, db }).collect()
}

/// The turning points of a curve.
fn turns(c: &[(f32, f32)]) -> impl Iterator<Item = &(f32, f32)> {
    (0..c.len())
        .filter(|&i| {
            let v = c[i].1;
            let side = |j: Option<usize>| j.and_then(|j| c.get(j)).is_none_or(|n| n.1 * v.signum() <= v.abs());
            v.abs() >= 1.0 && side(i.checked_sub(1)) && side(Some(i + 1))
        })
        .map(|i| &c[i])
}

struct Band {
    name: &'static str,
    lo: f32,
    hi: f32,
    max_cut: f32,
}

const BANDS: [Band; 4] = [
    Band { name: "proximity", lo: 100.0, hi: 200.0, max_cut: 5.0 },
    Band { name: "box", lo: 200.0, hi: 500.0, max_cut: 5.0 },
    Band { name: "nasal", lo: 700.0, hi: 1500.0, max_cut: 4.0 },
    Band { name: "harsh", lo: 2000.0, hi: 4500.0, max_cut: 5.0 },
];

/// 2:1 above threshold with a 6 dB soft knee. Returns the cut in dB.
fn two_to_one(over: f32) -> f32 {
    match over {
        o if o <= -3.0 => 0.0,
        o if o < 3.0 => (o + 3.0).powi(2) / 24.0,
        o => o * 0.5,
    }
}

/// Applies the EQ. Returns notes on what was done.
pub fn apply(ch: &mut [Vec<f32>], sr: u32, levels: &Levels, style: EqStyle) -> Vec<String> {
    let mono = mixdown(ch);
    match style {
        EqStyle::Gentle => gentle(ch, &mono, sr, levels),
        EqStyle::Full => full(ch, &mono, sr, levels),
    }
}

/// The curve and the bands as one STFT gain.
fn full(ch: &mut [Vec<f32>], mono: &[f32], sr: u32, levels: &Levels) -> Vec<String> {
    let curve = tone_curve(mono, sr, levels);
    let mut notes: Vec<String> = turns(&curve).map(|(hz, db)| format!("tone curve {db:+.1} dB at {hz:.0} Hz")).collect();
    let stft = Stft::new(frame_len(sr));
    let hz = sr as f32 / stft.n as f32;
    let hop_s = stft.hop as f32 / sr as f32;
    let spec = stft.forward(mono);
    let bins = spec.bins;
    let range = |lo: f32, hi: f32| (lo / hz).round() as usize..((hi / hz).round() as usize).min(bins - 1) + 1;

    let norm = 4.0 / (stft.n * stft.n) as f32;
    // Power per band and of the whole voice, for each frame.
    let power: Vec<[f32; BANDS.len() + 1]> = spec
        .data
        .par_chunks(bins)
        .map(|row| {
            std::array::from_fn(|i| {
                let (lo, hi) = BANDS.get(i).map_or((100.0, 10_000.0), |b| (b.lo, b.hi));
                row[range(lo, hi)].iter().map(|c| c.norm_sqr()).sum::<f32>()
            })
        })
        .collect();
    let smooth = (-hop_s / 0.03).exp();
    let mut held = [0f32; BANDS.len() + 1];
    let speaking: Vec<bool> =
        power.iter().map(|p| db(p[BANDS.len()] * norm) > levels.speech_threshold_db).collect();
    // Band level against the rest of the voice, so loudness does not matter.
    let against = |band: f32, total: f32| db(band) - db((total - band).max(total * 1e-4));
    let rows: Vec<Option<[f32; BANDS.len()]>> = power
        .iter()
        .zip(&speaking)
        .map(|(p, &on)| {
            held.iter_mut().zip(p).for_each(|(h, p)| *h = smooth * *h + (1.0 - smooth) * p);
            on.then(|| std::array::from_fn(|i| against(held[i], held[BANDS.len()])))
        })
        .collect();

    let shape = |b: &Band, f: f32| {
        // Half-octave cosine skirts.
        let outside = ((b.lo / f).log2().max((f / b.hi).log2()) * 2.0).clamp(0.0, 1.0);
        0.5 + 0.5 * (std::f32::consts::PI * outside).cos()
    };
    let freqs: Vec<f32> = (0..bins).map(|k| (k as f32 * hz).max(1.0)).collect();
    let fixed: Vec<f32> = freqs.iter().map(|&f| at(&curve, f)).collect();
    let mut gain_db: Vec<f32> = fixed.iter().copied().cycle().take(bins * rows.len()).collect();
    let (attack, release) = ((-hop_s / 0.02).exp(), (-hop_s / 0.15).exp());
    for (i, b) in BANDS.iter().enumerate() {
        let seen: Vec<f32> = rows.iter().flatten().map(|r| r[i]).collect();
        if seen.len() < 100 {
            break;
        }
        // The quiet side of the spread is untouched by the fault itself.
        let slow_cut = drift(&power, &speaking, i, (1.5 / hop_s) as usize, &against);
        let middle = percentile(&seen, 0.5);
        let threshold = middle + 1.15 * (middle - percentile(&seen, 0.16)).clamp(2.0, 6.0) + 2.5;
        let weight: Vec<f32> = freqs.iter().map(|&f| shape(b, f)).collect();
        let mut cut = 0f32;
        let (mut sum, mut active) = (0.0, 0);
        for ((row, slow), out) in rows.iter().zip(&slow_cut).zip(gain_db.chunks_mut(bins)) {
            let fast = row.map_or(0.0, |r| two_to_one(r[i] - slow - threshold));
            let want = if row.is_some() { (fast + slow).min(b.max_cut) } else { 0.0 };
            let c = if want > cut { attack } else { release };
            cut = c * cut + (1.0 - c) * want;
            if cut > 0.5 {
                sum += cut;
                active += 1;
            }
            if cut > 0.01 {
                out.iter_mut().zip(&weight).for_each(|(g, w)| *g -= cut * w);
            }
        }
        if active * 100 > seen.len() {
            notes.push(format!(
                "{} band eased by {:.1} dB during {}% of speech",
                b.name,
                sum / active as f32,
                (100 * active / seen.len()).min(100)
            ));
        }
    }
    apply_gain(ch, &stft, &gain_db);
    notes
}

/// How much to cut per frame because the band has been high for seconds, as when
/// the speaker leans in. Compares 3 s of speech with the file's median.
fn drift<const N: usize>(
    power: &[[f32; N]],
    speaking: &[bool],
    band: usize,
    half: usize,
    against: &dyn Fn(f32, f32) -> f32,
) -> Vec<f32> {
    let mut sums = vec![(0f64, 0f64, 0usize)];
    for (p, &on) in power.iter().zip(speaking) {
        let l = *sums.last().unwrap();
        sums.push(if on { (l.0 + p[band] as f64, l.1 + p[N - 1] as f64, l.2 + 1) } else { l });
    }
    let level: Vec<Option<f32>> = (0..power.len())
        .map(|f| {
            let (a, b) = (sums[f.saturating_sub(half)], sums[(f + half + 1).min(power.len())]);
            (b.2 - a.2 > half / 3).then(|| against((b.0 - a.0) as f32, (b.1 - a.1) as f32))
        })
        .collect();
    let known: Vec<f32> = level.iter().flatten().copied().collect();
    if known.is_empty() {
        return vec![0.0; power.len()];
    }
    let usual = percentile(&known, 0.5);
    level.iter().map(|l| l.map_or(0.0, |l| ((l - usual - 1.5) * 0.8).max(0.0))).collect()
}

/// Multiplies every channel by a frame-major gain in dB.
pub(crate) fn apply_gain(ch: &mut [Vec<f32>], stft: &Stft, gain_db: &[f32]) {
    for c in ch {
        let mut s = stft.forward(c);
        s.data
            .par_iter_mut()
            .zip(gain_db)
            .with_min_len(4096)
            .for_each(|(v, g)| *v *= 10f32.powf(g / 20.0));
        *c = stft.inverse(&s, c.len());
    }
}

/// Interpolates over log frequency, fading to 0 dB an octave outside the curve.
fn at(curve: &[(f32, f32)], f: f32) -> f32 {
    let (Some(a), Some(b)) = (curve.first(), curve.last()) else { return 0.0 };
    if f <= a.0 {
        return a.1 * (1.0 - (a.0 / f).log2()).max(0.0);
    }
    if f >= b.0 {
        return b.1 * (1.0 - (f / b.0).log2()).max(0.0);
    }
    let i = curve.partition_point(|p| p.0 < f).max(1);
    let (p, q) = (curve[i - 1], curve[i]);
    p.1 + (q.1 - p.1) * (f / p.0).ln() / (q.0 / p.0).ln()
}
