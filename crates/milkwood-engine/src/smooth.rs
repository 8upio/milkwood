/// One-pole parameter smoother, so gain changes do not produce zipper noise.
#[derive(Clone, Copy, Debug)]
pub struct Smoothed {
    current: f32,
    target: f32,
    coeff: f32,
}

impl Smoothed {
    /// `time_ms` is the time constant of the exponential approach.
    pub fn new(value: f32, sample_rate: f32, time_ms: f32) -> Self {
        let coeff = (-1.0 / (time_ms * 0.001 * sample_rate)).exp();
        Self {
            current: value,
            target: value,
            coeff,
        }
    }

    pub fn set(&mut self, target: f32) {
        self.target = target;
    }

    #[inline]
    pub fn tick(&mut self) -> f32 {
        self.current = self.target + (self.current - self.target) * self.coeff;
        self.current
    }

    pub fn current(&self) -> f32 {
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approaches_target_without_jump() {
        let mut s = Smoothed::new(0.0, 48_000.0, 10.0);
        s.set(1.0);
        let first = s.tick();
        assert!(first > 0.0 && first < 0.01);
        for _ in 0..48_000 {
            s.tick();
        }
        assert!((s.current() - 1.0).abs() < 1e-4);
    }
}
