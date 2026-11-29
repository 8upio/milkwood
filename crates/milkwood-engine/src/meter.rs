//! Meter values shared between the audio thread and the UI. Plain atomics:
//! the audio thread never waits on a reader.

use crate::params::{MAX_AUX, MAX_CHANNELS};
use std::sync::atomic::{AtomicU32, Ordering};

/// One `f32` that can be written and read from different threads.
#[derive(Default)]
pub struct Level(AtomicU32);

impl Level {
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
    pub fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }
}

/// Linear peak values with a decay applied by the engine.
pub struct Meters {
    /// After EQ, before the fader.
    pub channel_pre: [Level; MAX_CHANNELS],
    pub channel_post: [[Level; 2]; MAX_CHANNELS],
    /// Lowest compressor gain of the last block per channel (1.0 = none).
    pub channel_compressor: [Level; MAX_CHANNELS],
    pub aux: [Level; MAX_AUX],
    pub program: [Level; 2],
    /// Lowest limiter gain of the last block (1.0 = no reduction).
    pub limiter_gain: Level,
}

impl Default for Meters {
    fn default() -> Self {
        let m = Self {
            channel_pre: std::array::from_fn(|_| Level::default()),
            channel_post: std::array::from_fn(|_| [Level::default(), Level::default()]),
            channel_compressor: std::array::from_fn(|_| Level::default()),
            aux: std::array::from_fn(|_| Level::default()),
            program: [Level::default(), Level::default()],
            limiter_gain: Level::default(),
        };
        m.limiter_gain.set(1.0);
        for level in &m.channel_compressor {
            level.set(1.0);
        }
        m
    }
}

/// Highest absolute sample of a block.
pub(crate) fn peak(block: &[f32]) -> f32 {
    block.iter().fold(0.0f32, |m, s| m.max(s.abs()))
}
