//! A player from file to audio thread, with a loop standing in for the
//! audio callback.

use milkwood_player::{player, Player, PlayerPort};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const ENGINE: u32 = 48_000;
const BLOCK: usize = 256;

/// Writes a stereo test file: 440 Hz on the left, silence on the right,
/// except for a 2 kHz marker on the left from second 2 on.
fn test_file(name: &str, rate: u32, seconds: u32) -> PathBuf {
    let path = std::env::temp_dir().join(format!("milkwood-{}-{name}.wav", std::process::id()));
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for i in 0..rate * seconds {
        let hz = if i >= 2 * rate { 2000.0 } else { 440.0 };
        let sample = (std::f64::consts::TAU * hz * i as f64 / rate as f64).sin() * 0.5;
        writer.write_sample((sample * 32767.0) as i16).unwrap();
        writer.write_sample(0i16).unwrap();
    }
    writer.finalize().unwrap();
    path
}

/// Runs the "audio thread" until `done` says so, collecting the left channel.
fn run(port: &mut PlayerPort, mut done: impl FnMut(&[f32]) -> bool) -> Vec<f32> {
    let started = Instant::now();
    let mut left = Vec::new();
    loop {
        let block = port.render(BLOCK);
        assert!(
            block.chunks(2).all(|f| f[1].abs() < 1e-3),
            "right must stay silent"
        );
        left.extend(block.chunks(2).map(|f| f[0]));
        if done(&left) {
            return left;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "timed out");
        std::thread::sleep(Duration::from_micros(200));
    }
}

fn wait_until(
    player: &Player,
    port: &mut PlayerPort,
    mut ready: impl FnMut(&milkwood_player::Status) -> bool,
) {
    run(port, |_| ready(&player.status()));
}

fn level(signal: &[f32], hz: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (i, s) in signal.iter().enumerate() {
        let phase = std::f64::consts::TAU * hz * i as f64 / ENGINE as f64;
        re += *s as f64 * phase.cos();
        im += *s as f64 * phase.sin();
    }
    2.0 * (re * re + im * im).sqrt() / signal.len() as f64
}

#[test]
fn a_file_loads_plays_seeks_and_ends() {
    let path = test_file("play", 44_100, 3);
    let (player, mut port) = player(ENGINE, 1024);

    // Loaded: cued and silent.
    player.load(&path);
    wait_until(&player, &mut port, |s| s.path.is_some());
    let status = player.status();
    assert_eq!(status.title, path.file_stem().unwrap().to_string_lossy());
    assert!((status.duration.unwrap() - 3.0).abs() < 0.01);
    assert!(!status.playing && status.position == 0.0);
    let silent = run(&mut port, |left| left.len() >= 4800);
    assert!(silent.iter().all(|s| *s == 0.0));

    // Playing: the tone arrives at the engine's rate, and time moves.
    player.play();
    wait_until(&player, &mut port, |s| s.playing);
    let first = run(&mut port, |_| player.status().position >= 1.0);
    let tail = &first[first.len() - 24_000..];
    assert!(
        (level(tail, 440.0) - 0.5).abs() < 0.02,
        "level {}",
        level(tail, 440.0)
    );

    // Pause holds the position.
    player.pause();
    wait_until(&player, &mut port, |s| !s.playing);
    let held = player.status().position;
    run(&mut port, |left| left.len() >= 9600);
    assert_eq!(player.status().position, held);

    // Seek to just before the marker: 440 Hz first, 2 kHz from second 2.
    player.seek(1.9);
    wait_until(&player, &mut port, |s| (s.position - 1.9).abs() < 0.001);
    player.play();
    wait_until(&player, &mut port, |s| s.playing);
    let after = run(&mut port, |_| player.status().ended);
    let status = player.status();
    assert!(!status.playing);
    assert!(
        (status.position - 3.0).abs() < 0.01,
        "ended at {}",
        status.position
    );
    let marker_at = (0.1 * ENGINE as f64) as usize;
    assert!(level(&after[..marker_at - 480], 440.0) > 0.4);
    assert!(level(&after[marker_at + 480..marker_at + 24_000], 2000.0) > 0.4);
    // About 1.1 seconds were left to play.
    let played = after.iter().rposition(|s| s.abs() > 0.01).unwrap();
    assert!(
        played.abs_diff((1.1 * ENGINE as f64) as usize) < 600,
        "{played} frames after the seek"
    );

    // Play after the end starts over.
    player.play();
    wait_until(&player, &mut port, |s| s.playing && !s.ended);
    assert!(player.status().position < 0.5);

    // Eject empties the player.
    player.eject();
    wait_until(&player, &mut port, |s| s.path.is_none());
    assert!(!player.status().playing);
    let _ = std::fs::remove_file(path);
}

#[test]
fn a_file_that_is_not_audio_is_refused_with_a_reason() {
    let path = std::env::temp_dir().join(format!("milkwood-{}-notes.txt", std::process::id()));
    std::fs::write(&path, "not audio").unwrap();
    let (player, mut port) = player(ENGINE, 1024);
    player.load(&path);
    wait_until(&player, &mut port, |s| s.error.is_some());
    let status = player.status();
    assert!(status.path.is_none());
    assert!(status.error.unwrap().contains("not an audio file"));
    player.load(std::path::Path::new("/nowhere/missing.mp3"));
    wait_until(&player, &mut port, |s| {
        s.error.as_deref().is_some_and(|e| e.contains("opening"))
    });
    let _ = std::fs::remove_file(path);
}

/// Real compressed formats, made with ffmpeg. Skipped where ffmpeg is missing.
#[test]
fn common_formats_decode() {
    use std::process::{Command, Stdio};
    let have_ffmpeg = Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !have_ffmpeg {
        eprintln!("ffmpeg not found, skipping");
        return;
    }
    let source = test_file("formats", 44_100, 3);
    for (extension, codec) in [
        ("mp3", "libmp3lame"),
        ("flac", "flac"),
        ("ogg", "libvorbis"),
        ("m4a", "aac"),
    ] {
        let path = source.with_extension(extension);
        let made = Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error", "-i"])
            .arg(&source)
            .args(["-c:a", codec])
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            eprintln!("ffmpeg cannot write {extension}, skipping it");
            continue;
        }
        let (player, mut port) = player(ENGINE, 1024);
        player.load(&path);
        wait_until(&player, &mut port, |s| {
            s.path.is_some() || s.error.is_some()
        });
        let status = player.status();
        assert_eq!(status.error, None, "{extension}");
        if let Some(duration) = status.duration {
            assert!((duration - 3.0).abs() < 0.1, "{extension}: {duration} s");
        }
        // Into the marker tone, then to the end.
        player.seek(2.2);
        wait_until(&player, &mut port, |s| (s.position - 2.2).abs() < 0.05);
        player.play();
        let heard = run(&mut port, |_| player.status().ended);
        let marker = level(&heard[4800..24_000], 2000.0);
        assert!(marker > 0.3, "{extension}: marker level {marker}");
        let _ = std::fs::remove_file(path);
    }
    let _ = std::fs::remove_file(source);
}
