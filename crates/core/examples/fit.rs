//! Prints where pauses and soft syllables sit when the expander gets the signal.
//! usage: fit FILE.wav...
use voiceclean_core::{analysis::*, filters::butterworth_highpass, io, level, Expander, process, Settings, Stage};

fn main() {
    for path in std::env::args().skip(1) {
        let a = io::read(path.as_ref()).unwrap();
        let sr = a.sample_rate;
        let mut x = mixdown(&a.channels);
        butterworth_highpass(sr as f64, 80.0, 24).into_iter().for_each(|f| f.run(&mut x));
        let raw = find_gaps(&x, sr);
        let pauses = clean_pauses(&x, sr);
        println!("{path}\n  raw: speech {:.1} noise {:.1}, apart {:.1}, {} pauses", raw.speech_db, raw.noise_db, raw.speech_db - raw.noise_db, pauses.len());
        let hop = sr as usize / 200;
        // The expander's own detector: 25 ms every 5 ms.
        let level = |x: &[f32]| -> Vec<f32> {
            (0..x.len() / hop).map(|f| {
                let r = f.saturating_sub(2) * hop..((f + 3) * hop).min(x.len());
                db(x[r.clone()].iter().map(|v| v * v).sum::<f32>() / r.len() as f32)
            }).collect()
        };
        let before = level(&x);
        let inside: Vec<bool> = (0..before.len()).map(|f| pauses.iter().any(|p| p.contains(&(f * hop)) && p.contains(&((f + 1) * hop)))).collect();
        std::thread::scope(|s| {
            let over = voiceclean_core::voice_over_noise(&a).unwrap_or(25.0);
            let jobs: Vec<_> = [level::fitting_denoise_db(over), 15.0].map(|nr| {
                let (a, before, inside, raw) = (&a, &before, &inside, &raw);
                s.spawn(move || {
                    let set = Settings { denoise_db: Some(nr), loudness: None, ..Settings::default() }.before_and_after(Stage::Expand).0;
                    let y = mixdown(&process(a, &set, &mut |_, _| {}).unwrap().0.channels);
                    let (l, at) = (level(&y), find_gaps(&y, sr));
                    let pick = |k: &dyn Fn(usize) -> bool| -> Vec<f32> { (0..l.len()).filter(|&f| k(f)).map(|f| at.speech_db - l[f]).collect() };
                    let quiet = pick(&|f| inside[f]);
                    let said = pick(&|f| before[f] > raw.noise_db + 8.0);
                    let q = |v: &[f32], p| if v.is_empty() { f32::NAN } else { percentile(v, p) };
                    let t = Expander::default().fitting_threshold_db(over, nr);
                    let part = |v: &[f32], t: f32| 100.0 * v.iter().filter(|x| **x > t).count() as f32 / v.len().max(1) as f32;
                    format!("  threshold {t:.1}: turns down {:.1}% of speech (24 dB: {:.1}%), all 8 dB for {:.0}% of pauses\n{}", part(&said, t), part(&said, 24.0), part(&quiet, t + 8.0), format!("  NR {nr:2}: under the loud words: pauses {:.1} (loudest 5% {:.1}); speech median {:.1}, softest 10% {:.1}, 5% {:.1}, 2% {:.1}; change of loud words {:+.1}",
                        q(&quiet, 0.5), q(&quiet, 0.05), q(&said, 0.5), q(&said, 0.9), q(&said, 0.95), q(&said, 0.98), at.speech_db - raw.speech_db))
                })
            }).into_iter().map(|j| j.join().unwrap()).collect();
            jobs.iter().for_each(|l| println!("{l}"));
        });
    }
}

fn percentile(v: &[f32], p: f32) -> f32 {
    let mut s = v.to_vec();
    s.sort_by(f32::total_cmp);
    s[((s.len() - 1) as f32 * p) as usize]
}
