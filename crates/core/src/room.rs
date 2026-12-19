//! A short, quiet room around the cleaned voice.
use rayon::prelude::*;
use realfft::{num_complex::Complex32 as C32, RealFftPlanner};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RoomKind {
    /// Recorded vocal booth, 0.14 s. Needs the `rooms` feature.
    Booth,
    /// Generated treated room, 0.2 s.
    #[default]
    Studio,
    /// Generated furnished room, 0.3 s and darker.
    Cozy,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Room {
    pub kind: RoomKind,
    /// Level of the room against the voice, in dB.
    pub level_db: f32,
}

impl Default for Room {
    fn default() -> Self {
        Self { kind: RoomKind::default(), level_db: -20.0 }
    }
}

impl RoomKind {
    /// Whether this build holds the room.
    pub fn is_available(self) -> bool {
        self != Self::Booth || cfg!(feature = "rooms")
    }

    /// Left and right response without the direct sound.
    pub fn response(self, sr: u32) -> Result<[Vec<f32>; 2], String> {
        let mut h = match self {
            Self::Booth => booth(sr)?,
            Self::Studio => generated(sr, 0.25, 5000.0, [2.9, 2.5, 2.4]),
            Self::Cozy => generated(sr, 0.35, 2800.0, [3.9, 3.3, 2.5]),
        };
        // Low reflections would bring back the boom that the high-pass took out.
        for c in &mut h {
            let mut low = [0f32; 2];
            let a = 1.0 - (-std::f32::consts::TAU * 150.0 / sr as f32).exp();
            for v in c.iter_mut() {
                for l in &mut low {
                    *l += a * (*v - *l);
                    *v -= *l;
                }
            }
        }
        Ok(h)
    }
}

/// Studio booth of the Aachen Impulse Response database (MIT, see assets/AIR-LICENSE.txt).
#[cfg(feature = "rooms")]
fn booth(sr: u32) -> Result<[Vec<f32>; 2], String> {
    const DATA: &[u8] = include_bytes!("../assets/booth.s16");
    const SR: f32 = 48_000.0;
    Ok([0, 1].map(|c| {
        let x: Vec<f32> = DATA
            .chunks_exact(4)
            .enumerate()
            .map(|(i, b)| {
                // The direct sound ends 2 ms in. The voice itself replaces it.
                let open = ((i as f32 / SR - 0.002) / 0.001).clamp(0.0, 1.0);
                i16::from_le_bytes([b[2 * c], b[2 * c + 1]]) as f32 / 32768.0 * open
            })
            .collect();
        crate::resample::resample(&x, 48_000, sr)
    }))
}

#[cfg(not(feature = "rooms"))]
fn booth(_: u32) -> Result<[Vec<f32>; 2], String> {
    Err("this build has no recorded rooms (feature `rooms`)".into())
}

/// Early reflections of a box-shaped room, then a tail that loses its highs first.
fn generated(sr: u32, t60: f32, bright_hz: f32, size: [f32; 3]) -> [Vec<f32>; 2] {
    const SOUND: f32 = 343.0;
    const ORDER: i32 = 2;
    let fs = sr as f32;
    let len = (t60 * 1.2 * fs) as usize;
    // Off centre, so that no two walls reflect at the same moment.
    let voice = [0.43, 0.38, 0.49].map(|k: f32| k);
    let voice = [voice[0] * size[0], voice[1] * size[1], voice[2] * size[2]];
    let decay = |t: f32, t60: f32| 10f32.powf(-3.0 * t / t60);
    [0, 1].map(|c| {
        let mic = [voice[0] + if c == 0 { -0.09 } else { 0.09 }, voice[1] + 0.5, voice[2] + 0.05];
        let mut early = vec![0f32; len];
        let mut direct = 0.0;
        for pass in 0..2 {
            for x in -ORDER..=ORDER {
                for y in -ORDER..=ORDER {
                    for z in -ORDER..=ORDER {
                        let hits = x.abs() + y.abs() + z.abs();
                        if hits > ORDER || (pass == 0) != (hits == 0) {
                            continue;
                        }
                        let d = [x, y, z]
                            .iter()
                            .enumerate()
                            .map(|(a, &n)| {
                                let p = n as f32 * size[a] + if n % 2 == 0 { voice[a] } else { size[a] - voice[a] };
                                (p - mic[a]).powi(2)
                            })
                            .sum::<f32>()
                            .sqrt();
                        if pass == 0 {
                            direct = d;
                            continue;
                        }
                        let at = (d - direct) / SOUND * fs;
                        let (i, f) = (at as usize, at.fract());
                        let g = direct / d * 0.6f32.powi(hits);
                        for (k, w) in [(i, 1.0 - f), (i + 1, f)] {
                            if let Some(v) = early.get_mut(k) {
                                *v += g * w;
                            }
                        }
                    }
                }
            }
        }
        // Walls and furniture take the highs.
        let a = 1.0 - (-std::f32::consts::TAU * bright_hz / fs).exp();
        let mut s = 0.0;
        early.iter_mut().for_each(|v| {
            s += a * (*v - s);
            *v = s;
        });
        let mut seed = 0x9E37_79B9_7F4A_7C15u64 ^ (c as u64 + 1).wrapping_mul(0xD1B5_4A32_D192_ED03);
        let mut s = [0f32; 2];
        let mut tail: Vec<f32> = (0..len)
            .map(|i| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let n = (seed >> 40) as f32 / (1u64 << 23) as f32 - 1.0;
                let t = i as f32 / fs;
                s[0] += a * (n - s[0]);
                // Highs above a quarter of the cutoff fade twice as fast.
                s[1] += a * 0.25 * (s[0] - s[1]);
                let onset = ((t - 0.004) / 0.012).clamp(0.0, 1.0);
                onset * (s[1] * decay(t, t60) + (s[0] - s[1]) * decay(t, t60 * 0.5))
            })
            .collect();
        let energy = |x: &[f32]| x.iter().map(|v| v * v).sum::<f32>();
        let g = (0.6 * energy(&early) / energy(&tail).max(1e-20)).sqrt();
        tail.iter_mut().zip(&early).for_each(|(t, e)| *t = *t * g + e);
        tail
    })
}

/// The room alone for each output channel, `level_db` from the voice.
pub fn wet(voice: &[f32], sr: u32, room: Room, channels: usize) -> Result<Vec<Vec<f32>>, String> {
    let h = room.kind.response(sr)?;
    let power = |x: &[f32]| x.par_iter().map(|v| (v * v) as f64).sum::<f64>();
    let mut out: Vec<Vec<f32>> = h.iter().take(channels).map(|h| convolve(voice, h)).collect();
    let (dry, wet) = (power(voice), out.iter().map(|o| power(o)).sum::<f64>() / out.len() as f64);
    let g = if wet > 0.0 { (dry / wet).sqrt() as f32 * 10f32.powf(room.level_db / 20.0) } else { 0.0 };
    out.iter_mut().flatten().for_each(|v| *v *= g);
    Ok(out)
}

/// Overlap-save convolution, cut to the length of `x`.
fn convolve(x: &[f32], h: &[f32]) -> Vec<f32> {
    let n = (4 * h.len()).next_power_of_two();
    let hop = n - h.len() + 1;
    let mut plan = RealFftPlanner::<f32>::new();
    let (fwd, inv) = (plan.plan_fft_forward(n), plan.plan_fft_inverse(n));
    let mut pad = h.to_vec();
    pad.resize(n, 0.0);
    let mut spec = fwd.make_output_vec();
    fwd.process(&mut pad, &mut spec).expect("sizes match");
    let mut out = vec![0f32; x.len()];
    out.par_chunks_mut(hop).enumerate().for_each(|(b, o)| {
        let end = b * hop + o.len();
        let before = h.len() - 1;
        let mut buf = vec![0f32; n];
        let from = (b * hop).saturating_sub(before);
        let at = before - (b * hop - from);
        buf[at..at + end - from].copy_from_slice(&x[from..end]);
        let mut y: Vec<C32> = fwd.make_output_vec();
        fwd.process(&mut buf, &mut y).expect("sizes match");
        y.iter_mut().zip(&spec).for_each(|(a, b)| *a *= b / n as f32);
        // Rounding leaves a trace of imaginary part where a real signal has none.
        y[0].im = 0.0;
        y[n / 2].im = 0.0;
        inv.process(&mut y, &mut buf).expect("sizes match");
        o.copy_from_slice(&buf[before..before + o.len()]);
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convolution_matches_the_direct_sum() {
        let x: Vec<f32> = (0..5000).map(|i| ((i * i) as f32 * 0.01).sin()).collect();
        let h: Vec<f32> = (0..300).map(|i| (i as f32 * 0.7).cos() * (-(i as f32) / 80.0).exp()).collect();
        let y = convolve(&x, &h);
        for i in [0, 10, 299, 1700, 1749, 1750, 3500, 4999] {
            let want: f32 = (0..=i.min(299)).map(|k| h[k] * x[i - k]).sum();
            assert!((y[i] - want).abs() < 1e-3, "{i}: {} {want}", y[i]);
        }
    }

    #[test]
    fn rooms_fade_in_the_stated_time() {
        for (kind, t60) in [(RoomKind::Booth, 0.14), (RoomKind::Studio, 0.21), (RoomKind::Cozy, 0.28)] {
            if !kind.is_available() {
                continue;
            }
            for sr in [44_100, 48_000] {
                for h in kind.response(sr).unwrap() {
                    // Schroeder decay, -5 to -25 dB.
                    let mut e: Vec<f64> = h.iter().rev().scan(0.0, |s, v| { *s += (v * v) as f64; Some(*s) }).collect();
                    e.reverse();
                    let at = |db: f64| e.iter().position(|v| *v < e[0] * 10f64.powf(db / 10.0)).unwrap() as f64 / sr as f64;
                    let got = 3.0 * (at(-25.0) - at(-5.0));
                    eprintln!("{kind:?} {sr} {got:.2}");
                    assert!((got / t60 - 1.0).abs() < 0.1, "{kind:?} {got}");
                }
            }
        }
    }
}
