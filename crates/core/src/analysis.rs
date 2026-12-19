//! Measurements taken over the whole recording.
use crate::filters::Biquad;
use crate::stft::{Spec, Stft};
use rayon::prelude::*;
use realfft::RealFftPlanner;
use std::ops::Range;

pub fn db(p: f32) -> f32 {
    10.0 * p.max(1e-14).log10()
}

pub(crate) fn percentile(v: &[f32], q: f32) -> f32 {
    if v.is_empty() {
        return f32::NAN;
    }
    let mut s = v.to_vec();
    let i = ((s.len() - 1) as f32 * q) as usize;
    *s.select_nth_unstable_by(i, f32::total_cmp).1
}

/// Level in dB of each `n` samples.
pub(crate) fn levels(x: &[f32], n: usize) -> Vec<f32> {
    x.chunks(n).map(|c| db(c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32)).collect()
}

pub fn mixdown(ch: &[Vec<f32>]) -> Vec<f32> {
    if ch.len() == 1 {
        return ch[0].clone();
    }
    let k = 1.0 / ch.len() as f32;
    (0..ch[0].len()).map(|i| ch.iter().map(|c| c[i]).sum::<f32>() * k).collect()
}

#[derive(Clone, Debug, Default)]
pub struct Levels {
    /// Stretches holding only background noise, in samples.
    pub gaps: Vec<Range<usize>>,
    pub noise_db: f32,
    pub speech_db: f32,
    /// Level above which a 10 ms frame counts as speech.
    pub speech_threshold_db: f32,
}

/// Finds pauses: runs of at least 200 ms that stay near the recording's floor.
pub fn find_gaps(x: &[f32], sr: u32) -> Levels {
    let hop = sr as usize / 100;
    let lev = levels(x, hop);
    let smooth: Vec<f32> = (0..lev.len())
        .map(|i| {
            let r = i.saturating_sub(1)..(i + 2).min(lev.len());
            lev[r.clone()].iter().sum::<f32>() / r.len() as f32
        })
        .collect();
    // Gated or inserted silence carries no information about the noise.
    let live: Vec<f32> = smooth.iter().copied().filter(|&l| l > -100.0).collect();
    if live.len() < 20 {
        return Levels { noise_db: -100.0, speech_db: -100.0, speech_threshold_db: -100.0, gaps: vec![] };
    }
    let floor = percentile(&live, 0.05);
    let speech = percentile(&live, 0.9);
    let mut out = Levels {
        gaps: vec![],
        noise_db: floor,
        speech_db: speech,
        speech_threshold_db: (floor + 10.0).max(speech - 25.0),
    };
    // Uninterrupted speech has no true floor to find.
    if speech - floor < 8.0 {
        return out;
    }
    let limit = floor + 4.0;
    let mut i = 0;
    while i < smooth.len() {
        let quiet = |l: f32| l > -100.0 && l < limit;
        if !quiet(smooth[i]) {
            i += 1;
            continue;
        }
        let s = i;
        while i < smooth.len() && quiet(smooth[i]) {
            i += 1;
        }
        // The edges hold reverb tails and the onset of the next word.
        if i - s >= 20 {
            out.gaps.push((s + 5) * hop..((i - 3) * hop).min(x.len()));
        }
    }
    if !out.gaps.is_empty() {
        let (mut e, mut n) = (0f64, 0usize);
        for g in &out.gaps {
            e += x[g.clone()].iter().map(|v| (v * v) as f64).sum::<f64>();
            n += g.len();
        }
        out.noise_db = db((e / n as f64) as f32);
    }
    out
}

/// Shortest stretch that gives a noise profile.
const SAMPLE_S: f32 = 0.08;
/// A pause may exceed the local floor by this much on average and in its worst
/// band. Set from pauses picked by ear, which reach 1.4 and 4.2 dB.
const NEAR_FLOOR_DB: (f32, f32) = (2.0, 4.5);

/// Stretches of at least 80 ms that hold only background noise.
///
/// In a real pause every band sits at its own floor at once. Breaths lift the
/// high bands, reverb tails and soft vowels the low ones, and music shows as
/// tones. The floor is local, because the background changes over a recording.
pub fn clean_pauses(x: &[f32], sr: u32) -> Vec<Range<usize>> {
    const EDGES: [f32; 8] = [100.0, 200.0, 400.0, 800.0, 1600.0, 3200.0, 6400.0, 12_000.0];
    let mut y = x.to_vec();
    for q in [0.541, 1.307] {
        Biquad::highpass(sr as f64, 80.0, q).run(&mut y);
    }
    let hop = sr as usize / 100;
    let n = (sr as usize / 50).next_power_of_two();
    if y.len() < 20 * hop + n {
        return vec![];
    }
    let hz = sr as f32 / n as f32;
    let bands: Vec<Range<usize>> = EDGES
        .windows(2)
        .map(|e| (e[0] / hz).round() as usize..((e[1] / hz).round() as usize).min(n / 2))
        .filter(|r| r.len() > 1)
        .collect();
    let k = bands.len();
    let window = crate::stft::sqrt_hann(n);
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(n);
    let frames = (y.len() - n) / hop;
    let mut power = vec![0f32; frames * k];
    power.par_chunks_mut(k).enumerate().for_each_init(
        || (vec![0f32; n], fft.make_output_vec()),
        |(buf, out), (f, row)| {
            for (i, b) in buf.iter_mut().enumerate() {
                *b = y[f * hop + i] * window[i] * window[i];
            }
            fft.process(buf, out).unwrap();
            for (v, r) in row.iter_mut().zip(&bands) {
                *v = out[r.clone()].iter().map(|c| c.norm_sqr()).sum();
            }
        },
    );
    // Each stretch of `run` frames covers 80 ms with the length of one frame.
    let run = ((SAMPLE_S * sr as f32) as usize).saturating_sub(n).div_ceil(hop) + 1;
    let count = frames.saturating_sub(run - 1);
    let mut level = vec![0f32; count * k];
    level.par_chunks_mut(k).enumerate().for_each(|(f, row)| {
        for (b, v) in row.iter_mut().enumerate() {
            *v = db((0..run).map(|i| power[(f + i) * k + b]).sum::<f32>() / run as f32);
        }
    });
    let silent = |row: &[f32]| row.iter().all(|&l| l < -90.0);

    // Floors over 60 s either side, every 5 s.
    let (step, reach) = (500, 6000);
    let floors: Vec<Vec<f32>> = (0..count.div_ceil(step))
        .into_par_iter()
        .map(|i| {
            let r = (i * step).saturating_sub(reach)..(i * step + reach).min(count);
            let live: Vec<&[f32]> = level[r.start * k..r.end * k].chunks(k).filter(|r| !silent(r)).collect();
            (0..k).map(|b| percentile(&live.iter().map(|r| r[b]).collect::<Vec<_>>(), 0.01)).collect()
        })
        .collect();
    let mut found: Vec<Range<usize>> = vec![];
    for (f, row) in level.chunks(k).enumerate() {
        let floor = &floors[((f + step / 2) / step).min(floors.len() - 1)];
        let over = row.iter().zip(floor).map(|(l, f)| l - f);
        let (mean, worst) = (over.clone().sum::<f32>() / k as f32, over.fold(f32::MIN, f32::max));
        if silent(row) || mean.is_nan() || mean > NEAR_FLOOR_DB.0 || worst > NEAR_FLOOR_DB.1 {
            continue;
        }
        // The window hardly weighs its edges, so what lies there is unchecked.
        let at = f * hop + n / 8..(f + run - 1) * hop + n - n / 8;
        match found.last_mut() {
            Some(l) if at.start <= l.end => l.end = at.end,
            _ => found.push(at),
        }
    }
    let least = (SAMPLE_S * sr as f32) as usize;
    let mut out = vec![];
    for r in found {
        toneless(&y, r, sr, least, &mut out);
    }
    out
}

/// Keeps `r`, or those of its halves and quarters, that hold no tone.
fn toneless(y: &[f32], r: Range<usize>, sr: u32, least: usize, out: &mut Vec<Range<usize>>) {
    if !has_tone(&y[r.clone()], sr) {
        out.push(r);
    } else if r.len() >= 2 * least {
        let mid = r.start + r.len() / 2;
        toneless(y, r.start..mid, sr, least, out);
        toneless(y, mid..r.end, sr, least, out);
    }
}

/// Whether a spectral line between 300 and 8000 Hz lasts through `x`.
fn has_tone(x: &[f32], sr: u32) -> bool {
    let st = Stft::new(crate::stft::frame_len(sr));
    let bins = st.n / 2 + 1;
    let window = crate::stft::sqrt_hann(st.n);
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(st.n);
    let (mut buf, mut out) = (vec![0f32; st.n], fft.make_output_vec());
    let mut mean = vec![0f32; bins];
    let mut frames = 0;
    for s in (0..).map(|i| i * st.hop).take_while(|s| s + st.n <= x.len()) {
        for (i, b) in buf.iter_mut().enumerate() {
            *b = x[s + i] * window[i] * window[i];
        }
        fft.process(&mut buf, &mut out).unwrap();
        mean.iter_mut().zip(&out).for_each(|(m, c)| *m += c.norm_sqr());
        frames += 1;
    }
    if frames == 0 {
        return true;
    }
    // Plain noise peaks 8 dB above its neighbours in 6 frames and 4 dB in 27.
    // Music left in a pause stands 8 to 12 dB above them however long it is.
    let limit = 7.0 + 8.0 / frames as f32;
    let lev: Vec<f32> = mean.iter().map(|&m| db(m)).collect();
    let bin = |hz: f32| (hz * st.n as f32 / sr as f32) as usize;
    (bin(300.0)..bin(8000.0).min(bins)).any(|b| {
        let around = &lev[b.saturating_sub(12)..(b + 13).min(bins)];
        lev[b] - percentile(around, 0.5) > limit
    })
}

/// Noise spectra of the pauses, blended by distance in time.
pub struct NoiseMap {
    /// Frame, number of frames, mean power per bin.
    samples: Vec<(f32, f32, Vec<f32>)>,
    /// Frames in which a sample loses most of its weight.
    reach: f32,
    /// Upper bound per minute. The noise cannot exceed the quietest moments, so a
    /// pause from before the background changed does no harm.
    bounds: Vec<Option<Vec<f32>>>,
    minute: usize,
}

impl NoiseMap {
    /// `None` when no pause holds a whole frame.
    pub fn new(power: &[f32], bins: usize, stft: &Stft, pauses: &[Range<usize>], sr: u32) -> Option<Self> {
        let samples: Vec<_> = pauses
            .iter()
            .filter_map(|g| {
                let first = (g.start + stft.pad()).div_ceil(stft.hop);
                let last = (g.end + stft.pad()).checked_sub(stft.n)? / stft.hop;
                let rows = power.get(first * bins..(last + 1) * bins).filter(|r| !r.is_empty())?;
                let n = (rows.len() / bins) as f32;
                let mut mean = vec![0f32; bins];
                for r in rows.chunks(bins) {
                    mean.iter_mut().zip(r).for_each(|(m, v)| *m += v / n);
                }
                // A few frames leave each bin uncertain by several dB. Its
                // neighbours hold the same noise.
                let even = (0..bins)
                    .map(|b| {
                        let w = 2 + b / 24;
                        let r = b.saturating_sub(w)..(b + w + 1).min(bins);
                        mean[r.clone()].iter().sum::<f32>() / r.len() as f32
                    })
                    .collect();
                Some((0.5 * (first + last) as f32, n, even))
            })
            .collect();
        let minute = (60 * sr as usize / stft.hop).max(1);
        (!samples.is_empty()).then(|| Self {
            samples,
            reach: 15.0 * sr as f32 / stft.hop as f32,
            bounds: power.chunks(minute * bins).map(|p| quiet_floor(p, bins)).collect(),
            minute,
        })
    }

    /// The profile around a frame.
    pub fn at(&self, frame: usize, out: &mut [f32]) {
        let away = |s: &(f32, f32, Vec<f32>)| (s.0 - frame as f32).abs() / self.reach;
        let nearest = self.samples.iter().map(away).fold(f32::MAX, f32::min);
        out.fill(0.0);
        let mut total = 0.0;
        for s in &self.samples {
            let w = s.1 * (nearest - away(s)).exp();
            if w > 1e-3 {
                out.iter_mut().zip(&s.2).for_each(|(o, v)| *o += w * v);
                total += w;
            }
        }
        out.iter_mut().for_each(|o| *o /= total);
        if let Some(Some(b)) = self.bounds.get(frame / self.minute) {
            out.iter_mut().zip(b).for_each(|(o, b)| *o = o.min(*b));
        }
    }
}

/// Noise per bin from the quietest moments of that bin. Speech leaves every bin
/// alone now and then, between words and between harmonics, so this needs no pause.
pub fn quiet_floor(power: &[f32], bins: usize) -> Option<Vec<f32>> {
    const AVERAGE: usize = 12;
    /// Steady noise alone needs 2.3. Speech lifts the percentile by 1 to 3 dB.
    const BIAS: f32 = 1.6;
    let live: Vec<&[f32]> =
        power.chunks(bins).filter(|r| r.iter().sum::<f32>() > 1e-12 * bins as f32).collect();
    let groups = live.len() / (AVERAGE / 2);
    if groups < 20 {
        return None;
    }
    let every = groups.div_ceil(4000);
    let averages: Vec<Vec<f32>> = (0..groups - 1)
        .step_by(every)
        .map(|g| {
            let mut a = vec![0f32; bins];
            for r in &live[g * AVERAGE / 2..][..AVERAGE] {
                a.iter_mut().zip(*r).for_each(|(a, v)| *a += v / AVERAGE as f32);
            }
            a
        })
        .collect();
    let floor: Vec<f32> = (0..bins)
        .into_par_iter()
        .map(|b| BIAS * percentile(&averages.iter().map(|a| a[b]).collect::<Vec<_>>(), 0.05))
        .collect();
    Some(
        (0..bins)
            .map(|b| {
                let r = b.saturating_sub(2)..(b + 3).min(bins);
                floor[r.clone()].iter().sum::<f32>() / r.len() as f32
            })
            .collect(),
    )
}

/// Reverberation time by octave band, read from how fast the voice dies away
/// after words. Speech cannot decay faster than the room allows, so the steep
/// end of the observed slopes is the room.
#[derive(Clone, Debug, Default)]
pub struct Reverb {
    /// (band centre in Hz, T60 in seconds)
    pub bands: Vec<(f32, f32)>,
}

impl Reverb {
    /// False when the file held too few clean decays to measure.
    pub fn is_known(&self) -> bool {
        !self.bands.is_empty()
    }
    pub fn t60(&self) -> f32 {
        let v: Vec<f32> = self.bands.iter().map(|b| b.1).collect();
        if v.is_empty() { 0.0 } else { percentile(&v, 0.5) }
    }
    /// Interpolated over log frequency.
    pub fn at(&self, hz: f32) -> f32 {
        let b = &self.bands;
        let (Some(first), Some(last)) = (b.first(), b.last()) else { return 0.0 };
        if hz <= first.0 {
            return first.1;
        }
        for w in b.windows(2) {
            if hz <= w[1].0 {
                let t = (hz / w[0].0).ln() / (w[1].0 / w[0].0).ln();
                return w[0].1 + t * (w[1].1 - w[0].1);
            }
        }
        last.1
    }
}

pub fn estimate_reverb(x: &[f32], sr: u32) -> Reverb {
    let stft = Stft::new((sr as usize * 15 / 1000).next_power_of_two());
    let Spec { bins, frames, data } = stft.forward(x);
    let hop_s = stft.hop as f32 / sr as f32;
    let hz = sr as f32 / stft.n as f32;
    // A long window sees past the direct sound. Short files may only offer short
    // decays, so a shorter one is the fallback.
    for (window_s, enough) in [(0.2f32, 1), (0.12, 2)] {
        let win = (window_s / hop_s).round() as usize;
        let bands: Vec<(f32, f32)> = [250f32, 500.0, 1000.0, 2000.0, 4000.0]
            .into_iter()
            .filter_map(|fc| {
                let lo = (fc / 1.414 / hz).ceil() as usize;
                let hi = ((fc * 1.414 / hz) as usize).min(bins - 1);
                let env: Vec<f32> = (0..frames)
                    .map(|f| db(data[f * bins + lo..=f * bins + hi].iter().map(|c| c.norm_sqr()).sum()))
                    .collect();
                Some((fc, band_decay(&env, win, hop_s)?))
            })
            .collect();
        if bands.len() >= enough {
            return Reverb { bands };
        }
    }
    Reverb::default()
}

fn band_decay(env: &[f32], win: usize, hop_s: f32) -> Option<f32> {
    let live: Vec<f32> = env.iter().copied().filter(|&e| e > -90.0).collect();
    if live.len() < win * 5 {
        return None;
    }
    let floor = percentile(&live, 0.05);
    let top = percentile(&live, 0.95);
    let mut slopes = vec![];
    let mut f = 0;
    while f + win < env.len() {
        let seg = &env[f..f + win];
        let drop = seg[0] - seg[win - 1];
        if seg[0] > top - 30.0 && seg[win - 1] > floor + 8.0 && drop > 5.0 {
            let (slope, r2) = line_fit(seg);
            if r2 > 0.95 {
                slopes.push(-60.0 * hop_s / slope);
                f += win / 2;
                continue;
            }
        }
        f += 1;
    }
    (slopes.len() >= 3).then(|| percentile(&slopes, 0.3).clamp(0.05, 3.0))
}

/// Slope per step and r squared.
fn line_fit(y: &[f32]) -> (f32, f32) {
    let n = y.len() as f32;
    let mx = (n - 1.0) / 2.0;
    let my = y.iter().sum::<f32>() / n;
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for (i, v) in y.iter().enumerate() {
        let dx = i as f32 - mx;
        sxy += dx * (v - my);
        sxx += dx * dx;
        syy += (v - my) * (v - my);
    }
    (sxy / sxx, sxy * sxy / (sxx * syy).max(1e-9))
}

/// Discrete echoes between 40 and 600 ms, as (delay in s, relative amplitude).
/// Averaging the cepstrum over the file cancels the voice, which changes, and
/// keeps the echo, which does not.
pub fn find_echoes(x: &[f32], sr: u32) -> Vec<(f32, f32)> {
    let n = (sr as usize * 3 / 2).next_power_of_two();
    if x.len() < n * 3 {
        return vec![];
    }
    let mut p = RealFftPlanner::<f32>::new();
    let (fwd, inv) = (p.plan_fft_forward(n), p.plan_fft_inverse(n));
    let mut avg = vec![0f64; n / 2 + 1];
    let mut spec = fwd.make_output_vec();
    let total: f32 = x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32;
    let mut count = 0;
    for s in (0..=x.len() - n).step_by(n / 2) {
        let mut buf: Vec<f32> = (0..n)
            .map(|i| x[s + i] * (std::f32::consts::PI * i as f32 / n as f32).sin().powi(2))
            .collect();
        if buf.iter().map(|v| v * v).sum::<f32>() / (n as f32) < total * 0.05 {
            continue;
        }
        fwd.process(&mut buf, &mut spec).unwrap();
        avg.iter_mut().zip(&spec).for_each(|(a, c)| *a += c.norm_sqr().max(1e-12).ln() as f64);
        count += 1;
    }
    if count < 3 {
        return vec![];
    }
    // Only the voice band carries the echo reliably.
    let hz = sr as f32 / n as f32;
    let (lo, hi) = ((150.0 / hz) as usize, ((6000.0 / hz) as usize).min(n / 2));
    let logs: Vec<f32> = avg[lo..hi].iter().map(|a| (*a / count as f64) as f32).collect();
    let w = (60.0 / hz) as usize;
    let mut cum = vec![0f64];
    logs.iter().for_each(|l| cum.push(cum.last().unwrap() + *l as f64));
    let m = logs.len();
    for (i, s) in spec.iter_mut().enumerate() {
        let v = if (lo..hi).contains(&i) {
            let j = i - lo;
            let (a, b) = (j.saturating_sub(w), (j + w + 1).min(m));
            let taper = (std::f32::consts::PI * j as f32 / m as f32).sin().powi(2);
            (logs[j] - ((cum[b] - cum[a]) / (b - a) as f64) as f32) * taper
        } else {
            0.0
        };
        *s = realfft::num_complex::Complex32::new(v, 0.0);
    }
    let mut cep = inv.make_output_vec();
    inv.process(&mut spec, &mut cep).unwrap();
    // A single echo of amplitude a gives a cepstral peak of a.
    let k = 1.0 / m as f32;
    cep.iter_mut().for_each(|c| *c *= k);

    let (a, b) = (sr as usize * 4 / 100, (sr as usize * 6 / 10).min(n / 2));
    let sigma = percentile(&cep[a..b].iter().map(|c| c.abs()).collect::<Vec<_>>(), 0.5) / 0.6745;
    let mut found: Vec<(f32, f32)> = vec![];
    let mut order: Vec<usize> = (a..b).filter(|&i| cep[i] > (9.0 * sigma).max(0.05)).collect();
    order.sort_by(|&i, &j| cep[j].total_cmp(&cep[i]));
    for i in order {
        let t = i as f32 / sr as f32;
        // Repeats of one echo show up at multiples of its delay.
        let dup = found.iter().any(|f| {
            let r = t / f.0;
            (t - f.0).abs() < 0.005 || (r - r.round()).abs() * f.0 < 0.003
        });
        if !dup && found.len() < 3 {
            found.push((t, cep[i]));
        }
    }
    found
}

/// Mains hum: the harmonics found, in Hz.
pub fn find_hum(x: &[f32], sr: u32) -> Vec<f32> {
    let n = (sr as usize).next_power_of_two();
    let frames = if x.len() >= n { (x.len() - n) / (n / 2) + 1 } else { 0 };
    if frames < 3 {
        return vec![];
    }
    let hz = sr as f32 / n as f32;
    let top = (1000.0 / hz) as usize;
    let fwd = RealFftPlanner::<f32>::new().plan_fft_forward(n);
    let mut spec = fwd.make_output_vec();
    // At most 200 frames, spread over the file.
    let step = frames.div_ceil(200);
    let mut rows: Vec<Vec<f32>> = vec![vec![]; top];
    for f in (0..frames).step_by(step) {
        let s = f * (n / 2);
        let mut buf: Vec<f32> = (0..n)
            .map(|i| x[s + i] * (std::f32::consts::PI * i as f32 / n as f32).sin().powi(2))
            .collect();
        fwd.process(&mut buf, &mut spec).unwrap();
        rows.iter_mut().zip(&spec).for_each(|(r, c)| r.push(c.norm_sqr()));
    }
    // Hum is always present, so a low percentile keeps it and drops the voice.
    let p: Vec<f32> = rows.iter().map(|r| db(percentile(r, 0.2))).collect();
    let mut best = vec![];
    for base in [50f32, 60.0] {
        let mut hits = vec![];
        for h in 1..=12 {
            let f = base * h as f32;
            let c = (f / hz).round() as usize;
            let w = ((0.004 * f / hz).ceil() as usize).max(1);
            let far = (18.0 / hz) as usize;
            if c + far >= top || c < far {
                continue;
            }
            let peak = (c - w..=c + w).max_by(|&a, &b| p[a].total_cmp(&p[b])).unwrap();
            let near = (5.0 / hz) as usize;
            let mut around = p[c - far..c - near].to_vec();
            around.extend_from_slice(&p[c + near..c + far]);
            // Hum holds its level. A voice harmonic comes and goes.
            let steady = db(percentile(&rows[peak], 0.5)) - p[peak] < 3.0;
            if steady && p[peak] > -85.0 && p[peak] - percentile(&around, 0.5) > 12.0 {
                hits.push(peak as f32 * hz);
            }
        }
        if hits.len() >= 2 && hits[0] < base * 3.5 && hits.len() > best.len() {
            best = hits;
        }
    }
    best
}

#[derive(Clone, Copy, Debug)]
pub struct EqCut {
    pub hz: f32,
    pub db: f32,
}

/// Highest frequency shown by [`spectrogram`], in Hz.
pub fn spectrogram_top(sr: u32) -> f32 {
    16_000f32.min(sr as f32 * 0.48)
}

/// Levels in dB for display, row-major from the top frequency down. Rows are
/// spaced evenly in log frequency between 60 Hz and 16 kHz.
pub fn spectrogram(ch: &[Vec<f32>], sr: u32, cols: usize, rows: usize) -> Vec<f32> {
    let n = crate::stft::frame_len(sr);
    let fwd = RealFftPlanner::<f32>::new().plan_fft_forward(n);
    let window = crate::stft::sqrt_hann(n);
    let len = ch[0].len();
    let hz = sr as f32 / n as f32;
    let top = spectrogram_top(sr);
    let edge = |r: usize| 60.0 * (top / 60.0).powf(1.0 - r as f32 / rows as f32) / hz;
    let columns: Vec<Vec<f32>> = (0..cols)
        .into_par_iter()
        .map(|c| {
            let (a, b) = (c * len / cols, (c + 1) * len / cols);
            // Long files get a few evenly spaced looks per column.
            let looks = ((b - a) / (n / 2)).clamp(1, 6);
            let mut power = vec![0f32; n / 2 + 1];
            let mut spec = fwd.make_output_vec();
            for l in 0..looks {
                let at = (a + (b - a) * (2 * l + 1) / (2 * looks)) as isize - (n / 2) as isize;
                let mut buf: Vec<f32> = (0..n)
                    .map(|i| {
                        let t = usize::try_from(at + i as isize).ok();
                        let v: f32 = t.map_or(0.0, |t| ch.iter().filter_map(|c| c.get(t)).sum());
                        v * window[i] * window[i] / ch.len() as f32
                    })
                    .collect();
                fwd.process(&mut buf, &mut spec).unwrap();
                power.iter_mut().zip(&spec).for_each(|(p, s)| *p += s.norm_sqr() / looks as f32);
            }
            (0..rows)
                .map(|r| {
                    let lo = (edge(r + 1) as usize).min(n / 2);
                    let hi = (edge(r).ceil() as usize).clamp(lo + 1, n / 2 + 1);
                    db(power[lo..hi].iter().fold(0f32, |m, v| m.max(*v)))
                })
                .collect()
        })
        .collect();
    (0..rows * cols).map(|i| columns[i % cols][i / cols]).collect()
}
