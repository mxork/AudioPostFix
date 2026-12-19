//! Offline band-limited resampling.
use rayon::prelude::*;
use std::ops::Range;

pub fn resample(x: &[f32], from: u32, to: u32) -> Vec<f32> {
    resample_range(x, from, to, 0..resampled_len(x.len(), from, to))
}

pub fn resampled_len(len: usize, from: u32, to: u32) -> usize {
    (len as f64 / (from as f64 / to as f64)).round() as usize
}

/// The samples `r` of what `resample` returns, without computing the others.
pub fn resample_range(x: &[f32], from: u32, to: u32, r: Range<usize>) -> Vec<f32> {
    if from == to {
        return x[r].to_vec();
    }
    let step = from as f64 / to as f64;
    let cut = (1.0 / step).min(1.0) * 0.97;
    let half = (48.0 / cut).ceil() as isize;
    r.into_par_iter()
        .with_min_len(4096)
        .map(|i| {
            let t = i as f64 * step;
            let c = t.floor() as isize;
            let mut s = 0.0;
            for j in (c - half + 1).max(0)..=(c + half).min(x.len() as isize - 1) {
                let d = t - j as f64;
                let w = (std::f64::consts::PI * d / (2.0 * half as f64)).cos().powi(2);
                let a = std::f64::consts::PI * d * cut;
                let sinc = if a.abs() < 1e-9 { 1.0 } else { a.sin() / a };
                s += x[j as usize] as f64 * sinc * cut * w;
            }
            s as f32
        })
        .collect()
}
