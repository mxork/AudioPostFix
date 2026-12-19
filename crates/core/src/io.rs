//! Reads any common audio file and writes the same formats. WAV is written here,
//! the others by the `ffmpeg` program.
use crate::Audio;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use symphonia::core::codecs::audio::{well_known::*, AudioCodecParameters, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::errors::Error;
use symphonia::core::formats::{probe::Hint, TrackType};
use symphonia::core::io::MediaSourceStream;

pub const EXTENSIONS: &[&str] = &[
    "wav", "flac", "mp3", "m4a", "mp4", "aac", "ogg", "opus", "aif", "aiff", "caf", "mkv", "webm",
];

pub fn read(path: &Path) -> Result<Audio, String> {
    read_with_format(path).map(|r| r.0)
}

/// The audio, and the format to save it in again.
pub fn read_with_format(path: &Path) -> Result<(Audio, Format), String> {
    let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let file = std::fs::File::open(path).map_err(|e| fail(&e))?;
    let mut hint = Hint::new();
    if let Some(e) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(e);
    }
    let mut codecs = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut codecs);
    codecs.register_audio_decoder::<symphonia_opus::OpusDecoder>();

    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(&hint, mss, Default::default(), Default::default())
        .map_err(|e| fail(&e))?;
    let track = format.default_track(TrackType::Audio).ok_or_else(|| fail(&"no audio track"))?;
    let id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| fail(&"unknown codec"))?;
    let mut kind = Format::of(path, params);
    let mut bytes = 0;
    let mut dec = codecs
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| fail(&e))?;

    let mut out = Audio::default();
    let mut buf: Vec<f32> = vec![];
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) | Err(Error::ResetRequired) => break,
            // A truncated file still holds everything read so far.
            Err(_) if !out.is_empty() => break,
            Err(e) => return Err(fail(&e)),
        };
        if packet.track_id != id {
            continue;
        }
        bytes += packet.data.len();
        let audio = match dec.decode(&packet) {
            Ok(a) => a,
            Err(Error::DecodeError(_)) => continue,
            Err(e) => return Err(fail(&e)),
        };
        let n = audio.num_planes();
        if out.channels.is_empty() {
            out.sample_rate = audio.spec().rate();
            out.channels = vec![vec![]; n];
        }
        if n != out.channels.len() || audio.spec().rate() != out.sample_rate {
            return Err(fail(&"the format changes partway through the file"));
        }
        // Encoder padding. Some decoders drop it themselves, then nothing is left over.
        let (head, tail) = (packet.trim_start.get() as usize, packet.trim_end.get() as usize);
        let untrimmed = audio.frames() == packet.dur.get() as usize + head + tail;
        let (head, tail) = if untrimmed { (head, tail) } else { (0, 0) };
        audio.copy_to_vec_interleaved(&mut buf);
        for frame in buf[head * n..buf.len() - tail * n].chunks_exact(n) {
            out.channels.iter_mut().zip(frame).for_each(|(c, s)| c.push(*s));
        }
    }
    if out.is_empty() {
        return Err(fail(&"no audio decoded"));
    }
    kind.kbps = (bytes as f64 * 8.0 / 1000.0 * out.sample_rate as f64 / out.len() as f64).round() as u32;
    kind.channels = out.channels.len();
    Ok((out, kind))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    I16,
    I24,
    I32,
    F32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Pcm,
    Flac,
    Alac,
    Mp3,
    Aac,
    Vorbis,
    Opus,
}

impl Codec {
    pub fn is_lossless(self) -> bool {
        matches!(self, Self::Pcm | Self::Flac | Self::Alac)
    }
}

/// How a file is stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Format {
    /// File name ending, in lower case.
    pub ext: String,
    pub codec: Codec,
    /// For lossless codecs.
    pub depth: Depth,
    /// Average over the file, for the others.
    pub kbps: u32,
    pub channels: usize,
}

fn ending(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

impl Format {
    fn of(path: &Path, p: &AudioCodecParameters) -> Format {
        let codec = match p.codec {
            CODEC_ID_FLAC => Codec::Flac,
            CODEC_ID_ALAC => Codec::Alac,
            CODEC_ID_MP1 | CODEC_ID_MP2 | CODEC_ID_MP3 => Codec::Mp3,
            CODEC_ID_AAC => Codec::Aac,
            CODEC_ID_VORBIS => Codec::Vorbis,
            CODEC_ID_OPUS => Codec::Opus,
            _ => Codec::Pcm,
        };
        let float = [CODEC_ID_PCM_F32LE, CODEC_ID_PCM_F32BE, CODEC_ID_PCM_F64LE, CODEC_ID_PCM_F64BE].contains(&p.codec);
        let depth = match p.bits_per_sample.or(p.bits_per_coded_sample) {
            _ if float => Depth::F32,
            _ if !codec.is_lossless() => Depth::I24,
            Some(25..) => Depth::I32,
            Some(17..) => Depth::I24,
            _ => Depth::I16,
        };
        Format { ext: ending(path), codec, depth, kbps: 0, channels: 0 }
    }

    /// The format for saving as `path`: this one when the ending is the same,
    /// otherwise the usual one for that ending.
    pub fn for_path(&self, path: &Path) -> Result<Format, String> {
        let ext = ending(path);
        if ext == self.ext && (ext != "wav" || self.codec == Codec::Pcm) {
            return Ok(self.clone());
        }
        let codec = match ext.as_str() {
            "wav" | "aif" | "aiff" | "caf" => Codec::Pcm,
            "flac" => Codec::Flac,
            "mp3" => Codec::Mp3,
            "m4a" | "mp4" | "aac" => Codec::Aac,
            "ogg" => Codec::Vorbis,
            "opus" | "mkv" | "webm" => Codec::Opus,
            _ => return Err(format!("{}: unknown file ending, use one of {}", path.display(), EXTENSIONS.join(", "))),
        };
        // FLAC holds whole numbers only.
        let depth = if codec == Codec::Flac && self.depth != Depth::I16 { Depth::I24 } else { self.depth };
        Ok(Format { ext, codec, depth, kbps: if self.codec.is_lossless() { 192 } else { self.kbps }, channels: self.channels })
    }

    /// Fails when this format needs ffmpeg and it is not installed.
    pub fn check(&self) -> Result<(), String> {
        if self.ext == "wav" {
            return Ok(());
        }
        let found = ffmpeg().arg("-version").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        found.map(|_| ()).map_err(|_| format!("saving as .{} needs the ffmpeg program. Install it, or save as .wav", self.ext))
    }
}

/// On Windows a copy next to the program is found before one on the PATH.
fn ffmpeg() -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new("ffmpeg");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Without this the wizard flashes a console window.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

impl std::fmt::Display for Format {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let name = match self.codec {
            Codec::Pcm => self.ext.to_uppercase(),
            Codec::Flac => "FLAC".into(),
            Codec::Alac => "Apple Lossless".into(),
            Codec::Mp3 => "MP3".into(),
            Codec::Aac => "AAC".into(),
            Codec::Vorbis => "Ogg Vorbis".into(),
            Codec::Opus => "Opus".into(),
        };
        match (self.codec.is_lossless(), self.depth) {
            (false, _) => write!(f, "{name}, {} kb/s", self.kbps),
            (_, Depth::I16) => write!(f, "{name}, 16-bit"),
            (_, Depth::I24) => write!(f, "{name}, 24-bit"),
            (_, Depth::I32) => write!(f, "{name}, 32-bit"),
            (_, Depth::F32) => write!(f, "{name}, 32-bit float"),
        }
    }
}

pub fn write(path: &Path, a: &Audio, format: &Format) -> Result<(), String> {
    if format.ext == "wav" {
        return write_wav(path, a, format.depth);
    }
    format.check()?;
    let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let mut c = ffmpeg();
    c.args(["-v", "error", "-y", "-f", "f32le"]);
    c.args(["-ar", &a.sample_rate.to_string(), "-ac", &a.channels.len().to_string(), "-i", "pipe:0"]);
    let big = matches!(format.ext.as_str(), "aif" | "aiff");
    let codec = match (format.codec, format.depth) {
        (Codec::Pcm, d) => match (d, big) {
            (Depth::I16, true) => "pcm_s16be",
            (Depth::I16, false) => "pcm_s16le",
            (Depth::I24, true) => "pcm_s24be",
            (Depth::I24, false) => "pcm_s24le",
            (Depth::I32, true) => "pcm_s32be",
            (Depth::I32, false) => "pcm_s32le",
            (Depth::F32, true) => "pcm_f32be",
            (Depth::F32, false) => "pcm_f32le",
        },
        (Codec::Flac, _) => "flac",
        (Codec::Alac, _) => "alac",
        (Codec::Mp3, _) => "libmp3lame",
        (Codec::Aac, _) => "aac",
        (Codec::Vorbis, _) => "libvorbis",
        (Codec::Opus, _) => "libopus",
    };
    c.args(["-c:a", codec]);
    if format.codec.is_lossless() {
        if format.depth == Depth::I16 {
            c.args(["-af", "aresample=dither_method=triangular"]);
        }
        let planar = format.codec == Codec::Alac;
        match (format.codec, format.depth) {
            (Codec::Pcm, _) => {}
            (_, Depth::I16) => {
                c.args(["-sample_fmt", if planar { "s16p" } else { "s16" }]);
            }
            _ => {
                c.args(["-sample_fmt", if planar { "s32p" } else { "s32" }, "-bits_per_raw_sample", "24"]);
            }
        }
    } else {
        // A stereo music track doubles the channels of a mono recording.
        let kbps = format.kbps.max(8) as usize * a.channels.len() / format.channels.clamp(1, a.channels.len());
        c.args(["-b:a", &format!("{kbps}k")]);
        if format.codec == Codec::Opus && ![8000, 12_000, 16_000, 24_000, 48_000].contains(&a.sample_rate) {
            c.args(["-ar", "48000"]);
        }
    }
    // The prefix keeps a name with a dash or a colon from being read as something else.
    let mut target = std::ffi::OsString::from("file:");
    target.push(path);
    let mut child =
        c.arg(target).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| fail(&e))?;
    let mut pipe = std::io::BufWriter::with_capacity(1 << 16, child.stdin.take().ok_or("no pipe to ffmpeg")?);
    let sent = (0..a.len())
        .try_for_each(|i| a.channels.iter().try_for_each(|c| pipe.write_all(&c[i].to_le_bytes())))
        .and_then(|_| pipe.flush());
    drop(pipe);
    let done = child.wait_with_output().map_err(|e| fail(&e))?;
    if !done.status.success() {
        return Err(fail(&String::from_utf8_lossy(&done.stderr).trim()));
    }
    sent.map_err(|e| fail(&e))
}

pub fn write_wav(path: &Path, a: &Audio, depth: Depth) -> Result<(), String> {
    let fail = |e: hound::Error| format!("{}: {e}", path.display());
    let (bits, fmt) = match depth {
        Depth::I16 => (16, hound::SampleFormat::Int),
        Depth::I24 => (24, hound::SampleFormat::Int),
        Depth::I32 => (32, hound::SampleFormat::Int),
        Depth::F32 => (32, hound::SampleFormat::Float),
    };
    let spec = hound::WavSpec {
        channels: a.channels.len() as u16,
        sample_rate: a.sample_rate,
        bits_per_sample: bits,
        sample_format: fmt,
    };
    let mut w = hound::WavWriter::create(path, spec).map_err(fail)?;
    // Triangular dither, so 16-bit fades do not turn into distortion.
    let mut seed = 0x2545_f491u32;
    let mut rnd = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as f32 / u32::MAX as f32
    };
    for i in 0..a.len() {
        for c in &a.channels {
            match depth {
                Depth::F32 => w.write_sample(c[i]),
                Depth::I16 => {
                    let v = c[i] * 32767.0 + rnd() - rnd();
                    w.write_sample(v.round().clamp(-32768.0, 32767.0) as i32)
                }
                Depth::I32 => w.write_sample((c[i] as f64 * 2_147_483_647.0).round() as i32),
                Depth::I24 => w.write_sample(
                    (c[i] as f64 * 8_388_607.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32,
                ),
            }
            .map_err(fail)?;
        }
    }
    w.finalize().map_err(fail)?;
    if a.channels.len() == 1 {
        centre_mono(path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// hound marks the only channel of an extensible header as front left, which
/// players then send to one speaker. Rewrites the channel mask to front centre.
fn centre_mono(path: &Path) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut f = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
    let mut head = [0u8; 44];
    f.read_exact(&mut head)?;
    let extensible = &head[12..16] == b"fmt " && head[20..22] == [0xfe, 0xff];
    if extensible {
        f.seek(SeekFrom::Start(40))?;
        f.write_all(&4u32.to_le_bytes())?;
    }
    Ok(())
}
