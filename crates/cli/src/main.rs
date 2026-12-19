use clap::{Parser, ValueEnum};
use std::path::PathBuf;
use std::process::ExitCode;
use voiceclean_core::{
    analyze, io, level, offline::list_hz, process, voice_over_noise, Compressor, DenoiseStyle, EqStyle, Expander, Loudness, MusicBed, MusicMix, Report,
    Room, RoomKind, Sensitivity, Settings,
};

#[derive(Clone, Copy, ValueEnum)]
enum RoomArg {
    Off,
    Booth,
    Studio,
    Cozy,
}

#[derive(Clone, Copy, ValueEnum)]
enum DepthArg {
    #[value(name = "16")]
    I16,
    #[value(name = "24")]
    I24,
    #[value(name = "32f")]
    F32,
}

#[derive(Clone, Copy, ValueEnum)]
enum EqArg {
    Off,
    /// At most 3 dB, for the steady colour of the microphone and the room
    Gentle,
    /// At most 5 dB toward an average voice, and bands that duck while boxy or harsh
    Full,
}

#[derive(Clone, Copy, ValueEnum)]
enum StyleArg {
    /// Each frequency on its own
    Original,
    /// Averaged over frequency where little passes
    Frequency,
    /// The same, with attack and release
    Handrolled,
    /// The same, and only sounds that last open the gain
    Strict,
    /// Audacity's noise reduction
    Audacity,
}

/// Cleans up a voice recording: rumble, hum, noise, reverb, harshness, level.
#[derive(Parser)]
#[command(name = "audiopostfix-cli", version, max_term_width = 90)]
struct Args {
    /// Recording to clean (wav, flac, mp3, m4a, ogg, opus, aiff, ...)
    input: PathBuf,
    /// Output file. With the same ending as the input it keeps that format, bit depth and
    /// bit rate. Formats other than wav need ffmpeg. Optional with --analyze
    #[arg(required_unless_present = "analyze")]
    output: Option<PathBuf>,
    /// Only measure the recording and print what was found
    #[arg(long)]
    analyze: bool,
    /// Overwrite the output file if it exists
    #[arg(short, long)]
    force: bool,

    /// Mix in music from this file. It loops or is cut to the recording's length
    #[arg(long, value_name = "FILE")]
    music_file: Option<PathBuf>,
    /// Music gain in dB. At 0 the music is as loud as the voice
    #[arg(long, alias = "music-level", default_value_t = -9.0, allow_negative_numbers = true, value_name = "DB")]
    music_gain: f32,
    /// How far the music drops while someone speaks, in dB
    #[arg(long, default_value_t = 6.0, value_name = "DB")]
    duck: f32,
    /// Most extra reduction in the music bands the voice needs, in dB
    #[arg(long, default_value_t = 9.0, value_name = "DB")]
    carve: f32,
    /// Ducking times in ms: fall ahead of speech, shortest pause that lets the music rise, rise
    #[arg(long, default_value = "250,800,900", value_delimiter = ',', num_args = 1, value_name = "ATTACK,HOLD,RELEASE")]
    duck_times: Vec<f32>,
    /// What counts as speech for the ducking, in dB under the loud words
    #[arg(long, default_value_t = 28.0, value_name = "DB")]
    duck_threshold: f32,
    /// How far the music must be under the voice in a band to be left alone there, in dB
    #[arg(long, default_value_t = 12.0, value_name = "DB")]
    carve_clearance: f32,
    /// High-pass cutoff in Hz, 0 for off
    #[arg(long, default_value_t = 80.0, value_name = "HZ")]
    highpass: f32,
    /// High-pass roll-off in dB per octave
    #[arg(long, default_value = "24", value_parser = ["12", "24", "36", "48"], value_name = "DB")]
    slope: String,
    /// Noise reduction in dB, 0 for off. Estimated from the recording when absent
    #[arg(long, value_name = "DB")]
    denoise: Option<f32>,
    /// Version of the noise gain, for comparison
    #[arg(long, value_enum, default_value = "handrolled")]
    denoise_style: StyleArg,
    /// Skip reverb and echo removal
    #[arg(long)]
    no_deverb: bool,
    /// Reverb removal strength, 0 to 1
    #[arg(long, default_value_t = 0.7, value_name = "0-1")]
    deverb_strength: f32,
    /// Reverb time in seconds. Measured when absent
    #[arg(long, value_name = "SECONDS")]
    deverb_time: Option<f32>,
    /// Soften mouse clicks and glitches. Takes a sensitivity from 0 to 1, or uses 0.5
    #[arg(long, num_args = 0..=1, default_missing_value = "0.5", value_name = "0-1")]
    declick: Option<f32>,
    /// How hard found clicks are repaired, 0 to 1. Above 0.5 it reaches further in quiet places
    #[arg(long, default_value_t = 0.8, value_name = "0-1")]
    declick_strength: f32,
    /// Soften mouth sounds and chair creaks. Takes a sensitivity from 0 to 1, or uses 0.3
    #[arg(long, num_args = 0..=1, default_missing_value = "0.3", value_name = "0-1")]
    demouth: Option<f32>,
    /// How hard found mouth sounds are repaired, 0 to 1
    #[arg(long, default_value_t = 0.8, value_name = "0-1")]
    demouth_strength: f32,
    /// Soften desk thumps. Takes a sensitivity from 0 to 1, or uses 0.35
    #[arg(long, num_args = 0..=1, default_missing_value = "0.35", value_name = "0-1")]
    dethump: Option<f32>,
    /// How far thumps are turned down, 0 to 1. 0.5 meets their surroundings
    #[arg(long, default_value_t = 0.8, value_name = "0-1")]
    dethump_strength: f32,
    /// How far plosives are turned down, 0 to 1
    #[arg(long, default_value_t = 0.8, value_name = "0-1")]
    deplosive_strength: f32,
    /// Auto EQ
    #[arg(long, value_enum, default_value = "gentle")]
    eq: EqArg,
    /// De-esser amount 0 to 1, 0 for off
    #[arg(long, default_value_t = 0.3, value_name = "0-1")]
    deess: f32,
    /// Loudness target in LUFS for stereo. Mono files get 3 less. Without it the result is
    /// as loud as the input
    #[arg(long, allow_negative_numbers = true, value_name = "LUFS")]
    loudness: Option<f64>,
    /// Skip the final loudness step
    #[arg(long)]
    no_loudness: bool,
    /// Expander before the compressor: turns pauses down by up to this many dB, 0 for off
    #[arg(long, default_value_t = 8.0, value_name = "DB")]
    expand: f32,
    /// Expander ratio
    #[arg(long, default_value_t = 2.0, value_name = "N")]
    expand_ratio: f32,
    /// Expander threshold, in dB under the loud words. Estimated from the recording when absent
    #[arg(long, value_name = "DB")]
    expand_threshold: Option<f32>,
    /// Expander times in ms: open ahead of a word, wait after it, close
    #[arg(long, default_value = "30,80,250", value_delimiter = ',', num_args = 1, value_name = "OPEN,HOLD,CLOSE")]
    expand_times: Vec<f32>,
    /// Compressor ratio. Higher is stronger, 1 does nothing
    #[arg(long, default_value_t = 2.0, value_name = "N")]
    compress_ratio: f32,
    /// Compressor threshold, in dB under the loud words. Higher compresses more of the voice
    #[arg(long, default_value_t = 4.0, allow_negative_numbers = true, value_name = "DB")]
    compress_threshold: f32,
    /// Width in dB of the bend around the compressor threshold
    #[arg(long, default_value_t = 6.0, value_name = "DB")]
    compress_knee: f32,
    /// Compressor times in ms
    #[arg(long, default_value = "10,100", value_delimiter = ',', num_args = 1, value_name = "ATTACK,RELEASE")]
    compress_times: Vec<f32>,
    /// Room added around the cleaned voice: recorded booth, treated studio or furnished room
    #[arg(long, value_enum, default_value = "off")]
    room: RoomArg,
    /// Level of that room against the voice, in dB
    #[arg(long, default_value_t = -20.0, allow_negative_numbers = true, value_name = "DB")]
    room_level: f32,
    /// Skip the compressor
    #[arg(long)]
    no_compress: bool,
    /// Skip mains hum removal
    #[arg(long)]
    no_dehum: bool,
    /// Skip repair of clipped peaks
    #[arg(long)]
    no_declip: bool,
    /// Repair plosive pops
    #[arg(long)]
    deplosive: bool,
    /// Sample format for lossless output. The input's when absent
    #[arg(long, value_enum)]
    bits: Option<DepthArg>,
    /// Print nothing but errors
    #[arg(short, long)]
    quiet: bool,
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(a: Args) -> Result<(), String> {
    let input = &a.input;
    if let (Some(out), false) = (&a.output, a.analyze) {
        let same = |p: &PathBuf| matches!((p.canonicalize(), out.canonicalize()), (Ok(x), Ok(y)) if x == y);
        if same(input) || a.music_file.as_ref().is_some_and(same) {
            return Err("the output would overwrite an input file".into());
        }
        if out.exists() && !a.force {
            return Err(format!("{} exists, pass --force to overwrite it", out.display()));
        }
    }
    let (audio, source) = io::read_with_format(input)?;
    if a.analyze {
        let d = Sensitivity::default();
        let s = Sensitivity { click: a.declick.unwrap_or(d.click), mouth: a.demouth.unwrap_or(d.mouth), thump: a.dethump.unwrap_or(d.thump) };
        print_report(&analyze(&audio, s));
        return Ok(());
    }
    let path = a.output.as_ref().unwrap();
    let mut format = source.for_path(path)?;
    if let Some(bits) = a.bits {
        if !format.codec.is_lossless() {
            return Err(format!("--bits does not apply to .{} files", format.ext));
        }
        format.depth = match bits {
            DepthArg::I16 => io::Depth::I16,
            DepthArg::I24 => io::Depth::I24,
            DepthArg::F32 if format.codec == io::Codec::Pcm => io::Depth::F32,
            DepthArg::F32 => return Err(format!(".{} files cannot hold 32-bit float", format.ext)),
        };
    }
    format.check()?;
    let bed = match &a.music_file {
        Some(f) => Some(MusicBed::new(io::read(f)?)),
        None => None,
    };
    let needed = a.denoise.is_none() || (a.expand > 0.0 && a.expand_threshold.is_none());
    let over = if needed { voice_over_noise(&audio) } else { None };
    let settings = settings(&a, over, bed)?;
    if let (Some(o), false) = (over, a.quiet) {
        let nr = settings.denoise_db.unwrap_or(0.0);
        let t = settings.expand.map(|e| format!(", expander threshold {:.0} dB under the loud words", e.threshold_db));
        println!("  voice {o:.0} dB over the noise: noise reduction {nr:.0} dB{}", t.unwrap_or_default());
    }
    let mut last = String::new();
    let (out, notes) = process(&audio, &settings, &mut |stage, _| {
        if !a.quiet && stage != last {
            eprintln!("{stage}");
            last = stage.to_string();
        }
    })?;
    io::write(path, &out, &format)?;
    if !a.quiet {
        notes.iter().for_each(|n| println!("  {n}"));
        println!("wrote {} ({format})", path.display());
    }
    Ok(())
}

/// `over` is the distance between the loud words and the noise in dB, if known.
fn settings(a: &Args, over: Option<f32>, bed: Option<MusicBed>) -> Result<Settings, String> {
    let &[attack_ms, hold_ms, release_ms] = &a.duck_times[..] else {
        return Err("--duck-times takes ATTACK,HOLD,RELEASE in ms".into());
    };
    let mix = MusicMix {
        level_db: a.music_gain,
        duck_db: a.duck.max(0.0),
        carve_db: a.carve.max(0.0),
        attack_ms,
        hold_ms,
        release_ms,
        threshold_db: a.duck_threshold,
        clearance_db: a.carve_clearance,
    };
    let &[attack_ms, release_ms] = &a.compress_times[..] else {
        return Err("--compress-times takes ATTACK,RELEASE in ms".into());
    };
    let &[open_ms, hold_ms, close_ms] = &a.expand_times[..] else {
        return Err("--expand-times takes OPEN,HOLD,CLOSE in ms".into());
    };
    let positive = |v: f32| (v > 0.0).then_some(v);
    let denoise = a.denoise.or(over.map(level::fitting_denoise_db)).unwrap_or(15.0);
    let mut expander = Expander { range_db: a.expand, ratio: a.expand_ratio, open_ms, hold_ms, close_ms, ..Expander::default() };
    if let Some(t) = a.expand_threshold.or(over.map(|o| expander.fitting_threshold_db(o, denoise.max(0.0)))) {
        expander.threshold_db = t;
    }
    Ok(Settings {
        declip: !a.no_declip,
        bed: bed.map(|b| MusicBed { mix, ..b }),
        dethump: a.dethump.is_some(),
        deplosive: a.deplosive,
        deplosive_strength: a.deplosive_strength,
        demouth: a.demouth,
        demouth_strength: a.demouth_strength,
        highpass_hz: positive(a.highpass),
        highpass_slope: a.slope.parse().unwrap(),
        dehum: !a.no_dehum,
        declick: a.declick,
        declick_strength: a.declick_strength,
        dethump_sensitivity: a.dethump.unwrap_or(Sensitivity::default().thump),
        dethump_strength: a.dethump_strength,
        denoise_db: positive(denoise),
        denoise_style: match a.denoise_style {
            StyleArg::Original => DenoiseStyle::Original,
            StyleArg::Frequency => DenoiseStyle::Frequency,
            StyleArg::Handrolled => DenoiseStyle::Handrolled,
            StyleArg::Strict => DenoiseStyle::Strict,
            StyleArg::Audacity => DenoiseStyle::Audacity,
        },
        deverb: !a.no_deverb && a.deverb_strength > 0.0,
        deverb_strength: a.deverb_strength.clamp(0.0, 1.0),
        deverb_t60: a.deverb_time.map(|t| t.clamp(0.05, 3.0)),
        auto_eq: match a.eq {
            EqArg::Off => None,
            EqArg::Gentle => Some(EqStyle::Gentle),
            EqArg::Full => Some(EqStyle::Full),
        },
        deess: positive(a.deess),
        compress: (!a.no_compress).then_some(Compressor {
            ratio: a.compress_ratio,
            threshold_db: a.compress_threshold,
            knee_db: a.compress_knee,
            attack_ms,
            release_ms,
        }),
        expand: (a.expand > 0.0).then_some(expander),
        room: match a.room {
            RoomArg::Off => None,
            RoomArg::Booth => Some(RoomKind::Booth),
            RoomArg::Studio => Some(RoomKind::Studio),
            RoomArg::Cozy => Some(RoomKind::Cozy),
        }
        .map(|kind| Room { kind, level_db: a.room_level.min(0.0) }),
        loudness: (!a.no_loudness).then_some(a.loudness.map_or(Loudness::Input, Loudness::Lufs)),
        ..Settings::default()
    })
}

fn print_report(r: &Report) {
    println!("duration    {:.1} s", r.seconds);
    if let Some(l) = r.loudness {
        println!("loudness    {l:.1} LUFS, true peak {:.1} dBTP", r.true_peak_db);
    }
    println!("clipping    {}", if r.clipped { "yes" } else { "no" });
    println!("speech      {:.0} dBFS, noise {:.0} dBFS, {:.1} s of pauses", r.speech_db, r.noise_db, r.gap_seconds);
    println!("hum         {}", if r.hum_hz.is_empty() { "none".into() } else { list_hz(&r.hum_hz) });
    match r.reverb.is_known() {
        true => println!("reverb      T60 {:.2} s{}", r.reverb.t60(), if r.is_reverberant() { "" } else { ", dry" }),
        false => println!("reverb      not measurable"),
    }
    for (t, a) in &r.echoes {
        println!("echo        {:.0} ms at {:.0} dB", t * 1e3, 20.0 * a.log10());
    }
    println!("clicks      {}", r.clicks.len());
    println!("mouth       {} ticks", r.mouth.len());
    println!("thumps      {}", r.thumps.len());
    println!("plosives    {}", r.plosives.len());
    println!("esses       {}", r.esses.len());
    for c in &r.eq {
        println!("suggested EQ {:.1} dB at {:.0} Hz", c.db, c.hz);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The numbers in the help text are written by hand.
    #[test]
    fn default_flags_match_core_defaults() {
        let parse = |flags: &[&str]| Args::parse_from(["audiopostfix-cli", "a.wav", "b.wav"].iter().chain(flags));
        let s = settings(&parse(&[]), None, None).unwrap();
        assert_eq!(format!("{s:?}"), format!("{:?}", Settings::default()));
        let bed = || Some(MusicBed::new(Default::default()));
        assert_eq!(settings(&parse(&[]), None, bed()).unwrap().bed.unwrap().mix, MusicMix::default());
        let a = parse(&["--declick", "--demouth", "--dethump"]);
        let d = Sensitivity::default();
        assert_eq!((a.declick, a.demouth, a.dethump), (Some(d.click), Some(d.mouth), Some(d.thump)));
    }
}
