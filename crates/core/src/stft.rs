//! Square-root Hann STFT with 75% overlap, used for analysis and resynthesis.
use rayon::prelude::*;
use realfft::{num_complex::Complex32, ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::Arc;

pub type C32 = Complex32;

/// Periodic sqrt-Hann. Squared and overlapped four times it sums to exactly 2.
pub fn sqrt_hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| (std::f32::consts::PI * i as f32 / n as f32).sin())
        .collect()
}

/// FFT size giving frames of roughly 30 to 45 ms.
pub fn frame_len(sample_rate: u32) -> usize {
    (sample_rate as usize * 30 / 1000).next_power_of_two()
}

pub struct Spec {
    pub bins: usize,
    pub frames: usize,
    /// Frame-major: `data[frame * bins + bin]`.
    pub data: Vec<C32>,
}

pub struct Stft {
    pub n: usize,
    pub hop: usize,
    window: Vec<f32>,
    /// Sum of the overlapped squared windows.
    overlap: f32,
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
}

impl Stft {
    pub fn new(n: usize) -> Self {
        assert!(n.is_multiple_of(4));
        let mut p = RealFftPlanner::new();
        Self {
            n,
            hop: n / 4,
            window: sqrt_hann(n),
            overlap: 2.0,
            fwd: p.plan_fft_forward(n),
            inv: p.plan_fft_inverse(n),
        }
    }

    /// Hann window on the way in and out, which separates tones better.
    pub fn hann(n: usize) -> Self {
        let window = sqrt_hann(n).iter().map(|w| w * w).collect();
        Self { window, overlap: 1.5, ..Self::new(n) }
    }

    /// Frame `f` covers samples starting at `f * hop - pad()`.
    pub fn pad(&self) -> usize {
        self.n - self.hop
    }

    pub fn forward(&self, x: &[f32]) -> Spec {
        let bins = self.n / 2 + 1;
        let frames = (x.len() + self.pad()).div_ceil(self.hop);
        let mut data = vec![C32::default(); frames * bins];
        data.par_chunks_mut(bins).enumerate().for_each_init(
            || (vec![0f32; self.n], self.fwd.make_scratch_vec()),
            |(buf, scratch), (f, out)| {
                let start = (f * self.hop) as isize - self.pad() as isize;
                for (i, b) in buf.iter_mut().enumerate() {
                    let s = start + i as isize;
                    *b = if s >= 0 {
                        x.get(s as usize).copied().unwrap_or(0.0) * self.window[i]
                    } else {
                        0.0
                    };
                }
                self.fwd.process_with_scratch(buf, out, scratch).unwrap();
            },
        );
        Spec { bins, frames, data }
    }

    pub fn inverse(&self, spec: &Spec, len: usize) -> Vec<f32> {
        let mut time = vec![0f32; spec.frames * self.n];
        time.par_chunks_mut(self.n)
            .zip(spec.data.par_chunks(spec.bins))
            .for_each_init(
                || (vec![C32::default(); spec.bins], self.inv.make_scratch_vec()),
                |(tmp, scratch), (out, s)| {
                    tmp.copy_from_slice(s);
                    tmp[0].im = 0.0;
                    tmp[spec.bins - 1].im = 0.0;
                    self.inv.process_with_scratch(tmp, out, scratch).unwrap();
                },
            );
        let mut y = vec![0f32; len];
        let k = 1.0 / (self.overlap * self.n as f32);
        for (f, frame) in time.chunks(self.n).enumerate() {
            let start = (f * self.hop) as isize - self.pad() as isize;
            for (i, v) in frame.iter().enumerate() {
                let s = start + i as isize;
                if s >= 0 && (s as usize) < len {
                    y[s as usize] += v * self.window[i] * k;
                }
            }
        }
        y
    }
}
