//! Loudness of the program bus after EBU R128, measured off the audio thread.

use ebur128::{EbuR128, Mode};
use milkwood_engine::meter::Level;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Latest values. Loudness in LUFS, true peak in dBTP; `-inf` while silent.
pub struct Loudness {
    pub momentary: Level,
    pub short_term: Level,
    pub integrated: Level,
    pub true_peak: Level,
    reset: AtomicBool,
}

impl Loudness {
    /// Restarts the integrated measurement and the true-peak hold.
    pub fn reset(&self) {
        self.reset.store(true, Ordering::Relaxed);
    }
}

/// Owns the measuring thread; dropping it stops the thread.
pub struct LoudnessMeter {
    pub values: Arc<Loudness>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl LoudnessMeter {
    /// `tap` delivers the program bus as interleaved stereo.
    pub fn spawn(mut tap: rtrb::Consumer<f32>, sample_rate: u32) -> Self {
        let values = Arc::new(Loudness {
            momentary: Level::default(),
            short_term: Level::default(),
            integrated: Level::default(),
            true_peak: Level::default(),
            reset: AtomicBool::new(false),
        });
        for v in [
            &values.momentary,
            &values.short_term,
            &values.integrated,
            &values.true_peak,
        ] {
            v.set(f32::NEG_INFINITY);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let values = values.clone();
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("milkwood-loudness".into())
                .spawn(move || {
                    let mode = Mode::M | Mode::S | Mode::I | Mode::TRUE_PEAK;
                    let Ok(mut meter) = EbuR128::new(2, sample_rate, mode) else {
                        return;
                    };
                    let mut buf: Vec<f32> = Vec::with_capacity(sample_rate as usize);
                    let mut peak = 0.0f64;
                    while !stop.load(Ordering::Relaxed) {
                        if values.reset.swap(false, Ordering::Relaxed) {
                            meter.reset();
                            peak = 0.0;
                        }
                        buf.clear();
                        let samples = tap.slots() / 2 * 2;
                        for _ in 0..samples {
                            buf.push(tap.pop().unwrap_or(0.0));
                        }
                        if !buf.is_empty() && meter.add_frames_f32(&buf).is_ok() {
                            let lufs = |r: Result<f64, ebur128::Error>| {
                                r.map(|v| v as f32).unwrap_or(f32::NEG_INFINITY)
                            };
                            values.momentary.set(lufs(meter.loudness_momentary()));
                            values.short_term.set(lufs(meter.loudness_shortterm()));
                            values.integrated.set(lufs(meter.loudness_global()));
                            for ch in 0..2 {
                                peak = peak.max(meter.true_peak(ch).unwrap_or(0.0));
                            }
                            values.true_peak.set(if peak > 0.0 {
                                (20.0 * peak.log10()) as f32
                            } else {
                                f32::NEG_INFINITY
                            });
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                })
                .ok()
        };
        Self {
            values,
            stop,
            thread,
        }
    }
}

impl Drop for LoudnessMeter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
