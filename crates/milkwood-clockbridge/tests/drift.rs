//! Simulates a slave device whose clock runs off the master's and checks that
//! the bridge locks: no underruns or overruns, fill near target, ratio equal
//! to the true clock ratio.

use milkwood_clockbridge::{bridge, BridgeConfig};

struct Sim {
    drift_ppm: f64,
    seconds: f64,
    master_block: usize,
    slave_block: usize,
}

struct Outcome {
    underruns: u64,
    overruns: u64,
    final_ratio: f64,
    max_fill_dev_last_half: f64,
}

fn run(sim: Sim) -> Outcome {
    let sr = 48_000.0;
    let mut cfg = BridgeConfig::new(2, sr);
    // The target must cover one block of each side, or the sawtooth of the
    // fill level dips below zero.
    cfg.target_fill_frames = cfg
        .target_fill_frames
        .max(sim.master_block + sim.slave_block + 64);
    cfg.capacity_frames = cfg.target_fill_frames * 4;
    let target = cfg.target_fill_frames as f64;
    let (mut prod, mut cons) = bridge(cfg);

    let slave_rate = sr * (1.0 + sim.drift_ppm * 1e-6);
    let master_period = sim.master_block as f64 / sr;
    let slave_period = sim.slave_block as f64 / slave_rate;

    let mut t_master = 0.0;
    let mut t_slave = 0.0;
    let mut phase = 0.0f64;
    let slave_buf_len = sim.slave_block * 2;
    let mut slave_buf = vec![0.0f32; slave_buf_len];
    let mut out = vec![0.0f32; sim.master_block * 2];
    let mut max_dev = 0.0f64;

    while t_master < sim.seconds {
        if t_slave + slave_period <= t_master {
            for frame in slave_buf.chunks_exact_mut(2) {
                let v = (phase * std::f64::consts::TAU).sin() as f32 * 0.5;
                frame[0] = v;
                frame[1] = v;
                phase = (phase + 440.0 / slave_rate).fract();
            }
            t_slave += slave_period;
            prod.push(&slave_buf, t_slave);
        } else {
            cons.pull(&mut out, t_master);
            t_master += master_period;
            if t_master > sim.seconds / 2.0 {
                max_dev = max_dev.max((cons.fill_frames() - target).abs());
            }
        }
    }

    Outcome {
        underruns: cons.underruns(),
        overruns: prod.overruns(),
        final_ratio: cons.ratio(),
        max_fill_dev_last_half: max_dev,
    }
}

fn assert_locks(drift_ppm: f64, master_block: usize, slave_block: usize) {
    let o = run(Sim {
        drift_ppm,
        seconds: 600.0,
        master_block,
        slave_block,
    });
    let expected = 1.0 + drift_ppm * 1e-6;
    let ratio_err_ppm = (o.final_ratio - expected).abs() * 1e6;
    assert_eq!(o.underruns, 0, "underruns at {drift_ppm} ppm");
    assert_eq!(o.overruns, 0, "overruns at {drift_ppm} ppm");
    assert!(
        ratio_err_ppm < 5.0,
        "ratio off by {ratio_err_ppm:.2} ppm at {drift_ppm} ppm"
    );
    // The real fill sits below the estimate and swings by up to one block of
    // each side between callbacks.
    let allowed = (master_block + slave_block) as f64 + 80.0;
    assert!(
        o.max_fill_dev_last_half < allowed,
        "fill deviation {:.1} frames (allowed {allowed}) at {drift_ppm} ppm",
        o.max_fill_dev_last_half
    );
}

#[test]
fn locks_on_fast_slave() {
    assert_locks(80.0, 128, 128);
}

#[test]
fn locks_on_slow_slave() {
    assert_locks(-120.0, 128, 128);
}

#[test]
fn locks_with_different_block_sizes() {
    assert_locks(35.0, 128, 441);
}

#[test]
fn locks_without_drift() {
    assert_locks(0.0, 256, 64);
}
