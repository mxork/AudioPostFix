//! Compression, loudness and true-peak limiting.
use ebur128::{EbuR128, Mode};

/// Integrated loudness in LUFS. `None` when nothing passes the gate.
pub fn loudness(ch: &[Vec<f32>], sr: u32) -> Option<f64> {
    let mut m = EbuR128::new(ch.len() as u32, sr, Mode::I).ok()?;
    let refs: Vec<&[f32]> = ch.iter().map(|c| c.as_slice()).collect();
    m.add_frames_planar_f32(&refs).ok()?;
    m.loudness_global().ok().filter(|l| l.is_finite())
}

pub fn true_peak_db(ch: &[Vec<f32>], sr: u32) -> f64 {
    let Ok(mut m) = EbuR128::new(ch.len() as u32, sr, Mode::TRUE_PEAK) else { return f64::NAN };
    let refs: Vec<&[f32]> = ch.iter().map(|c| c.as_slice()).collect();
    let _ = m.add_frames_planar_f32(&refs);
    let p = (0..ch.len() as u32).filter_map(|c| m.true_peak(c).ok()).fold(0.0, f64::max);
    20.0 * p.max(1e-9).log10()
}

/// Thresholds are in dB under the loud words, so they fit any recording.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Compressor {
    pub ratio: f32,
    pub threshold_db: f32,
    /// Width of the bend around the threshold.
    pub knee_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
}

impl Default for Compressor {
    fn default() -> Self {
        Self { ratio: 2.0, threshold_db: 4.0, knee_db: 6.0, attack_ms: 10.0, release_ms: 100.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Expander {
    /// Most it turns anything down, in dB.
    pub range_db: f32,
    pub ratio: f32,
    /// In dB under the loud words.
    pub threshold_db: f32,
    /// Time to open ahead of a word.
    pub open_ms: f32,
    /// Wait after a word.
    pub hold_ms: f32,
    pub close_ms: f32,
}

impl Default for Expander {
    fn default() -> Self {
        // Soft syllables stay above 24 dB under the loud words.
        Self { range_db: 8.0, ratio: 2.0, threshold_db: 24.0, open_ms: 30.0, hold_ms: 80.0, close_ms: 250.0 }
    }
}

/// Noise this far under the loud words is out of the way, in dB.
const CLEAN_DB: f32 = 40.0;

/// Noise reduction that a recording needs, from the distance between its loud
/// words and its noise in dB. Above 24 dB the voice suffers.
pub fn fitting_denoise_db(voice_over_noise: f32) -> f32 {
    (CLEAN_DB - voice_over_noise).clamp(3.0, 24.0)
}

impl Expander {
    /// Threshold that turns the pauses all the way down and goes no higher, so
    /// soft syllables pass. `denoise_db` is the noise reduction before it.
    pub fn fitting_threshold_db(&self, voice_over_noise: f32, denoise_db: f32) -> f32 {
        // Noise swings about 3 dB over its average.
        let pauses = voice_over_noise + denoise_db - 3.0;
        (pauses - self.range_db / (self.ratio - 1.0).max(0.1)).clamp(18.0, 40.0)
    }
}

/// Turns down what is above the threshold. `speech_db` is the level of the loud words.
pub fn compress(ch: &mut [Vec<f32>], sr: u32, speech_db: f32, p: &Compressor) {
    let per_ms = sr as f32 / 1000.0;
    let atk = (-1.0 / (p.attack_ms.max(0.1) * per_ms)).exp();
    let rel = (-1.0 / (p.release_ms.max(1.0) * per_ms)).exp();
    let threshold = speech_db - p.threshold_db;
    let slope = 1.0 - 1.0 / p.ratio.max(1.0);
    let half = p.knee_db.max(0.0) / 2.0;
    let mut env = 0f32;
    for i in 0..ch[0].len() {
        let v = ch.iter().map(|c| c[i] * c[i]).sum::<f32>() / ch.len() as f32;
        let c = if v > env { atk } else { rel };
        env = c * env + (1.0 - c) * v;
        let red = match crate::analysis::db(env) - threshold {
            o if o <= -half => continue,
            o if o < half => slope * (o + half).powi(2) / (4.0 * half),
            o => slope * o,
        };
        let g = 10f32.powf(-red / 20.0);
        ch.iter_mut().for_each(|c| c[i] *= g);
    }
}

/// Turns down what is below the threshold. The file is known ahead, so the gain
/// is back up before a word starts.
pub fn expand(ch: &mut [Vec<f32>], sr: u32, speech_db: f32, p: &Expander) {
    let (threshold_db, range_db) = (speech_db - p.threshold_db, p.range_db.max(0.0));
    let hop = (sr as usize / 200).max(1);
    let hop_s = hop as f32 / sr as f32;
    let n = ch[0].len().div_ceil(hop);
    let k = 1.0 / ch.len() as f32;
    // Wanted reduction per 5 ms, from the level over 25 ms.
    let power: Vec<f32> = (0..n)
        .map(|f| {
            let r = f * hop..((f + 1) * hop).min(ch[0].len());
            ch.iter().map(|c| c[r.clone()].iter().map(|v| v * v).sum::<f32>()).sum::<f32>() * k / r.len() as f32
        })
        .collect();
    let mut cut: Vec<f32> = (0..n)
        .map(|f| {
            let r = f.saturating_sub(2)..(f + 3).min(n);
            let level = crate::analysis::db(power[r.clone()].iter().sum::<f32>() / r.len() as f32);
            ((threshold_db - level) * (p.ratio - 1.0).max(0.0)).clamp(0.0, range_db)
        })
        .collect();
    let (open, close) = (range_db * hop_s * 1000.0 / p.open_ms.max(1.0), range_db * hop_s * 1000.0 / p.close_ms.max(1.0));
    let hold = (p.hold_ms / 1000.0 / hop_s) as usize;
    let mut since = hold;
    for f in 1..n {
        // Every rise in the reduction waits for the hold, then goes slowly.
        since = if cut[f] <= cut[f - 1] { 0 } else { since + 1 };
        cut[f] = cut[f].min(cut[f - 1] + if since > hold { close } else { 0.0 });
    }
    for f in (0..n - 1).rev() {
        cut[f] = cut[f].min(cut[f + 1] + open);
    }
    let gain: Vec<f32> = cut.iter().map(|c| 10f32.powf(-c / 20.0)).collect();
    for c in ch.iter_mut() {
        for (i, v) in c.iter_mut().enumerate() {
            let pos = (i as f32 / hop as f32 - 0.5).max(0.0);
            let (f, t) = (pos as usize, pos.fract());
            *v *= gain[f] * (1.0 - t) + gain[(f + 1).min(n - 1)] * t;
        }
    }
}

pub fn gain(ch: &mut [Vec<f32>], db: f64) {
    let g = 10f64.powf(db / 20.0) as f32;
    ch.iter_mut().flatten().for_each(|v| *v *= g);
}

/// Look-ahead limiter working on 4x interpolated peaks.
pub fn limit(ch: &mut [Vec<f32>], sr: u32, ceiling_db: f64) {
    const TAPS: usize = 16;
    let ceil = 10f64.powf(ceiling_db / 20.0) as f32;
    let phases: Vec<Vec<f32>> = (1..4)
        .map(|p| {
            (0..TAPS)
                .map(|t| {
                    let d = t as f32 - (TAPS / 2 - 1) as f32 - p as f32 / 4.0;
                    let s = (std::f32::consts::PI * d).sin() / (std::f32::consts::PI * d);
                    s * (std::f32::consts::PI * d / TAPS as f32).cos().powi(2)
                })
                .collect()
        })
        .collect();
    let n = ch[0].len();
    let mut need = vec![1f32; n];
    for c in ch.iter() {
        for i in 0..n {
            let mut peak = c[i].abs();
            if peak > ceil * 0.5 && i + TAPS / 2 < n && i + 1 >= TAPS / 2 {
                let w = &c[i + 1 - TAPS / 2..=i + TAPS / 2];
                for p in &phases {
                    peak = peak.max(w.iter().zip(p).map(|(a, b)| a * b).sum::<f32>().abs());
                }
            }
            if peak > ceil {
                need[i] = need[i].min(ceil / peak);
            }
        }
    }
    if need.iter().all(|&g| g >= 1.0) {
        return;
    }
    // Minimum over +-look, then a box average of the same span, so the gain is
    // already down when the peak arrives.
    let look = (sr as usize / 500).max(1);
    let mut q: std::collections::VecDeque<usize> = Default::default();
    let mut held = vec![1f32; n];
    for i in 0..n + look {
        if i < n {
            while q.back().is_some_and(|&b| need[b] >= need[i]) {
                q.pop_back();
            }
            q.push_back(i);
        }
        if i >= look {
            let o = i - look;
            while q.front().is_some_and(|&f| f + look < o) {
                q.pop_front();
            }
            held[o] = need[*q.front().unwrap()];
        }
    }
    let rel = (-1.0 / (0.08 * sr as f32)).exp();
    let mut g = 1f32;
    for h in held.iter_mut() {
        g = if *h < g { *h } else { rel * g + (1.0 - rel) * *h };
        *h = g;
    }
    let mut cum = vec![0f64; n + 1];
    for i in 0..n {
        cum[i + 1] = cum[i] + held[i] as f64;
    }
    for i in 0..n {
        let (a, b) = (i.saturating_sub(look), (i + look + 1).min(n));
        let g = ((cum[b] - cum[a]) / (b - a) as f64) as f32;
        ch.iter_mut().for_each(|c| c[i] *= g);
    }
}
