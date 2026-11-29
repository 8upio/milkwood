//! Multitrack recorder. The audio thread only pushes samples into a ring
//! buffer; a writer thread turns them into WAV files (24 bit).

use crate::core::{RecCmd, RecSink};
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

type Wav = crate::bwf::BwfWriter;

/// One channel to record, in channel order.
pub struct TrackSpec {
    pub name: String,
    pub stereo: bool,
}

pub struct Recorder {
    cmd: rtrb::Producer<RecCmd>,
    garbage: rtrb::Consumer<RecSink>,
    sample_rate: u32,
    active: Option<Active>,
}

struct Active {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Result<()>>,
    dropped: Arc<AtomicU64>,
    started: Instant,
    dir: PathBuf,
}

impl Recorder {
    pub fn new(
        cmd: rtrb::Producer<RecCmd>,
        garbage: rtrb::Consumer<RecSink>,
        sample_rate: u32,
    ) -> Self {
        Self {
            cmd,
            garbage,
            sample_rate,
            active: None,
        }
    }

    pub fn is_recording(&self) -> bool {
        self.active.is_some()
    }

    pub fn elapsed(&self) -> Option<Duration> {
        self.active.as_ref().map(|a| a.started.elapsed())
    }

    /// Frames lost so far because the disk could not keep up.
    pub fn dropped_frames(&self) -> u64 {
        self.active
            .as_ref()
            .map_or(0, |a| a.dropped.load(Ordering::Relaxed))
    }

    /// Starts recording `program.wav` plus one file per track into `dir`.
    pub fn start(&mut self, dir: &Path, tracks: &[TrackSpec]) -> Result<()> {
        if self.active.is_some() {
            return Err(anyhow!("already recording"));
        }
        if tracks.len() > 64 {
            return Err(anyhow!("at most 64 tracks"));
        }
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;

        // Every file of this take carries the same start time, so a DAW can
        // line them up, also against other takes of the day.
        let started_at = crate::bwf::StartTime::now();
        let open = |name: &str, channels: u16| -> Result<Wav> {
            let description = name.trim_end_matches(".wav");
            Wav::create(
                &dir.join(name),
                channels,
                self.sample_rate,
                description,
                started_at,
            )
        };
        let program = open("program.wav", 2)?;
        let mut writers = Vec::with_capacity(tracks.len());
        let mut stereo_mask = 0u64;
        let mut width = 2;
        for (i, track) in tracks.iter().enumerate() {
            let file = format!("{:02}-{}.wav", i + 1, sanitize(&track.name));
            writers.push((open(&file, if track.stereo { 2 } else { 1 })?, track.stereo));
            if track.stereo {
                stereo_mask |= 1 << i;
            }
            width += if track.stereo { 2 } else { 1 };
        }

        // One second of headroom between audio thread and disk.
        let (tx, rx) = rtrb::RingBuffer::new(width * self.sample_rate as usize);
        let dropped = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let sink = RecSink {
            tx,
            channels: tracks.len(),
            stereo_mask,
            width,
            dropped: dropped.clone(),
        };
        let thread = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("milkwood-recorder".into())
                .spawn(move || write_loop(rx, program, writers, width, stop))?
        };
        self.cmd
            .push(RecCmd::Start(sink))
            .map_err(|_| anyhow!("audio thread is not taking commands"))?;
        self.active = Some(Active {
            stop,
            thread,
            dropped,
            started: Instant::now(),
            dir: dir.to_path_buf(),
        });
        Ok(())
    }

    /// Stops recording and finalizes the files. Returns the directory.
    pub fn stop(&mut self) -> Result<Option<PathBuf>> {
        let Some(active) = self.active.take() else {
            return Ok(None);
        };
        let _ = self.cmd.push(RecCmd::Stop);
        active.stop.store(true, Ordering::Relaxed);
        // Dropping the returned sink tells the writer that no more data comes.
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if self.garbage.pop().is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        active
            .thread
            .join()
            .map_err(|_| anyhow!("recorder thread panicked"))??;
        Ok(Some(active.dir))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn write_loop(
    mut rx: rtrb::Consumer<f32>,
    mut program: Wav,
    mut tracks: Vec<(Wav, bool)>,
    width: usize,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let mut frame = vec![0.0f32; width];
    let mut stop_seen: Option<Instant> = None;
    loop {
        let frames = rx.slots() / width;
        if frames == 0 {
            if stop.load(Ordering::Relaxed) {
                let since = *stop_seen.get_or_insert_with(Instant::now);
                if rx.is_abandoned() || since.elapsed() > Duration::from_secs(1) {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        for _ in 0..frames {
            for s in frame.iter_mut() {
                *s = rx.pop().unwrap_or(0.0);
            }
            program.write_sample(to_i24(frame[0]))?;
            program.write_sample(to_i24(frame[1]))?;
            let mut at = 2;
            for (writer, stereo) in tracks.iter_mut() {
                writer.write_sample(to_i24(frame[at]))?;
                at += 1;
                if *stereo {
                    writer.write_sample(to_i24(frame[at]))?;
                    at += 1;
                }
            }
        }
    }
    program.finalize()?;
    for (writer, _) in tracks {
        writer.finalize()?;
    }
    Ok(())
}

fn to_i24(sample: f32) -> i32 {
    (sample.clamp(-1.0, 1.0) * 8_388_607.0) as i32
}

fn sanitize(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "channel".into()
    } else {
        cleaned
    }
}
