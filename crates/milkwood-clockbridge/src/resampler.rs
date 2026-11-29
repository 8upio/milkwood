/// Streaming resampler with a continuously variable ratio, using 4-point,
/// 3rd-order Hermite interpolation. Keeps a history of 4 input frames.
///
/// `ratio` is input frames consumed per output frame: 1.0 passes through,
/// 1.0001 consumes 100 ppm more input than it produces.
pub struct HermiteResampler {
    channels: usize,
    /// History of 4 frames, oldest first, interleaved: [x(-1), x0, x1, x2].
    hist: Vec<f32>,
    /// Fractional position between x0 and x1, in [0, 1).
    frac: f64,
    scratch: Vec<f32>,
}

impl HermiteResampler {
    pub fn new(channels: usize) -> Self {
        Self {
            channels,
            hist: vec![0.0; channels * 4],
            frac: 0.0,
            scratch: vec![0.0; channels],
        }
    }

    /// Fractional read position between the two middle history frames.
    pub fn frac(&self) -> f64 {
        self.frac
    }

    /// Fills `out` (interleaved). `next_frame` writes one input frame into the
    /// given slice and returns `false` when no input is available. Returns
    /// `false` if input ran out; the rest of `out` is then silence.
    pub fn process<F>(&mut self, ratio: f64, out: &mut [f32], mut next_frame: F) -> bool
    where
        F: FnMut(&mut [f32]) -> bool,
    {
        let ch = self.channels;
        for (i, frame) in out.chunks_exact_mut(ch).enumerate() {
            let t = self.frac as f32;
            for (c, sample) in frame.iter_mut().enumerate() {
                let xm1 = self.hist[c];
                let x0 = self.hist[ch + c];
                let x1 = self.hist[2 * ch + c];
                let x2 = self.hist[3 * ch + c];
                *sample = hermite(xm1, x0, x1, x2, t);
            }
            self.frac += ratio;
            while self.frac >= 1.0 {
                self.frac -= 1.0;
                if !next_frame(&mut self.scratch) {
                    self.frac = 0.0;
                    out[(i + 1) * ch..].fill(0.0);
                    return false;
                }
                self.hist.copy_within(ch.., 0);
                self.hist[3 * ch..].copy_from_slice(&self.scratch);
            }
        }
        true
    }
}

#[inline]
fn hermite(xm1: f32, x0: f32, x1: f32, x2: f32, t: f32) -> f32 {
    let c0 = x0;
    let c1 = 0.5 * (x1 - xm1);
    let c2 = xm1 - 2.5 * x0 + 2.0 * x1 - 0.5 * x2;
    let c3 = 0.5 * (x2 - xm1) + 1.5 * (x0 - x1);
    ((c3 * t + c2) * t + c1) * t + c0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unity_ratio_passes_signal_with_fixed_delay() {
        let mut r = HermiteResampler::new(1);
        let input: Vec<f32> = (0..64).map(|i| i as f32).collect();
        let mut it = input.iter().copied();
        let mut out = vec![0.0; 32];
        assert!(r.process(1.0, &mut out, |f| match it.next() {
            Some(v) => {
                f[0] = v;
                true
            }
            None => false,
        }));
        // Delay of 3 frames through the history; a ramp is reproduced exactly.
        for (i, v) in out.iter().enumerate().skip(4) {
            assert!((v - (i as f32 - 3.0)).abs() < 1e-5, "i={i} v={v}");
        }
    }

    #[test]
    fn sine_survives_small_ratio_change() {
        let sr = 48_000.0_f64;
        let f = 1_000.0_f64;
        let ratio = 1.0005;
        let mut r = HermiteResampler::new(1);
        let mut n = 0u64;
        let mut out = vec![0.0; 4_800];
        r.process(ratio, &mut out, |frame| {
            frame[0] = (2.0 * std::f64::consts::PI * f * n as f64 / sr).sin() as f32;
            n += 1;
            true
        });
        // Compare against the ideal resampled sine (delay of 3 input frames).
        let mut max_err = 0.0f32;
        for (i, v) in out.iter().enumerate().skip(16) {
            let t_in = i as f64 * ratio - 3.0;
            let ideal = (2.0 * std::f64::consts::PI * f * t_in / sr).sin() as f32;
            max_err = max_err.max((v - ideal).abs());
        }
        assert!(max_err < 1e-3, "max error {max_err}");
    }
}
