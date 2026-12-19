//! Prints thumps and plosives. usage: thumps FILE [SENSITIVITY]
use voiceclean_core::{analysis::mixdown, io, repair::find_low_bursts};
fn main() {
    let f = io::read(std::env::args().nth(1).unwrap().as_ref()).unwrap();
    let sr = f.sample_rate as f32;
    let low = find_low_bursts(&mixdown(&f.channels), f.sample_rate, std::env::args().nth(2).map_or(0.35, |s| s.parse().unwrap()));
    for (what, found) in [("thump", low.thumps), ("plosive", low.plosives)] {
        for r in found.at {
            println!("{:.3} s, {what}, {:.0} ms", r.start as f32 / sr, r.len() as f32 * 1e3 / sr);
        }
    }
}
