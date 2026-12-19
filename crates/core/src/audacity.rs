//! Noise reduction as Audacity 3.7 does it, with its default settings: a bin
//! passes when 3 of 5 frames lie clear of the noise, the gain leads each passing
//! bin by 20 ms and trails it by 100 ms, and is averaged over 13 bins.
use crate::analysis::quiet_floor;
use crate::denoise::lasting;
use crate::stft::{frame_len, Stft};
use rayon::prelude::*;
use std::ops::Range;

const SENSITIVITY: f32 = 6.0;
const ATTACK_S: f32 = 0.02;
const RELEASE_S: f32 = 0.1;
const SMOOTHING: usize = 6;

/// Without a pause long enough to measure, the quietest moments give the noise.
pub fn reduce(ch: &mut [Vec<f32>], sr: u32, amount_db: f32, pauses: &[Range<usize>]) {
    let stft = Stft::hann(frame_len(sr));
    let mut specs: Vec<_> = ch.iter().map(|c| stft.forward(c)).collect();
    let (bins, frames) = (specs[0].bins, specs[0].frames);
    let k = 1.0 / specs.len() as f32;
    let mut power = vec![0f32; specs[0].data.len()];
    for sp in &specs {
        power.par_iter_mut().zip(&sp.data).for_each(|(p, c)| *p += c.norm_sqr() * k);
    }
    let Some(noise) = profile(&power, bins, &stft, pauses).or_else(|| quiet_floor(&power, bins)) else { return };

    let floor = 10f32.powf(-amount_db / 20.0);
    let step = |s: f32| floor.powf(1.0 / (1 + (s * sr as f32 / stft.hop as f32) as i32) as f32);
    let (lead, trail) = (step(ATTACK_S), step(RELEASE_S));
    let mut gain = vec![floor; power.len()];
    gain.par_chunks_mut(bins).enumerate().for_each_init(
        || vec![0f32; bins],
        |held, (f, g)| {
            lasting(&power, bins, f, held);
            for k in 0..bins {
                if held[k] > SENSITIVITY * std::f32::consts::LN_10 * noise[k] {
                    g[k] = 1.0;
                }
            }
        },
    );
    for f in (0..frames - 1).rev() {
        let (now, next) = gain[f * bins..].split_at_mut(bins);
        now.iter_mut().zip(next).for_each(|(a, b)| *a = a.max(*b * lead));
    }
    for f in 1..frames {
        let (last, now) = gain[(f - 1) * bins..].split_at_mut(bins);
        now.iter_mut().zip(last).for_each(|(a, b)| *a = a.max(*b * trail));
    }
    gain.par_chunks_mut(bins).for_each_init(
        || vec![0f32; bins],
        |logs, g| {
            logs.iter_mut().zip(g.iter()).for_each(|(l, g)| *l = g.ln());
            for k in 0..bins {
                let r = k.saturating_sub(SMOOTHING)..(k + SMOOTHING + 1).min(bins);
                g[k] = (logs[r.clone()].iter().sum::<f32>() / r.len() as f32).exp();
            }
        },
    );
    for (c, sp) in ch.iter_mut().zip(&mut specs) {
        sp.data.par_iter_mut().zip(&gain).for_each(|(c, g)| *c *= *g);
        *c = stft.inverse(sp, c.len());
    }
}

/// Mean power of the frames that lie inside a pause.
fn profile(power: &[f32], bins: usize, stft: &Stft, pauses: &[Range<usize>]) -> Option<Vec<f32>> {
    let (mut sum, mut n) = (vec![0f32; bins], 0);
    for p in pauses {
        let first = (p.start + stft.pad()).div_ceil(stft.hop);
        let end = (p.end + stft.pad()).saturating_sub(stft.n) / stft.hop;
        for row in power.chunks(bins).take(end + 1).skip(first) {
            sum.iter_mut().zip(row).for_each(|(s, p)| *s += p);
            n += 1;
        }
    }
    (n > 0).then(|| sum.iter().map(|s| s / n as f32).collect())
}
