//! File players: each one decodes an audio file on its own thread and hands
//! finished stereo samples at the engine's rate to the audio thread through
//! a lock-free buffer. The audio thread never touches a file.
//!
//! A player has two ends. [`Player`] is for the UI: load, play, pause, seek.
//! [`PlayerPort`] sits in the audio callback and only copies samples.

pub mod resample;

use anyhow::{anyhow, Context, Result};
use resample::Resampler;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as DecodeError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::units::{TimeBase, Timestamp};

/// State shared between the three threads, all lock-free.
#[derive(Default)]
struct Shared {
    playing: AtomicBool,
    /// Set by the decoder when the buffer holds the file's last samples.
    eof: AtomicBool,
    /// Set by the audio thread when the file has played to its end.
    ended: AtomicBool,
    /// Frames played since the last flush.
    played: AtomicU64,
    /// The decoder asks for the buffer to be emptied by raising this ...
    flush_request: AtomicU64,
    /// ... and the audio thread answers by copying the value here.
    flush_done: AtomicU64,
}

/// The audio thread's end of a player.
pub struct PlayerPort {
    rx: rtrb::Consumer<f32>,
    shared: Arc<Shared>,
    /// The current block, interleaved stereo.
    block: Vec<f32>,
}

impl PlayerPort {
    /// Produces the next `frames` frames and returns them as interleaved
    /// stereo. Real-time safe: no allocation, no locks, no waiting.
    pub fn render(&mut self, frames: usize) -> &[f32] {
        let block = &mut self.block[..frames * 2];
        let request = self.shared.flush_request.load(Ordering::Acquire);
        if request != self.shared.flush_done.load(Ordering::Relaxed) {
            let stale = self.rx.slots();
            if let Ok(chunk) = self.rx.read_chunk(stale) {
                chunk.commit_all();
            }
            self.shared.played.store(0, Ordering::Relaxed);
            self.shared.flush_done.store(request, Ordering::Release);
        }
        if !self.shared.playing.load(Ordering::Relaxed) {
            block.fill(0.0);
            return block;
        }
        // Whole frames only.
        let available = self.rx.slots().min(block.len()) / 2 * 2;
        if let Ok(chunk) = self.rx.read_chunk(available) {
            let (first, second) = chunk.as_slices();
            block[..first.len()].copy_from_slice(first);
            block[first.len()..available].copy_from_slice(second);
            chunk.commit_all();
        }
        block[available..].fill(0.0);
        self.shared
            .played
            .fetch_add(available as u64 / 2, Ordering::Relaxed);
        if available < block.len() && self.shared.eof.load(Ordering::Relaxed) {
            self.shared.playing.store(false, Ordering::Relaxed);
            self.shared.ended.store(true, Ordering::Relaxed);
        }
        block
    }
}

impl PlayerPort {
    /// The block the last `render` produced, again.
    pub fn last(&self, frames: usize) -> &[f32] {
        &self.block[..frames * 2]
    }
}

/// What a player is doing, for the UI.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// The loaded file.
    pub path: Option<PathBuf>,
    pub title: String,
    /// Length in seconds, if the file says.
    pub duration: Option<f64>,
    pub position: f64,
    pub playing: bool,
    /// Played to the end; `play` starts over.
    pub ended: bool,
    pub error: Option<String>,
}

impl Status {
    pub fn remaining(&self) -> Option<f64> {
        self.duration.map(|d| (d - self.position).max(0.0))
    }
}

enum Command {
    Load(PathBuf),
    Play,
    Pause,
    Seek(f64),
    Eject,
}

/// What the decoder thread tells the UI.
#[derive(Default)]
struct Info {
    path: Option<PathBuf>,
    title: String,
    duration: Option<f64>,
    /// Position of the frame that `Shared::played` counts from.
    base: f64,
    error: Option<String>,
}

/// The UI's end of a player. Dropping it stops the decoder thread.
pub struct Player {
    tx: Sender<Command>,
    shared: Arc<Shared>,
    info: Arc<Mutex<Info>>,
    rate: u32,
}

/// Creates a player for an engine running at `rate`. `max_block` is the
/// largest number of frames the audio thread asks for at once.
pub fn player(rate: u32, max_block: usize) -> (Player, PlayerPort) {
    // One second of audio decoded ahead.
    let (ring_tx, ring_rx) = rtrb::RingBuffer::new(rate as usize * 2);
    let shared = Arc::new(Shared::default());
    let info = Arc::new(Mutex::new(Info::default()));
    let (tx, rx) = channel();
    let decoder = Decoder {
        rx,
        ring: ring_tx,
        shared: shared.clone(),
        info: info.clone(),
        rate,
        track: None,
        pending: Vec::new(),
        sent: 0,
    };
    std::thread::Builder::new()
        .name("milkwood-player".into())
        .spawn(move || decoder.run())
        .expect("starting a player thread");
    let port = PlayerPort {
        rx: ring_rx,
        shared: shared.clone(),
        block: vec![0.0; max_block * 2],
    };
    (
        Player {
            tx,
            shared,
            info,
            rate,
        },
        port,
    )
}

impl Player {
    /// Loads a file, cued at its start and paused.
    pub fn load(&self, path: &Path) {
        let _ = self.tx.send(Command::Load(path.to_path_buf()));
    }

    pub fn play(&self) {
        let _ = self.tx.send(Command::Play);
    }

    pub fn pause(&self) {
        let _ = self.tx.send(Command::Pause);
    }

    /// Pauses and returns to the start.
    pub fn stop(&self) {
        let _ = self.tx.send(Command::Pause);
        let _ = self.tx.send(Command::Seek(0.0));
    }

    /// Jumps to a position in seconds.
    pub fn seek(&self, seconds: f64) {
        let _ = self.tx.send(Command::Seek(seconds.max(0.0)));
    }

    /// Unloads the file.
    pub fn eject(&self) {
        let _ = self.tx.send(Command::Eject);
    }

    pub fn status(&self) -> Status {
        let info = self.info.lock().unwrap_or_else(|e| e.into_inner());
        let played = self.shared.played.load(Ordering::Relaxed) as f64 / self.rate as f64;
        let position = info.base + played;
        Status {
            path: info.path.clone(),
            title: info.title.clone(),
            duration: info.duration,
            position: info.duration.map_or(position, |d| position.min(d)),
            playing: self.shared.playing.load(Ordering::Relaxed),
            ended: self.shared.ended.load(Ordering::Relaxed),
            error: info.error.clone(),
        }
    }
}

struct Track {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    rate: u32,
    resampler: Resampler,
    /// Frames to throw away after a seek that landed before the target.
    skip: usize,
    scratch: Vec<f32>,
    stereo: Vec<f32>,
}

fn open(path: &Path, engine_rate: u32) -> Result<(Track, Option<f64>)> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(extension);
    }
    let format = symphonia::default::get_probe()
        .probe(&hint, stream, Default::default(), Default::default())
        .map_err(|_| anyhow!("this is not an audio file Milkwood can read"))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| anyhow!("the file has no audio track"))?;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| anyhow!("the file has no audio track"))?;
    let rate = params
        .sample_rate
        .ok_or_else(|| anyhow!("the file does not state its sample rate"))?;
    let decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|_| anyhow!("this audio format is not supported"))?;
    let duration = track.num_frames.map(|frames| frames as f64 / rate as f64);
    let track = Track {
        track_id: track.id,
        time_base: track.time_base,
        format,
        decoder,
        rate,
        resampler: Resampler::new(2, rate, engine_rate),
        skip: 0,
        scratch: Vec::new(),
        stereo: Vec::new(),
    };
    Ok((track, duration))
}

impl Track {
    /// Decodes the next packet and appends it to `out` as stereo at the
    /// engine's rate. `Ok(false)` at the end of the file.
    fn decode(&mut self, out: &mut Vec<f32>) -> Result<bool> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(false),
                // Some readers report the end as an I/O error.
                Err(DecodeError::IoError(_)) => return Ok(false),
                Err(e) => return Err(anyhow!("reading the file failed: {e}")),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            let buffer = match self.decoder.decode(&packet) {
                Ok(buffer) => buffer,
                // A damaged packet: skip it and go on.
                Err(DecodeError::DecodeError(_)) => continue,
                Err(e) => return Err(anyhow!("decoding failed: {e}")),
            };
            let channels = buffer.spec().channels().count().max(1);
            self.scratch.resize(buffer.samples_interleaved(), 0.0);
            buffer.copy_to_slice_interleaved(&mut self.scratch[..]);

            // To stereo: mono on both sides, surround down to its front pair.
            self.stereo.clear();
            for frame in self.scratch.chunks_exact(channels) {
                if self.skip > 0 {
                    self.skip -= 1;
                    continue;
                }
                let right = if channels > 1 { frame[1] } else { frame[0] };
                self.stereo.extend_from_slice(&[frame[0], right]);
            }
            self.resampler.process(&self.stereo, out);
            return Ok(true);
        }
    }

    /// Moves to `seconds`. Returns the position actually reached.
    fn seek(&mut self, seconds: f64) -> Result<f64> {
        let base = self
            .time_base
            .ok_or_else(|| anyhow!("this file cannot be searched"))?;
        let per_second = base.denom.get() as f64 / base.numer.get() as f64;
        let target = Timestamp::new((seconds * per_second).round() as i64);
        let reached = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Timestamp {
                    ts: target,
                    track_id: self.track_id,
                },
            )
            .map_err(|_| anyhow!("this position is outside the file"))?;
        self.decoder.reset();
        self.resampler.reset();
        // Containers seek to packet starts: drop the frames before the target.
        let landed = reached.actual_ts.get() as f64 / per_second;
        self.skip = ((seconds - landed).max(0.0) * self.rate as f64).round() as usize;
        Ok(seconds.max(landed))
    }
}

struct Decoder {
    rx: Receiver<Command>,
    ring: rtrb::Producer<f32>,
    shared: Arc<Shared>,
    info: Arc<Mutex<Info>>,
    rate: u32,
    track: Option<Track>,
    /// Decoded samples waiting for room in the ring.
    pending: Vec<f32>,
    sent: usize,
}

impl Decoder {
    fn run(mut self) {
        loop {
            // With nothing to decode, sleep until a command comes.
            let idle = self.track.is_none() || self.shared.eof.load(Ordering::Relaxed);
            let wait = Duration::from_millis(if idle { 100 } else { 5 });
            let busy = self.sent < self.pending.len() && self.ring.slots() == 0;
            let command = if idle || busy {
                match self.rx.recv_timeout(wait) {
                    Ok(command) => Some(command),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match self.rx.try_recv() {
                    Ok(command) => Some(command),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                }
            };
            if let Some(command) = command {
                self.handle(command);
                continue;
            }
            self.fill();
        }
    }

    fn info(&self) -> std::sync::MutexGuard<'_, Info> {
        self.info.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn fail(&mut self, error: anyhow::Error) {
        self.shared.playing.store(false, Ordering::Relaxed);
        self.info().error = Some(format!("{error:#}"));
    }

    /// Empties the ring (through the audio thread) and restarts the position
    /// count at `base`.
    fn flush(&mut self, base: f64) {
        self.pending.clear();
        self.sent = 0;
        self.shared.eof.store(false, Ordering::Relaxed);
        self.shared.ended.store(false, Ordering::Relaxed);
        let request = self.shared.flush_request.fetch_add(1, Ordering::AcqRel) + 1;
        // Without a running audio thread nobody answers; the flush then
        // happens on its first block, before anything is played.
        let asked = Instant::now();
        while self.shared.flush_done.load(Ordering::Acquire) != request
            && asked.elapsed() < Duration::from_millis(250)
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        self.info().base = base;
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Load(path) => {
                self.shared.playing.store(false, Ordering::Relaxed);
                self.track = None;
                self.flush(0.0);
                let opened = open(&path, self.rate);
                let mut info = self.info();
                *info = Info::default();
                match opened {
                    Ok((track, duration)) => {
                        info.title = path
                            .file_stem()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        info.path = Some(path);
                        info.duration = duration;
                        drop(info);
                        self.track = Some(track);
                    }
                    Err(error) => info.error = Some(format!("{error:#}")),
                }
            }
            Command::Play => {
                if self.track.is_none() {
                    return;
                }
                if self.shared.ended.load(Ordering::Relaxed) {
                    self.seek(0.0);
                }
                self.shared.playing.store(true, Ordering::Relaxed);
            }
            Command::Pause => self.shared.playing.store(false, Ordering::Relaxed),
            Command::Seek(seconds) => self.seek(seconds),
            Command::Eject => {
                self.shared.playing.store(false, Ordering::Relaxed);
                self.track = None;
                self.flush(0.0);
                *self.info() = Info::default();
            }
        }
    }

    fn seek(&mut self, seconds: f64) {
        let Some(track) = &mut self.track else {
            return;
        };
        let limit = self.info.lock().ok().and_then(|i| i.duration);
        let seconds = limit.map_or(seconds, |d| seconds.min(d));
        match track.seek(seconds) {
            Ok(reached) => self.flush(reached),
            Err(error) => self.fail(error),
        }
    }

    /// Decodes ahead until the ring is full.
    fn fill(&mut self) {
        loop {
            if self.sent < self.pending.len() {
                let room = self.ring.slots().min(self.pending.len() - self.sent);
                if room == 0 {
                    return;
                }
                if let Ok(mut chunk) = self.ring.write_chunk(room) {
                    let source = &self.pending[self.sent..self.sent + room];
                    let (first, second) = chunk.as_mut_slices();
                    first.copy_from_slice(&source[..first.len()]);
                    second.copy_from_slice(&source[first.len()..]);
                    chunk.commit_all();
                }
                self.sent += room;
                continue;
            }
            self.pending.clear();
            self.sent = 0;
            if self.shared.eof.load(Ordering::Relaxed) {
                return;
            }
            let Some(track) = &mut self.track else {
                return;
            };
            match track.decode(&mut self.pending) {
                Ok(true) => {}
                Ok(false) => {
                    self.shared.eof.store(true, Ordering::Relaxed);
                    return;
                }
                Err(error) => {
                    self.shared.eof.store(true, Ordering::Relaxed);
                    self.fail(error);
                    return;
                }
            }
        }
    }
}
