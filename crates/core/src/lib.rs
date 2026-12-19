//! Voice cleanup: whole-file processing in [`offline`], live in [`realtime`].
pub mod analysis;
pub mod audacity;
pub mod denoise;
pub mod filters;
#[cfg(feature = "files")]
pub mod io;
pub mod level;
pub mod mix;
pub mod offline;
pub mod preview;
pub mod realtime;
pub mod repair;
pub mod resample;
pub mod room;
pub mod stft;
pub mod ticks;
pub mod tone;
pub mod wpe;

pub use mix::{MusicBed, MusicMix};
pub use denoise::DenoiseStyle;
pub use tone::EqStyle;
pub use level::{Compressor, Expander};
pub use room::{Room, RoomKind};
pub use offline::{voice_over_noise, working_gain, analyze, process, Loudness, Report, Sensitivity, Settings, ASSUMED_T60, Stage};

#[derive(Clone, Debug, Default)]
pub struct Audio {
    pub sample_rate: u32,
    /// One vector per channel, all the same length.
    pub channels: Vec<Vec<f32>>,
}

impl Audio {
    pub fn len(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
