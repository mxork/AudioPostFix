//! Puts music under the cleaned voice without masking it: the whole track ducks
//! while someone speaks, and each band where the voice needs room ducks further.
use crate::analysis::{db, mixdown, percentile};
use crate::resample::{resample, resample_range, resampled_len};
use crate::stft::{frame_len, Stft};
use crate::{level, Audio};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MusicMix {
    /// Music level in dB, relative to the voice's loudness.
    pub level_db: f32,
    /// Reduction of the whole track during speech, in dB.
    pub duck_db: f32,
    /// Most extra reduction in the bands the voice occupies, in dB.
    pub carve_db: f32,
    /// How long before speech the track starts to fall.
    pub attack_ms: f32,
    /// Pauses shorter than this stay ducked, so the music does not pump.
    pub hold_ms: f32,
    /// How long the track takes to come back.
    pub release_ms: f32,
    /// Sounds down to this far under the loud words count as speech, in dB.
    pub threshold_db: f32,
    /// Music this far below the voice in a band is left alone there, in dB.
    pub clearance_db: f32,
}

impl MusicMix {
    /// Whether speech turns the music down.
    pub fn ducks(&self) -> bool {
        self.duck_db > 0.0 || self.carve_db > 0.0
    }

    /// The same level throughout.
    pub fn flat(self) -> Self {
        Self { level_db: self.level_db, duck_db: 0.0, carve_db: 0.0, ..Self::default() }
    }
}

impl Default for MusicMix {
    fn default() -> Self {
        Self {
            level_db: -9.0,
            duck_db: 6.0,
            carve_db: 9.0,
            attack_ms: 250.0,
            hold_ms: 800.0,
            release_ms: 900.0,
            threshold_db: 28.0,
            clearance_db: 12.0,
        }
    }
}

/// A music track from another file, mixed in under the cleaned voice.
#[derive(Clone, Debug)]
pub struct MusicBed {
    pub track: Arc<Audio>,
    pub mix: MusicMix,
    /// Where in the looped track the recording starts, in seconds.
    pub offset_s: f64,
}

impl MusicBed {
    pub fn new(track: Audio) -> Self {
        Self { track: Arc::new(track), mix: MusicMix::default(), offset_s: 0.0 }
    }

    /// The track at the voice's loudness, fitted to its length: cut when longer,
    /// looped with a crossfade when shorter. A stereo track makes a mono voice
    /// stereo.
    pub(crate) fn fit(&self, voice: &mut Vec<Vec<f32>>, sr: u32) -> Result<Vec<Vec<f32>>, String> {
        let n = voice[0].len();
        let t = &self.track;
        let stereo = t.channels.len() > 1 && t.channels[0] != t.channels[1];
        if voice.len() == 1 && stereo {
            voice.push(voice[0].clone());
        }
        let start = (self.offset_s * sr as f64) as usize;
        let long = resampled_len(t.len(), t.sample_rate, sr);
        let mut sides: Vec<Vec<f32>> = t
            .channels
            .iter()
            .take(if stereo { 2 } else { 1 })
            .map(|c| {
                let c: Vec<f32> = c.iter().map(|v| if v.is_finite() { *v } else { 0.0 }).collect();
                if start + n <= long {
                    resample_range(&c, t.sample_rate, sr, start..start + n)
                } else {
                    looped(&resample(&c, t.sample_rate, sr), start, n, sr)
                }
            })
            .collect();
        let (rise, fall) = (sr as usize, 3 * sr as usize);
        for c in &mut sides {
            for (i, v) in c.iter_mut().enumerate() {
                *v *= (i as f32 / rise as f32).min((n - i) as f32 / fall as f32).min(1.0);
            }
        }
        let mut out: Vec<Vec<f32>> = (0..voice.len())
            .map(|i| match (stereo, i) {
                (false, _) => sides[0].clone(),
                (true, 0 | 1) => sides[i].clone(),
                _ => vec![0.0; n],
            })
            .collect();
        let own = level::loudness(&out, sr).ok_or("the music track is silent or too short")?;
        let target = level::loudness(voice, sr).unwrap_or(-23.0);
        level::gain(&mut out, target - own);
        Ok(out)
    }
}

/// `n` samples from `start` of the endlessly repeated track.
fn looped(x: &[f32], start: usize, n: usize, sr: u32) -> Vec<f32> {
    if x.is_empty() {
        return vec![0.0; n];
    }
    let fade = (2 * sr as usize).min(x.len() / 4);
    let period = x.len() - fade;
    (start..start + n)
        .map(|i| {
            let at = i % period;
            if i < period || at >= fade {
                return x[at];
            }
            // Each pass fades in over the end of the one before.
            let (rise, fall) = (at as f32 / fade as f32 * std::f32::consts::FRAC_PI_2).sin_cos();
            x[at] * rise + x[period + at] * fall
        })
        .collect()
}

/// Adds `music` to `voice`.
pub fn mix_back(voice: &mut [Vec<f32>], music: &[Vec<f32>], sr: u32, m: &MusicMix) {
    let stft = Stft::new(frame_len(sr));
    let hop_s = stft.hop as f32 / sr as f32;
    let hz = sr as f32 / stft.n as f32;
    let (v, u) = (stft.forward(&mixdown(voice)), stft.forward(&mixdown(music)));
    let (bins, frames) = (v.bins, v.frames);
    let norm = 4.0 / (stft.n * stft.n) as f32;

    // Third-octave bands from 100 Hz to 10 kHz.
    let edges: Vec<usize> = (0..=20)
        .map(|i| ((100.0 * 2f32.powf(i as f32 / 3.0) / hz).round() as usize).min(bins))
        .collect();
    let bands = edges.len() - 1;
    let levels = |row: &[crate::stft::C32]| -> Vec<f32> {
        edges
            .windows(2)
            .map(|e| db(row[e[0]..e[1].max(e[0] + 1).min(bins)].iter().map(|c| c.norm_sqr()).sum::<f32>() * norm))
            .collect()
    };
    let voice_bands: Vec<Vec<f32>> = v.data.chunks(bins).map(levels).collect();
    let music_bands: Vec<Vec<f32>> = u.data.chunks(bins).map(levels).collect();
    let voice_total: Vec<f32> = voice_bands
        .iter()
        .map(|b| db(b.iter().map(|l| 10f32.powf(l / 10.0)).sum()))
        .collect();
    let loud = percentile(&voice_total, 0.95);
    let speaking: Vec<bool> = voice_total.iter().map(|&l| l > (loud - m.threshold_db).max(-60.0)).collect();
    let duck = duck_curve(&speaking, hop_s, m);

    // How loud each band gets when the voice really uses it.
    let usual: Vec<f32> = (0..bands)
        .map(|b| percentile(&voice_bands.iter().map(|r| r[b]).collect::<Vec<_>>(), 0.95))
        .collect();
    // Bands a narrow recording never fills need no room.
    let top = usual.iter().copied().fold(f32::MIN, f32::max);
    let present: Vec<f32> = usual.iter().map(|u| ((u - top + 45.0) / 15.0).clamp(0.0, 1.0)).collect();
    let (attack, release) = ((-hop_s / 0.03).exp(), (-hop_s / 0.25).exp());
    let mut carve = vec![vec![0f32; bands]; frames];
    let mut now = vec![0f32; bands];
    for f in 0..frames {
        // One frame of look-ahead.
        let key = &voice_bands[(f + 1).min(frames - 1)];
        let on = speaking[(f + 1).min(frames - 1)];
        for b in 0..bands {
            let used = ((key[b] - usual[b] + 25.0) / 12.0).clamp(0.0, 1.0);
            let clash = music_bands[f][b] + m.level_db + duck[f] - (key[b].max(usual[b] - 13.0) - m.clearance_db);
            let want = if on { present[b] * used * clash.clamp(0.0, m.carve_db) } else { 0.0 };
            let c = if want > now[b] { attack } else { release };
            now[b] = c * now[b] + (1.0 - c) * want;
            carve[f][b] = now[b];
        }
    }
    let mut gain = vec![0f32; bins * frames];
    for (f, row) in gain.chunks_mut(bins).enumerate() {
        for (k, g) in row.iter_mut().enumerate() {
            let pos = ((k as f32 * hz).max(1.0) / 100.0).log2() * 3.0 - 0.5;
            let cut = if pos <= -1.0 || pos >= bands as f32 {
                0.0
            } else {
                let i = pos.floor();
                let t = pos - i;
                let at = |j: f32| if j < 0.0 || j >= bands as f32 { 0.0 } else { carve[f][j as usize] };
                at(i) * (1.0 - t) + at(i + 1.0) * t
            };
            *g = m.level_db + duck[f] - cut;
        }
    }
    let mut under = music.to_vec();
    crate::tone::apply_gain(&mut under, &stft, &gain);
    for (v, u) in voice.iter_mut().zip(&under) {
        v.iter_mut().zip(u).for_each(|(v, u)| *v += u);
    }
}

/// Gain in dB per frame. It falls before speech starts and rises after it ends,
/// both as straight lines in dB.
fn duck_curve(speaking: &[bool], hop_s: f32, m: &MusicMix) -> Vec<f32> {
    let n = speaking.len();
    let mut on = speaking.to_vec();
    let bridge = (m.hold_ms / 1000.0 / hop_s) as usize;
    let mut last = None;
    for i in 0..n {
        if speaking[i] {
            if let Some(l) = last.filter(|l| i - l <= bridge) {
                on[l..i].fill(true);
            }
            last = Some(i);
        }
    }
    let mut g: Vec<f32> = on.iter().map(|&s| if s { -m.duck_db } else { 0.0 }).collect();
    let step = |ms: f32| m.duck_db * hop_s / (ms / 1000.0).max(hop_s);
    let (down, up) = (step(m.attack_ms), step(m.release_ms));
    for i in (0..n.saturating_sub(1)).rev() {
        g[i] = g[i].min(g[i + 1] + down);
    }
    for i in 1..n {
        g[i] = g[i].min(g[i - 1] + up);
    }
    g
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_tracks_loop_without_gaps() {
        let x = vec![1f32; 1000];
        let y = looped(&x, 0, 5000, 100);
        assert_eq!(y.len(), 5000);
        assert!(y.iter().all(|v| (0.99..1.42).contains(v)));
    }

    #[test]
    fn a_part_of_a_track_resamples_like_the_whole() {
        let x: Vec<f32> = (0..4410).map(|i| (i as f32 * 0.05).sin()).collect();
        let y = resample(&x, 44_100, 48_000);
        assert_eq!(y.len(), 4800);
        assert_eq!(resample_range(&x, 44_100, 48_000, 3000..4800), y[3000..]);
    }

    #[test]
    fn duck_leads_speech_bridges_pauses_and_recovers() {
        let hop = 0.01;
        let speaking: Vec<bool> =
            (0..600).map(|i| (100..200).contains(&i) || (240..300).contains(&i)).collect();
        let m = MusicMix::default();
        let g = duck_curve(&speaking, hop, &m);
        assert_eq!(g[50], 0.0);
        assert!(g[90] < -2.0 && g[90] > -6.0);
        assert!(g[100..300].iter().all(|&v| v == -6.0));
        assert!(g[340] > -6.0 && g[340] < 0.0);
        assert_eq!(g[450], 0.0);
        // Shorter times open in the 0.4 s pause and follow at once.
        let g = duck_curve(&speaking, hop, &MusicMix { attack_ms: 0.0, hold_ms: 100.0, release_ms: 100.0, ..m });
        assert_eq!((g[98], g[100], g[220]), (0.0, -6.0, 0.0));
    }
}
