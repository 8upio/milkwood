//! Channel strip: gain, phase, high-pass, gate, 4-band EQ, compressor,
//! de-esser, mute, fader, pan or balance. Mono strips read only the left
//! input.

use crate::biquad::{Biquad, FilterKind};
use crate::db_to_gain;
use crate::dynamics::{Compressor, DeEsser, Gate};
use crate::params::{ChannelParams, MAX_AUX, OFF_DB};
use crate::smooth::Smoothed;

#[derive(Clone)]
pub(crate) struct Strip {
    sample_rate: f32,
    pub params: ChannelParams,
    hpf: [Biquad; 2],
    eq: [[Biquad; 4]; 2],
    gate: Gate,
    compressor: Compressor,
    de_esser: DeEsser,
    gain: Smoothed,
    level_l: Smoothed,
    level_r: Smoothed,
    /// Linear send gains: target for this block and value at the end of the
    /// previous one. The engine ramps between them.
    pub send_gain: [f32; MAX_AUX],
    pub send_prev: [f32; MAX_AUX],
    /// Lowest compressor gain of the last block (1.0 = no reduction).
    pub compressor_gain: f32,
}

impl Strip {
    pub fn new(sample_rate: f32) -> Self {
        let mut s = Self {
            sample_rate,
            params: ChannelParams::default(),
            hpf: [Biquad::bypass(); 2],
            eq: [[Biquad::bypass(); 4]; 2],
            gate: Gate::new(sample_rate),
            compressor: Compressor::new(sample_rate),
            de_esser: DeEsser::new(sample_rate),
            gain: Smoothed::new(1.0, sample_rate, 10.0),
            level_l: Smoothed::new(0.0, sample_rate, 10.0),
            level_r: Smoothed::new(0.0, sample_rate, 10.0),
            send_gain: [0.0; MAX_AUX],
            send_prev: [0.0; MAX_AUX],
            compressor_gain: 1.0,
        };
        s.set_params(ChannelParams::default());
        s
    }

    /// Back to defaults with cleared filter state, for a freshly added channel.
    pub fn reset(&mut self) {
        *self = Self::new(self.sample_rate);
    }

    pub fn set_params(&mut self, p: ChannelParams) {
        let sr = self.sample_rate;
        for side in 0..2 {
            self.hpf[side].set(FilterKind::HighPass, sr, p.hpf_hz, 0.707, 0.0);
            for (f, b) in self.eq[side].iter_mut().zip(p.eq.iter()) {
                if b.gain_db.abs() < 0.01 {
                    f.make_bypass();
                } else {
                    f.set(b.kind, sr, b.freq, b.q, b.gain_db);
                }
            }
        }
        self.gate.set(&p.gate, sr);
        self.compressor.set(&p.compressor, sr);
        self.de_esser.set(&p.de_esser, sr);

        let sign = if p.phase_invert { -1.0 } else { 1.0 };
        self.gain.set(sign * db_to_gain(p.gain_db));

        let fader = if p.mute || p.fader_db <= OFF_DB {
            0.0
        } else {
            db_to_gain(p.fader_db)
        };
        let pan = p.pan.clamp(-1.0, 1.0);
        if p.stereo {
            // Balance: the louder side stays at unity.
            self.level_l.set(fader * (1.0 - pan.max(0.0)));
            self.level_r.set(fader * (1.0 + pan.min(0.0)));
        } else {
            // Constant-power pan law, -3 dB in the centre.
            let angle = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
            self.level_l.set(fader * angle.cos());
            self.level_r.set(fader * angle.sin());
        }

        for (g, s) in self.send_gain.iter_mut().zip(p.sends.iter()) {
            *g = if p.mute || s.level_db <= OFF_DB {
                0.0
            } else {
                db_to_gain(s.level_db)
            };
        }
        self.params = p;
    }

    /// Processes `n` frames. `pre` receives the signal after EQ and dynamics
    /// (before the fader), `post` the signal after fader and pan.
    ///
    /// Order: gain, high-pass, gate, EQ, compressor, de-esser, fader.
    #[allow(clippy::needless_range_loop)]
    pub fn process(
        &mut self,
        n: usize,
        input: &[Vec<f32>; 2],
        pre: &mut [Vec<f32>; 2],
        post: &mut [Vec<f32>; 2],
    ) {
        let p = self.params;
        let stereo = p.stereo;
        let (in_l, in_r) = (&input[0][..n], &input[1][..n]);
        let [pre_l, pre_r] = pre;
        let [post_l, post_r] = post;
        let mut lowest = 1.0f32;
        for i in 0..n {
            let g = self.gain.tick();
            let mut l = in_l[i] * g;
            // Mono strips carry silence on the right until the end, so the
            // linked detectors see only the left side.
            let mut r = if stereo { in_r[i] * g } else { 0.0 };
            if p.hpf_on {
                l = self.hpf[0].tick(l);
                if stereo {
                    r = self.hpf[1].tick(r);
                }
            }
            if p.gate.on {
                let gain = self.gate.tick(l.abs().max(r.abs()));
                l *= gain;
                r *= gain;
            }
            for f in self.eq[0].iter_mut() {
                l = f.tick(l);
            }
            if stereo {
                for f in self.eq[1].iter_mut() {
                    r = f.tick(r);
                }
            }
            if p.compressor.on {
                let gain = self.compressor.tick(l.abs().max(r.abs()));
                lowest = lowest.min(self.compressor.reduction());
                l *= gain;
                r *= gain;
            }
            if p.de_esser.on {
                (l, r) = self.de_esser.tick(l, r, stereo);
            }
            if !stereo {
                r = l;
            }
            pre_l[i] = l;
            pre_r[i] = r;
            post_l[i] = l * self.level_l.tick();
            post_r[i] = r * self.level_r.tick();
        }
        self.compressor_gain = lowest;
    }
}
