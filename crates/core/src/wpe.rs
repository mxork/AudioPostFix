//! Weighted prediction error dereverberation (Nakatani et al. 2010), batch form.
//!
//! A room is a fixed linear filter, so each STFT bin's late reverberation can be
//! predicted from its own past. One filter is fitted to the whole block, which
//! is why a file gives a better result than a live stream.
use crate::stft::{Spec, Stft, C32};
use rayon::prelude::*;
use realfft::num_complex::Complex64;

/// Long files are fitted in blocks this long, crossfaded, to bound memory.
const BLOCK_S: usize = 180;
const ITERATIONS: usize = 3;
/// Frames between the predicted frame and the newest regressor. Frames overlap
/// by 75%, so a smaller gap would let the filter whiten the speech itself.
const DELAY: usize = 3;

pub struct WpeParams {
    pub t60: f32,
    /// 1 subtracts the whole prediction.
    pub strength: f32,
}

pub fn dereverb(channels: &mut [Vec<f32>], sr: u32, p: &WpeParams) {
    let len = channels[0].len();
    let block = BLOCK_S * sr as usize;
    let fade = sr as usize;
    if len <= block + block / 2 {
        return dereverb_block(channels, sr, p);
    }
    let mut out: Vec<Vec<f32>> = channels.iter().map(|c| vec![0f32; c.len()]).collect();
    let mut start = 0;
    loop {
        let last = start + block + block / 2 >= len;
        let end = if last { len } else { start + block + fade };
        let mut part: Vec<Vec<f32>> = channels.iter().map(|c| c[start..end].to_vec()).collect();
        dereverb_block(&mut part, sr, p);
        for (o, part) in out.iter_mut().zip(&part) {
            for (i, v) in part.iter().enumerate() {
                let up = if start > 0 { (i as f32 / fade as f32).min(1.0) } else { 1.0 };
                let down = if last { 1.0 } else { ((end - start - i) as f32 / fade as f32).min(1.0) };
                o[start + i] += v * up * down;
            }
        }
        if last {
            break;
        }
        start += block;
    }
    channels.iter_mut().zip(out).for_each(|(c, o)| *c = o);
}

fn dereverb_block(channels: &mut [Vec<f32>], sr: u32, p: &WpeParams) {
    let stft = Stft::new(crate::stft::frame_len(sr));
    let hop_s = stft.hop as f32 / sr as f32;
    let mut specs: Vec<Spec> = channels.iter().map(|c| stft.forward(c)).collect();
    let (bins, frames) = (specs[0].bins, specs[0].frames);

    // Two microphones hear the room twice, so each needs a shorter filter.
    let most = if channels.len() > 1 { 22 } else { 36 };
    let taps = ((p.t60 * 0.5 / hop_s).ceil() as usize).clamp(8, most);
    let delays: Vec<usize> = (DELAY..DELAY + taps).collect();
    // With too little audio the filter would fit the speech and not the room.
    if frames < delays.len() * channels.len() * 5 {
        return;
    }

    let predicted: Vec<Vec<Vec<C32>>> = (0..bins)
        .into_par_iter()
        .map(|k| {
            let x: Vec<Vec<C32>> = specs
                .iter()
                .map(|s| (0..frames).map(|f| s.data[f * bins + k]).collect())
                .collect();
            predict_bin(&x, &delays)
        })
        .collect();
    for (c, spec) in specs.iter_mut().enumerate() {
        spec.data.par_chunks_mut(bins).enumerate().for_each(|(f, row)| {
            for (k, v) in row.iter_mut().enumerate() {
                *v -= predicted[k][c][f] * p.strength;
            }
        });
    }
    for (c, s) in channels.iter_mut().zip(&specs) {
        *c = stft.inverse(s, c.len());
    }
}

/// Predicted late reverberation for one frequency bin, per channel.
fn predict_bin(x: &[Vec<C32>], delays: &[usize]) -> Vec<Vec<C32>> {
    let (nch, frames) = (x.len(), x[0].len());
    let mut pred = vec![vec![C32::default(); frames]; nch];
    let mean = x.iter().flatten().map(|v| v.norm_sqr()).sum::<f32>() / (nch * frames) as f32;
    if mean < 1e-14 {
        return pred;
    }
    // Each regressor is a delayed view of one zero-padded row per channel.
    let pad = *delays.last().unwrap();
    let rows: Vec<(Vec<f32>, Vec<f32>)> = x
        .iter()
        .map(|ch| {
            let zeros = std::iter::repeat_n(0f32, pad);
            (
                zeros.clone().chain(ch.iter().map(|c| c.re)).collect(),
                zeros.chain(ch.iter().map(|c| c.im)).collect(),
            )
        })
        .collect();
    let regs: Vec<(&[f32], &[f32])> = rows
        .iter()
        .flat_map(|(re, im)| {
            delays.iter().map(move |d| (&re[pad - d..][..frames], &im[pad - d..][..frames]))
        })
        .collect();
    let m = regs.len();
    let mut w = vec![0f32; frames];

    for _ in 0..ITERATIONS {
        let pow: Vec<f32> = (0..frames)
            .map(|f| (0..nch).map(|c| (x[c][f] - pred[c][f]).norm_sqr()).sum::<f32>() / nch as f32)
            .collect();
        for f in 0..frames {
            let (a, b) = (f.saturating_sub(1), (f + 2).min(frames));
            let p = pow[a..b].iter().sum::<f32>() / (b - a) as f32;
            w[f] = mean / p.max(mean * 1e-3);
        }
        let mut r = vec![Complex64::default(); m * m];
        let mut rhs = vec![vec![Complex64::default(); m]; nch];
        let (mut wr, mut wi) = ([0f32; SPAN], [0f32; SPAN]);
        // Short spans keep every regressor in cache while all pairs are formed.
        for s in (0..frames).step_by(SPAN) {
            let e = (s + SPAN).min(frames);
            let n = e - s;
            for i in 0..m {
                for l in 0..n {
                    wr[l] = regs[i].0[s + l] * w[s + l];
                    wi[l] = regs[i].1[s + l] * w[s + l];
                }
                // Lower triangle of r[i][j] = sum w * conj(reg_i) * reg_j
                for j in 0..=i {
                    r[i * m + j] += cdot(&wr[..n], &wi[..n], &regs[j].0[s..e], &regs[j].1[s..e]);
                }
                for c in 0..nch {
                    let row = &rows[c];
                    rhs[c][i] += cdot(&wr[..n], &wi[..n], &row.0[pad + s..pad + e], &row.1[pad + s..pad + e]);
                }
            }
        }
        let load = (0..m).map(|i| r[i * m + i].re).sum::<f64>() / m as f64 * 1e-4 + 1e-30;
        (0..m).for_each(|i| r[i * m + i].re += load);
        if !cholesky(&mut r, m) {
            break;
        }
        for c in 0..nch {
            cholesky_solve(&r, m, &mut rhs[c]);
            pred[c].fill(C32::default());
            for (i, (re, im)) in regs.iter().enumerate() {
                let g = C32::new(rhs[c][i].re as f32, rhs[c][i].im as f32);
                for ((p, re), im) in pred[c].iter_mut().zip(*re).zip(*im) {
                    p.re += g.re * re - g.im * im;
                    p.im += g.re * im + g.im * re;
                }
            }
        }
    }
    // The prediction must never add energy to a frame.
    for c in 0..nch {
        for f in 0..frames {
            let (p, v) = (pred[c][f], x[c][f]);
            if (v - p).norm_sqr() > v.norm_sqr() {
                let s = (v.norm() / p.norm().max(1e-20)).min(1.0);
                pred[c][f] = if (v - p * s).norm_sqr() > v.norm_sqr() { C32::default() } else { p * s };
            }
        }
    }
    pred
}

const SPAN: usize = 256;

/// sum conj(a) * b over at most `SPAN` values.
#[inline]
fn cdot(ar: &[f32], ai: &[f32], br: &[f32], bi: &[f32]) -> Complex64 {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        // SAFETY: both features were just detected.
        return unsafe { cdot_avx2(ar, ai, br, bi) };
    }
    cdot_lanes(ar, ai, br, bi)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn cdot_avx2(ar: &[f32], ai: &[f32], br: &[f32], bi: &[f32]) -> Complex64 {
    cdot_lanes(ar, ai, br, bi)
}

#[inline(always)]
fn cdot_lanes(ar: &[f32], ai: &[f32], br: &[f32], bi: &[f32]) -> Complex64 {
    const L: usize = 16;
    let n = ar.len();
    let (ai, br, bi) = (&ai[..n], &br[..n], &bi[..n]);
    let (mut sr, mut si) = ([0f32; L], [0f32; L]);
    let whole = n / L * L;
    for i in (0..whole).step_by(L) {
        let (ar, ai): (&[f32; L], &[f32; L]) =
            (ar[i..i + L].try_into().unwrap(), ai[i..i + L].try_into().unwrap());
        let (br, bi): (&[f32; L], &[f32; L]) =
            (br[i..i + L].try_into().unwrap(), bi[i..i + L].try_into().unwrap());
        for l in 0..L {
            sr[l] += ar[l] * br[l] + ai[l] * bi[l];
            si[l] += ar[l] * bi[l] - ai[l] * br[l];
        }
    }
    for i in whole..n {
        sr[0] += ar[i] * br[i] + ai[i] * bi[i];
        si[0] += ar[i] * bi[i] - ai[i] * br[i];
    }
    Complex64::new(sr.iter().sum::<f32>() as f64, si.iter().sum::<f32>() as f64)
}

fn cholesky(a: &mut [Complex64], n: usize) -> bool {
    for j in 0..n {
        let d = a[j * n + j].re - (0..j).map(|k| a[j * n + k].norm_sqr()).sum::<f64>();
        if d <= 0.0 || !d.is_finite() {
            return false;
        }
        let d = d.sqrt();
        a[j * n + j] = Complex64::new(d, 0.0);
        for i in j + 1..n {
            let s: Complex64 = (0..j).map(|k| a[i * n + k] * a[j * n + k].conj()).sum();
            a[i * n + j] = (a[i * n + j] - s) / d;
        }
    }
    true
}

fn cholesky_solve(l: &[Complex64], n: usize, b: &mut [Complex64]) {
    for i in 0..n {
        let s: Complex64 = (0..i).map(|k| l[i * n + k] * b[k]).sum();
        b[i] = (b[i] - s) / l[i * n + i].re;
    }
    for i in (0..n).rev() {
        let s: Complex64 = (i + 1..n).map(|k| l[k * n + i].conj() * b[k]).sum();
        b[i] = (b[i] - s) / l[i * n + i].re;
    }
}

/// Removes one discrete echo. The inverse of `1 + h z^-d` is approximated by
/// short filters at d, 2d and 3d, fitted to the whole recording at once. All the
/// terms of that least-squares problem are autocorrelation values of the
/// whitened signal.
pub fn cancel_echo(x: &mut [f32], sr: u32, delay_s: f32) {
    const HALF: usize = 20;
    let d = (delay_s * sr as f32).round() as usize;
    let a = crate::repair::lpc(x);
    let white: Vec<f32> = (0..x.len())
        .map(|i| (0..a.len().min(i + 1)).map(|j| a[j] * x[i - j] as f64).sum::<f64>() as f32)
        .collect();
    let lags: Vec<usize> = (1..=3).flat_map(|k| k * d - HALF..=k * d + HALF).collect();
    let r = autocorrelation(&white, *lags.last().unwrap() + 1);
    let m = lags.len();
    let mut mat = vec![Complex64::default(); m * m];
    for i in 0..m {
        for j in 0..m {
            mat[i * m + j].re = r[lags[i].abs_diff(lags[j])];
        }
        mat[i * m + i].re *= 1.0 + 1e-3;
    }
    let mut h: Vec<Complex64> = lags.iter().map(|&l| Complex64::new(r[l], 0.0)).collect();
    if !cholesky(&mut mat, m) {
        return;
    }
    cholesky_solve(&mat, m, &mut h);
    let src = x.to_vec();
    x.par_iter_mut().enumerate().with_min_len(4096).for_each(|(i, v)| {
        for (l, h) in lags.iter().zip(&h) {
            if i >= *l {
                *v -= h.re as f32 * src[i - l];
            }
        }
    });
}

fn autocorrelation(x: &[f32], lags: usize) -> Vec<f64> {
    let n = (4 * lags).next_power_of_two();
    let mut p = realfft::RealFftPlanner::<f64>::new();
    let (f, inv) = (p.plan_fft_forward(n), p.plan_fft_inverse(n));
    let mut acc = f.make_output_vec();
    let block = n - lags;
    // Correlate each block with itself plus the `lags` samples after it.
    for s in (0..x.len()).step_by(block) {
        let mut a = vec![0f64; n];
        let mut b = vec![0f64; n];
        for i in 0..n.min(x.len() - s) {
            b[i] = x[s + i] as f64;
            if i < block {
                a[i] = b[i];
            }
        }
        let (mut sa, mut sb) = (f.make_output_vec(), f.make_output_vec());
        f.process(&mut a, &mut sa).unwrap();
        f.process(&mut b, &mut sb).unwrap();
        for ((o, a), b) in acc.iter_mut().zip(&sa).zip(&sb) {
            *o += a.conj() * b;
        }
    }
    acc[0].im = 0.0;
    acc[n / 2].im = 0.0;
    let mut r = inv.make_output_vec();
    inv.process(&mut acc, &mut r).unwrap();
    r.truncate(lags);
    r
}
