//! Sample repair: clipped peaks and clicks.
use crate::analysis::{db, percentile};
use crate::filters::Biquad;
use crate::ticks::{find_taps, find_ticks};
use crate::stft::{sqrt_hann, C32};
use rayon::prelude::*;
use realfft::RealFftPlanner;
use std::ops::Range;

/// Flat-topped level of a clipped recording, or `None` when peaks are natural.
pub fn clip_level(x: &[f32]) -> Option<f32> {
    let peak = x.iter().fold(0f32, |m, v| m.max(v.abs()));
    if peak < 0.05 {
        return None;
    }
    let level = peak * 0.998;
    let (mut run, mut runs) = (0, 0);
    for v in x {
        if v.abs() >= level {
            run += 1;
            if run == 4 {
                runs += 1;
            }
        } else {
            run = 0;
        }
    }
    (runs >= 5).then_some(level)
}

/// A-SPADE (Kitic et al. 2015, Zaviska et al. 2019): finds the sparsest
/// spectrum whose waveform matches the good samples and exceeds the clipped ones.
pub fn declip(x: &mut [f32], level: f32) {
    const N: usize = 1024;
    const HOP: usize = N / 4;
    let window = crate::stft::sqrt_hann(N);
    let mut pl = RealFftPlanner::<f32>::new();
    let (fwd, inv) = (pl.plan_fft_forward(2 * N), pl.plan_fft_inverse(2 * N));
    let scale = 1.0 / (2.0 * N as f32).sqrt();
    let frames = (x.len() + N - HOP).div_ceil(HOP);
    let src: &[f32] = x;
    let get = |f: usize, i: usize| {
        let s = (f * HOP + i) as isize - (N - HOP) as isize;
        if s >= 0 { src.get(s as usize).copied().unwrap_or(0.0) } else { 0.0 }
    };
    let solved: Vec<Option<Vec<f32>>> = (0..frames)
        .into_par_iter()
        .map(|f| {
            let y: Vec<f32> = (0..N).map(|i| get(f, i)).collect();
            if !y.iter().any(|v| v.abs() >= level) {
                return None;
            }
            let target: Vec<f32> = y.iter().zip(&window).map(|(a, w)| a * w).collect();
            let eps = 0.02 * target.iter().map(|v| v * v).sum::<f32>().sqrt();
            let mut est = target.clone();
            let mut buf = vec![0f32; 2 * N];
            let mut ax = fwd.make_output_vec();
            let mut u = vec![C32::default(); N + 1];
            for it in 0..400 {
                buf[..N].copy_from_slice(&est);
                buf[N..].fill(0.0);
                fwd.process(&mut buf, &mut ax).unwrap();
                let mut z: Vec<C32> = ax.iter().zip(&u).map(|(a, u)| a * scale + u).collect();
                let keep = it + 1;
                if keep < z.len() {
                    let mags: Vec<f32> = z.iter().map(|c| c.norm_sqr()).collect();
                    let cut = percentile(&mags, 1.0 - keep as f32 / z.len() as f32);
                    z.iter_mut().for_each(|c| if c.norm_sqr() < cut { *c = C32::default() });
                }
                let err: f32 = ax.iter().zip(&z).map(|(a, z)| (a * scale - z).norm_sqr()).sum();
                if (2.0 * err).sqrt() <= eps {
                    break;
                }
                let mut s: Vec<C32> = z.iter().zip(&u).map(|(z, u)| z - u).collect();
                s[0].im = 0.0;
                s[N].im = 0.0;
                inv.process(&mut s, &mut buf).unwrap();
                for i in 0..N {
                    let v = buf[i] * scale;
                    est[i] = if y[i] >= level {
                        v.max(target[i])
                    } else if y[i] <= -level {
                        v.min(target[i])
                    } else {
                        target[i]
                    };
                }
                buf[..N].copy_from_slice(&est);
                buf[N..].fill(0.0);
                fwd.process(&mut buf, &mut ax).unwrap();
                for k in 0..=N {
                    u[k] += ax[k] * scale - z[k];
                }
            }
            Some(est)
        })
        .collect();
    let mut add = vec![0f32; x.len()];
    for (f, s) in solved.iter().enumerate() {
        for i in 0..N {
            let t = (f * HOP + i) as isize - (N - HOP) as isize;
            if t < 0 || t as usize >= x.len() {
                continue;
            }
            let v = match s {
                Some(s) => s[i],
                None => x[t as usize] * window[i],
            };
            add[t as usize] += v * window[i] * 0.5;
        }
    }
    for (x, a) in x.iter_mut().zip(add) {
        if x.abs() >= level {
            // Beyond 12 dB over the clip level the estimate is not believable.
            *x = a.clamp(-4.0 * level, 4.0 * level);
        }
    }
}

/// Bursts of energy below the voice.
#[derive(Default)]
pub struct Thumps {
    /// Where they are, in samples.
    pub at: Vec<Range<usize>>,
    /// Gain reduction in dB per 10 ms frame and band at half strength.
    cut: Vec<[f32; LOW]>,
    /// The same at full strength, which also works under a voice that is not at its loudest.
    full: Vec<[f32; LOW]>,
}

fn lowpass_zero_phase(x: &[f32], sr: u32, hz: f64) -> Vec<f32> {
    let mut y = x.to_vec();
    for q in [0.541, 1.307] {
        let f = Biquad::lowpass(sr as f64, hz, q);
        f.run(&mut y);
        y.reverse();
        f.run(&mut y);
        y.reverse();
    }
    y
}

/// Below 60 Hz, 60 to 200 Hz, 200 to 400 Hz, 400 to 800 Hz.
const LOW: usize = 4;

fn low_bands(x: &[f32], sr: u32) -> [Vec<f32>; LOW] {
    let mut b: Vec<Vec<f32>> =
        [60.0, 200.0, 400.0, 800.0].par_iter().map(|&hz| lowpass_zero_phase(x, sr, hz)).collect();
    for k in (1..LOW).rev() {
        let (below, this) = b.split_at_mut(k);
        this[0].iter_mut().zip(&below[k - 1]).for_each(|(t, l)| *t -= l);
    }
    b.try_into().expect("one per band")
}

/// Bursts below the voice, by cause.
#[derive(Default)]
pub struct LowBursts {
    /// Hits on the desk or the stand.
    pub thumps: Thumps,
    /// Puffs of air into the microphone, on a "p" or a hard "s".
    pub plosives: Thumps,
}

/// A voice has little below 60 Hz, so a jump there marks a burst. Without a voice
/// next to it, or with a click at its start and no voice after, it is a thump.
/// A hit on a desk can also sit at 60 to 200 Hz, where the pitch of a voice is. It
/// counts when it starts at once in a pause, or under speech together with a click.
/// Where no voice sounds, a burst goes down to the background around it.
/// Run this before the high-pass, which would hide the evidence. `sensitivity` is for
/// thumps, 0..1: each 0.1 less asks for a jump that is 2 dB higher.
pub fn find_low_bursts(x: &[f32], sr: u32, sensitivity: f32) -> LowBursts {
    let stricter = 20.0 * (0.5 - sensitivity.clamp(0.0, 1.0));
    let hop = sr as usize / 100;
    let levels = |b: &[f32]| -> Vec<f32> {
        b.chunks(hop).map(|c| db(c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32)).collect()
    };
    let env = low_bands(x, sr).map(|b| levels(&b));
    // Vowels are loud from 400 to 2000 Hz. The breath of a plosive is not.
    let mut mid = lowpass_zero_phase(x, sr, 2000.0);
    mid.iter_mut().zip(lowpass_zero_phase(x, sr, 400.0)).for_each(|(m, l)| *m -= l);
    let mid = levels(&mid);
    let usual = |e: &[f32], q| {
        let live: Vec<f32> = e.iter().copied().filter(|&v| v > -100.0).collect();
        if live.is_empty() { -100.0 } else { percentile(&live, q) }
    };
    let refs = [0, 1, 2, 3].map(|b| usual(&env[b], 0.75));
    let (sub_ref, voice) = (refs[0], usual(&mid, 0.75));
    let n = env[0].len();
    let ticks = find_ticks(x, sr, 1.0, 1.0);
    let clicked: Vec<usize> = ticks.clicks.iter().chain(&ticks.mouth).map(|r| r.start / hop).collect();
    let click_in = |r: Range<usize>| clicked.iter().any(|c| r.contains(c));
    let median = |e: &[f32], r: Range<usize>| {
        let r = r.start.min(n)..r.end.min(n);
        if r.is_empty() { -100.0 } else { percentile(&e[r], 0.5) }
    };

    let mut found: Vec<(Range<usize>, bool)> = vec![];
    // Nothing below -50 dBFS is audible once the high-pass has run.
    let trigger = (sub_ref + 10.0).max(-50.0);
    let thump_trigger = (sub_ref + 10.0 + stricter).max(-50.0);
    let mut i = 0;
    while i < n {
        // A deep voice leaks a little below 60 Hz but stays well under its pitch.
        let is_burst = env[0][i] > trigger.min(thump_trigger) && env[0][i] > env[1][i] - 6.0;
        if !is_burst {
            i += 1;
            continue;
        }
        // Take in the skirts of the burst on both sides.
        let mut a = i;
        while a > 0 && i - a < 5 && env[0][a - 1] > sub_ref + 3.0 {
            a -= 1;
        }
        while i < n && env[0][i] > sub_ref + 3.0 {
            i += 1;
        }
        // Longer than half a second is rumble, which the high-pass handles.
        if i - a > 50 {
            continue;
        }
        let spoken = mid[a.saturating_sub(3)..(i + 3).min(n)].iter().any(|&m| m > voice - 10.0);
        let hit = click_in(a.saturating_sub(2)..a + 4) && median(&mid, a + 3..a + 10) < voice - 10.0;
        let is_thump = !spoken || hit;
        let peak = env[0][a..i].iter().copied().fold(f32::MIN, f32::max);
        if peak > if is_thump { thump_trigger } else { trigger } {
            found.push((a..i, is_thump));
        }
    }
    let taken = |f: usize, found: &[(Range<usize>, bool)]| found.iter().any(|(r, _)| r.start <= f + 2 && f < r.end + 2);
    let mut f = 20;
    let mut pitch = vec![];
    while f + 1 < n {
        let e = &env[1];
        let before = median(e, f - 17..f - 2);
        let in_pause = e[f] > before + 10.0 + stricter
            && median(&mid, f + 2..f + 9) < voice - 10.0
            && median(&mid, f - 8..f - 1) < voice - 10.0;
        let under_speech = click_in(f.saturating_sub(4)..f + 2)
            && e[f] > median(e, f - 15..f + 16) + 5.0 + stricter
            && e[f] > percentile(&e[f - 6..f - 2], 0.8) + 4.0
            // The pitch of a word that starts here jumps as well.
            && median(&mid, f + 1..f + 8) < median(&mid, f - 9..f - 2) + 4.0;
        let sudden = e[f] > -50.0 && e[f] - e[f - 2].min(e[f - 1]) > 4.0;
        if !sudden || !(in_pause || under_speech) || taken(f, &found) {
            f += 1;
            continue;
        }
        let most = if in_pause { 25 } else { 6 };
        let a = f - 1;
        f += 1;
        while f < n && f - a < most && e[f] > before + 3.0 {
            f += 1;
        }
        pitch.push((a..f, true));
    }
    found.extend(pitch);
    found.sort_by_key(|(r, _)| r.start);

    let mut out = LowBursts::default();
    for t in [&mut out.thumps, &mut out.plosives] {
        t.cut = vec![[0f32; LOW]; n];
        t.full = t.cut.clone();
    }
    for (frames, is_thump) in found {
        let (a, i) = (frames.start, frames.end);
        let t = if is_thump { &mut out.thumps } else { &mut out.plosives };
        t.at.push(a * hop..(i * hop).min(x.len()));
        let around: Vec<usize> = (a.saturating_sub(40)..a).chain(i..(i + 40).min(n)).collect();
        let local = [0, 1, 2, 3].map(|b| {
            let side: Vec<f32> = around.iter().map(|&f| env[b][f]).filter(|&v| v > -100.0).collect();
            if side.len() < 10 { refs[b] } else { percentile(&side, 0.4).min(refs[b]) }
        });
        for f in a..i {
            // 1 without a voice, 0 from 6 dB below its usual level.
            let silent = ((voice - 6.0 - mid[f]) / 6.0).clamp(0.0, 1.0);
            // A desk rings up to 800 Hz. In a plosive that range is the "p" itself.
            for b in 0..if is_thump { 4 } else { 3 } {
                // The upper bands belong to the voice as soon as there is one.
                let keep = if b >= 2 { env[b][f] } else { refs[b] };
                let target = keep + (local[b] - keep) * silent;
                t.cut[f][b] = (env[b][f] - target).max(0.0);
                let free = ((voice + [12.0, 8.0, 2.0, -3.0][b] - mid[f]) / 6.0).clamp(0.0, 1.0);
                let over = (env[b][f] - keep - (local[b] - keep) * free).max(0.0);
                t.full[f][b] = (over + over.min(10.0) * free).max(t.cut[f][b]);
            }
        }
    }
    out
}

/// `strength` 0.5 brings a burst down to its surroundings, 0 leaves it, and 1 goes
/// up to 10 dB below them, also where a voice sounds.
pub fn repair_thumps(x: &mut [f32], sr: u32, t: &Thumps, strength: f32) {
    if t.at.is_empty() {
        return;
    }
    let hop = sr as usize / 100;
    let n = t.cut.len();
    let (amount, extra) = halves(strength);
    let gains: Vec<[f32; LOW]> = (0..n)
        .map(|f| {
            let near = f.saturating_sub(1)..(f + 2).min(n);
            let most = |c: &[[f32; LOW]], b: usize| c[near.clone()].iter().map(|c| c[b]).fold(0.0, f32::max);
            [0, 1, 2, 3].map(|b| {
                let (half, full) = (most(&t.cut, b), most(&t.full, b));
                10f32.powf(-(amount * half + extra * (full - half)) / 20.0)
            })
        })
        .collect();
    let bands = low_bands(x, sr);
    for (i, v) in x.iter_mut().enumerate() {
        let pos = (i as f32 / hop as f32 - 0.5).max(0.0);
        let f = (pos as usize).min(n - 1);
        let t = pos - f as f32;
        for b in 0..LOW {
            let g = gains[f][b] * (1.0 - t) + gains[(f + 1).min(n - 1)][b] * t;
            *v -= bands[b][i] * (1.0 - g);
        }
    }
}

/// Splits a 0..1 strength: the share of the normal repair, full from 0.5, and how far past it to go.
fn halves(strength: f32) -> (f32, f32) {
    let s = strength.clamp(0.0, 1.0) * 2.0;
    (s.min(1.0), (s - 1.0).max(0.0))
}

const ORDER: usize = 32;

pub(crate) fn lpc(x: &[f32]) -> Vec<f64> {
    let n = x.len();
    let w: Vec<f64> = (0..n)
        .map(|i| x[i] as f64 * (std::f64::consts::PI * (i as f64 + 0.5) / n as f64).sin())
        .collect();
    let mut r: Vec<f64> = (0..=ORDER)
        .map(|l| (l..n).map(|i| w[i] * w[i - l]).sum())
        .collect();
    r[0] = r[0] * (1.0 + 1e-6) + 1e-12;
    let mut a = vec![0f64; ORDER + 1];
    a[0] = 1.0;
    let mut e = r[0];
    for i in 1..=ORDER {
        let k = -(0..i).map(|j| a[j] * r[i - j]).sum::<f64>() / e;
        let prev = a.clone();
        for j in 1..=i {
            a[j] = prev[j] + k * prev[i - j];
        }
        e *= 1.0 - k * k;
    }
    a
}

/// Finds clicks by two signs: isolated prediction-error spikes, such as a digital
/// glitch, and single short hits above 3 kHz, such as a mouse button.
pub fn find_clicks(x: &[f32], sr: u32, sensitivity: f32) -> Vec<Range<usize>> {
    let (mut all, ticks) =
        rayon::join(|| find_spikes(x, sr, sensitivity), || find_ticks(x, sr, sensitivity, sensitivity));
    // One tick of a mouth sound can look like a glitch.
    let near = sr as usize / 20;
    all.retain(|r| !ticks.mouth.iter().any(|m| m.start < r.end + near && r.start < m.end + near));
    all.extend(ticks.clicks);
    all.sort_by_key(|r| r.start);
    let mut out: Vec<Range<usize>> = vec![];
    for r in all.into_iter().filter(|r| r.start > ORDER * 4) {
        match out.last_mut() {
            Some(l) if l.end >= r.start => l.end = l.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

/// Everything the click stage repairs, each sound once: clicks and taps.
pub fn find_clicks_and_taps(x: &[f32], sr: u32, sensitivity: f32) -> Vec<Range<usize>> {
    let (mut all, taps) = rayon::join(|| find_clicks(x, sr, sensitivity), || find_taps(x, sr, sensitivity));
    let near = sr as usize / 100;
    all.retain(|r| !taps.iter().any(|t| t.start < r.end + near && r.start < t.end + near));
    all.extend(taps);
    all.sort_by_key(|r| r.start);
    all
}

/// Turns taps down to the level around them between 400 and 3000 Hz. What lies
/// above, such as the hiss of an "s", stays. `strength` as for `repair_clicks`.
pub fn repair_taps(x: &mut [f32], sr: u32, taps: &[Range<usize>], strength: f32) {
    let ms = sr as usize / 1000;
    let (amount, extra) = halves(strength);
    for t in taps {
        let reach = 120 * ms;
        let (from, to) = (t.start.saturating_sub(reach), (t.end + reach).min(x.len()));
        let part = &x[from..to];
        // Two bands, because a tap is often dull or bright.
        let edges = [400.0, 1000.0, 3000.0].map(|hz| lowpass_zero_phase(part, sr, hz));
        for k in 0..2 {
            let band: Vec<f32> = edges[k + 1].iter().zip(&edges[k]).map(|(a, b)| a - b).collect();
            let level: Vec<f32> =
                band.chunks(2 * ms).map(|c| db(c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32)).collect();
            let (a, b) = ((t.start - from) / (2 * ms), (t.end - from).div_ceil(2 * ms).min(level.len()));
            let side: Vec<f32> =
                level[a.saturating_sub(30)..a].iter().chain(&level[b..(b + 30).min(level.len())]).copied().collect();
            if side.is_empty() {
                continue;
            }
            // The quieter part of the surroundings, which a word close by does not raise.
            let target = percentile(&side, 0.4) - 3.0 * extra;
            let gain: Vec<f32> = (0..level.len())
                .map(|i| {
                    let over = if (a..b).contains(&i) { (level[i] - target).max(0.0) } else { 0.0 };
                    10f32.powf(-amount * over / 20.0)
                })
                .collect();
            for (i, v) in band.iter().enumerate() {
                let pos = (i as f32 / (2 * ms) as f32 - 0.5).max(0.0);
                let (f, w) = (pos as usize, pos.fract());
                let g = gain[f] * (1.0 - w) + gain[(f + 1).min(gain.len() - 1)] * w;
                x[from + i] -= v * (1.0 - g);
            }
        }
    }
}

/// Clusters of small ticks from a mouth or a chair. `repair_clicks` removes them.
pub fn find_mouth_sounds(x: &[f32], sr: u32, sensitivity: f32) -> Vec<Range<usize>> {
    let mut m = find_ticks(x, sr, sensitivity, sensitivity).mouth;
    m.retain(|r| r.start > ORDER * 4);
    m
}

/// Finds isolated spikes of the prediction error. Voiced speech also spikes, once
/// per pitch period, so a click must stand above its neighbours within 25 ms.
/// Plosives are kept because the breath after them raises that reference.
fn find_spikes(x: &[f32], sr: u32, sensitivity: f32) -> Vec<Range<usize>> {
    let hop = sr as usize / 50;
    let ms = (sr as usize / 1000).max(8);
    let res: Vec<f32> = (0..x.len().div_ceil(hop))
        .into_par_iter()
        .flat_map_iter(|b| {
            let s = b * hop;
            let e = (s + hop).min(x.len());
            // Wide enough that a click does not teach the model to predict it.
            let ctx = &x[s.saturating_sub(hop)..(e + hop).min(x.len())];
            let a = lpc(ctx);
            (s..e).map(move |i| {
                (0..=ORDER.min(i)).map(|j| a[j] * x[i - j] as f64).sum::<f64>().abs() as f32
            })
        })
        .collect();
    let peaks: Vec<f32> = res.chunks(ms).map(|c| c.iter().fold(0f32, |m, v| m.max(*v))).collect();
    let ratio = 6.0 - 3.5 * sensitivity.clamp(0.0, 1.0);
    let longest = 6 * ms;
    let mut out: Vec<Range<usize>> = vec![];
    for b in 0..peaks.len() {
        let near = b.saturating_sub(2)..(b + 3).min(peaks.len());
        if peaks[near.clone()].iter().any(|&p| p > peaks[b]) || peaks[b] < 1e-5 {
            continue;
        }
        let mut side: Vec<f32> = (b.saturating_sub(25)..(b + 26).min(peaks.len()))
            .filter(|i| i.abs_diff(b) > 4)
            .map(|i| peaks[i])
            .collect();
        if side.len() < 20 {
            continue;
        }
        side.sort_by(|a, b| b.total_cmp(a));
        let reference = side[2].max(1e-6);
        if peaks[b] < ratio * reference {
            continue;
        }
        let start = b * ms;
        let c = (start..(start + ms).min(res.len())).max_by(|&i, &j| res[i].total_cmp(&res[j])).unwrap();
        // Ringing 22 dB below the peak is left alone.
        let edge = (reference * 1.2).max(peaks[b] * 0.08);
        let loud = |i: usize| res[i] > edge;
        let quiet_run = ms;
        let (mut lo, mut hi) = (c, c);
        let mut i = c;
        while i > 0 && lo - i < quiet_run && c - i < longest {
            i -= 1;
            if loud(i) {
                lo = i;
            }
        }
        i = c;
        while i + 1 < res.len() && i - hi < quiet_run && i - c < longest {
            i += 1;
            if loud(i) {
                hi = i;
            }
        }
        if hi - lo > longest {
            continue;
        }
        let r = lo.saturating_sub(4)..(hi + 5).min(x.len());
        match out.last_mut() {
            Some(l) if l.end >= r.start => l.end = l.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

/// Rebuilds the clicks' upper band and leaves the voice below 800 Hz as it was.
/// `strength` below 0.5 mixes the click back in. Above, it reaches further in quiet places.
pub fn repair_clicks(x: &mut [f32], sr: u32, clicks: &[Range<usize>], strength: f32) {
    if clicks.is_empty() {
        return;
    }
    let (amount, extra) = halves(strength);
    let half = (sr as usize / 400) as isize;
    let fc = 800.0 / sr as f32;
    let kernel: Vec<f32> = (-half..=half)
        .map(|i| {
            let t = std::f32::consts::PI * i as f32;
            let sinc = if i == 0 { 2.0 * fc } else { (2.0 * fc * t).sin() / t };
            sinc * (t / (2.0 * half as f32)).cos().powi(2)
        })
        .collect();
    let src: &[f32] = x;
    let high: Vec<f32> = (0..src.len() as isize)
        .into_par_iter()
        .with_min_len(4096)
        .map(|i| {
            let low: f32 = kernel
                .iter()
                .enumerate()
                .filter_map(|(k, w)| Some(w * src.get(usize::try_from(i + k as isize - half).ok()?)?))
                .sum();
            src[i as usize] - low
        })
        .collect();
    let mut fixed = high.clone();
    interpolate(&mut fixed, clicks);
    for c in clicks {
        for t in c.clone() {
            x[t] += amount * (fixed[t] - high[t]);
        }
    }
    soften_bounces(x, sr, clicks, amount, 0.0);
    if extra > 0.0 {
        // A second pass, so a word within the longer reach cannot undo the first.
        soften_bounces(x, sr, clicks, 1.0, extra);
    }
}

/// A mouse button or a tongue hits more than once. Turns short hits above 800 Hz
/// around each click down to the level of the sound on either side. Works only where
/// both sides are quiet: next to speech the pitch pulses look like bounces.
/// `extra` (0..1) goes lower in pitch, takes longer sounds, and goes up to 6 dB under the surroundings.
fn soften_bounces(x: &mut [f32], sr: u32, clicks: &[Range<usize>], amount: f32, extra: f32) {
    let between = |a: f32, b: f32| a + (b - a) * extra;
    let n = (sr as usize / 250).next_power_of_two();
    let hop = n / 4;
    let ms = sr as usize / 1000;
    let window = sqrt_hann(n);
    let mut planner = RealFftPlanner::<f32>::new();
    let (fwd, inv) = (planner.plan_fft_forward(n), planner.plan_fft_inverse(n));
    let bins = n / 2 + 1;
    let first = (between(800.0, 250.0) * n as f32 / sr as f32).ceil() as usize;
    let upper = (2500.0 * n as f32 / sr as f32).ceil() as usize;
    if upper + 4 > bins {
        return;
    }
    // Clicks closer than their reach form one cluster.
    let mut areas: Vec<Range<usize>> = vec![];
    for c in clicks {
        let a = c.start.saturating_sub(15 * ms)..c.end + between(60.0, 90.0) as usize * ms;
        match areas.last_mut() {
            Some(l) if a.start <= l.end => l.end = l.end.max(a.end),
            _ => areas.push(a),
        }
    }
    let src = x.to_vec();
    // Level of speech: the loud tenth of the file, on the scale of the spectra below.
    let blocks: Vec<f32> = src.chunks_exact(n).map(|c| c.iter().map(|v| v * v).sum()).collect();
    let speech = percentile(&blocks, 0.9) * n as f32 / 4.0;
    for a in areas {
        let around = 100 * ms;
        let a = a.start..a.end.min(x.len());
        let from = a.start.saturating_sub(around);
        let until = (a.end + around).min(x.len());
        if until < from + n + hop {
            continue;
        }
        let frames = (until - from - n) / hop;
        let mut spec: Vec<_> = (0..frames)
            .map(|f| {
                let mut buf: Vec<f32> = src[from + f * hop..][..n].iter().zip(&window).map(|(v, w)| v * w).collect();
                let mut out = fwd.make_output_vec();
                fwd.process(&mut buf, &mut out).unwrap();
                out
            })
            .collect();
        let (lo, hi) = ((a.start - from) / hop, ((a.end - from) / hop).min(frames));
        // Frames on either side that do not overlap the area. A file edge can leave one side.
        let sides: Vec<Range<usize>> =
            [0..lo.saturating_sub(n / hop), hi..frames].into_iter().filter(|r| r.len() > 8).collect();
        let level = |r: &Range<usize>| {
            let all: Vec<f32> = spec[r.clone()].iter().map(|s| s[1..].iter().map(|c| c.norm_sqr()).sum()).collect();
            percentile(&all, 0.8)
        };
        // 15 dB below speech, 10 dB at full strength.
        if sides.is_empty() || sides.iter().any(|r| level(r) > between(0.032, 0.1) * speech) {
            continue;
        }
        // The louder side counts, so a word that starts here keeps its onset.
        let side = |r: &Range<usize>, b: usize| {
            percentile(&spec[r.clone()].iter().map(|s| s[b].norm_sqr()).collect::<Vec<_>>(), 0.6)
        };
        let raw: Vec<f32> =
            (0..bins).map(|b| sides.iter().map(|r| side(r, b)).fold(0.0, f32::max)).collect();
        let usual: Vec<f32> = (0..bins)
            .map(|b| {
                let r = b.saturating_sub(2)..(b + 3).min(bins);
                raw[r.clone()].iter().sum::<f32>() / r.len() as f32
            })
            .collect();
        // Where a hit is taken down to.
        let target: Vec<f32> = usual.iter().map(|u| u * between(1.0, 0.25)).collect();
        let reference: f32 = usual[upper..].iter().sum();
        let hit: Vec<bool> = (0..frames)
            .map(|f| (lo..hi).contains(&f) && spec[f][upper..].iter().map(|c| c.norm_sqr()).sum::<f32>() > 2.5 * reference)
            .collect();
        let mut f = lo;
        let mut changed = vec![false; frames];
        while f < hi {
            let end = (f..hi).find(|&i| !hit[i]).unwrap_or(hi);
            // A longer sound is taken for a consonant, at full strength from 90 ms. The frame itself adds its length.
            if end > f && (end - f) * hop < between(12.0, 90.0) as usize * ms + n {
                for i in f.saturating_sub(1).max(lo)..(end + 1).min(hi) {
                    changed[i] = true;
                    for (c, u) in spec[i].iter_mut().zip(&target).skip(first) {
                        let p = c.norm_sqr();
                        if p > *u {
                            *c *= 1.0 - amount * (1.0 - (u / p).sqrt());
                        }
                    }
                }
            }
            f = end.max(f + 1);
        }
        for i in (0..frames).filter(|&i| changed[i]) {
            let at = from + i * hop;
            let mut before = fwd.make_output_vec();
            let mut buf: Vec<f32> = src[at..][..n].iter().zip(&window).map(|(v, w)| v * w).collect();
            fwd.process(&mut buf, &mut before).unwrap();
            before.iter_mut().zip(&spec[i]).for_each(|(b, s)| *b = s - *b);
            before[0].im = 0.0;
            before[bins - 1].im = 0.0;
            inv.process(&mut before, &mut buf).unwrap();
            for (k, v) in buf.iter().enumerate() {
                x[at + k] += v * window[k] / (2.0 * n as f32);
            }
        }
    }
}

/// Least-squares autoregressive interpolation (Janssen et al. 1986).
fn interpolate(x: &mut [f32], clicks: &[Range<usize>]) {
    for c in clicks {
        let n = c.len();
        let ctx = (6 * n).max(1024);
        let (a0, b0) = (c.start.saturating_sub(ctx), (c.end + ctx).min(x.len()));
        if n == 0 || c.start < a0 + ORDER * 4 || b0 < c.end + ORDER * 4 {
            continue;
        }
        // Start from a straight line so the click does not shape the model.
        let (l, r) = (x[c.start - 1], x[c.end]);
        for (i, t) in c.clone().enumerate() {
            x[t] = l + (r - l) * (i + 1) as f32 / (n + 1) as f32;
        }
        for _ in 0..2 {
            let a = lpc(&x[a0..b0]);
            let bb: Vec<f64> = (0..=ORDER)
                .map(|l| (0..=ORDER - l).map(|j| a[j] * a[j + l]).sum())
                .collect();
            let at = |d: usize| if d <= ORDER { bb[d] } else { 0.0 };
            let mut m = vec![0f64; n * n];
            let mut rhs = vec![0f64; n];
            for i in 0..n {
                for j in 0..n {
                    m[i * n + j] = at(i.abs_diff(j));
                }
                m[i * n + i] *= 1.0 + 1e-9;
                let t = c.start + i;
                for k in t - ORDER..=(t + ORDER).min(x.len() - 1) {
                    if !c.contains(&k) {
                        rhs[i] -= at(k.abs_diff(t)) * x[k] as f64;
                    }
                }
            }
            if !solve_banded(&mut m, &mut rhs, n) {
                break;
            }
            for (i, v) in rhs.iter().enumerate() {
                x[c.start + i] = *v as f32;
            }
        }
    }
}

/// In-place Cholesky solve of a symmetric system with bandwidth `ORDER`.
fn solve_banded(m: &mut [f64], b: &mut [f64], n: usize) -> bool {
    for j in 0..n {
        let k0 = j.saturating_sub(ORDER);
        let d = m[j * n + j] - (k0..j).map(|k| m[j * n + k].powi(2)).sum::<f64>();
        if d <= 0.0 || !d.is_finite() {
            return false;
        }
        let d = d.sqrt();
        m[j * n + j] = d;
        for i in j + 1..(j + ORDER + 1).min(n) {
            let s: f64 = (i.saturating_sub(ORDER)..j).map(|k| m[i * n + k] * m[j * n + k]).sum();
            m[i * n + j] = (m[i * n + j] - s) / d;
        }
    }
    for i in 0..n {
        let s: f64 = (i.saturating_sub(ORDER)..i).map(|k| m[i * n + k] * b[k]).sum();
        b[i] = (b[i] - s) / m[i * n + i];
    }
    for i in (0..n).rev() {
        let s: f64 = (i + 1..(i + ORDER + 1).min(n)).map(|k| m[k * n + i] * b[k]).sum();
        b[i] = (b[i] - s) / m[i * n + i];
    }
    true
}
