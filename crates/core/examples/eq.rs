//! Prints what the gentle EQ does to recordings as they are, and with a known colour
//! added to all of it or to the middle third.
//! usage: eq FILE.wav...
use voiceclean_core::{analysis::*, filters::{butterworth_highpass, Biquad}, io, tone, EqStyle};

fn main() {
    for path in std::env::args().skip(1) {
        let a = io::read(path.as_ref()).unwrap();
        let sr = a.sample_rate;
        let mut x = mixdown(&a.channels);
        butterworth_highpass(sr as f64, 80.0, 24).into_iter().for_each(|f| f.run(&mut x));
        println!("{path}");
        let line = |name: &str, x: &[f32]| {
            let mut y = vec![x.to_vec()];
            println!("  {name:24} {}", tone::apply(&mut y, sr, &find_gaps(x, sr), EqStyle::Gentle).iter().map(|n| n.replace("tone: ", "").replace(" follows the microphone,", " slow").replace(" of speech", "")).collect::<Vec<_>>().join("; "));
        };
        line("as it is", &x);
        for (name, f) in [
            ("+6 dB at 4 kHz", Biquad::peaking(sr as f64, 4000.0, 0.8, 6.0)),
            ("+6 dB at 315 Hz", Biquad::peaking(sr as f64, 315.0, 0.8, 6.0)),
            ("-8 dB at 3 kHz", Biquad::peaking(sr as f64, 3000.0, 0.6, -8.0)),
        ] {
            let mut y = x.clone();
            f.run(&mut y);
            line(name, &y);
            let third = x.len() / 3;
            y[..third].copy_from_slice(&x[..third]);
            y[2 * third..].copy_from_slice(&x[2 * third..]);
            line(&format!("{name}, middle"), &y);
        }
    }
}
