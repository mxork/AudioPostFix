//! Review-step previews: cached excerpts and the one player that plays them.
use crate::model;
use crate::player::Player;
use std::sync::Arc;
use voiceclean_core::{Audio, Stage};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Before,
    After,
    Removed,
    /// The detected regions of a stage, joined.
    Found,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Slot {
    pub stage: Stage,
    pub kind: Kind,
}

pub struct PauseInfo {
    pub count: usize,
    pub seconds: f32,
    pub used: bool,
    pub audio: Arc<Audio>,
}

/// One stage run alone on an excerpt. Tracks are before, after, removed.
pub struct Ready {
    /// What the noise stage measured, for its excerpt only.
    pub pauses: Option<PauseInfo>,
    pub tracks: [Arc<Audio>; 3],
    pub boost_db: f32,
}

impl Ready {
    /// `added`: the stage added a track, so the third track is after minus before.
    pub fn new(e: voiceclean_core::preview::Excerpt, added: bool) -> Ready {
        let removed = if added {
            // A mono excerpt can come back stereo, so each side is compared with the one before channel.
            let last = e.before.channels.len() - 1;
            let channels = e.after.channels.iter().enumerate();
            let channels = channels.map(|(c, a)| a.iter().zip(&e.before.channels[c.min(last)]).map(|(a, b)| a - b).collect());
            Audio { sample_rate: e.after.sample_rate, channels: channels.collect() }
        } else {
            e.removed()
        };
        let pauses = e.pauses.map(|p| PauseInfo { count: p.count, seconds: p.seconds, used: p.used, audio: Arc::new(p.audio) });
        Ready { pauses, boost_db: model::boost_db(&removed), tracks: [Arc::new(e.before), Arc::new(e.after), Arc::new(removed)] }
    }
}

#[derive(Default)]
pub struct Preview {
    cache: Vec<(Stage, String, Arc<Ready>)>,
    /// What to play when the excerpt being computed arrives.
    pub pending: Option<(Stage, String, Kind)>,
    pub active: Option<Slot>,
    pub player: Option<Player>,
    /// Gain the boost would give the active track, in dB.
    avail_db: f32,
    /// Gain applied to the active track, in dB.
    pub applied_db: f32,
}

impl Preview {
    pub fn cached(&self, stage: Stage, key: &str) -> Option<Arc<Ready>> {
        self.cache.iter().find(|c| c.0 == stage && c.1 == key).map(|c| c.2.clone())
    }

    pub fn store(&mut self, stage: Stage, key: String, r: Arc<Ready>) {
        self.cache.retain(|c| c.0 != stage);
        self.cache.push((stage, key, r));
    }

    /// Silences the player and forgets a preview that is still being prepared.
    pub fn stop(&mut self) {
        self.player = None;
        self.active = None;
        self.pending = None;
    }

    /// Every press ends what plays or is being prepared. Returns whether `slot` should start:
    /// a press on the button that was already on only stops it.
    pub fn press(&mut self, slot: Slot) -> bool {
        let on = self.active == Some(slot) || self.pending.as_ref().is_some_and(|p| (p.0, p.2) == (slot.stage, slot.kind));
        self.stop();
        !on
    }

    /// Clears the highlight when playback reached the end.
    pub fn tick(&mut self) {
        if self.active.is_some() && !self.player.as_ref().is_some_and(|p| p.playing()) {
            self.stop();
        }
    }

    pub fn play(&mut self, stage: Stage, kind: Kind, r: &Arc<Ready>, boost: bool) {
        let k = match kind {
            Kind::Before => 0,
            Kind::After => 1,
            _ => 2,
        };
        let avail = if kind == Kind::Removed { r.boost_db } else { 0.0 };
        self.start(Slot { stage, kind }, r.tracks[k].clone(), avail, boost);
    }

    /// `quiet` marks a signal that may be boosted, like the pauses.
    pub fn play_found(&mut self, stage: Stage, found: Arc<Audio>, boost: bool, quiet: bool) {
        let avail = if quiet { model::boost_db(&found) } else { 0.0 };
        self.start(Slot { stage, kind: Kind::Found }, found, avail, boost);
    }

    /// Plays from the first sample.
    fn start(&mut self, slot: Slot, audio: Arc<Audio>, avail_db: f32, boost: bool) {
        self.stop();
        self.player = Some(Player::new(vec![audio]));
        self.active = Some(slot);
        self.avail_db = avail_db;
        self.set_boost(boost);
        if let Some(p) = &self.player {
            p.toggle();
        }
    }

    pub fn set_boost(&mut self, on: bool) {
        self.applied_db = if on { self.avail_db } else { 0.0 };
        if let Some(p) = &self.player {
            p.set_gain(0, 10f32.powf(self.applied_db / 20.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Arc<Ready> {
        let a = || Arc::new(Audio { sample_rate: 100, channels: vec![vec![0.1; 1000]] });
        Arc::new(Ready { pauses: None, tracks: [a(), a(), a()], boost_db: 12.0 })
    }

    #[test]
    fn ready_keeps_the_pauses_the_stage_measured() {
        let audio = Audio { sample_rate: 100, channels: vec![vec![0.1; 100]] };
        let p = voiceclean_core::preview::Pauses { count: 3, seconds: 0.8, used: false, audio: audio.clone() };
        let e = voiceclean_core::preview::Excerpt { at: 0..100, before: audio.clone(), after: audio, pauses: Some(p) };
        let r = Ready::new(e, false);
        let p = r.pauses.unwrap();
        assert_eq!((p.count, p.used, p.audio.len()), (3, false, 100));
    }

    #[test]
    fn cache_is_per_stage_and_key() {
        let mut p = Preview::default();
        p.store(Stage::Denoise, "15".into(), ready());
        assert!(p.cached(Stage::Denoise, "15").is_some());
        assert!(p.cached(Stage::Denoise, "20").is_none());
        assert!(p.cached(Stage::Deess, "15").is_none());
        p.store(Stage::Denoise, "20".into(), ready());
        assert!(p.cached(Stage::Denoise, "15").is_none());
    }

    #[test]
    fn every_press_starts_from_the_beginning() {
        let (mut p, r) = (Preview::default(), ready());
        p.play(Stage::Denoise, Kind::Before, &r, true);
        p.player.as_ref().unwrap().seek(400.0);
        p.play(Stage::Denoise, Kind::Removed, &r, true);
        assert_eq!(p.player.as_ref().unwrap().shared.position(), 0.0);
        assert_eq!(p.active, Some(Slot { stage: Stage::Denoise, kind: Kind::Removed }));
        assert_eq!(p.applied_db, 12.0);
        p.play(Stage::Denoise, Kind::After, &r, true);
        assert_eq!(p.applied_db, 0.0);
    }

    #[test]
    fn one_press_stops_playback_and_preparation() {
        let (mut p, r) = (Preview::default(), ready());
        let after = Slot { stage: Stage::Deess, kind: Kind::After };
        p.play(after.stage, after.kind, &r, false);
        assert!(!p.press(after) && p.player.is_none() && p.active.is_none());
        // While one preview is prepared, the old sound is already off.
        p.play(after.stage, after.kind, &r, false);
        let other = Slot { stage: Stage::Denoise, kind: Kind::Before };
        assert!(p.press(other) && p.player.is_none());
        p.pending = Some((other.stage, "15".into(), other.kind));
        assert!(!p.press(other) && p.pending.is_none());
        // Another button of the same stage takes over from the one being prepared.
        p.pending = Some((other.stage, "15".into(), other.kind));
        assert!(p.press(Slot { stage: Stage::Denoise, kind: Kind::After }));
    }

    #[test]
    fn stops_when_playback_has_ended() {
        let (mut p, r) = (Preview::default(), ready());
        p.play(Stage::Deess, Kind::After, &r, false);
        // With no audio device nothing plays, which looks the same as the end.
        if !p.player.as_ref().unwrap().playing() {
            p.tick();
            assert!(p.active.is_none() && p.player.is_none());
        }
    }
}
