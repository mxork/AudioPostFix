//! The other formats need the ffmpeg program, so without it only WAV is tested.
use voiceclean_core::{io, level, Audio};

#[test]
fn a_file_is_saved_in_the_format_it_came_in() {
    // Noise, because a plain tone needs next to no bit rate.
    let mut seed = 1u32;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as f32 / u32::MAX as f32 - 0.5
    };
    let mut tone = |hz: f32| (0..96_000).map(|i| 0.2 * (i as f32 * hz * std::f32::consts::TAU / 48_000.0).sin() + 0.1 * noise()).collect();
    let a = Audio { sample_rate: 48_000, channels: vec![tone(440.0), tone(660.0)] };
    let dir = std::env::temp_dir().join(format!("voiceclean-formats-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let first = dir.join("first.wav");
    for depth in [io::Depth::I16, io::Depth::I24, io::Depth::I32, io::Depth::F32] {
        io::write_wav(&first, &a, depth).unwrap();
        let (_, f) = io::read_with_format(&first).unwrap();
        assert_eq!((f.depth, f.codec), (depth, io::Codec::Pcm));
        assert_eq!(f.for_path(&dir.join("b.wav")).unwrap(), f);
    }
    io::write_wav(&first, &a, io::Depth::I24).unwrap();
    let wav = io::read_with_format(&first).unwrap().1;
    assert!(wav.for_path(&dir.join("x.txt")).is_err());
    if wav.for_path(&dir.join("x.flac")).unwrap().check().is_err() {
        eprintln!("no ffmpeg, only WAV tested");
        return;
    }
    // Loudness moves little through any of them, so the samples arrive whole.
    let lufs = |a: &Audio| level::loudness(&a.channels, a.sample_rate).unwrap();
    for ext in ["wav", "flac", "aiff", "caf", "mp3", "m4a", "aac", "ogg", "opus", "webm", "mkv"] {
        let (one, two) = (dir.join(format!("- one.{ext}")), dir.join(format!("two: 2.{ext}")));
        io::write(&one, &a, &wav.for_path(&one).unwrap()).unwrap();
        let (b, f) = io::read_with_format(&one).unwrap();
        assert!((lufs(&b) - lufs(&a)).abs() < 0.5 && b.channels.len() == 2, "{ext}");
        assert!(b.len().abs_diff(a.len()) < 5000, "{ext} {}", b.len());
        io::write(&two, &b, &f.for_path(&two).unwrap()).unwrap();
        let g = io::read_with_format(&two).unwrap().1;
        assert_eq!((&g.ext, g.codec, g.depth), (&f.ext, f.codec, f.depth), "{ext}");
        assert!(f.codec.is_lossless() || (g.kbps as f32 / f.kbps as f32 - 1.0).abs() < 0.35, "{ext} {} {}", f.kbps, g.kbps);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
