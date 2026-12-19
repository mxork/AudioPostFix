//! Times the previews of a long file. usage: preview_time FILE [START_S]
use std::time::Instant;
use voiceclean_core::{io, level, preview, working_gain, Settings, Stage};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let f = io::read(a[1].as_ref()).unwrap();
    let start = a.get(2).map_or(900.0, |v| v.parse().unwrap());
    let gain = working_gain(level::loudness(&f.channels, f.sample_rate));
    for stage in Stage::ALL {
        let t = Instant::now();
        preview::excerpt(&f, gain, start, stage, &Settings::default()).unwrap();
        println!("{stage:?} {:.2} s", t.elapsed().as_secs_f32());
    }
}
