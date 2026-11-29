//! Stereo-linked peak limiter with a short look-ahead and a hard clip as the
//! last line of defence. Works on sample peaks; true-peak limiting needs
//! oversampling and is not implemented yet.

const LOOKAHEAD: usize = 64;

pub(crate) struct Limiter {
    delay: [[f32; LOOKAHEAD]; 2],
    pos: usize,
    env: f32,
    attack: f32,
    release: f32,
}

impl Limiter {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            delay: [[0.0; LOOKAHEAD]; 2],
            pos: 0,
            env: 1.0,
            // Reaches about 99 % of the target within the look-ahead window.
            attack: 1.0 - (-4.6 / LOOKAHEAD as f32).exp(),
            release: 1.0 - (-1.0 / (0.1 * sample_rate)).exp(),
        }
    }

    /// Limits in place and returns the lowest gain applied in this block.
    pub fn process(&mut self, left: &mut [f32], right: &mut [f32], ceiling: f32) -> f32 {
        let mut min_gain = 1.0f32;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let peak = l.abs().max(r.abs());
            let target = if peak > ceiling { ceiling / peak } else { 1.0 };
            let coeff = if target < self.env {
                self.attack
            } else {
                self.release
            };
            self.env += (target - self.env) * coeff;
            min_gain = min_gain.min(self.env);

            let dl = std::mem::replace(&mut self.delay[0][self.pos], *l);
            let dr = std::mem::replace(&mut self.delay[1][self.pos], *r);
            self.pos = (self.pos + 1) % LOOKAHEAD;
            *l = (dl * self.env).clamp(-ceiling, ceiling);
            *r = (dr * self.env).clamp(-ceiling, ceiling);
        }
        min_gain
    }
}
