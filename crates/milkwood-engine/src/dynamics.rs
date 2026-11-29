//! Channel dynamics: gate, compressor and de-esser. All three are
//! stereo-linked (one gain for both sides) and add no latency.

use crate::biquad::{Biquad, FilterKind};
use crate::params::{CompressorParams, DeEsserParams, GateParams};

/// 20 / ln(10): natural log of a linear level to decibels.
const LN_TO_DB: f32 = 8.685_89;
/// ln(10) / 20: decibels to the exponent of a linear gain.
const DB_TO_LN: f32 = 0.115_129_25;

#[inline]
fn to_db(level: f32) -> f32 {
    (level + 1e-9).ln() * LN_TO_DB
}

#[inline]
fn to_gain(db: f32) -> f32 {
    (db * DB_TO_LN).exp()
}

/// Per-sample coefficient of a one-pole smoother with the given time constant.
fn coeff(ms: f32, sample_rate: f32) -> f32 {
    1.0 - (-1.0 / (ms.max(0.01) * 0.001 * sample_rate)).exp()
}

/// Gate with range: below the threshold the signal is turned down by
/// `range_db` instead of being cut off, which sounds less abrupt on speech.
#[derive(Clone)]
pub(crate) struct Gate {
    open: bool,
    hold: u32,
    gain: f32,
    open_level: f32,
    close_level: f32,
    floor: f32,
    hold_samples: u32,
    attack: f32,
    release: f32,
}

impl Gate {
    pub fn new(sample_rate: f32) -> Self {
        let mut g = Self {
            open: true,
            hold: 0,
            gain: 1.0,
            open_level: 0.0,
            close_level: 0.0,
            floor: 1.0,
            hold_samples: 0,
            attack: 1.0,
            release: 1.0,
        };
        g.set(&GateParams::default(), sample_rate);
        g
    }

    pub fn set(&mut self, p: &GateParams, sample_rate: f32) {
        self.open_level = to_gain(p.threshold_db);
        // Closes 3 dB below where it opens, so it does not chatter.
        self.close_level = to_gain(p.threshold_db - 3.0);
        self.floor = to_gain(-p.range_db.abs());
        self.hold_samples = (p.hold_ms.max(0.0) * 0.001 * sample_rate) as u32;
        self.attack = coeff(p.attack_ms, sample_rate);
        self.release = coeff(p.release_ms, sample_rate);
    }

    /// Takes the peak of the current frame and returns the gain to apply.
    /// The hold time bridges the zero crossings of the waveform.
    #[inline]
    pub fn tick(&mut self, level: f32) -> f32 {
        if level > self.open_level {
            self.open = true;
            self.hold = self.hold_samples;
        } else if self.hold > 0 {
            self.hold -= 1;
        } else if level < self.close_level {
            self.open = false;
        }
        let target = if self.open { 1.0 } else { self.floor };
        let c = if target > self.gain {
            self.attack
        } else {
            self.release
        };
        self.gain += (target - self.gain) * c;
        self.gain
    }
}

/// Feed-forward compressor with a soft knee.
#[derive(Clone)]
pub(crate) struct Compressor {
    /// Current gain reduction in dB (zero or negative).
    reduction_db: f32,
    threshold_db: f32,
    /// `1 / ratio - 1`: gain change per dB above the threshold.
    slope: f32,
    knee_db: f32,
    makeup_db: f32,
    attack: f32,
    release: f32,
}

impl Compressor {
    pub fn new(sample_rate: f32) -> Self {
        let mut c = Self {
            reduction_db: 0.0,
            threshold_db: 0.0,
            slope: 0.0,
            knee_db: 0.0,
            makeup_db: 0.0,
            attack: 1.0,
            release: 1.0,
        };
        c.set(&CompressorParams::default(), sample_rate);
        c
    }

    pub fn set(&mut self, p: &CompressorParams, sample_rate: f32) {
        self.threshold_db = p.threshold_db;
        self.slope = 1.0 / p.ratio.max(1.0) - 1.0;
        self.knee_db = p.knee_db.max(0.0);
        self.makeup_db = p.makeup_db;
        self.attack = coeff(p.attack_ms, sample_rate);
        self.release = coeff(p.release_ms, sample_rate);
    }

    /// Current gain reduction as a linear factor, without make-up gain.
    pub fn reduction(&self) -> f32 {
        to_gain(self.reduction_db)
    }

    /// Takes the peak of the current frame and returns the gain to apply,
    /// make-up gain included.
    #[inline]
    pub fn tick(&mut self, level: f32) -> f32 {
        let over = to_db(level) - self.threshold_db;
        let knee = self.knee_db;
        let target = if 2.0 * over < -knee {
            0.0
        } else if knee > 0.0 && 2.0 * over.abs() <= knee {
            let x = over + knee / 2.0;
            self.slope * x * x / (2.0 * knee)
        } else {
            self.slope * over
        };
        let c = if target < self.reduction_db {
            self.attack
        } else {
            self.release
        };
        self.reduction_db += (target - self.reduction_db) * c;
        to_gain(self.reduction_db + self.makeup_db)
    }
}

/// De-esser: a dynamic high shelf. A steep high-pass listens for sibilance;
/// while it is louder than the threshold, the highs are turned down. The
/// shelf is first order, built from a one-pole low-pass and its exact
/// remainder, so with no reduction the output equals the input.
#[derive(Clone)]
pub(crate) struct DeEsser {
    detector: [Biquad; 2],
    low: [f32; 2],
    shelf: f32,
    reduction_db: f32,
    threshold_db: f32,
    range_db: f32,
    attack: f32,
    release: f32,
}

impl DeEsser {
    pub fn new(sample_rate: f32) -> Self {
        let mut d = Self {
            detector: [Biquad::bypass(); 2],
            low: [0.0; 2],
            shelf: 1.0,
            reduction_db: 0.0,
            threshold_db: 0.0,
            range_db: 0.0,
            attack: 1.0,
            release: 1.0,
        };
        d.set(&DeEsserParams::default(), sample_rate);
        d
    }

    pub fn set(&mut self, p: &DeEsserParams, sample_rate: f32) {
        for f in &mut self.detector {
            f.set(FilterKind::HighPass, sample_rate, p.freq_hz, 0.707, 0.0);
        }
        // The shelf starts a little below the detector, so the cut is well
        // under way at the sibilant frequencies.
        let corner = (p.freq_hz * 0.7).min(sample_rate * 0.45);
        self.shelf = 1.0 - (-std::f32::consts::TAU * corner / sample_rate).exp();
        self.threshold_db = p.threshold_db;
        self.range_db = p.range_db.abs();
        self.attack = coeff(0.5, sample_rate);
        self.release = coeff(60.0, sample_rate);
    }

    /// Processes one frame. Mono strips pass `stereo = false` and use only
    /// the left result.
    #[inline]
    pub fn tick(&mut self, left: f32, right: f32, stereo: bool) -> (f32, f32) {
        let heard_l = self.detector[0].tick(left);
        let heard_r = if stereo {
            self.detector[1].tick(right)
        } else {
            0.0
        };
        let over = to_db(heard_l.abs().max(heard_r.abs())) - self.threshold_db;
        // Three quarters of the excess, up to the range.
        let target = -(over.max(0.0) * 0.75).min(self.range_db);
        let c = if target < self.reduction_db {
            self.attack
        } else {
            self.release
        };
        self.reduction_db += (target - self.reduction_db) * c;
        let cut = to_gain(self.reduction_db) - 1.0;
        self.low[0] += self.shelf * (left - self.low[0]);
        self.low[1] += self.shelf * (right - self.low[1]);
        (
            left + (left - self.low[0]) * cut,
            right + (right - self.low[1]) * cut,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    fn sine(freq: f32, amplitude: f32, i: usize) -> f32 {
        amplitude * (std::f32::consts::TAU * freq * i as f32 / SR).sin()
    }

    #[test]
    fn gate_turns_down_quiet_signal_and_passes_loud_signal() {
        let mut gate = Gate::new(SR);
        gate.set(
            &GateParams {
                on: true,
                threshold_db: -40.0,
                range_db: 20.0,
                ..Default::default()
            },
            SR,
        );
        let mut gain = 1.0;
        for i in 0..48_000 {
            gain = gate.tick(sine(200.0, 0.001, i).abs());
        }
        assert!((gain - 0.1).abs() < 0.01, "closed gain {gain}");
        for i in 0..4_800 {
            gain = gate.tick(sine(200.0, 0.1, i).abs());
        }
        assert!(gain > 0.99, "open gain {gain}");
    }

    #[test]
    fn gate_stays_open_through_zero_crossings() {
        let mut gate = Gate::new(SR);
        gate.set(
            &GateParams {
                on: true,
                threshold_db: -40.0,
                ..Default::default()
            },
            SR,
        );
        let mut lowest = 1.0f32;
        for i in 0..48_000 {
            let g = gate.tick(sine(100.0, 0.1, i).abs());
            if i > 4_800 {
                lowest = lowest.min(g);
            }
        }
        assert!(lowest > 0.99, "gain dipped to {lowest}");
    }

    #[test]
    fn compressor_follows_its_ratio() {
        let mut comp = Compressor::new(SR);
        comp.set(
            &CompressorParams {
                on: true,
                threshold_db: -20.0,
                ratio: 4.0,
                knee_db: 0.0,
                makeup_db: 0.0,
                ..Default::default()
            },
            SR,
        );
        let mut gain = 1.0;
        for _ in 0..48_000 {
            gain = comp.tick(1.0);
        }
        // 20 dB over at 4:1 leaves 5 dB over: 15 dB of reduction.
        assert!((to_db(gain) + 15.0).abs() < 0.1, "gain {} dB", to_db(gain));
        for _ in 0..48_000 {
            gain = comp.tick(0.05);
        }
        assert!((gain - 1.0).abs() < 0.01, "below threshold: {gain}");
    }

    #[test]
    fn compressor_makeup_raises_quiet_signal() {
        let mut comp = Compressor::new(SR);
        comp.set(
            &CompressorParams {
                on: true,
                makeup_db: 6.0,
                ..Default::default()
            },
            SR,
        );
        let mut gain = 1.0;
        for _ in 0..48_000 {
            gain = comp.tick(0.001);
        }
        assert!((to_db(gain) - 6.0).abs() < 0.1);
    }

    #[test]
    fn de_esser_cuts_sibilance_and_leaves_the_voice_alone() {
        let params = DeEsserParams {
            on: true,
            freq_hz: 6_000.0,
            threshold_db: -30.0,
            range_db: 8.0,
        };
        let peak_after = |freq: f32| {
            let mut d = DeEsser::new(SR);
            d.set(&params, SR);
            let mut peak = 0.0f32;
            for i in 0..48_000 {
                let (l, _) = d.tick(sine(freq, 0.25, i), 0.0, false);
                if i > 24_000 {
                    peak = peak.max(l.abs());
                }
            }
            peak
        };
        let hiss = peak_after(9_000.0);
        // A first-order shelf with 8 dB of range cuts about 4 dB at 9 kHz.
        assert!(hiss < 0.25 * 0.68, "9 kHz only fell to {hiss}");
        let voice = peak_after(300.0);
        assert!((voice - 0.25).abs() < 0.005, "300 Hz changed to {voice}");
    }
}
