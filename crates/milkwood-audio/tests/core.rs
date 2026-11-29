//! Runs the render core without hardware: a simulated input device feeds a
//! clock bridge, the core renders blocks, and the recorder writes files.

use milkwood_audio::core::{Core, InputPort, PortStats, Probe};
use milkwood_audio::{Recorder, TrackSpec};
use milkwood_clockbridge::{bridge, BridgeConfig};
use milkwood_engine::{ChannelParams, Command, Meters, Source};
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

const RATE: f64 = 48_000.0;
const BLOCK: usize = 256;

#[test]
fn input_reaches_output_and_recording() {
    let meters = Arc::new(Meters::default());
    let (engine, mut commands) = milkwood_engine::engine(RATE as f32, meters.clone());

    let mut cfg = BridgeConfig::new(2, RATE);
    cfg.target_fill_frames = 2 * BLOCK + 128;
    cfg.capacity_frames = cfg.target_fill_frames * 4;
    let (mut producer, consumer) = bridge(cfg);
    let stats = Arc::new(PortStats::default());

    let (tap_tx, mut tap_rx) = rtrb::RingBuffer::new(48_000 * 2);
    let (rec_tx, rec_rx) = rtrb::RingBuffer::new(4);
    let (probe_tx, mut probe_rx) = rtrb::RingBuffer::new(48_000 * 4);
    let (garbage_tx, garbage_rx) = rtrb::RingBuffer::new(4);
    let mut core = Core::new(
        engine,
        vec![InputPort::new(consumer, stats.clone())],
        tap_tx,
        rec_rx,
        garbage_tx,
    )
    .with_probe(Probe {
        tx: probe_tx,
        channel: Arc::new(AtomicUsize::new(0)),
    });
    let mut recorder = Recorder::new(rec_tx, garbage_rx, RATE as u32);

    // Channel 1 listens to the second channel of the simulated device.
    commands
        .push(Command::SetChannel(
            0,
            ChannelParams {
                source: Source {
                    device: 0,
                    left: 1,
                    right: 1,
                },
                ..Default::default()
            },
        ))
        .unwrap();

    let dir = std::env::temp_dir().join(format!("milkwood-test-{}", std::process::id()));
    recorder
        .start(
            &dir,
            &[TrackSpec {
                name: "Host / Mic".into(),
                stereo: false,
            }],
        )
        .unwrap();

    // 4 output channels: monitor on 1/2, aux 1 on 3/4.
    let mut out = vec![0.0f32; BLOCK * 4];
    let mut input = vec![0.0f32; BLOCK * 2];
    let mut phase = 0.0f64;
    let mut peak_out = 0.0f32;
    for block in 0..400 {
        let now = block as f64 * BLOCK as f64 / RATE;
        for frame in input.chunks_exact_mut(2) {
            frame[0] = 0.0;
            frame[1] = (phase * std::f64::consts::TAU).sin() as f32 * 0.5;
            phase = (phase + 440.0 / RATE).fract();
        }
        producer.push(&input, now);
        core.render(now, &mut out, 4);
        if block > 200 {
            for frame in out.chunks_exact(4) {
                peak_out = peak_out.max(frame[0].abs());
            }
        }
        // Give the writer thread time to drain, as real time would.
        if block % 50 == 0 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    // 0.5 peak through a centred mono channel: about 0.35 on each side.
    assert!((peak_out - 0.354).abs() < 0.02, "monitor peak {peak_out}");
    assert!(meters.channel_pre[0].get() > 0.4);
    assert_eq!(
        stats.underruns.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert!(tap_rx.slots() > 0, "loudness tap received the program bus");
    // The probe carries channel 1's raw input for the soundcheck.
    let mut probed = 0.0f32;
    while let Ok(sample) = probe_rx.pop() {
        probed = probed.max(sample.abs());
    }
    assert!((probed - 0.5).abs() < 0.02, "probe peak {probed}");
    while tap_rx.pop().is_ok() {}

    // Stopping needs the audio side to hand the sink back.
    let stopper = std::thread::spawn(move || {
        let result = recorder.stop();
        (recorder, result)
    });
    for block in 400..420 {
        core.render(block as f64 * BLOCK as f64 / RATE, &mut out, 4);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let (_recorder, result) = stopper.join().unwrap();
    assert_eq!(result.unwrap().as_deref(), Some(dir.as_path()));

    let program = hound::WavReader::open(dir.join("program.wav")).unwrap();
    assert_eq!(program.spec().channels, 2);
    assert!(program.duration() > 48_000, "about two seconds recorded");
    let mut track = hound::WavReader::open(dir.join("01-Host___Mic.wav")).unwrap();
    assert_eq!(track.spec().channels, 1);
    let loudest = track
        .samples::<i32>()
        .map(|s| s.unwrap().abs())
        .max()
        .unwrap();
    assert!(loudest > 3_000_000, "track holds the input signal");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Level of one frequency in a signal, by correlation.
fn tone_level(signal: &[f32], hz: f64, rate: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (i, s) in signal.iter().enumerate() {
        let phase = std::f64::consts::TAU * hz * i as f64 / rate;
        re += *s as f64 * phase.cos();
        im += *s as f64 * phase.sin();
    }
    2.0 * (re * re + im * im).sqrt() / signal.len() as f64
}

#[test]
fn a_remote_guest_is_mixed_in_and_hears_everyone_else() {
    use milkwood_audio::{RemotePort, REMOTE_BASE};
    const ENGINE: f64 = 44_100.0;
    const NET: f64 = 48_000.0;

    let meters = Arc::new(Meters::default());
    let (engine, mut commands) = milkwood_engine::engine(ENGINE as f32, meters);

    // A local microphone (1 kHz) on device 0.
    let mut cfg = BridgeConfig::new(1, ENGINE);
    cfg.target_fill_frames = 2 * BLOCK + 128;
    cfg.capacity_frames = cfg.target_fill_frames * 4;
    let (mut mic, mic_rx) = bridge(cfg);

    // The guest slot: voice in at 48 kHz (300 Hz), feed back out at 48 kHz.
    let (mut voice_tx, voice_rx) = bridge(BridgeConfig {
        channels: 1,
        sample_rate: ENGINE,
        input_rate: NET,
        capacity_frames: 48_000,
        target_fill_frames: 2880,
        controller: Default::default(),
    });
    let (feed_tx, mut feed_rx) = bridge(BridgeConfig {
        channels: 1,
        sample_rate: NET,
        input_rate: ENGINE,
        capacity_frames: 44_100,
        target_fill_frames: 2205,
        controller: Default::default(),
    });

    let (tap_tx, mut tap_rx) = rtrb::RingBuffer::new(44_100 * 8);
    let (_rec_tx, rec_rx) = rtrb::RingBuffer::new(4);
    let (garbage_tx, _garbage_rx) = rtrb::RingBuffer::new(4);
    let mut core = Core::new(
        engine,
        vec![InputPort::new(mic_rx, Arc::new(PortStats::default()))],
        tap_tx,
        rec_rx,
        garbage_tx,
    )
    .with_remote(vec![RemotePort::new(
        voice_rx,
        Arc::new(PortStats::default()),
        feed_tx,
    )]);

    let open = |device: u8| ChannelParams {
        source: Source {
            device,
            left: 0,
            right: 0,
        },
        fader_db: 0.0,
        hpf_on: false,
        ..Default::default()
    };
    commands.push(Command::SetChannel(0, open(0))).unwrap();
    commands
        .push(Command::SetChannel(1, open(REMOTE_BASE)))
        .unwrap();

    let tone = |hz: f64, rate: f64, start: usize, n: usize| -> Vec<f32> {
        (start..start + n)
            .map(|i| (0.25 * (std::f64::consts::TAU * hz * i as f64 / rate).sin()) as f32)
            .collect()
    };
    let mut out = vec![0.0f32; BLOCK * 2];
    let mut heard = Vec::new();
    let (mut mic_pos, mut voice_pos, mut next_packet) = (0usize, 0usize, 0.0f64);
    let mut next_pull = 0.0f64;
    for block in 0..(4.0 * ENGINE / BLOCK as f64) as usize {
        let now = block as f64 * BLOCK as f64 / ENGINE;
        mic.push(&tone(1000.0, ENGINE, mic_pos, BLOCK), now);
        mic_pos += BLOCK;
        // The network delivers and takes 20 ms packets.
        while next_packet <= now {
            voice_tx.push(&tone(300.0, NET, voice_pos, 960), next_packet);
            voice_pos += 960;
            next_packet += 0.020;
        }
        core.render(now, &mut out, 2);
        while next_pull <= now {
            let mut packet = [0.0f32; 960];
            feed_rx.pull(&mut packet, next_pull);
            heard.extend_from_slice(&packet);
            next_pull += 0.020;
        }
    }

    // The program carries both voices.
    let mut program = Vec::new();
    while let Ok(left) = tap_rx.pop() {
        let _right = tap_rx.pop();
        program.push(left);
    }
    let program = &program[program.len() - 8_820..];
    assert!(tone_level(program, 1000.0, ENGINE) > 0.1);
    assert!(tone_level(program, 300.0, ENGINE) > 0.1);

    // The guest hears the local microphone, but not themselves.
    let heard = &heard[heard.len() - 9_600..];
    let local = tone_level(heard, 1000.0, NET);
    let own = tone_level(heard, 300.0, NET);
    assert!(local > 0.1, "local voice missing in the feed: {local}");
    assert!(own < 0.002, "the guest hears their own voice: {own}");
    assert_eq!(feed_rx.underruns(), 0);
}

#[test]
fn a_file_player_plays_through_its_channel() {
    use milkwood_audio::PLAYER_BASE;
    const RATE: u32 = 48_000;
    let path = std::env::temp_dir().join(format!("milkwood-core-{}.wav", std::process::id()));
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    // Left only, so the stereo path shows.
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for i in 0..RATE * 2 {
        let sample = (std::f64::consts::TAU * 1000.0 * i as f64 / RATE as f64).sin() * 0.5;
        writer.write_sample((sample * 32767.0) as i16).unwrap();
        writer.write_sample(0i16).unwrap();
    }
    writer.finalize().unwrap();

    let meters = Arc::new(Meters::default());
    let (engine, mut commands) = milkwood_engine::engine(RATE as f32, meters);
    let (player, port) = milkwood_player::player(RATE, milkwood_engine::MAX_BLOCK);
    let (tap_tx, mut tap_rx) = rtrb::RingBuffer::new(RATE as usize * 8);
    let (_rec_tx, rec_rx) = rtrb::RingBuffer::new(4);
    let (garbage_tx, _garbage_rx) = rtrb::RingBuffer::new(4);
    let mut core =
        Core::new(engine, Vec::new(), tap_tx, rec_rx, garbage_tx).with_players(vec![port]);
    commands
        .push(Command::SetChannel(
            0,
            ChannelParams {
                source: Source {
                    device: PLAYER_BASE,
                    left: 0,
                    right: 1,
                },
                stereo: true,
                fader_db: 0.0,
                hpf_on: false,
                ..Default::default()
            },
        ))
        .unwrap();

    player.load(&path);
    player.play();
    let mut out = vec![0.0f32; BLOCK * 2];
    let (mut left, mut right) = (Vec::new(), Vec::new());
    let started = std::time::Instant::now();
    while left.len() < RATE as usize && started.elapsed().as_secs() < 10 {
        core.render(0.0, &mut out, 2);
        while let (Ok(l), Ok(r)) = (tap_rx.pop(), tap_rx.pop()) {
            if l != 0.0 || !left.is_empty() {
                left.push(l);
                right.push(r);
            }
        }
        std::thread::sleep(std::time::Duration::from_micros(300));
    }
    let window = &left[9_600..38_400];
    assert!(
        tone_level(window, 1000.0, RATE as f64) > 0.2,
        "the file is not in the program"
    );
    assert!(
        right.iter().all(|s| s.abs() < 1e-3),
        "right side should be silent"
    );
    assert!(player.status().position > 0.9);
    let _ = std::fs::remove_file(path);
}

#[test]
fn a_player_without_a_fader_goes_straight_to_the_program() {
    use milkwood_audio::PLAYER_BASE;
    const RATE: u32 = 48_000;
    let path = std::env::temp_dir().join(format!("milkwood-direct-{}.wav", std::process::id()));
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for i in 0..RATE * 6 {
        let sample = (std::f64::consts::TAU * 1000.0 * i as f64 / RATE as f64).sin() * 0.5;
        writer.write_sample((sample * 32767.0) as i16).unwrap();
        writer.write_sample((sample * 32767.0) as i16).unwrap();
    }
    writer.finalize().unwrap();

    let meters = Arc::new(Meters::default());
    let (engine, mut commands) = milkwood_engine::engine(RATE as f32, meters);
    let (player, port) = milkwood_player::player(RATE, milkwood_engine::MAX_BLOCK);
    let (tap_tx, mut tap_rx) = rtrb::RingBuffer::new(RATE as usize * 8);
    let (_rec_tx, rec_rx) = rtrb::RingBuffer::new(4);
    let (garbage_tx, _garbage_rx) = rtrb::RingBuffer::new(4);
    let mut core =
        Core::new(engine, Vec::new(), tap_tx, rec_rx, garbage_tx).with_players(vec![port]);

    player.load(&path);
    player.play();
    let mut out = vec![0.0f32; BLOCK * 2];
    let mut collect = |core: &mut Core, frames: usize| {
        let mut left = Vec::new();
        let started = std::time::Instant::now();
        while left.len() < frames && started.elapsed().as_secs() < 10 {
            core.render(0.0, &mut out, 2);
            while let (Ok(l), Ok(_)) = (tap_rx.pop(), tap_rx.pop()) {
                if l != 0.0 || !left.is_empty() {
                    left.push(l);
                }
            }
            std::thread::sleep(std::time::Duration::from_micros(300));
        }
        left
    };

    // No channel has the player: it is in the program at full level.
    let direct = collect(&mut core, RATE as usize);
    let level = tone_level(&direct[9_600..38_400], 1000.0, RATE as f64);
    assert!(
        (level - 0.5).abs() < 0.05,
        "the player should be in the program as it is, got {level}"
    );

    // A muted channel takes it: now the fader alone decides, so silence.
    commands
        .push(Command::SetChannel(
            0,
            ChannelParams {
                source: Source {
                    device: PLAYER_BASE,
                    left: 0,
                    right: 1,
                },
                stereo: true,
                mute: true,
                ..Default::default()
            },
        ))
        .unwrap();
    for _ in 0..200 {
        core.render(0.0, &mut out, 2);
    }
    while tap_rx.pop().is_ok() {}
    let before = player.status().position;
    let mut peak = 0.0f32;
    for _ in 0..200 {
        core.render(0.0, &mut out, 2);
        while let Ok(sample) = tap_rx.pop() {
            peak = peak.max(sample.abs());
        }
        std::thread::sleep(std::time::Duration::from_micros(300));
    }
    assert!(
        peak < 1e-3,
        "a muted fader should silence the player, got {peak}"
    );
    assert!(
        player.status().position > before,
        "the player keeps running"
    );
    let _ = std::fs::remove_file(path);
}
