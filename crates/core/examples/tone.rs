//! Scores the auto EQ on dry speech with known tone faults.
//! usage: tone DRY_SPEECH.wav
use voiceclean_core::{analysis::*, filters::Biquad, io, offline::*, stft::Stft, tone, Audio};

/// Average level change in dB around `hz` over the samples `keep` selects.
fn change(a: &[f32], b: &[f32], sr: u32, hz: f32, keep: &dyn Fn(usize) -> bool) -> f32 {
    let st = Stft::new(4096);
    let (x, y) = (st.forward(a), st.forward(b));
    let bin = |f: f32| (f * 4096.0 / sr as f32) as usize;
    let r = bin(hz / 1.12)..bin(hz * 1.12) + 1;
    let (mut p, mut q) = (0f64, 0f64);
    for f in (0..x.frames).filter(|f| keep(f * st.hop)) {
        for k in r.clone() {
            p += x.data[f * x.bins + k].norm_sqr() as f64;
            q += y.data[f * y.bins + k].norm_sqr() as f64;
        }
    }
    (10.0 * (q / p).log10()) as f32
}

fn main() {
    let path = std::env::args().nth(1).unwrap();
    let dry = io::read(path.as_ref()).unwrap();
    let sr = dry.sample_rate;
    let one = mixdown(&dry.channels);
    // Repeated, because the percentiles need more than a few seconds.
    let x: Vec<f32> = one.iter().copied().cycle().take(one.len().max(40 * sr as usize)).collect();
    let run = |v: &[f32]| {
        let s = Settings { auto_eq: Some(tone::EqStyle::Gentle), ..Settings::off() };
        let (a, n) = process(&Audio { sample_rate: sr, channels: vec![v.to_vec()] }, &s, &mut |_, _| {}).unwrap();
        (a.channels.into_iter().next().unwrap(), n)
    };
    let all = |_: usize| true;
    let levels = find_gaps(&x, sr);
    let pitch = tone::median_pitch(&x, sr, &levels);
    println!("pitch {pitch:?}");
    let (y, notes) = run(&x);
    let bands = [125.0, 160.0, 200.0, 300.0, 500.0, 800.0, 1200.0, 2000.0, 3000.0, 5000.0, 8000.0];
    let line = |a: &[f32], b: &[f32]| bands.map(|f| format!("{f:.0}:{:+.1}", change(a, b, sr, f, &all))).join(" ");
    println!("dry            {}\n  {}", line(&x, &y), notes.join("; "));
    let bell = |hz: f64, q: f64, db: f64, v: &[f32]| {
        let mut w = v.to_vec();
        Biquad::peaking(sr as f64, hz, q, db).run(&mut w);
        w
    };
    for (hz, q, db) in [(300.0, 1.2, 6.0), (1000.0, 1.2, 6.0), (3000.0, 1.2, 6.0), (800.0, 8.0, 10.0)] {
        let bad = bell(hz, q, db, &x);
        let (z, _) = run(&bad);
        println!("+{db} dB at {hz:4}  fixed all file: cut beyond dry {:+.1}", change(&bad, &z, sr, hz as f32, &all) - change(&x, &y, sr, hz as f32, &all));
        let on = |i: usize| i / (5 * sr as usize) % 3 == 1;
        let part: Vec<f32> = (0..x.len()).map(|i| if on(i) { bad[i] } else { x[i] }).collect();
        let (z, _) = run(&part);
        let rel = |k: &dyn Fn(usize) -> bool| change(&part, &z, sr, hz as f32, k) - change(&x, &y, sr, hz as f32, k);
        println!("                 5 s of every 15: while on {:+.1}, while off {:+.1}", rel(&on), rel(&|i| !on(i)));
    }
}
