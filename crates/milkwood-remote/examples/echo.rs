//! Connects to a server as the studio and plays every guest's voice back to
//! them, without a mixer. For trying the guest connection by hand and for
//! `scripts/e2e-guest.mjs`.
//!
//!   cargo run -p milkwood-remote --example echo -- http://localhost:8080 <key>

use milkwood_clockbridge::{bridge, BridgeConfig};
use milkwood_remote::{Audio, Remote, SlotAudio, RATE, SLOTS};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(server), Some(key)) = (args.next(), args.next()) else {
        eprintln!("usage: echo <server address> <studio key or token>");
        std::process::exit(2);
    };
    let clock = Instant::now();
    let rate = RATE as f64;
    let mut slots = Vec::new();
    let mut loops = Vec::new();
    for _ in 0..SLOTS {
        // 60 ms toward the "engine", 40 ms back.
        let mut config = BridgeConfig::new(1, rate);
        config.target_fill_frames = 2880;
        config.capacity_frames = 48_000;
        let (incoming, from_guest) = bridge(config.clone());
        config.target_fill_frames = 1920;
        let (to_guest, outgoing) = bridge(config);
        slots.push(SlotAudio { incoming, outgoing });
        loops.push((from_guest, to_guest));
    }
    let remote = Remote::start();
    remote.set_audio(Some(Audio { clock, slots }));
    remote.connect(&server, &key);
    for flag in &remote.flags.on_air {
        flag.store(true, Ordering::Relaxed);
    }
    remote.flags.recording.store(true, Ordering::Relaxed);

    // Stands in for the audio callback: 10 ms blocks.
    let mut block = [0.0f32; 480];
    let mut next = Instant::now();
    let mut shown = remote.status();
    loop {
        let now_s = clock.elapsed().as_secs_f64();
        for (from_guest, to_guest) in &mut loops {
            from_guest.pull(&mut block, now_s);
            to_guest.push(&block, now_s);
        }
        let status = remote.status();
        if status != shown {
            println!("{status:?}");
            shown = status;
        }
        next += Duration::from_millis(10);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
}
