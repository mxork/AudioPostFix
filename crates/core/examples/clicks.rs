//! Prints clicks, mouth sounds and esses. usage: clicks FILE [SENSITIVITY]
use voiceclean_core::{analysis::mixdown, filters::cut_rumble, io, repair, ticks};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let f = io::read(a[1].as_ref()).unwrap();
    let s = a.get(2).map_or(0.5, |v| v.parse().unwrap());
    let sr = f.sample_rate;
    let mut x = mixdown(&f.channels);
    cut_rumble(&mut x, sr);
    for (what, found) in [
        ("click", repair::find_clicks(&x, sr, s)),
        ("tap", ticks::find_taps(&x, sr, s)),
        ("mouth", repair::find_mouth_sounds(&x, sr, s)),
        ("ess", ticks::find_esses(&x, sr)),
    ] {
        for r in found {
            println!("{:.3} s, {what}, {:.1} ms", r.start as f32 / sr as f32, r.len() as f32 * 1e3 / sr as f32);
        }
    }
}
