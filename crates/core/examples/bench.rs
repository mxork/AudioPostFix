//! Scores each stage on dry speech with known damage.
//! usage: bench DRY_SPEECH.wav [OUT_DIR]
use std::path::Path;
use voiceclean_core::{analysis::*, io, offline::*, repair, Audio};

struct Rng(u64);
impl Rng {
    fn uniform(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
    fn normal(&mut self) -> f32 {
        (0..12).map(|_| self.uniform()).sum::<f32>() - 6.0
    }
}

fn convolve(x: &[f32], h: &[f32]) -> Vec<f32> {
    let n = (x.len() + h.len()).next_power_of_two();
    let mut p = realfft::RealFftPlanner::<f32>::new();
    let (f, i) = (p.plan_fft_forward(n), p.plan_fft_inverse(n));
    let spec = |v: &[f32]| {
        let mut b = vec![0.0; n];
        b[..v.len()].copy_from_slice(v);
        let mut s = f.make_output_vec();
        f.process(&mut b, &mut s).unwrap();
        s
    };
    let (mut a, b) = (spec(x), spec(h));
    a.iter_mut().zip(&b).for_each(|(a, b)| *a = *a * b / n as f32);
    let mut y = vec![0.0; n];
    i.process(&mut a, &mut y).unwrap();
    y.truncate(x.len());
    y
}

/// Exponentially decaying noise after a direct path, `drr` dB below it in total.
fn room(sr: f32, t60: f32, drr: f32, rng: &mut Rng) -> Vec<f32> {
    let mut h: Vec<f32> = (0..(t60 * 1.2 * sr) as usize)
        .map(|i| rng.normal() * 10f32.powf(-3.0 * i as f32 / sr / t60))
        .collect();
    h[..(0.003 * sr) as usize].fill(0.0);
    let e: f32 = h.iter().map(|v| v * v).sum();
    let k = (10f32.powf(-drr / 10.0) / e).sqrt();
    h.iter_mut().for_each(|v| *v *= k);
    h[0] = 1.0;
    h
}

/// Scale-invariant SDR in dB.
fn sdr(est: &[f32], want: &[f32]) -> f32 {
    let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| (a * b) as f64).sum::<f64>();
    let k = dot(est, want) / dot(want, want);
    let e: f64 = est.iter().zip(want).map(|(a, b)| (*a as f64 - k * *b as f64).powi(2)).sum();
    (10.0 * (k * k * dot(want, want) / e).log10()) as f32
}

/// Mean log-spectral distance in dB over frames and bins within 50 dB of the peak.
fn lsd(est: &[f32], want: &[f32], sr: u32) -> f32 {
    let st = voiceclean_core::stft::Stft::new(1024);
    let (a, b) = (st.forward(est), st.forward(want));
    let k: f32 = (want.iter().map(|v| v * v).sum::<f32>() / est.iter().map(|v| v * v).sum::<f32>()).sqrt();
    let top = b.data.iter().map(|c| c.norm_sqr()).fold(0f32, f32::max) * 1e-5;
    let hi = 8000 * 1024 / sr as usize;
    let (mut s, mut n) = (0.0, 0);
    for (a, b) in a.data.chunks(a.bins).zip(b.data.chunks(b.bins)) {
        for (a, b) in a[..hi].iter().zip(b) {
            s += (db(a.norm_sqr() * k * k + top) - db(b.norm_sqr() + top)).abs() as f64;
            n += 1;
        }
    }
    (s / n as f64) as f32
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dry = io::read(Path::new(&args[1])).unwrap();
    let sr = dry.sample_rate;
    let mut x = mixdown(&dry.channels);
    let p = x.iter().fold(0f32, |m, v| m.max(v.abs()));
    x.iter_mut().for_each(|v| *v *= 0.3 / p);
    let rng = &mut Rng(0x9E3779B97F4A7C15);
    let off = Settings {
        declip: false, dethump: false, deplosive: false, highpass_hz: None, dehum: false, declick: None, denoise_db: None,
        demouth: None, auto_eq: None, deverb: false, deess: None, compress: None, expand: None, room: None, loudness: None, ceiling_db: 60.0,
        ..Default::default()
    };
    let save = |name: &str, v: &[f32]| {
        if let Some(d) = args.get(2) {
            let a = Audio { sample_rate: sr, channels: vec![v.to_vec()] };
            io::write_wav(&Path::new(d).join(format!("{name}.wav")), &a, io::Depth::F32).unwrap();
        }
    };
    let run = |v: &[f32], s: &Settings| {
        let a = Audio { sample_rate: sr, channels: vec![v.to_vec()] };
        let t = std::time::Instant::now();
        let (o, n) = process(&a, s, &mut |_, _| {}).unwrap();
        (o.channels.into_iter().next().unwrap(), n, t.elapsed().as_secs_f32())
    };
    let score = |name: &str, bad: &[f32], good: &[f32], want: &[f32], note: String| {
        println!(
            "{name:22} SDR {:6.1} -> {:6.1}   LSD {:5.2} -> {:5.2}   {note}",
            sdr(bad, want), sdr(good, want), lsd(bad, want, sr), lsd(good, want, sr)
        );
        save(&format!("{name}-in"), bad);
        save(&format!("{name}-out"), good);
    };

    // The dry file itself must pass through nearly untouched.
    let r = estimate_reverb(&x, sr);
    println!("dry: T60 {:.2} echoes {:?} hum {:?} clip {:?} clicks {}", r.t60(), find_echoes(&x, sr), find_hum(&x, sr), repair::clip_level(&x), repair::find_clicks(&x, sr, 0.5).len());
    let cl = Settings { deverb: true, ..off.clone() };

    let (y, n, _) = run(&x, &cl);
    println!("  deverb on dry speech: SDR {:.1}, {}", sdr(&y, &x), n.join("; "));
    for (t60, drr) in [(0.4, 3.0), (0.7, 3.0), (0.7, -3.0), (1.2, 0.0)] {
        let h = room(sr as f32, t60, drr, rng);
        let wet = convolve(&x, &h);
        let early = convolve(&x, &h[..(0.05 * sr as f32) as usize]);
        let r = estimate_reverb(&wet, sr);
        let (y, _, s) = run(&wet, &cl);
        score(&format!("reverb-{t60}s-{drr}dB"), &wet, &y, &early, format!("T60 est {:.2}, {s:.1} s", r.t60()));
    }
    {
        let d = (0.23 * sr as f32) as usize;
        let wet: Vec<f32> = (0..x.len()).map(|i| x[i] + if i >= d { 0.4 * x[i - d] } else { 0.0 }).collect();
        let (y, _, _) = run(&wet, &cl);
        score("echo-230ms", &wet, &y, &x, format!("found {:?}", find_echoes(&wet, sr)));
    }
    let e = x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32;
    for snr in [20.0, 10.0, 5.0] {
        let k = (e * 10f32.powf(-snr / 10.0)).sqrt();
        let (mut lp, mut noise) = (0.0, vec![]);
        for _ in 0..x.len() {
            lp = 0.95 * lp + 0.31 * rng.normal();
            noise.push(0.7 * lp + 0.4 * rng.normal());
        }
        let e: f32 = (noise.iter().map(|v| v * v).sum::<f32>() / noise.len() as f32).sqrt();
        let bad: Vec<f32> = x.iter().zip(&noise).map(|(x, n)| x + n * k / e).collect();
        let (y, n, _) = run(&bad, &Settings { denoise_db: Some(20.0), ..off.clone() });
        score(&format!("noise-{snr}dB"), &bad, &y, &x, n.join("; "));
    }
    {
        let bad: Vec<f32> = (0..x.len())
            .map(|i| {
                let t = std::f64::consts::TAU * i as f64 / sr as f64;
                x[i] + [(60.0, 0.01), (120.0, 0.006), (180.0, 0.004)].iter().map(|(f, a)| (a * (t * f).sin()) as f32).sum::<f32>()
                    + 0.0005 * rng.normal()
            })
            .collect();
        let (y, n, _) = run(&bad, &Settings { dehum: true, ..off.clone() });
        score("hum-60Hz", &bad, &y, &x, n.join("; "));
    }
    {
        let lim = 0.12;
        let bad: Vec<f32> = x.iter().map(|v| v.clamp(-lim, lim)).collect();
        let (y, n, s) = run(&bad, &Settings { declip: true, ..off.clone() });
        score("clip", &bad, &y, &x, format!("{}, {s:.1} s", n.join("; ")));
    }
    {
        let mut bad = x.clone();
        let mut at = vec![];
        let mut i = sr as usize / 2;
        while i + 2000 < x.len() {
            at.push(i);
            let (f, a) = (2000.0 + 3000.0 * rng.uniform(), 0.02 + 0.06 * rng.uniform());
            for j in 0..(sr as usize / 400) {
                let t = j as f32 / sr as f32;
                bad[i + j] += a * (std::f32::consts::TAU * f * t).sin() * (-t * 2500.0).exp();
            }
            i += (sr as f32 * (0.2 + 0.4 * rng.uniform())) as usize;
        }
        let found = repair::find_clicks(&bad, sr, 0.5);
        let hit = at.iter().filter(|&&a| found.iter().any(|r| r.start < a + sr as usize / 400 && r.end > a)).count();
        let (y, _, _) = run(&bad, &Settings { declick: Some(0.5), ..off.clone() });
        score("clicks", &bad, &y, &x, format!("{hit} of {} found, {} other", at.len(), found.len() - hit));
        let (z, _, _) = run(&x, &Settings { declick: Some(0.5), ..off.clone() });
        println!("  declick on clean speech: SDR {:.1}", sdr(&z, &x));
    }
}
