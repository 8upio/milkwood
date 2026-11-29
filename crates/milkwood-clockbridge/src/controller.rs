/// Tuning of the drift controller.
#[derive(Clone, Debug)]
pub struct DriftControllerConfig {
    /// Proportional gain, in ratio per frame of fill error.
    pub kp: f64,
    /// Integral gain, in ratio per (frame of error x second).
    pub ki: f64,
    /// Time constant of the low-pass filter on the measured fill, in seconds.
    /// The fill jumps by a whole callback block every time either side runs,
    /// so it must be smoothed before it drives the ratio.
    pub smoothing_s: f64,
    /// Largest allowed deviation of the ratio from 1.0 (1e-3 = 1000 ppm).
    pub max_deviation: f64,
}

impl Default for DriftControllerConfig {
    fn default() -> Self {
        Self {
            // At 48 kHz this gives a critically damped loop with a natural
            // frequency of about 0.2 rad/s: slow enough to be inaudible,
            // fast enough to lock within a minute.
            kp: 8.3e-6,
            ki: 8.3e-7,
            smoothing_s: 0.5,
            max_deviation: 1e-3,
        }
    }
}

/// PI controller that turns the ring-buffer fill error into a resampling ratio.
///
/// A positive error (buffer fuller than the target) means the slave runs fast,
/// so the ratio rises above 1.0 and the consumer eats input a little faster.
pub struct DriftController {
    cfg: DriftControllerConfig,
    sample_rate: f64,
    filtered_error: f64,
    integral: f64,
    ratio: f64,
    started: bool,
}

impl DriftController {
    pub fn new(cfg: DriftControllerConfig, sample_rate: f64) -> Self {
        Self {
            cfg,
            sample_rate,
            filtered_error: 0.0,
            integral: 0.0,
            ratio: 1.0,
            started: false,
        }
    }

    /// Forgets the filter state but keeps the learned drift (integral), so a
    /// re-prime after an underrun does not start from scratch.
    pub fn reset(&mut self) {
        self.started = false;
    }

    /// Feeds one measurement taken before processing a block of `frames`
    /// output frames and returns the ratio to use for that block.
    pub fn update(&mut self, error_frames: f64, frames: usize) -> f64 {
        let dt = frames as f64 / self.sample_rate;
        if !self.started {
            self.filtered_error = error_frames;
            self.started = true;
        } else {
            let alpha = dt / (self.cfg.smoothing_s + dt);
            self.filtered_error += alpha * (error_frames - self.filtered_error);
        }

        let max = self.cfg.max_deviation;
        let proposed_integral = self.integral + self.cfg.ki * self.filtered_error * dt;
        let unclamped = 1.0 + self.cfg.kp * self.filtered_error + proposed_integral;
        // Anti-windup: only integrate while the output is not saturated.
        if (unclamped - 1.0).abs() < max {
            self.integral = proposed_integral;
        }
        let deviation = (self.cfg.kp * self.filtered_error + self.integral).clamp(-max, max);
        self.ratio = 1.0 + deviation;
        self.ratio
    }

    pub fn ratio(&self) -> f64 {
        self.ratio
    }
}
