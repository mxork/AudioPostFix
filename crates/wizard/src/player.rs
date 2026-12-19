//! Playback of one of several equal-length tracks (A/B and previews) on the default output device. The stream callback shares only
//! atomics and immutable `Arc` audio with the UI, so it never waits on a lock.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use voiceclean_core::Audio;

pub struct Shared {
    /// Position in source frames, as f64 bits.
    pos: AtomicU64,
    playing: AtomicBool,
    /// Index of the track that is heard.
    sel: AtomicUsize,
    gain: Vec<AtomicU32>,
    len: usize,
}

impl Shared {
    pub fn position(&self) -> f64 {
        f64::from_bits(self.pos.load(Relaxed))
    }
}

pub struct Player {
    pub shared: Arc<Shared>,
    /// Why there is no sound, if so.
    pub error: Option<String>,
    _stream: Option<Stream>,
}

impl Player {
    /// Starts on the last track, which is the cleaned one in an A/B pair.
    pub fn new(tracks: Vec<Arc<Audio>>) -> Player {
        let shared = Arc::new(Shared {
            pos: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            sel: AtomicUsize::new(tracks.len() - 1),
            gain: tracks.iter().map(|_| AtomicU32::new(1f32.to_bits())).collect(),
            len: tracks.iter().map(|t| t.len()).min().unwrap_or(0),
        });
        match open(&shared, tracks) {
            Ok(s) => Player { shared, error: None, _stream: Some(s) },
            Err(e) => Player { shared, error: Some(e), _stream: None },
        }
    }

    pub fn can_play(&self) -> bool {
        self._stream.is_some()
    }
    pub fn playing(&self) -> bool {
        self.shared.playing.load(Relaxed)
    }
    pub fn toggle(&self) {
        let s = &self.shared;
        if !self.can_play() {
            return;
        }
        if !self.playing() && s.position() >= s.len as f64 - 1.0 {
            self.seek(0.0);
        }
        s.playing.store(!self.playing(), Relaxed);
    }
    pub fn pause(&self) {
        self.shared.playing.store(false, Relaxed);
    }
    pub fn seek(&self, frame: f64) {
        self.shared.pos.store(frame.clamp(0.0, self.shared.len as f64).to_bits(), Relaxed);
    }
    /// Switches track without moving the position.
    pub fn set_track(&self, k: usize) {
        self.shared.sel.store(k, Relaxed);
    }
    pub fn set_gain(&self, k: usize, g: f32) {
        self.shared.gain[k].store(g.to_bits(), Relaxed);
    }
}

/// Tests never touch an audio device.
fn open(sh: &Arc<Shared>, t: Vec<Arc<Audio>>) -> Result<Stream, String> {
    if cfg!(test) {
        return Err("no audio device in tests".into());
    }
    let dev = cpal::default_host().default_output_device().ok_or("no audio output device found")?;
    let cfg = dev.default_output_config().map_err(|e| e.to_string())?;
    let fmt = cfg.sample_format();
    let cfg: StreamConfig = cfg.into();
    let stream = match fmt {
        SampleFormat::F32 => build::<f32>(&dev, cfg, sh, t),
        SampleFormat::I16 => build::<i16>(&dev, cfg, sh, t),
        SampleFormat::I32 => build::<i32>(&dev, cfg, sh, t),
        SampleFormat::U16 => build::<u16>(&dev, cfg, sh, t),
        SampleFormat::F64 => build::<f64>(&dev, cfg, sh, t),
        f => return Err(format!("unsupported audio sample format {f}")),
    }?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

fn build<T: SizedSample + FromSample<f32>>(
    dev: &cpal::Device,
    cfg: StreamConfig,
    sh: &Arc<Shared>,
    t: Vec<Arc<Audio>>,
) -> Result<Stream, String> {
    let (sh, ch) = (sh.clone(), cfg.channels as usize);
    let step = t[0].sample_rate as f64 / cfg.sample_rate as f64;
    // Per-track fade, so an A/B switch does not click. About 5 ms.
    let ramp = 1.0 / (0.005 * cfg.sample_rate as f32);
    let mut fade: Vec<f32> = (0..t.len()).map(|k| (k + 1 == t.len()) as u8 as f32).collect();
    let mut buf = vec![0f32; 0];
    dev.build_output_stream(
        cfg,
        move |out: &mut [T], _| {
            buf.resize(out.len(), 0.0);
            let refs: Vec<&Audio> = t.iter().map(|a| &**a).collect();
            fill(&mut buf, ch, step, ramp, &mut fade, &sh, &refs);
            out.iter_mut().zip(&buf).for_each(|(o, v)| *o = T::from_sample(*v));
        },
        |e| eprintln!("audio stream: {e}"),
        None,
    )
    .map_err(|e| e.to_string())
}

fn at(a: &Audio, i: usize, frac: f32, ch: usize, n: usize) -> f32 {
    let one = |c: &[f32]| c[i] + (c[(i + 1).min(c.len() - 1)] - c[i]) * frac;
    if n == 1 {
        a.channels.iter().map(|c| one(c)).sum::<f32>() / a.channels.len() as f32
    } else {
        one(&a.channels[ch.min(a.channels.len() - 1)])
    }
}

fn fill(out: &mut [f32], n: usize, step: f64, ramp: f32, fade: &mut [f32], sh: &Shared, t: &[&Audio]) {
    let start = sh.pos.load(Relaxed);
    let mut pos = f64::from_bits(start);
    let playing = sh.playing.load(Relaxed);
    let sel = sh.sel.load(Relaxed);
    let want = |k: usize| (k == sel) as u8 as f32;
    let gain = |k: usize| f32::from_bits(sh.gain[k].load(Relaxed));
    for frame in out.chunks_mut(n) {
        for (k, f) in fade.iter_mut().enumerate() {
            *f += (want(k) - *f).clamp(-ramp, ramp);
        }
        let i = pos as usize;
        if !playing || i >= sh.len {
            frame.fill(0.0);
            continue;
        }
        let frac = (pos - i as f64) as f32;
        for (c, o) in frame.iter_mut().enumerate() {
            *o = (0..t.len()).filter(|&k| fade[k] > 0.0).map(|k| fade[k] * gain(k) * at(t[k], i, frac, c, n)).sum();
        }
        pos += step;
    }
    if playing {
        if pos as usize >= sh.len {
            pos = sh.len as f64;
            sh.playing.store(false, Relaxed);
        }
        // A seek during this callback wins over our position.
        let _ = sh.pos.compare_exchange(start, pos.to_bits(), Relaxed, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(len: usize) -> Shared {
        Shared {
            pos: AtomicU64::new(0),
            playing: AtomicBool::new(true),
            sel: AtomicUsize::new(0),
            gain: vec![AtomicU32::new(1f32.to_bits()), AtomicU32::new(1f32.to_bits())],
            len,
        }
    }

    #[test]
    fn resamples_and_stops_at_end() {
        let a = Audio { sample_rate: 1, channels: vec![vec![0.0, 1.0, 2.0, 3.0]] };
        let sh = shared(4);
        let mut out = vec![0f32; 8];
        // Device twice as fast as the file: half-frame steps, linear interpolation.
        fill(&mut out, 1, 0.5, 1.0, &mut [1.0, 0.0], &sh, &[&a, &a]);
        assert_eq!(out, [0.0, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 3.0]);
        assert!(!sh.playing.load(Relaxed));
        assert_eq!(sh.position(), 4.0);
    }

    #[test]
    fn mono_original_and_stereo_cleaned_both_play() {
        let mono = Audio { sample_rate: 1, channels: vec![vec![0.5; 4]] };
        let stereo = Audio { sample_rate: 1, channels: vec![vec![0.25; 4], vec![-0.25; 4]] };
        let sh = shared(4);
        let mut out = vec![0f32; 4];
        fill(&mut out, 2, 1.0, 1.0, &mut [1.0, 0.0], &sh, &[&mono, &stereo]);
        assert_eq!(out, [0.5; 4]);
        sh.sel.store(1, Relaxed);
        sh.pos.store(0f64.to_bits(), Relaxed);
        sh.playing.store(true, Relaxed);
        fill(&mut out, 2, 1.0, 1.0, &mut [0.0, 1.0], &sh, &[&mono, &stereo]);
        assert_eq!(out, [0.25, -0.25, 0.25, -0.25]);
    }

    #[test]
    fn mono_to_stereo_and_gain() {
        let a = Audio { sample_rate: 1, channels: vec![vec![1.0; 4]] };
        let sh = shared(4);
        sh.gain[0].store(0.5f32.to_bits(), Relaxed);
        let mut out = vec![0f32; 4];
        fill(&mut out, 2, 1.0, 1.0, &mut [1.0, 0.0], &sh, &[&a, &a]);
        assert_eq!(out, [0.5; 4]);
    }
}

#[cfg(test)]
mod switch_tests {
    use super::*;

    #[test]
    fn switching_tracks_keeps_the_position() {
        let p = Player { shared: Arc::new(Shared { pos: AtomicU64::new(0), playing: AtomicBool::new(true), sel: AtomicUsize::new(0), gain: (0..3).map(|_| AtomicU32::new(1f32.to_bits())).collect(), len: 100 }), error: None, _stream: None };
        p.seek(40.0);
        p.set_track(2);
        assert_eq!(p.shared.position(), 40.0);
        assert_eq!(p.shared.sel.load(Relaxed), 2);
    }
}

/// Why nothing can play, if so. Opening a stream is left to `Player::new`.
pub fn probe() -> Option<String> {
    match cpal::default_host().default_output_device() {
        None => Some("no audio output device found".into()),
        Some(d) => d.default_output_config().err().map(|e| e.to_string()),
    }
}
