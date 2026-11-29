//! Clock bridge: moves audio from a device running on its own clock into the
//! clock domain of the master device.
//!
//! The producer side (the slave device's callback) pushes interleaved frames
//! into a lock-free ring buffer. The consumer side (the master device's
//! callback, i.e. the mix engine) pulls exactly the number of frames it needs.
//! The fill level of the ring buffer is the error signal for a PI controller
//! that nudges the resampling ratio by a few ppm, so the buffer settles at its
//! target fill and never under- or overruns while both clocks drift.
//!
//! The raw fill level is useless as an error signal: it jumps by a whole
//! block whenever either callback runs, and with nearly equal rates that
//! sawtooth has a period of many seconds. Both sides therefore pass the time
//! of their callback, and the consumer works with an estimated fractional
//! fill ("frames that have arrived by now" minus "frames consumed so far").
//! Callers should pass the timestamp the audio API reports for the callback,
//! or a monotonic clock read at its start.
//!
//! Nothing in [`Producer::push`] or [`Consumer::pull`] allocates or locks, so
//! both are safe to call from real-time audio threads.
//!
//! The resampler is a 4-point Hermite interpolator with a continuously
//! variable ratio. It is good enough for drift compensation of a few hundred
//! ppm; a windowed-sinc resampler can replace it behind the same interface.

mod controller;
mod resampler;

pub use controller::{DriftController, DriftControllerConfig};
pub use resampler::HermiteResampler;

use rtrb::RingBuffer;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Configuration of one bridge.
#[derive(Clone, Debug)]
pub struct BridgeConfig {
    /// Interleaved channels per frame.
    pub channels: usize,
    /// Sample rate of the consuming (master) side, in Hz.
    pub sample_rate: f64,
    /// Nominal sample rate of the producing (slave) side, in Hz. Usually the
    /// same as `sample_rate`; if it differs, the bridge also converts the rate.
    pub input_rate: f64,
    /// Capacity of the ring buffer in frames.
    pub capacity_frames: usize,
    /// Estimated fill the controller aims for at the start of a pull, in
    /// frames. This is the added latency. It must exceed one block of the
    /// master plus one block of the slave, or the buffer runs dry between
    /// callbacks.
    pub target_fill_frames: usize,
    pub controller: DriftControllerConfig,
}

impl BridgeConfig {
    /// Sensible defaults: target 3 ms of buffer, capacity 4x the target.
    pub fn new(channels: usize, sample_rate: f64) -> Self {
        let target = (sample_rate * 0.003).round() as usize;
        Self {
            channels,
            sample_rate,
            input_rate: sample_rate,
            capacity_frames: target * 4,
            target_fill_frames: target,
            controller: DriftControllerConfig::default(),
        }
    }
}

/// Creates a connected producer/consumer pair.
pub fn bridge(config: BridgeConfig) -> (Producer, Consumer) {
    assert!(config.channels > 0, "channels must be > 0");
    assert!(
        config.target_fill_frames < config.capacity_frames,
        "target fill must be below capacity"
    );
    let (tx, rx) = RingBuffer::<f32>::new(config.capacity_frames * config.channels);
    let epoch = Arc::new(AtomicU64::new(f64::NAN.to_bits()));
    let producer = Producer {
        tx,
        channels: config.channels,
        sample_rate: config.input_rate,
        pushed_frames: 0,
        epoch: epoch.clone(),
        overruns: 0,
    };
    let consumer = Consumer {
        rx,
        channels: config.channels,
        sample_rate: config.input_rate,
        nominal: config.input_rate / config.sample_rate,
        popped_frames: 0,
        epoch,
        target_fill: config.target_fill_frames as f64,
        controller: DriftController::new(config.controller.clone(), config.sample_rate),
        resampler: HermiteResampler::new(config.channels),
        primed: false,
        underruns: 0,
    };
    (producer, consumer)
}

/// Slave side. Call from the slave device's audio callback.
pub struct Producer {
    tx: rtrb::Producer<f32>,
    channels: usize,
    sample_rate: f64,
    pushed_frames: u64,
    /// Time at which frame 0 would have arrived at the nominal rate, as f64
    /// bits. A single atomic, so the consumer always reads a consistent value.
    epoch: Arc<AtomicU64>,
    overruns: u64,
}

impl Producer {
    /// Pushes interleaved samples captured up to `now_s` (seconds on a clock
    /// shared with the consumer). Frames that do not fit are dropped and
    /// counted as an overrun.
    pub fn push(&mut self, interleaved: &[f32], now_s: f64) {
        debug_assert_eq!(interleaved.len() % self.channels, 0);
        let free = self.tx.slots() / self.channels * self.channels;
        let n = interleaved.len().min(free);
        if n < interleaved.len() {
            self.overruns += 1;
        }
        if n > 0 {
            self.write(&interleaved[..n]);
            self.pushed_frames += (n / self.channels) as u64;
        }
        let epoch = now_s - self.pushed_frames as f64 / self.sample_rate;
        self.epoch.store(epoch.to_bits(), Ordering::Release);
    }

    fn write(&mut self, interleaved: &[f32]) {
        let n = interleaved.len();
        if let Ok(mut chunk) = self.tx.write_chunk_uninit(n) {
            let (a, b) = chunk.as_mut_slices();
            let split = a.len();
            for (dst, src) in a.iter_mut().zip(&interleaved[..split]) {
                dst.write(*src);
            }
            for (dst, src) in b.iter_mut().zip(&interleaved[split..n]) {
                dst.write(*src);
            }
            // SAFETY: every slot of both slices was written above.
            unsafe { chunk.commit_all() };
        }
    }

    pub fn overruns(&self) -> u64 {
        self.overruns
    }
}

/// Master side. Call from the master device's audio callback.
pub struct Consumer {
    rx: rtrb::Consumer<f32>,
    channels: usize,
    sample_rate: f64,
    nominal: f64,
    popped_frames: u64,
    epoch: Arc<AtomicU64>,
    target_fill: f64,
    controller: DriftController,
    resampler: HermiteResampler,
    primed: bool,
    underruns: u64,
}

impl Consumer {
    /// Fills `out` (interleaved) completely; `now_s` is the time of this
    /// callback on the clock the producer uses. Outputs silence until the
    /// buffer has reached its target fill once, and after an underrun.
    pub fn pull(&mut self, out: &mut [f32], now_s: f64) {
        debug_assert_eq!(out.len() % self.channels, 0);
        let frames_out = out.len() / self.channels;
        let estimated = self.estimated_fill(now_s);

        if !self.primed {
            if estimated.is_finite() && self.fill_frames() >= self.target_fill {
                self.primed = true;
                self.controller.reset();
                // Start at the target: frames beyond it would take the
                // controller a long time to work off at a few hundred ppm,
                // and until then they are extra latency.
                let excess = (estimated - self.target_fill).floor().max(0.0) as usize;
                let drop = excess.min(self.rx.slots() / self.channels);
                for _ in 0..drop * self.channels {
                    let _ = self.rx.pop();
                }
                self.popped_frames += drop as u64;
            } else {
                out.fill(0.0);
                return;
            }
        }

        let error = estimated - self.target_fill;
        let ratio = self.controller.update(error, frames_out) * self.nominal;

        let rx = &mut self.rx;
        let channels = self.channels;
        let popped = &mut self.popped_frames;
        let ok = self.resampler.process(ratio, out, |frame| {
            if rx.slots() < channels {
                return false;
            }
            for s in frame.iter_mut() {
                *s = rx.pop().unwrap_or(0.0);
            }
            *popped += 1;
            true
        });
        if !ok {
            self.underruns += 1;
            self.primed = false;
        }
    }

    /// Fractional fill at `now_s`: frames that have arrived by now at the
    /// nominal rate, minus frames consumed including the resampler's
    /// fractional position. NaN before the first push.
    pub fn estimated_fill(&self, now_s: f64) -> f64 {
        let epoch = f64::from_bits(self.epoch.load(Ordering::Acquire));
        (now_s - epoch) * self.sample_rate - (self.popped_frames as f64 + self.resampler.frac())
    }

    /// Frames currently waiting in the ring buffer.
    pub fn fill_frames(&self) -> f64 {
        (self.rx.slots() / self.channels) as f64
    }

    /// Current resampling ratio (input frames consumed per output frame).
    pub fn ratio(&self) -> f64 {
        self.controller.ratio()
    }

    /// Measured clock offset of the slave against its nominal rate, in ppm.
    pub fn drift_ppm(&self) -> f64 {
        (self.controller.ratio() - 1.0) * 1e6
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn underruns(&self) -> u64 {
        self.underruns
    }
}
