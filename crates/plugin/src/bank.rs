//! Engine switching and noise-profile handling, independent of the host.
use voiceclean_core::realtime::{Profile, Realtime, RealtimeParams, FFT_SIZES};

/// Largest bin count of any FFT size, so profile buffers never grow in process().
const MAX_BINS: usize = FFT_SIZES[FFT_SIZES.len() - 1] / 2 + 1;

pub struct Bank {
    engines: Vec<Realtime>,
    active: usize,
    channels: usize,
    profile: Profile,
    has_profile: bool,
    learning: bool,
}

pub fn empty_profile() -> Profile {
    Profile { sample_rate: 0.0, power: Vec::with_capacity(MAX_BINS) }
}

pub fn copy_profile(dst: &mut Profile, src: &Profile) {
    dst.sample_rate = src.sample_rate;
    dst.power.clear();
    dst.power.extend_from_slice(&src.power);
}

impl Bank {
    /// Builds one engine per FFT size. Allocates, so call it from activate().
    pub fn new(sample_rate: f32, channels: usize, params: RealtimeParams, active: usize, stored: Option<&Profile>) -> Self {
        let mut b = Self {
            engines: FFT_SIZES.iter().map(|&n| Realtime::new(sample_rate, channels, n, params)).collect(),
            active: active.min(FFT_SIZES.len() - 1),
            channels,
            profile: empty_profile(),
            has_profile: false,
            learning: false,
        };
        if let Some(p) = stored {
            b.load_profile(p);
        }
        b
    }

    pub fn latency(&self) -> usize {
        self.engines[self.active].latency()
    }

    pub fn has_profile(&self) -> bool {
        self.has_profile
    }

    pub fn learning(&self) -> bool {
        self.learning
    }

    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    /// Replaces the profile. Ignores empty or oversized input.
    pub fn load_profile(&mut self, p: &Profile) {
        if p.power.len() < 2 || p.power.len() > MAX_BINS || p.sample_rate <= 0.0 {
            return;
        }
        copy_profile(&mut self.profile, p);
        self.has_profile = true;
        self.apply_profile();
    }

    fn apply_profile(&mut self) {
        let p = self.has_profile.then_some(&self.profile);
        let e = &mut self.engines[self.active];
        e.set_profile(p);
    }

    pub fn clear_profile(&mut self) {
        self.has_profile = false;
        self.profile.power.clear();
        self.apply_profile();
    }

    /// Switches engine. Returns true when the index changed. The new engine is
    /// reset because it holds audio from the last time it ran.
    pub fn select(&mut self, idx: usize) -> bool {
        let idx = idx.min(self.engines.len() - 1);
        if idx == self.active {
            return false;
        }
        self.active = idx;
        self.engines[idx].reset();
        self.apply_profile();
        let e = &mut self.engines[idx];
        if self.learning {
            e.start_learning();
        }
        true
    }

    /// Returns true when a learn pass just finished and produced a new profile.
    pub fn set_learning(&mut self, on: bool) -> bool {
        if on == self.learning {
            return false;
        }
        self.learning = on;
        let e = &mut self.engines[self.active];
        if on {
            e.start_learning();
            false
        } else if e.finish_learning(&mut self.profile) {
            self.has_profile = true;
            true
        } else {
            false
        }
    }

    pub fn process(&mut self, params: RealtimeParams, io: &mut [&mut [f32]]) {
        let e = &mut self.engines[self.active];
        e.set_params(params);
        let n = io.iter().map(|c| c.len()).min().unwrap_or(0);
        let ch = io.len().min(self.channels);
        let mut frame = [0.0f32; 2];
        for i in 0..n {
            for c in 0..ch {
                frame[c] = io[c][i];
            }
            e.tick(&mut frame[..self.channels]);
            for c in 0..ch {
                io[c][i] = frame[c];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nice_assert_no_alloc::assert_no_alloc as process_wrapper;

    fn noise(seed: &mut u32, len: usize, amp: f32) -> Vec<f32> {
        (0..len)
            .map(|_| {
                *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                ((*seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * amp
            })
            .collect()
    }

    #[test]
    fn switching_and_learning_do_not_allocate() {
        let params = RealtimeParams::default();
        let mut bank = Bank::new(48000.0, 2, params, 2, None);
        let mut seed = 1;
        let mut l = noise(&mut seed, 4800, 0.1);
        let mut r = l.clone();
        process_wrapper(|| {
            assert!(bank.set_learning(true) == false);
            bank.process(params, &mut [&mut l[..], &mut r[..]]);
            assert!(bank.set_learning(false));
            for idx in [0, 3, 1, 2] {
                assert!(bank.select(idx));
                bank.process(params, &mut [&mut l[..], &mut r[..]]);
            }
            bank.clear_profile();
        });
        assert!(l.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn profile_follows_the_engine_and_flush_silences_it() {
        let params = RealtimeParams::default();
        let mut bank = Bank::new(48000.0, 1, params, 2, None);
        let mut seed = 7;
        bank.set_learning(true);
        bank.process(params, &mut [&mut noise(&mut seed, 24000, 0.1)[..]]);
        assert!(bank.set_learning(false));
        assert_eq!(bank.profile().power.len(), 2048 / 2 + 1);
        assert!(bank.select(0) && bank.has_profile());
        assert_eq!(bank.latency(), 512);
        let mut zeros = vec![0.0f32; 4096];
        bank.process(params, &mut [&mut zeros[..]]);
        assert!(zeros.iter().all(|v| v.abs() < 1e-6), "stale audio leaked after switch");
        bank.clear_profile();
        assert!(!bank.has_profile());
    }
}
