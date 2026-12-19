//! Biquads (RBJ cookbook) and the Butterworth high-pass.
use std::f64::consts::PI;

#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn norm(b: [f64; 3], a: [f64; 3]) -> Self {
        Self {
            b: b.map(|v| v / a[0]),
            a: [a[1] / a[0], a[2] / a[0]],
            z: [0.0; 2],
        }
    }
    fn w(sr: f64, f: f64, q: f64) -> (f64, f64) {
        let w = 2.0 * PI * (f / sr).min(0.49);
        (w.cos(), w.sin() / (2.0 * q))
    }
    pub fn highpass(sr: f64, f: f64, q: f64) -> Self {
        let (c, al) = Self::w(sr, f, q);
        Self::norm(
            [(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0],
            [1.0 + al, -2.0 * c, 1.0 - al],
        )
    }
    pub fn lowpass(sr: f64, f: f64, q: f64) -> Self {
        let (c, al) = Self::w(sr, f, q);
        Self::norm(
            [(1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0],
            [1.0 + al, -2.0 * c, 1.0 - al],
        )
    }
    pub fn notch(sr: f64, f: f64, q: f64) -> Self {
        let (c, al) = Self::w(sr, f, q);
        Self::norm([1.0, -2.0 * c, 1.0], [1.0 + al, -2.0 * c, 1.0 - al])
    }
    pub fn peaking(sr: f64, f: f64, q: f64, db: f64) -> Self {
        let (c, al) = Self::w(sr, f, q);
        let a = 10f64.powf(db / 40.0);
        Self::norm(
            [1.0 + al * a, -2.0 * c, 1.0 - al * a],
            [1.0 + al / a, -2.0 * c, 1.0 - al / a],
        )
    }
    #[inline]
    pub fn tick(&mut self, x: f32) -> f32 {
        let x = x as f64;
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y as f32
    }
    /// Takes another filter's response and keeps this one's state.
    pub fn retune(&mut self, other: &Self) {
        self.b = other.b;
        self.a = other.a;
    }
    pub fn reset(&mut self) {
        self.z = [0.0; 2];
    }
    pub fn run(mut self, x: &mut [f32]) {
        x.iter_mut().for_each(|s| *s = self.tick(*s));
    }
}

/// Butterworth high-pass. `db_per_octave` is rounded to 12, 24, 36 or 48.
pub fn butterworth_highpass(sr: f64, f: f64, db_per_octave: u32) -> impl Iterator<Item = Biquad> {
    let sections = (db_per_octave / 12).clamp(1, 4) as usize;
    let order = 2 * sections;
    (0..sections).map(move |k| {
        let q = 1.0 / (2.0 * (PI * (2 * k + 1) as f64 / (2 * order) as f64).cos());
        Biquad::highpass(sr, f, q)
    })
}

/// The fixed high-pass at 80 Hz that the detectors listen through.
pub fn cut_rumble(x: &mut [f32], sr: u32) {
    butterworth_highpass(sr as f64, 80.0, 24).for_each(|f| f.run(x));
}

/// Ducks the sibilance band when it is loud relative to the rest of the voice.
#[derive(Clone)]
pub struct DeEsser {
    bp: [Biquad; 2],
    env_band: f32,
    env_rest: f32,
    attack: f32,
    release: f32,
    rest_decay: f32,
    threshold: f32,
    max_cut: f32,
}

impl DeEsser {
    /// `amount` 0..1 sets how early and how deep it acts (12 dB at most).
    pub fn new(sr: f64, amount: f32) -> Self {
        let mut d = Self {
            bp: [
                Biquad::highpass(sr, 4500.0, 0.707),
                Biquad::lowpass(sr, 10000.0, 0.707),
            ],
            env_band: 0.0,
            env_rest: 0.0,
            attack: (-1.0 / (0.001 * sr)).exp() as f32,
            release: (-1.0 / (0.04 * sr)).exp() as f32,
            rest_decay: (-1.0 / (0.4 * sr)).exp() as f32,
            threshold: 1.0,
            max_cut: 1.0,
        };
        d.set_amount(amount);
        d
    }
    pub fn reset(&mut self) {
        self.bp.iter_mut().for_each(Biquad::reset);
        self.env_band = 0.0;
        self.env_rest = 0.0;
    }
    /// Sets the threshold from this voice's own sibilance, 8 dB of cut at most.
    /// `x` is the voice, `active` the level above which it counts as speech.
    pub fn fit(&mut self, x: &[f32], active_db: f32, amount: f32) {
        let active = 10f32.powf(active_db / 10.0);
        let mut ratios = vec![];
        for (i, v) in x.iter().enumerate() {
            self.detect(*v);
            if i % 64 == 0 && self.env_rest > active {
                ratios.push(self.env_band / (self.env_rest + 1e-9));
            }
        }
        self.reset();
        if ratios.len() > 200 {
            let a = amount.clamp(0.0, 1.0);
            // A dull voice has no sibilance to tame, whatever its percentile says.
            let own = crate::analysis::percentile(&ratios, 0.97 - 0.12 * a);
            self.threshold = own.max(10f32.powf(-1.2));
            self.max_cut = 10f32.powf(-(4.0 + 4.0 * a) / 20.0);
        }
    }
    pub fn set_amount(&mut self, amount: f32) {
        let a = amount.clamp(0.0, 1.0);
        // Band power over recent total power at which ducking starts.
        self.threshold = 10f32.powf((-2.0 - 12.0 * a) / 10.0);
        self.max_cut = 10f32.powf(-12.0 * a / 20.0);
    }
    #[inline]
    fn detect(&mut self, x: f32) -> f32 {
        let hp = self.bp[0].tick(x);
        let band = self.bp[1].tick(hp);
        let p = band * band;
        let c = if p > self.env_band { self.attack } else { self.release };
        self.env_band = c * self.env_band + (1.0 - c) * p;
        self.env_rest = (self.rest_decay * self.env_rest) + (1.0 - self.rest_decay) * x * x;
        band
    }
    #[inline]
    pub fn tick(&mut self, x: f32) -> f32 {
        let band = self.detect(x);
        let over = self.env_band / (self.threshold * self.env_rest + 1e-9);
        if over <= 1.0 {
            return x;
        }
        // 3:1 above threshold.
        let g = over.powf(-1.0 / 3.0).max(self.max_cut);
        x - band * (1.0 - g)
    }
}
