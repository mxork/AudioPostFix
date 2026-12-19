//! Short excerpts that let a listener check what one stage adds to the chain.
use crate::offline::{run, Settings, Stage};
use crate::Audio;
use std::ops::Range;

pub const EXCERPT_S: usize = 10;
/// Audio processed for an excerpt, with the excerpt in its middle where the
/// recording allows, so the room and the noise are measured on more than 10 s.
pub const CLIP_S: usize = 30;

/// Positions in the recording, in samples: the excerpt from `start_s`, and the
/// clip around it.
pub fn clip_around(a: &Audio, start_s: f32) -> (Range<usize>, Range<usize>) {
    let sr = a.sample_rate as usize;
    let len = (EXCERPT_S * sr).min(a.len());
    let start = ((start_s.max(0.0) as f64 * sr as f64) as usize).min(a.len() - len);
    let clip = (CLIP_S * sr).min(a.len());
    let from = start.saturating_sub((CLIP_S - EXCERPT_S) / 2 * sr).min(a.len() - clip);
    (start..start + len, from..from + clip)
}

pub struct Excerpt {
    /// Position in the recording, in samples.
    pub at: Range<usize>,
    /// The enabled stages up to this one.
    pub before: Audio,
    /// The same with this stage.
    pub after: Audio,
    /// For the noise stage.
    pub pauses: Option<Pauses>,
}

/// The pauses the noise stage measured in and around the excerpt.
pub struct Pauses {
    pub count: usize,
    pub seconds: f32,
    /// False when there were none, and the quietest moments at each frequency
    /// were used instead.
    pub used: bool,
    /// Them, back to back, as the noise stage heard them.
    pub audio: Audio,
}

impl Excerpt {
    /// What the stage took out.
    pub fn removed(&self) -> Audio {
        difference(&self.before, &self.after)
    }

    /// What the stage put in.
    pub fn added(&self) -> Audio {
        difference(&self.after, &self.before)
    }
}

fn difference(a: &Audio, b: &Audio) -> Audio {
    let channels = a.channels.iter().zip(&b.channels);
    Audio {
        sample_rate: a.sample_rate,
        channels: channels.map(|(a, b)| a.iter().zip(b).map(|(a, b)| a - b).collect()).collect(),
    }
}

pub fn cut(a: &Audio, r: Range<usize>) -> Audio {
    Audio { sample_rate: a.sample_rate, channels: a.channels.iter().map(|c| c[r.clone()].to_vec()).collect() }
}

/// Runs the chain up to `stage` on the clip around the 10 s from `start_s`.
/// `gain` is the `working_gain` of the whole recording.
pub fn excerpt(a: &Audio, gain: f32, start_s: f32, stage: Stage, s: &Settings) -> Result<Excerpt, String> {
    let sr = a.sample_rate as usize;
    let (at, around) = clip_around(a, start_s);
    let inner = at.start - around.start..at.end - around.start;
    let (mut without, mut with) = s.before_and_after(stage);
    for bed in [&mut without.bed, &mut with.bed].into_iter().flatten() {
        bed.offset_s += around.start as f64 / sr as f64;
    }
    let input = cut(a, around);
    let mut heard = None;
    let (before, after) = rayon::join(
        || run(&input, &without, gain, &mut |_, _| {}, None),
        || run(&input, &with, gain, &mut |_, _| {}, Some(&mut heard)),
    );
    let (mut before, after) = (before?.0, after?.0);
    // A stereo music track widens a mono recording.
    if before.channels.len() < after.channels.len() {
        before.channels = vec![before.channels[0].clone(); after.channels.len()];
    }
    let mut heard = heard.filter(|_| stage == Stage::Denoise);
    if let Some(h) = &mut heard {
        h.audio.channels.iter_mut().flatten().for_each(|v| *v /= gain);
    }
    Ok(Excerpt {
        before: cut(&before, inner.clone()),
        after: cut(&after, inner),
        pauses: heard.map(|h| Pauses {
            count: h.pauses.len(),
            seconds: h.pauses.iter().map(|p| p.len()).sum::<usize>() as f32 / sr as f32,
            used: h.used,
            audio: found(&h.audio, &h.pauses, 0.0),
        }),
        at,
    })
}

/// The detected regions played back to back, each with `context_s` either side
/// and a 100 ms gap after it. At most 60 s.
pub fn found(a: &Audio, regions: &[Range<usize>], context_s: f32) -> Audio {
    let sr = a.sample_rate as usize;
    let ctx = (context_s * sr as f32) as usize;
    let fade = sr / 200;
    let mut channels = vec![vec![]; a.channels.len()];
    let mut end = 0;
    for r in regions {
        let (s, e) = (r.start.saturating_sub(ctx).max(end), (r.end + ctx).min(a.len()));
        if e <= s || channels[0].len() > 60 * sr {
            continue;
        }
        end = e;
        for (o, c) in channels.iter_mut().zip(&a.channels) {
            let n = e - s;
            o.extend(c[s..e].iter().enumerate().map(|(i, v)| v * (i.min(n - 1 - i) as f32 / fade as f32).min(1.0)));
            o.extend(std::iter::repeat_n(0.0, sr / 10));
        }
    }
    Audio { sample_rate: a.sample_rate, channels }
}
