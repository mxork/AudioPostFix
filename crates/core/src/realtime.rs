//! Streaming chain for live use: high-pass, noise and reverb suppression,
//! de-esser. Latency equals the FFT size. The batch dereverberation filter
//! needs the whole file, so only the decay-model suppression runs here.
use crate::denoise::{Suppressor, SuppressorParams};
use crate::filters::{Biquad, DeEsser};
use crate::stft::{sqrt_hann, C32};
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::Arc;

pub const FFT_SIZES: [usize; 4] = [512, 1024, 2048, 4096];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RealtimeParams {
    pub highpass_hz: f32,
    pub highpass_slope: u32,
    /// Noise reduction in dB, 0 for off.
    pub denoise_db: f32,
    /// Reverb reduction in dB, 0 for off.
    pub deverb_db: f32,
    pub t60: f32,
    /// 0..1
    pub deess: f32,
}

impl Default for RealtimeParams {
    fn default() -> Self {
        Self { highpass_hz: 80.0, highpass_slope: 24, denoise_db: 15.0, deverb_db: 8.0, t60: 0.5, deess: 0.3 }
    }
}

/// A noise profile tied to the FFT size and sample rate it was measured at.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profile {
    pub sample_rate: f32,
    pub power: Vec<f32>,
}

impl Profile {
    /// Converts to another FFT size. Noise power per bin grows with the size.
    fn write_to(&self, out: &mut [f32], sample_rate: f32) {
        let (a, b) = (self.power.len() - 1, out.len() - 1);
        let k = b as f32 / a as f32;
        for (i, o) in out.iter_mut().enumerate() {
            let pos = (i as f32 * a as f32 / b as f32 * sample_rate / self.sample_rate).min(a as f32);
            let j = (pos as usize).min(a - 1);
            let t = pos - j as f32;
            *o = (self.power[j] * (1.0 - t) + self.power[j + 1] * t) * k;
        }
    }
}

struct Channel {
    hp: [Biquad; 4],
    deess: DeEsser,
    /// Last `n` input samples, oldest first.
    input: Vec<f32>,
    ola: Vec<f32>,
    spec: Vec<C32>,
}

pub struct Realtime {
    sr: f32,
    n: usize,
    hop: usize,
    pos: usize,
    params: RealtimeParams,
    sections: usize,
    ch: Vec<Channel>,
    sup: Suppressor,
    window: Vec<f32>,
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
    buf: Vec<f32>,
    scratch_f: Vec<C32>,
    scratch_i: Vec<C32>,
    power: Vec<f32>,
    gains: Vec<f32>,
    learning: Option<u32>,
    learned: Vec<f32>,
}

impl Realtime {
    pub fn new(sample_rate: f32, channels: usize, n: usize, params: RealtimeParams) -> Self {
        let mut p = RealFftPlanner::new();
        let (fwd, inv) = (p.plan_fft_forward(n), p.plan_fft_inverse(n));
        let hop = n / 4;
        let bins = n / 2 + 1;
        let sr = sample_rate as f64;
        let mut s = Self {
            sr: sample_rate,
            n,
            hop,
            pos: 0,
            params,
            sections: 0,
            ch: (0..channels)
                .map(|_| Channel {
                    hp: [Biquad::highpass(sr, 80.0, 0.707); 4],
                    deess: DeEsser::new(sr, params.deess),
                    input: vec![0.0; n],
                    ola: vec![0.0; n],
                    spec: vec![C32::default(); bins],
                })
                .collect(),
            sup: Suppressor::new(
                bins,
                hop as f32 / sample_rate,
                SuppressorParams { noise_db: 0.0, reverb_db: 0.0, reverb_feed: 0.35 },
            ),
            window: sqrt_hann(n),
            buf: vec![0.0; n],
            scratch_f: fwd.make_scratch_vec(),
            scratch_i: inv.make_scratch_vec(),
            fwd,
            inv,
            power: vec![0.0; bins],
            gains: vec![1.0; bins],
            learning: None,
            learned: vec![0.0; bins],
        };
        s.apply(params, true);
        s
    }

    pub fn latency(&self) -> usize {
        self.n
    }

    /// Clears all audio history. Keeps parameters and the noise profile.
    pub fn reset(&mut self) {
        self.pos = 0;
        self.learning = None;
        self.sup.reset();
        for c in &mut self.ch {
            c.hp.iter_mut().for_each(Biquad::reset);
            c.deess.reset();
            c.input.fill(0.0);
            c.ola.fill(0.0);
        }
    }

    pub fn set_params(&mut self, p: RealtimeParams) {
        if p != self.params {
            self.apply(p, false);
        }
    }

    fn apply(&mut self, p: RealtimeParams, force: bool) {
        let old = self.params;
        if force || (p.highpass_hz, p.highpass_slope) != (old.highpass_hz, old.highpass_slope) {
            self.sections = (p.highpass_slope / 12).min(4) as usize;
            let order = 4 * self.sections.max(1);
            for i in 0..self.sections {
                let a = std::f64::consts::PI * (2 * i + 1) as f64 / order as f64;
                let q = 1.0 / (2.0 * a.cos());
                let f = Biquad::highpass(self.sr as f64, p.highpass_hz as f64, q);
                self.ch.iter_mut().for_each(|c| c.hp[i].retune(&f));
            }
        }
        self.sup.params.noise_db = p.denoise_db;
        self.sup.params.reverb_db = p.deverb_db;
        if force || p.t60 != old.t60 {
            self.sup.set_t60(|_| p.t60);
        }
        self.ch.iter_mut().for_each(|c| c.deess.set_amount(p.deess));
        self.params = p;
    }

    /// Averages everything heard until `finish_learning`. Feed it room tone.
    pub fn start_learning(&mut self) {
        self.learned.fill(0.0);
        self.learning = Some(0);
    }

    /// Copies the measured profile into `out`. Returns false when no frame was heard.
    pub fn finish_learning(&mut self, out: &mut Profile) -> bool {
        let Some(n @ 1..) = self.learning.take() else { return false };
        out.sample_rate = self.sr;
        out.power.clear();
        out.power.extend(self.learned.iter().map(|v| v / n as f32));
        self.set_profile(Some(out));
        true
    }

    pub fn set_profile(&mut self, p: Option<&Profile>) {
        match p.filter(|p| p.power.len() > 1 && p.sample_rate > 0.0) {
            Some(p) => {
                p.write_to(&mut self.gains, self.sr);
                self.sup.set_profile(Some(&self.gains));
            }
            None => self.sup.set_profile(None),
        }
    }

    /// Processes one sample per channel in place. Does not allocate.
    #[inline]
    pub fn tick(&mut self, frame: &mut [f32]) {
        let at = self.n - self.hop + self.pos;
        for (c, s) in self.ch.iter_mut().zip(frame.iter_mut()) {
            let mut x = if s.is_finite() { *s } else { 0.0 };
            for f in &mut c.hp[..self.sections] {
                x = f.tick(x);
            }
            c.input[at] = x;
            let y = c.ola[self.pos];
            *s = if self.params.deess > 0.0 { c.deess.tick(y) } else { y };
        }
        self.pos += 1;
        if self.pos == self.hop {
            self.pos = 0;
            self.transform();
        }
    }

    fn transform(&mut self) {
        self.power.fill(0.0);
        let k = 1.0 / self.ch.len() as f32;
        for c in &mut self.ch {
            for i in 0..self.n {
                self.buf[i] = c.input[i] * self.window[i];
            }
            self.fwd.process_with_scratch(&mut self.buf, &mut c.spec, &mut self.scratch_f).unwrap();
            self.power.iter_mut().zip(&c.spec).for_each(|(p, s)| *p += s.norm_sqr() * k);
        }
        if let Some(n) = &mut self.learning {
            *n += 1;
            self.learned.iter_mut().zip(&self.power).for_each(|(a, p)| *a += p);
        }
        // Channels share one gain so the stereo image stays put.
        self.sup.gains(&self.power, &mut self.gains);
        let scale = 0.5 / self.n as f32;
        for c in &mut self.ch {
            c.spec.iter_mut().zip(&self.gains).for_each(|(s, g)| *s *= *g);
            let last = c.spec.len() - 1;
            c.spec[0].im = 0.0;
            c.spec[last].im = 0.0;
            self.inv.process_with_scratch(&mut c.spec, &mut self.buf, &mut self.scratch_i).unwrap();
            c.ola.copy_within(self.hop.., 0);
            c.ola[self.n - self.hop..].fill(0.0);
            for i in 0..self.n {
                c.ola[i] += self.buf[i] * self.window[i] * scale;
            }
            c.input.copy_within(self.hop.., 0);
        }
    }
}
