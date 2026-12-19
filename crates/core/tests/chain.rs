use std::f32::consts::TAU;
use voiceclean_core::realtime::{Profile, Realtime, RealtimeParams, FFT_SIZES};
use voiceclean_core::{analysis, filters::Biquad, io, level, mix, process, repair, tone, Audio, EqStyle, Loudness, MusicBed, MusicMix, Settings, Stage};

const SR: u32 = 48_000;

fn noise(n: usize, amp: f32, mut seed: u32) -> Vec<f32> {
    (0..n)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed as f32 / u32::MAX as f32 * 2.0 - 1.0) * amp
        })
        .collect()
}

/// Harmonic syllables with pauses: enough like a voice for the detectors.
fn voice(seconds: usize) -> Vec<f32> {
    (0..seconds * SR as usize)
        .map(|i| {
            let t = i as f32 / SR as f32;
            let on = t % 2.0 < 1.4;
            let syllable = (TAU * 2.5 * t).sin().max(0.0);
            let tone: f32 = (1..20).map(|h| (h as f32 * (TAU * 113.0 * t + 4.0 * (TAU * 0.4 * t).sin())).sin() / h as f32).sum();
            if on { 0.1 * syllable * tone } else { 0.0 }
        })
        .collect()
}

fn off() -> Settings {
    Settings { ceiling_db: 0.0, ..Settings::off() }
}

fn run(x: &[f32], s: &Settings) -> Vec<f32> {
    let a = Audio { sample_rate: SR, channels: vec![x.to_vec()] };
    process(&a, s, &mut |_, _| {}).unwrap().0.channels.remove(0)
}

fn rms_db(x: &[f32]) -> f32 {
    analysis::db(x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32)
}

#[test]
fn stages_are_listed_in_chain_order() {
    assert!(Stage::ALL.iter().enumerate().all(|(i, s)| *s as usize == i));
}

/// A clip without measurable loudness must come back at its own level.
#[test]
fn a_quiet_clip_keeps_its_level_in_previews() {
    let a = Audio { sample_rate: SR, channels: vec![noise(12 * SR as usize, 1e-4, 5)] };
    let s = Settings { loudness: Some(Loudness::Input), ..off() };
    let p = voiceclean_core::preview::excerpt(&a, 10.0, 0.0, Stage::Loudness, &s).unwrap();
    assert!((rms_db(&p.after.channels[0]) - rms_db(&a.channels[0][..10 * SR as usize])).abs() < 0.1);
}

#[test]
fn everything_off_changes_nothing() {
    let x = voice(3);
    assert!(run(&x, &off()).iter().zip(&x).all(|(a, b)| (a - b).abs() < 1e-6));
}

#[test]
fn highpass_rolls_off_at_24_db_per_octave() {
    let tone = |f: f32| (0..SR).map(|i| 0.5 * (TAU * f * i as f32 / SR as f32).sin()).collect::<Vec<_>>();
    let s = Settings { highpass_hz: Some(80.0), ..off() };
    let loss = |f| {
        let x = tone(f);
        rms_db(&run(&x, &s)[24_000..]) - rms_db(&x[24_000..])
    };
    assert!((loss(80.0) + 3.0).abs() < 0.2);
    assert!((loss(40.0) + 24.1).abs() < 0.5);
    assert!(loss(400.0).abs() < 0.1);
}

#[test]
fn denoise_lowers_pauses_and_keeps_speech() {
    let v = voice(10);
    let x: Vec<f32> = v.iter().zip(noise(v.len(), 0.01, 7)).map(|(a, b)| a + b).collect();
    let y = run(&x, &Settings { denoise_db: Some(20.0), ..off() });
    let pause = 5 * SR as usize + 24_000 + 4_800..6 * SR as usize - 4_800;
    let drop = rms_db(&x[pause.clone()]) - rms_db(&y[pause]);
    assert!((15.0..22.0).contains(&drop), "{drop}");
    let speech = 4 * SR as usize + 2_000..4 * SR as usize + 8_000;
    assert!((rms_db(&x[speech.clone()]) - rms_db(&y[speech])).abs() < 0.5);
}

#[test]
fn loudness_and_ceiling_are_met() {
    let x = voice(10);
    let s = Settings { loudness: Some(Loudness::Lufs(-16.0)), ceiling_db: -1.0, ..off() };
    for ch in [1, 2] {
        // Differing channels, so the pair is not folded to mono.
        let channels: Vec<_> =
            (0..ch).map(|c| x.iter().map(|v| v * (1.0 - 0.1 * c as f32)).collect()).collect();
        let a = Audio { sample_rate: SR, channels };
        let (y, _) = process(&a, &s, &mut |_, _| {}).unwrap();
        let want = if ch == 1 { -19.0 } else { -16.0 };
        assert!((level::loudness(&y.channels, SR).unwrap() - want).abs() < 0.5);
        assert!(level::true_peak_db(&y.channels, SR) < -0.8);
    }
}

#[test]
fn hum_is_found_only_when_present() {
    let v = voice(8);
    let floor = noise(v.len(), 0.001, 3);
    let clean: Vec<f32> = v.iter().zip(&floor).map(|(a, b)| a + b).collect();
    assert!(analysis::find_hum(&clean, SR).is_empty());
    let hum: Vec<f32> = clean
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let t = TAU * 50.0 * i as f32 / SR as f32;
            x + 0.01 * t.sin() + 0.005 * (3.0 * t).sin()
        })
        .collect();
    let found = analysis::find_hum(&hum, SR);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!((found[0] - 50.0).abs() < 1.0 && (found[1] - 150.0).abs() < 1.0);
}

#[test]
fn natural_peaks_are_not_called_clipping() {
    let x = voice(4);
    assert!(repair::clip_level(&x).is_none());
    let hard: Vec<f32> = x.iter().map(|v| v.clamp(-0.1, 0.1)).collect();
    assert!(repair::clip_level(&hard).is_some());
}

#[test]
fn awkward_inputs_survive_the_full_chain() {
    let s = Settings { declick: Some(1.0), auto_eq: Some(EqStyle::Full), ..Settings::default() };
    for x in [vec![0.0; 10], vec![0.0; 96_000], vec![1.0; 48_000], vec![f32::NAN; 5_000], noise(200_000, 1.0, 9)] {
        let y = run(&x, &s);
        assert_eq!(y.len(), x.len());
        assert!(y.iter().all(|v| v.is_finite()));
    }
    let empty = Audio { sample_rate: SR, channels: vec![vec![]] };
    assert!(process(&empty, &s, &mut |_, _| {}).is_err());
}

#[test]
fn realtime_is_transparent_after_its_latency() {
    let p = RealtimeParams { highpass_slope: 0, denoise_db: 0.0, deverb_db: 0.0, deess: 0.0, ..Default::default() };
    let x = voice(1);
    for n in FFT_SIZES {
        let mut rt = Realtime::new(SR as f32, 1, n, p);
        let y: Vec<f32> = x.iter().map(|v| { let mut f = [*v]; rt.tick(&mut f); f[0] }).collect();
        let lag = rt.latency();
        let worst = (lag..x.len()).map(|i| (y[i] - x[i - lag]).abs()).fold(0.0, f32::max);
        assert!(worst < 1e-4, "{n}: {worst}");
    }
}

#[test]
fn learned_profile_carries_over_to_other_fft_sizes() {
    let room = noise(2 * SR as usize, 0.01, 5);
    let p = RealtimeParams { denoise_db: 20.0, deverb_db: 0.0, deess: 0.0, highpass_slope: 0, ..Default::default() };
    let mut rt = Realtime::new(SR as f32, 1, 2048, p);
    let mut profile = Profile::default();
    assert!(!rt.finish_learning(&mut profile));
    rt.start_learning();
    room.iter().for_each(|v| rt.tick(&mut [*v]));
    assert!(rt.finish_learning(&mut profile));
    for n in FFT_SIZES {
        let mut rt = Realtime::new(SR as f32, 1, n, p);
        rt.set_profile(Some(&profile));
        let y: Vec<f32> = room.iter().map(|v| { let mut f = [*v]; rt.tick(&mut f); f[0] }).collect();
        let drop = rms_db(&room) - rms_db(&y[SR as usize..]);
        assert!(drop > 14.0, "{n}: {drop}");
    }
}

#[test]
fn wav_round_trip() {
    let path = std::env::temp_dir().join(format!("voiceclean-test-{}.wav", std::process::id()));
    let a = Audio { sample_rate: SR, channels: vec![voice(1), noise(SR as usize, 0.5, 1)] };
    for (depth, tol) in [(io::Depth::I16, 1e-4), (io::Depth::I24, 1e-6), (io::Depth::F32, 0.0)] {
        io::write_wav(&path, &a, depth).unwrap();
        let b = io::read(&path).unwrap();
        assert_eq!((b.sample_rate, b.channels.len(), b.len()), (SR, 2, a.len()));
        let worst = a.channels.iter().flatten().zip(b.channels.iter().flatten()).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max);
        assert!(worst <= tol, "{depth:?}: {worst}");
    }
    let mono = Audio { sample_rate: SR, channels: vec![voice(1)] };
    for depth in [io::Depth::I24, io::Depth::F32] {
        io::write_wav(&path, &mono, depth).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        // A WAVE_FORMAT_EXTENSIBLE mono file must say front centre (4).
        assert!(bytes[20..22] != [0xfe, 0xff] || bytes[40..44] == [4, 0, 0, 0]);
        assert_eq!(io::read(&path).unwrap().channels.len(), 1);
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn thumps_are_removed_and_the_voice_is_not() {
    let v: Vec<f32> = voice(10).iter().zip(noise(10 * SR as usize, 0.002, 4)).map(|(a, b)| a + b).collect();
    let count = |x: &[f32]| {
        let l = repair::find_low_bursts(x, SR, 0.5);
        l.thumps.at.len() + l.plosives.at.len()
    };
    assert_eq!(count(&v), 0);
    let mut x = v.clone();
    for at in [1.6f32, 3.7, 6.2] {
        for i in 0..SR as usize / 4 {
            let t = i as f32 / SR as f32;
            x[(at * SR as f32) as usize + i] += 0.4 * (TAU * 45.0 * t).sin() * (-t * 25.0).exp();
        }
    }
    assert_eq!(count(&x), 3);
    let y = run(&x, &Settings { dethump: true, deplosive: true, ..off() });
    let err = |a: &[f32]| rms_db(&a.iter().zip(&v).map(|(a, b)| a - b).collect::<Vec<_>>());
    assert!(err(&y) < err(&x) - 12.0, "{} {}", err(&x), err(&y));
}

#[test]
fn excerpts_cover_the_features_and_isolate_one_stage() {
    use voiceclean_core::{analyze, preview, Stage};
    let mut v = voice(60);
    v.iter_mut().zip(noise(60 * SR as usize, 0.003, 4)).for_each(|(a, b)| *a += b);
    let burst = 47 * SR as usize + SR as usize * 7 / 10;
    for i in 0..SR as usize / 4 {
        let t = i as f32 / SR as f32;
        v[burst + i] += 0.4 * (TAU * 45.0 * t).sin() * (-t * 25.0).exp();
    }
    let a = Audio { sample_rate: SR, channels: vec![v] };
    let r = analyze(&a, Default::default());
    assert!(!r.pauses.is_empty());
    assert_eq!((r.thumps.len(), r.plosives.len()), (1, 0));
    let gain = voiceclean_core::working_gain(r.loudness);
    let p = preview::excerpt(&a, gain, 42.0, Stage::Dethump, &off()).unwrap();
    assert_eq!(p.at, 42 * SR as usize..52 * SR as usize);
    // Near the end the excerpt keeps its length.
    let last = preview::excerpt(&a, gain, 55.0, Stage::Highpass, &off()).unwrap();
    assert_eq!(last.at, 50 * SR as usize..60 * SR as usize);
    // The clip is 30 s, centred on the excerpt, and moves inward at the ends.
    let clip = |start| {
        let (at, around) = preview::clip_around(&a, start);
        (around.start / SR as usize, around.end / SR as usize, at.start / SR as usize)
    };
    assert_eq!([clip(20.0), clip(0.0), clip(55.0)], [(10, 40, 20), (0, 30, 0), (30, 60, 50)]);
    assert!(p.before.channels[0].iter().zip(&a.channels[0][p.at.clone()]).all(|(a, b)| (a - b).abs() < 1e-6));
    assert_eq!(p.after.len(), p.before.len());
    let removed = p.removed();
    let local = burst - p.at.start;
    assert!(rms_db(&removed.channels[0][local..local + 4800]) > -25.0);
    // Only the thump stage ran, so the rest is untouched.
    assert!(rms_db(&removed.channels[0][..SR as usize]) < -80.0);
    // The other stages run on both sides when they are on.
    let s = Settings { highpass_hz: Some(300.0), ..off() };
    let q = preview::excerpt(&a, gain, 42.0, Stage::Denoise, &s).unwrap();
    let raw = &a.channels[0][q.at.clone()];
    assert!(level_at(&q.before.channels[0], 113.0, &|_| true) < level_at(raw, 113.0, &|_| true) - 12.0);
    let pauses = q.pauses.unwrap();
    assert!(pauses.used && pauses.count > 3 && rms_db(&pauses.audio.channels[0]) < -45.0);
    let found = preview::found(&a, &r.pauses, 0.0);
    assert!(rms_db(&found.channels[0]) < -45.0);
}

/// Level in dB of `x` around `hz`, over the samples `keep` selects.
fn level_at(x: &[f32], hz: f64, keep: &dyn Fn(usize) -> bool) -> f32 {
    let mut y = x.to_vec();
    Biquad::highpass(SR as f64, hz / 1.3, 0.707).run(&mut y);
    Biquad::lowpass(SR as f64, hz * 1.3, 0.707).run(&mut y);
    let part: Vec<f32> = y.iter().enumerate().filter(|(i, _)| keep(*i)).map(|(_, v)| *v).collect();
    rms_db(&part)
}

#[test]
fn music_ducks_under_speech_most_where_they_clash() {
    // Speech in the middle 8 s of 24, steady "music" throughout that is
    // strong at 400 Hz, where the voice is too, and weak at 12 kHz.
    let n = 24 * SR as usize;
    let mut v = vec![0f32; n];
    v[8 * SR as usize..16 * SR as usize].copy_from_slice(&voice(8));
    let mut music = noise(n, 0.15, 7);
    Biquad::peaking(SR as f64, 400.0, 1.0, 20.0).run(&mut music);
    let mix = |m: MusicMix| {
        let mut out = vec![v.clone()];
        mix::mix_back(&mut out, &[music.clone()], SR, &m);
        // The voice itself is added unchanged, so this leaves the music.
        out[0].iter().zip(&v).map(|(a, b)| a - b).collect::<Vec<f32>>()
    };
    let second = |i: usize| i / SR as usize;
    let alone = |i: usize| second(i) < 6 || second(i) >= 19;
    let under = |i: usize| (9..15).contains(&second(i));
    let drop = |x: &[f32], hz| level_at(x, hz, &alone) - level_at(x, hz, &under);

    let ducked = mix(MusicMix { level_db: 0.0, carve_db: 0.0, ..MusicMix::default() });
    assert!((level_at(&ducked, 500.0, &alone) - level_at(&music, 500.0, &alone)).abs() < 0.3);
    assert!((drop(&ducked, 500.0) - 6.0).abs() < 0.7, "{}", drop(&ducked, 500.0));

    let carved = mix(MusicMix { level_db: 0.0, ..MusicMix::default() });
    let (low, high) = (drop(&carved, 400.0), drop(&carved, 12_000.0));
    assert!(low > high + 2.0, "400 Hz {low}, 12 kHz {high}");
    assert!(high < 7.0, "{high}");
}

#[test]
fn eq_follows_a_fault_that_comes_and_goes() {
    let x = voice(45);
    let mut bad = x.clone();
    Biquad::peaking(SR as f64, 1000.0, 1.2, 8.0).run(&mut bad);
    let on = |i: usize| i / (5 * SR as usize) % 3 == 1;
    let part: Vec<f32> = (0..x.len()).map(|i| if on(i) { bad[i] } else { x[i] }).collect();
    let y = run(&part, &Settings { auto_eq: Some(EqStyle::Full), ..off() });
    let cut = |k: &dyn Fn(usize) -> bool| level_at(&part, 1000.0, k) - level_at(&y, 1000.0, k);
    let (during, outside) = (cut(&on), cut(&|i| !on(i)));
    assert!(during > outside + 1.5, "on {during}, off {outside}");
}

#[test]
fn pitch_is_measured() {
    let x = voice(10);
    let p = tone::median_pitch(&x, SR, &analysis::find_gaps(&x, SR)).unwrap();
    assert!((p - 113.0).abs() < 6.0, "{p}");
}

#[test]
fn a_separate_track_is_looped_matched_and_ducked() {
    let x = voice(20);
    let n = x.len();
    // 7 s at another sample rate, far louder than the voice.
    let track = |channels| Audio { sample_rate: 44_100, channels };
    let (l, r) = (noise(7 * 44_100, 0.9, 3), noise(7 * 44_100, 0.9, 5));
    let go = |input: Vec<Vec<f32>>, t: Audio, mix: MusicMix| {
        let s = Settings { bed: Some(MusicBed { mix, ..MusicBed::new(t) }), ceiling_db: 60.0, ..off() };
        process(&Audio { sample_rate: SR, channels: input }, &s, &mut |_, _| {}).unwrap().0.channels
    };
    let flat = MusicMix::default().flat();
    let out = go(vec![x.clone()], track(vec![l.clone()]), flat);
    assert_eq!((out.len(), out[0].len()), (1, n));
    let music: Vec<f32> = out[0].iter().zip(&x).map(|(a, b)| a - b).collect();
    let lufs = |x: &[f32]| level::loudness(&[x.to_vec()], SR).unwrap();
    assert!((lufs(&music) - lufs(&x) + 9.0).abs() < 0.5, "{} {}", lufs(&music), lufs(&x));
    // Present in every second until the fade at the end, so the loop has no hole.
    for s in 1..17 {
        let here = rms_db(&music[s * SR as usize..(s + 1) * SR as usize]);
        assert!((here - rms_db(&music[SR as usize..17 * SR as usize])).abs() < 3.5, "second {s}: {here}");
    }
    assert!(music[n - 1].abs() < 1e-3);

    // A stereo track widens mono, and an identical pair of channels.
    for input in [vec![x.clone()], vec![x.clone(), x.clone()]] {
        let out = go(input, track(vec![l.clone(), r.clone()]), MusicMix::default());
        assert_eq!(out.len(), 2);
        assert!(out[0] != out[1]);
    }
    assert!(process(
        &Audio { sample_rate: SR, channels: vec![x] },
        &Settings { bed: Some(MusicBed::new(track(vec![vec![0.0; 44_100]]))), ..off() },
        &mut |_, _| {}
    )
    .is_err());
}

#[test]
fn pauses_for_the_noise_profile_hold_only_steady_noise() {
    let sr = SR as usize;
    let mut x = noise(14 * sr, 0.003, 11);
    let v = voice(14);
    // Loud speech with half-second pauses at 2, 5, 8 and 11 s.
    let pause = |s: usize| s * sr..s * sr + sr / 2;
    for i in 0..x.len() {
        if ![2, 5, 8, 11].iter().any(|&s| pause(s).contains(&i)) {
            x[i] += 3.0 * v[i % (sr / 2) + sr / 100] + noise(1, 0.05, i as u32 + 1)[0];
        }
    }
    // Two stay clean. One holds a soft high tone, one a breath.
    let mut breath = noise(sr / 2, 0.006, 5);
    Biquad::highpass(SR as f64, 3000.0, 0.7).run(&mut breath);
    for i in 0..sr / 2 {
        x[5 * sr + i] += 0.0006 * (TAU * 2100.0 * i as f32 / SR as f32).sin();
        x[8 * sr + i] += breath[i];
    }
    let clean = analysis::clean_pauses(&x, SR);
    let total = |s: usize| {
        let p = pause(s);
        clean.iter().filter(|g| g.start < p.end && p.start < g.end).map(|g| g.len()).sum::<usize>() as f32 / sr as f32
    };
    assert!(total(2) > 0.25 && total(11) > 0.25, "{clean:?}");
    assert!(total(5) < 0.1 && total(8) < 0.1, "{clean:?}");
    assert!(clean.iter().all(|g| [2, 5, 8, 11].iter().any(|&s| pause(s).start <= g.start && g.end <= pause(s).end)), "{clean:?}");
}

#[test]
fn the_noise_profile_follows_a_background_that_changes() {
    // The noise drops by 10 dB halfway. One profile would be wrong in one half.
    let sr = SR as usize;
    let mut x = voice(120);
    let n = noise(x.len(), 0.01, 31);
    let gain = |i: usize| if i < 60 * sr { 1.0 } else { 0.316 };
    x.iter_mut().enumerate().for_each(|(i, v)| *v += n[i] * gain(i));
    let y = run(&x, &Settings { denoise_db: Some(15.0), ..off() });
    for half in [10 * sr..50 * sr, 70 * sr..110 * sr] {
        let keep = |i: usize| half.contains(&i);
        let cut = level_at(&x, 15_000.0, &keep) - level_at(&y, 15_000.0, &keep);
        assert!((11.0..16.5).contains(&cut), "{half:?}: {cut}");
    }
}

#[test]
fn noise_is_lowered_without_any_pause() {
    // Speech that never stops for 200 ms.
    let x: Vec<f32> = voice(40).chunks(SR as usize / 5).enumerate().filter(|(i, _)| i % 10 < 7).flat_map(|(_, c)| c.to_vec()).collect();
    let n = noise(x.len(), 0.004, 21);
    let noisy: Vec<f32> = x.iter().zip(&n).map(|(a, b)| a + b).collect();
    let y = run(&noisy, &Settings { denoise_db: Some(15.0), ..off() });
    // The voice ends near 2 kHz and its skirts are gone by 15 kHz.
    let (before, after) = (level_at(&noisy, 15_000.0, &|_| true), level_at(&y, 15_000.0, &|_| true));
    assert!(after < before - 10.0, "{before} {after}");
}

#[test]
fn the_result_is_as_loud_as_the_recording() {
    let lufs = |c: &[Vec<f32>]| level::loudness(c, SR).unwrap();
    for gain in [0.1, 1.0] {
        let x: Vec<f32> = voice(10).iter().zip(noise(10 * SR as usize, 0.002, 4)).map(|(a, b)| (a + b) * gain).collect();
        for input in [vec![x.clone()], vec![x.clone(), x.clone()]] {
            let a = Audio { sample_rate: SR, channels: input };
            let y = process(&a, &Settings::default(), &mut |_, _| {}).unwrap().0;
            assert!((lufs(&y.channels) - lufs(&a.channels)).abs() < 0.5, "{} {}", lufs(&a.channels), lufs(&y.channels));
        }
        // A stereo track widens a mono voice. Two speakers then sound as loud as the mono file did.
        let bed = Audio { sample_rate: SR, channels: vec![noise(SR as usize, 0.1, 3), noise(SR as usize, 0.1, 5)] };
        let a = Audio { sample_rate: SR, channels: vec![x.clone()] };
        let y = process(&a, &Settings { bed: Some(MusicBed::new(bed)), ..Settings::default() }, &mut |_, _| {}).unwrap().0;
        assert!((lufs(&y.channels) - lufs(&[x.clone(), x]) ).abs() < 0.5);
    }
}

#[test]
fn a_click_is_repaired_with_its_bounces() {
    let sr = SR as usize;
    let mut v = voice(6);
    v.iter_mut().zip(noise(6 * sr, 0.002, 4)).for_each(|(a, b)| *a += b);
    let mut x = v.clone();
    // Three hits within 40 ms during a pause, the second one broad and louder.
    let at = 3 * sr + sr * 6 / 10;
    for (ms, amp, len) in [(0, 0.12, 1.0), (14, 0.15, 3.0), (38, 0.05, 2.0)] {
        for (i, h) in noise(sr / 100, 1.0, 40 + ms as u32).iter().enumerate() {
            x[at + ms * sr / 1000 + i] += amp * h * (-(i as f32) / (len * 48.0)).exp();
        }
    }
    // Only the first hit is marked, as on the recordings.
    #[allow(clippy::single_range_in_vec_init)]
    let clicks = [at - 48..at + 144];
    let mut y = x.clone();
    repair::repair_clicks(&mut y, SR, &clicks, 0.5);
    let zone = |i: usize| (at..at + sr / 20).contains(&i);
    let excess = |s: &[f32]| level_at(s, 5000.0, &zone) - level_at(&v, 5000.0, &zone);
    assert!(excess(&x) > 15.0 && excess(&y) < 5.0, "{} {}", excess(&x), excess(&y));
    // Speech a tenth of a second away is untouched.
    assert!(x[..at - sr / 5] == y[..at - sr / 5] && x[at + sr / 3..] == y[at + sr / 3..]);
}

#[test]
fn a_plosive_in_a_pause_goes_down_to_the_background() {
    let sr = SR as usize;
    let mut v = voice(6);
    v.iter_mut().zip(noise(6 * sr, 0.001, 5)).for_each(|(a, b)| *a += b);
    let mut x = v.clone();
    let at = 3 * sr + sr * 6 / 10;
    for i in 0..sr / 12 {
        let t = i as f32 / SR as f32;
        x[at + i] += 0.2 * (-t / 0.02).exp() * ((TAU * 40.0 * t).sin() + 0.5 * (TAU * 110.0 * t).sin());
    }
    let found = repair::find_low_bursts(&x, SR, 0.5).thumps;
    assert!(found.at.iter().any(|r| r.contains(&(at + sr / 100))), "{:?}", found.at);
    let mut y = x.clone();
    repair::repair_thumps(&mut y, SR, &found, 0.5);
    let zone = |i: usize| (at..at + sr / 12).contains(&i);
    let excess = |s: &[f32]| level_at(s, 110.0, &zone) - level_at(&v, 110.0, &zone);
    assert!(excess(&x) > 20.0 && excess(&y) < 8.0, "{} {}", excess(&x), excess(&y));
}

/// A quiet and a loud copy of one recording must come out the same.
#[test]
fn the_input_level_does_not_matter() {
    use voiceclean_core::analyze;
    let mut v = voice(12);
    v.iter_mut().zip(noise(12 * SR as usize, 0.002, 6)).for_each(|(a, b)| *a += b);
    let quiet: Vec<f32> = v.iter().map(|x| x * 0.01).collect();
    let s = Settings { loudness: Some(Loudness::Lufs(-16.0)), auto_eq: Some(EqStyle::Full), dethump: true, declick: Some(0.5), demouth: Some(0.3), ..Settings::default() };
    let (a, b) = (run(&v, &s), run(&quiet, &s));
    let gap: Vec<f32> = a.iter().zip(&b).map(|(a, b)| a - b).collect();
    assert!(rms_db(&gap) < rms_db(&a) - 60.0, "{}", rms_db(&gap) - rms_db(&a));
    // Without a loudness target the original level comes back.
    let keep = Settings { loudness: None, compress: None, expand: None, room: None, ..Settings::default() };
    assert!((rms_db(&run(&v, &keep)) - rms_db(&run(&quiet, &keep)) - 40.0).abs() < 0.1);
    let report = |x: Vec<f32>| analyze(&Audio { sample_rate: SR, channels: vec![x] }, Default::default());
    let (p, q) = (report(v), report(quiet));
    assert_eq!(p.pauses, q.pauses);
    assert!((p.noise_db - q.noise_db - 40.0).abs() < 0.1);
}

#[test]
fn every_denoiser_version_lowers_the_noise_and_keeps_the_voice() {
    use voiceclean_core::DenoiseStyle::*;
    let mut x = voice(12);
    x.iter_mut().zip(noise(12 * SR as usize, 0.003, 8)).for_each(|(a, b)| *a += b);
    let pause = |i: usize| i > 2 * SR as usize && (i as f32 / SR as f32 % 2.0) > 1.6;
    for denoise_style in [Original, Frequency, Handrolled, Strict, Audacity] {
        let y = run(&x, &Settings { denoise_db: Some(15.0), denoise_style, ..off() });
        let part = |x: &[f32], on: bool| {
            let v: Vec<f32> = x.iter().enumerate().filter(|(i, _)| pause(*i) == on).map(|(_, v)| *v).collect();
            rms_db(&v)
        };
        let (noise, voice) = (part(&y, true) - part(&x, true), part(&y, false) - part(&x, false));
        // Audacity averages over 13 bins, which lowers the lone harmonics of this voice.
        let most = if denoise_style == Audacity { 1.5 } else { 0.5 };
        assert!(noise < -11.0 && voice.abs() < most, "{denoise_style:?} {noise} {voice}");
    }
}

#[test]
fn the_expander_lowers_pauses_and_opens_before_words() {
    let mut x = voice(12);
    x.iter_mut().zip(noise(12 * SR as usize, 0.0005, 3)).for_each(|(a, b)| *a += b);
    let y = run(&x, &Settings { expand: Some(Default::default()), ..off() });
    let change = |from: f32, to: f32| {
        let r = (from * SR as f32) as usize..(to * SR as f32) as usize;
        rms_db(&y[r.clone()]) - rms_db(&x[r])
    };
    assert!((change(5.7, 5.9) + 8.0).abs() < 0.3, "{}", change(5.7, 5.9));
    // Words start at whole even seconds.
    assert!(change(6.02, 6.3).abs() < 0.1, "{}", change(6.02, 6.3));
}

#[test]
fn the_room_sits_below_the_voice_and_keeps_the_channels() {
    use voiceclean_core::{Room, RoomKind};
    let x = voice(6);
    let room = |kind| Settings { room: Some(Room { kind, level_db: -20.0 }), ..off() };
    for kind in [RoomKind::Booth, RoomKind::Studio, RoomKind::Cozy].into_iter().filter(|k| k.is_available()) {
        let y = run(&x, &room(kind));
        let added: Vec<f32> = y.iter().zip(&x).map(|(y, x)| y - x).collect();
        let level = rms_db(&added) - rms_db(&x);
        assert!((level + 20.0).abs() < 0.2, "{kind:?} {level}");
    }
    let stereo = Audio { sample_rate: SR, channels: vec![x.clone(), x.clone()] };
    let y = process(&stereo, &room(RoomKind::Cozy), &mut |_, _| {}).unwrap().0.channels;
    assert!(y.len() == 2 && y[0] != y[1]);
}

#[test]
fn strength_scales_the_thump_repair() {
    let mut x = voice(8);
    let at = (3.6 * SR as f32) as usize;
    for i in 0..SR as usize / 10 {
        let t = i as f32 / SR as f32;
        x[at + i] += 0.3 * (TAU * 40.0 * t).sin() * (-t * 30.0).exp();
    }
    let level = |strength| {
        let y = run(&x, &Settings { dethump: true, dethump_strength: strength, ..off() });
        rms_db(&y[at..at + SR as usize / 10])
    };
    let (none, half, full) = (level(0.0), level(0.5), level(1.0));
    assert!((none - rms_db(&x[at..at + SR as usize / 10])).abs() < 0.1, "{none}");
    assert!(half < none - 10.0 && full < half - 2.0, "{none} {half} {full}");
}

#[test]
fn strength_scales_the_click_repair_in_a_pause() {
    // A button: a click, then a fainter rattle 80 ms later.
    let mut x = voice(8);
    x.iter_mut().zip(noise(8 * SR as usize, 0.0005, 3)).for_each(|(a, b)| *a += b);
    let at = (3.65 * SR as f32) as usize;
    for (from, size) in [(0.0, 0.1), (0.08, 0.02)] {
        let s = at + (from * SR as f32) as usize;
        for i in 0..SR as usize / 100 {
            let t = i as f32 / SR as f32;
            x[s + i] += size * (TAU * 3500.0 * t).sin() * (-t * 500.0).exp();
        }
    }
    let level = |strength| {
        let y = run(&x, &Settings { declick: Some(0.5), declick_strength: strength, ..off() });
        rms_db(&y[at..at + SR as usize / 8])
    };
    let (none, half, full) = (level(0.0), level(0.5), level(1.0));
    assert!(half < none - 6.0 && full <= half + 0.1, "{none} {half} {full}");
    assert!(full < -60.0, "{none} {half} {full}");
}

#[test]
fn compressor_follows_its_ratio_and_threshold() {
    use voiceclean_core::{level, Compressor};
    let tone = |db: f32| -> Vec<f32> {
        let a = 10f32.powf(db / 20.0) * 2f32.sqrt();
        (0..SR).map(|i| a * (TAU * 1000.0 * i as f32 / SR as f32).sin()).collect()
    };
    let cut = |ratio, threshold_db| {
        let mut y = vec![tone(-14.0)];
        level::compress(&mut y, SR, -20.0, &Compressor { ratio, threshold_db, ..Default::default() });
        -14.0 - rms_db(&y[0][SR as usize / 2..])
    };
    assert!(cut(1.0, 6.0).abs() < 0.01);
    // 4:1 takes off three quarters of what is over, 2:1 half.
    assert!((cut(4.0, 6.0) / cut(2.0, 6.0) - 1.5).abs() < 0.02);
    assert!((cut(2.0, 10.0) - cut(2.0, 6.0) - 2.0).abs() < 0.05);
}

#[test]
fn short_sounds_are_told_apart() {
    let sr = SR as usize;
    let mut v = voice(12);
    v.iter_mut().zip(noise(12 * sr, 0.001, 5)).for_each(|(a, b)| *a += b);
    let put = |x: &mut [f32], at: f32, amp: f32, fade_ms: f32, len: usize| {
        for (i, h) in noise(len, 1.0, 77).iter().enumerate() {
            x[(at * SR as f32) as usize + i] += amp * h * (-(i as f32) / (fade_ms * 48.0)).exp();
        }
    };
    let near = |r: &[std::ops::Range<usize>], at: f32| r.iter().any(|r| (r.start as f32 / SR as f32 - at).abs() < 0.025);
    let mut x = v.clone();
    put(&mut x, 3.65, 0.015, 1.0, sr / 100);
    for k in 0..4 {
        put(&mut x, 5.6 + 0.02 * k as f32, 0.01, 1.0, sr / 100);
    }
    // The burst of a "t": a tick, then breath.
    put(&mut x, 7.65, 0.02, 25.0, sr / 12);
    let (clicks, mouth) = (repair::find_clicks(&x, SR, 0.5), repair::find_mouth_sounds(&x, SR, 0.5));
    assert!(near(&clicks, 3.65) && !near(&mouth, 3.65), "{clicks:?}");
    assert!(near(&mouth, 5.62) && !near(&clicks, 5.62), "{mouth:?}");
    assert!(!near(&clicks, 7.65) && !near(&mouth, 7.65), "{clicks:?}");

    // A desk hit that has nothing below 60 Hz.
    let at = (9.6 * SR as f32) as usize;
    for i in 0..sr / 8 {
        let t = i as f32 / SR as f32;
        v[at + i] += 0.1 * (TAU * 120.0 * t).sin() * (-t * 30.0).exp();
    }
    let low = repair::find_low_bursts(&v, SR, 0.5);
    assert!(near(&low.thumps.at, 9.6) && low.plosives.at.is_empty(), "{:?}", low.thumps.at);
}

#[test]
fn a_tap_during_an_s_goes_and_the_hiss_stays() {
    let sr = SR as usize;
    let mut v = voice(8);
    v.iter_mut().zip(noise(8 * sr, 0.0005, 5)).for_each(|(a, b)| *a += b);
    // An "s" from 3.50 to 3.75 s, all above 4 kHz.
    let mut hiss = noise(sr / 4, 0.1, 9);
    for f in voiceclean_core::filters::butterworth_highpass(SR as f64, 4000.0, 48) {
        f.run(&mut hiss);
    }
    let from = 3 * sr + sr / 2;
    hiss.iter().enumerate().for_each(|(i, h)| v[from + i] += h);
    let mut x = v.clone();
    let at = from + sr / 8;
    for i in 0..sr / 50 {
        let t = i as f32 / SR as f32;
        x[at + i] += 0.06 * (TAU * 800.0 * t).sin() * (-t * 300.0).exp();
    }
    let y = run(&x, &Settings { declick: Some(0.5), ..off() });
    let zone = |i: usize| (at..at + sr / 50).contains(&i);
    let gap = |s: &[f32], hz| level_at(s, hz, &zone) - level_at(&v, hz, &zone);
    assert!(gap(&x, 800.0) > 15.0 && gap(&y, 800.0) < 6.0, "{} {}", gap(&x, 800.0), gap(&y, 800.0));
    assert!(gap(&y, 6000.0).abs() < 1.0, "{}", gap(&y, 6000.0));
}

/// Steady colour goes, and so does a change that lasts. Short ones stay.
#[test]
fn the_gentle_eq_follows_the_microphone_slowly() {
    let n = 400 * SR as usize;
    // Repeated, because the generator loses precision over minutes.
    let mut v: Vec<f32> = voice(20).into_iter().cycle().take(n).collect();
    // Real speech falls off faster than these harmonics.
    Biquad::peaking(SR as f64, 2500.0, 0.4, -12.0).run(&mut v);
    let x: Vec<f32> = v.iter().zip(noise(n, 0.0005, 8)).map(|(a, b)| a + b).collect();
    let s = Settings { auto_eq: Some(EqStyle::Gentle), ..off() };
    let second = |i: usize| i / SR as usize;
    // Change that the EQ makes around 1250 Hz when the colour is on from `a` to `b` seconds.
    let change = |a: usize, b: usize, db: f64| {
        let mut full = x.clone();
        Biquad::peaking(SR as f64, 1250.0, 0.9, db).run(&mut full);
        let y: Vec<f32> = (0..n).map(|i| if (a..b).contains(&second(i)) { full[i] } else { x[i] }).collect();
        let z = run(&y, &s);
        move |from: usize, to: usize| {
            let part = |i: usize| (from..to).contains(&second(i));
            level_at(&z, 1250.0, &part) - level_at(&y, 1250.0, &part)
        }
    };
    let plain = change(0, 0, 0.0);
    assert!(plain(0, 400).abs() < 1.5, "plain {}", plain(0, 400));
    let always = change(0, 400, 10.0);
    // What is missing from a voice in general is not lifted here, so compare the totals.
    assert!((-3.2..-0.8).contains(&always(0, 400)), "always on: {}, plain {}", always(0, 400), plain(0, 400));
    let long = change(160, 260, 8.0);
    let (on, before) = (long(195, 225) - plain(195, 225), long(0, 80) - plain(0, 80));
    assert!(on < before - 0.8 && on > -3.2 && before.abs() < 0.8, "100 s: {on}, before {before}");
    let short = change(60, 63, 8.0);
    assert!((short(60, 63) - plain(60, 63)).abs() < 0.8, "3 s: {}", short(60, 63) - plain(60, 63));
}

#[test]
fn ducking_is_a_stage_of_its_own_after_the_room_and_the_music() {
    use voiceclean_core::Stage;
    let at = |s| Stage::ALL.iter().position(|x| *x == s).unwrap();
    assert!(at(Stage::Room) < at(Stage::Music) && at(Stage::Music) < at(Stage::Duck));
    let bed = MusicBed::new(Audio { sample_rate: SR, channels: vec![noise(SR as usize, 0.1, 3)] });
    let mix = |s: Settings| s.bed.map(|b| b.mix);
    let s = Settings { bed: Some(bed), ..off() };
    let (before, after) = s.before_and_after(Stage::Duck);
    assert_eq!((mix(before), mix(after)), (Some(MusicMix::default().flat()), Some(MusicMix::default())));
    let (before, after) = s.before_and_after(Stage::Music);
    assert_eq!((mix(before), mix(after)), (None, Some(MusicMix::default().flat())));
}
