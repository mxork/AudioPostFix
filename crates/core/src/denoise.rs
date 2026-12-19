//! Spectral gain shared by the file and real-time paths: OMLSA speech-presence
//! weighting over a log-spectral-amplitude estimator, against the sum of the
//! noise floor and the predicted late reverberation.
use crate::analysis::db;
use std::collections::VecDeque;

/// Median of each bin over the 5 frames around frame `f`.
pub fn lasting(power: &[f32], bins: usize, f: usize, out: &mut [f32]) {
    let last = power.len() / bins - 1;
    let row = |d: isize| &power[(f as isize + d).clamp(0, last as isize) as usize * bins..][..bins];
    let r = [row(-2), row(-1), row(0), row(1), row(2)];
    for (k, o) in out.iter_mut().enumerate() {
        let (a, b) = (r[0][k].min(r[1][k]), r[0][k].max(r[1][k]));
        let (c, d) = (r[3][k].min(r[4][k]), r[3][k].max(r[4][k]));
        // The least and the greatest of the four cannot be the median.
        let (lo, hi, e) = (a.max(c), b.min(d), r[2][k]);
        *o = lo.min(hi).max(lo.max(hi).min(e));
    }
}

/// How the noise gain is kept from fluttering. All are kept for comparison.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DenoiseStyle {
    /// The bare gain of each bin.
    Original,
    /// Averaged over neighbouring bins where little passes.
    Frequency,
    /// The same, with 40 ms attack in noise and 50 ms release.
    #[default]
    Handrolled,
    /// The same with 25 ms release, and bins open only for sounds that last.
    Strict,
    /// Audacity's noise reduction. Live use falls back to `Strict`.
    Audacity,
}

#[derive(Clone, Copy, Debug)]
pub struct SuppressorParams {
    /// Most attenuation applied to noise, in dB.
    pub noise_db: f32,
    /// Most attenuation applied to late reverberation, in dB. 0 disables it.
    pub reverb_db: f32,
    /// Share of each frame's energy assumed to feed the reverberant tail, 0..1.
    pub reverb_feed: f32,
}

pub struct Suppressor {
    bins: usize,
    hop_s: f32,
    pub params: SuppressorParams,
    pub style: DenoiseStyle,
    profile: Vec<f32>,
    has_profile: bool,
    noise: Vec<f32>,
    started: bool,
    spp_avg: Vec<f32>,
    prev_clean: Vec<f32>,
    xi: Vec<f32>,
    zeta: Vec<f32>,
    cum: Vec<f32>,
    /// Running sums over frequency of the power that passes and of the log gain.
    passed: Vec<f32>,
    logs: Vec<f32>,
    /// Log gain of the last frame.
    held: Vec<f32>,
    /// Power decay per frame, per bin.
    decay: Vec<f32>,
    tail: Vec<f32>,
    tail_hist: VecDeque<Vec<f32>>,
}

/// Late reverberation starts this long after the direct sound.
const LATE_S: f32 = 0.05;

impl Suppressor {
    pub fn new(bins: usize, hop_s: f32, params: SuppressorParams) -> Self {
        let lag = (LATE_S / hop_s).round().max(1.0) as usize;
        Self {
            bins,
            hop_s,
            params,
            style: DenoiseStyle::default(),
            profile: vec![0.0; bins],
            has_profile: false,
            noise: vec![1e-12; bins],
            started: false,
            spp_avg: vec![0.5; bins],
            prev_clean: vec![0.0; bins],
            xi: vec![0.0; bins],
            zeta: vec![0.0; bins],
            cum: vec![0.0; bins + 1],
            passed: vec![0.0; bins + 1],
            logs: vec![0.0; bins + 1],
            held: vec![0.0; bins],
            decay: vec![0.0; bins],
            tail: vec![0.0; bins],
            tail_hist: (0..lag).map(|_| vec![0.0; bins]).collect(),
        }
    }

    /// Mean noise power per bin. Tracking then stays within 6 dB of it.
    pub fn set_profile(&mut self, p: Option<&[f32]>) {
        self.has_profile = p.is_some();
        if let Some(p) = p {
            self.noise.copy_from_slice(p);
            self.profile.copy_from_slice(p);
            self.started = true;
        }
    }

    /// Moves to a profile measured elsewhere in the recording and keeps tracking.
    pub fn follow_profile(&mut self, p: &[f32]) {
        if !self.has_profile {
            return self.set_profile(Some(p));
        }
        for k in 0..self.bins {
            self.noise[k] *= p[k] / self.profile[k].max(1e-12);
            self.profile[k] = p[k];
        }
    }

    /// Forgets the signal heard so far. Keeps the profile and parameters.
    pub fn reset(&mut self) {
        self.started = self.has_profile;
        self.noise.copy_from_slice(&self.profile);
        self.spp_avg.fill(0.5);
        for v in [&mut self.prev_clean, &mut self.xi, &mut self.zeta, &mut self.tail, &mut self.held] {
            v.fill(0.0);
        }
        self.tail_hist.iter_mut().for_each(|h| h.fill(0.0));
    }

    /// Reverberation time per bin, in seconds. 0 means no tail.
    pub fn set_t60(&mut self, t60: impl Fn(usize) -> f32) {
        for (k, d) in self.decay.iter_mut().enumerate() {
            let t = t60(k);
            *d = if t > 0.0 { 10f32.powf(-6.0 * self.hop_s / t) } else { 0.0 };
        }
    }

    pub fn noise(&self) -> &[f32] {
        &self.noise
    }

    /// Turns one frame of bin powers into gains.
    pub fn gains(&mut self, power: &[f32], out: &mut [f32]) {
        self.gains_if_lasting(power, None, out);
    }

    /// `lasting` is the power each bin holds in 3 of the 5 frames around this one,
    /// see `lasting`. A bin opens only where that stands clear of the noise, which
    /// keeps out short remains. It looks 2 frames ahead, so live use goes without.
    pub fn gains_if_lasting(&mut self, power: &[f32], lasting: Option<&[f32]>, out: &mut [f32]) {
        let n = self.bins;
        if !self.started {
            // Digital silence would pin the estimate at zero.
            if power.iter().sum::<f32>() < 1e-9 {
                out.fill(1.0);
                return;
            }
            self.noise.copy_from_slice(power);
            self.started = true;
        }
        self.track_noise(power);
        self.predict_tail(power);

        let floor_n = 10f32.powf(-self.params.noise_db / 20.0);
        let floor_r = 10f32.powf(-self.params.reverb_db / 20.0);
        let late = self.tail_hist.front().unwrap();
        // Decision-directed smoothing of 0.98 at an 8 ms hop.
        let alpha = 0.98f32.powf(self.hop_s / 0.008);

        self.cum[0] = 0.0;
        for k in 0..n {
            let lam = self.noise[k] + late[k] + 1e-12;
            let gamma = (power[k] / lam).min(1e3);
            self.xi[k] =
                (alpha * self.prev_clean[k] / lam + (1.0 - alpha) * (gamma - 1.0).max(0.0))
                    .clamp(1e-3, 1e4);
            self.zeta[k] = 0.7 * self.zeta[k] + 0.3 * self.xi[k];
            self.cum[k + 1] = self.cum[k] + self.zeta[k];
        }
        for k in 0..n {
            let lam = self.noise[k] + late[k] + 1e-12;
            let gamma = (power[k] / lam).min(1e3);
            let xi = self.xi[k];
            // Prior speech presence from the SNR of the neighbourhood.
            let (lo, hi) = (k.saturating_sub(3), (k + 4).min(n));
            let z = (self.cum[hi] - self.cum[lo]).max(0.0) / (hi - lo) as f32;
            let prior = ((10.0 * z.max(1e-6).log10() + 10.0) / 8.0).clamp(0.02, 0.98);
            let v = (gamma * xi / (1.0 + xi)).clamp(1e-4, 500.0);
            let p = 1.0 / (1.0 + (1.0 - prior) / prior * (1.0 + xi) * (-v).exp());
            let g_speech = (xi / (1.0 + xi) * (0.5 * expint(v)).exp()).min(1.0);
            let floor = (self.noise[k] * floor_n + late[k] * floor_r + 1e-12) / lam;
            let g = (g_speech.max(1e-3).powf(p) * floor.powf(1.0 - p)).max(floor);
            self.prev_clean[k] = g_speech * g_speech * power[k];
            out[k] = match lasting {
                Some(l) => {
                    // Shut below 6 dB over the noise, free above 10 dB.
                    let open = ((db(l[k] / lam) - 6.0) / 4.0).clamp(0.0, 1.0);
                    g.powf(open) * floor.powf(1.0 - open)
                }
                None => g,
            };
        }
        if self.style != DenoiseStyle::Original {
            self.smooth(power, out);
        }
    }

    /// Single bins that open in noise sound like voices in the next room. Where
    /// little of the sound around a bin passes, its gain is averaged with its
    /// neighbours. Speech passes and keeps its sharp gain. After Esch and Vary (2009).
    /// Over time the gain opens at once for speech and slowly for noise, and closes slowly.
    fn smooth(&mut self, power: &[f32], gain: &mut [f32]) {
        const SPEECH: f32 = 0.6;
        const WIDTH: f32 = 0.2;
        let (attack_s, release_s) = match self.style {
            DenoiseStyle::Original | DenoiseStyle::Frequency => (0.0, 0.0),
            DenoiseStyle::Handrolled => (0.04, 0.05),
            DenoiseStyle::Strict | DenoiseStyle::Audacity => (0.04, 0.025),
        };
        // 0 for a time of 0.
        let hop_s = self.hop_s;
        let keep_over = |s: f32| if s > 0.0 { (-hop_s / s).exp() } else { 0.0 };
        let release = keep_over(release_s);
        let n = self.bins;
        let late = self.tail_hist.front().unwrap();
        self.cum[0] = 0.0;
        for k in 0..n {
            // Relative to the floor, so that rumble does not decide for the rest.
            let snr = power[k] / (self.noise[k] + late[k] + 1e-12);
            self.cum[k + 1] = self.cum[k] + snr;
            self.passed[k + 1] = self.passed[k] + snr * gain[k] * gain[k];
            self.logs[k + 1] = self.logs[k] + gain[k].max(1e-6).ln();
        }
        let around = |k: usize, r: usize| (k.saturating_sub(r), (k + r + 1).min(n));
        for k in 0..n {
            let (lo, hi) = around(k, (k / 4).max(8));
            let share = (self.passed[hi] - self.passed[lo]) / (self.cum[hi] - self.cum[lo] + 1e-12);
            let quiet = (1.0 - share / SPEECH).clamp(0.0, 1.0);
            let (lo, hi) = around(k, (quiet * (WIDTH * k as f32).max(4.0)) as usize);
            let g = if hi - lo > 1 {
                (self.logs[hi] - self.logs[lo]) / (hi - lo) as f32
            } else {
                gain[k].max(1e-6).ln()
            };
            let keep = if g < self.held[k] {
                release
            } else {
                keep_over(attack_s * quiet)
            };
            self.held[k] = keep * self.held[k] + (1.0 - keep) * g;
            gain[k] = self.held[k].exp();
        }
    }

    /// Gerkmann and Hendriks (2012): update the floor by the probability that
    /// each bin holds no speech.
    fn track_noise(&mut self, power: &[f32]) {
        const XI1: f32 = 31.6;
        let tau = if self.has_profile { 0.4 } else { 0.07 };
        let a = (-self.hop_s / tau).exp();
        let a_spp = (-self.hop_s / 0.15).exp();
        for k in 0..self.bins {
            let g = power[k] / (self.noise[k] + 1e-12);
            let mut p = 1.0 / (1.0 + (1.0 + XI1) * (-(g * XI1 / (1.0 + XI1)).min(80.0)).exp());
            self.spp_avg[k] = a_spp * self.spp_avg[k] + (1.0 - a_spp) * p;
            if self.spp_avg[k] > 0.99 {
                p = p.min(0.99);
            }
            let est = p * self.noise[k] + (1.0 - p) * power[k];
            self.noise[k] = a * self.noise[k] + (1.0 - a) * est;
            if self.has_profile {
                let p = self.profile[k];
                self.noise[k] = self.noise[k].clamp(p * 0.25, p * 4.0);
            }
        }
    }

    /// Lebart's exponential-decay model with Habets' direct-path correction.
    fn predict_tail(&mut self, power: &[f32]) {
        let feed = self.params.reverb_feed;
        let on = self.params.reverb_db > 0.0;
        let lag = self.tail_hist.len() as i32;
        let mut slot = self.tail_hist.pop_front().unwrap();
        for k in 0..self.bins {
            let d = if on { self.decay[k] } else { 0.0 };
            let x = (power[k] - self.noise[k]).max(0.0);
            self.tail[k] = d * ((1.0 - feed) * self.tail[k] + feed * x);
            slot[k] = self.tail[k] * d.powi(lag - 1);
        }
        self.tail_hist.push_back(slot);
    }
}

/// Exponential integral E1, Abramowitz and Stegun 5.1.53 and 5.1.56.
fn expint(x: f32) -> f32 {
    if x < 1.0 {
        -x.ln() - 0.577_215_66
            + x * (0.999_991_93
                + x * (-0.249_910_55
                    + x * (0.055_199_68 + x * (-0.009_760_04 + x * 0.001_078_57))))
    } else {
        let n = x * x + 2.334_733 * x + 0.250_621;
        let d = x * x + 3.330_657 * x + 1.681_534;
        n / d * (-x).exp() / x
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn median_of_five() {
        let mut seed = 3u32;
        for _ in 0..500 {
            let v: Vec<f32> = (0..5)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 28) as f32
                })
                .collect();
            let mut s = v.clone();
            s.sort_by(f32::total_cmp);
            let mut m = [0.0];
            super::lasting(&v, 1, 2, &mut m);
            assert_eq!(m[0], s[2], "{v:?}");
        }
    }

    /// A sound of 2 frames stays shut, one of 8 frames opens.
    #[test]
    fn short_remains_stay_shut() {
        let (bins, frames) = (129, 60);
        let p = super::SuppressorParams { noise_db: 15.0, reverb_db: 0.0, reverb_feed: 0.25 };
        let loudest = |long: usize| {
            let mut power = vec![1.0; bins * frames];
            (30..30 + long).for_each(|f| power[f * bins + 60..f * bins + 70].fill(60.0));
            let mut s = super::Suppressor::new(bins, 0.01, p);
            s.set_profile(Some(&vec![1.0; bins]));
            let (mut g, mut l, mut most) = (vec![0.0; bins], vec![0.0; bins], 0f32);
            for (f, row) in power.chunks(bins).enumerate() {
                super::lasting(&power, bins, f, &mut l);
                s.gains_if_lasting(row, Some(&l), &mut g);
                if f >= 30 {
                    most = most.max(g[65]);
                }
            }
            most
        };
        assert!(loudest(2) < 0.2 && loudest(8) > 0.7, "{} {}", loudest(2), loudest(8));
    }

    /// The gains of steady noise must not jump between frames and bins.
    #[test]
    fn leftover_noise_is_even() {
        let (bins, mut seed) = (513, 9u32);
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            -(seed as f32 / u32::MAX as f32).max(1e-9).ln()
        };
        let p = super::SuppressorParams { noise_db: 15.0, reverb_db: 0.0, reverb_feed: 0.25 };
        let mut s = super::Suppressor::new(bins, 0.01, p);
        s.set_profile(Some(&vec![1.0; bins]));
        let (mut g, mut open, mut all) = (vec![0.0; bins], 0, 0);
        for f in 0..400 {
            // 2 dB louder than the profile, as a room drifts.
            let row: Vec<f32> = (0..bins).map(|_| 1.6 * random()).collect();
            s.gains(&row, &mut g);
            if f > 20 {
                open += g[20..].iter().filter(|g| **g > 0.3).count();
                all += bins - 20;
            }
        }
        assert!((open as f32) < 0.002 * all as f32, "{open} of {all}");
        // A harmonic 25 dB above the floor passes whole.
        for _ in 0..20 {
            let row: Vec<f32> = (0..bins).map(|k| if k % 12 < 3 { 300.0 } else { random() }).collect();
            s.gains(&row, &mut g);
        }
        assert!(g[121] > 0.9, "{}", g[121]);
    }

    #[test]
    fn expint_matches_tables() {
        for (x, want) in [(0.1, 1.822924), (1.0, 0.219384), (5.0, 0.001148296)] {
            assert!((super::expint(x) / want - 1.0).abs() < 1e-3, "{x}");
        }
    }
}
