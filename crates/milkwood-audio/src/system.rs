//! Wires the render core to real devices through cpal.
//!
//! The output device is the clock master: its callback runs the engine.
//! Every input device runs its own stream and feeds a clock bridge.
//!
//! Timestamps come from a monotonic clock read at the start of each
//! callback. That is jittery compared with the timestamps a host API
//! reports; the bridge's controller filters it, and proper device timestamps
//! are a follow-up.

use crate::core::{Core, InputPort, PortStats, Probe, RemotePort};
use crate::recorder::Recorder;
use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, SupportedBufferSize};
use milkwood_clockbridge::{bridge, BridgeConfig, Consumer, Producer};
use milkwood_engine::meter::Level;
use milkwood_engine::{Command, Meters};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Block size assumed for a device that does not accept a fixed one.
const ASSUMED_BLOCK: u32 = 1024;

#[derive(Clone, Debug)]
pub struct DeviceEntry {
    pub name: String,
    pub channels: u16,
    pub sample_rate: u32,
}

#[derive(Clone, Debug, Default)]
pub struct DeviceList {
    pub inputs: Vec<DeviceEntry>,
    pub outputs: Vec<DeviceEntry>,
    pub default_input: Option<String>,
    pub default_output: Option<String>,
}

/// Lists the input and output devices of the default host.
pub fn list_devices() -> DeviceList {
    let host = cpal::default_host();
    let mut list = DeviceList {
        default_input: host.default_input_device().and_then(|d| d.name().ok()),
        default_output: host.default_output_device().and_then(|d| d.name().ok()),
        ..Default::default()
    };
    if let Ok(devices) = host.input_devices() {
        for d in devices {
            if let (Ok(name), Ok(cfg)) = (d.name(), d.default_input_config()) {
                list.inputs.push(DeviceEntry {
                    name,
                    channels: cfg.channels(),
                    sample_rate: cfg.sample_rate().0,
                });
            }
        }
    }
    if let Ok(devices) = host.output_devices() {
        for d in devices {
            if let (Ok(name), Ok(cfg)) = (d.name(), d.default_output_config()) {
                list.outputs.push(DeviceEntry {
                    name,
                    channels: cfg.channels(),
                    sample_rate: cfg.sample_rate().0,
                });
            }
        }
    }
    list
}

pub struct StartConfig {
    /// `None` = the system default output.
    pub output_device: Option<String>,
    /// Input devices by name. A channel's `Source::device` indexes this list.
    pub input_devices: Vec<String>,
    /// Requested block size in frames, used where the device allows it.
    pub buffer_frames: u32,
    /// Slots for remote guests. Each one costs two idle bridges.
    pub remote_slots: usize,
    /// File players.
    pub players: usize,
}

/// Sample rate of the remote ends, the rate Opus runs at.
pub const REMOTE_RATE: u32 = 48_000;

/// The network side of the remote guest slots: per slot, where the guest's
/// decoded voice goes and where their return feed comes from. Both are mono
/// at [`REMOTE_RATE`]; the bridges convert to and from the engine's rate.
pub struct RemoteEnds {
    /// Timestamps for the bridges are seconds since this instant.
    pub clock: Instant,
    pub slots: Vec<(Producer, Consumer)>,
}

pub struct InputStatus {
    pub name: String,
    pub channels: usize,
    pub sample_rate: u32,
    pub stats: Arc<PortStats>,
    /// Set if the device could not be opened; its channels stay silent.
    pub error: Option<String>,
}

/// A running audio setup. Dropping it stops all streams.
pub struct AudioSystem {
    // Streams are not `Send` on every platform: keep this on the thread that
    // created it.
    _streams: Vec<cpal::Stream>,
    pub sample_rate: u32,
    pub output_name: String,
    pub output_channels: usize,
    /// Block size in frames, or `None` if the device chooses it.
    pub output_block: Option<u32>,
    pub inputs: Vec<InputStatus>,
    /// Errors reported by the streams while running.
    pub errors: Arc<Mutex<Vec<String>>>,
    pub commands: rtrb::Producer<Command>,
    /// Program bus for the loudness meter; taken once.
    pub tap: Option<rtrb::Consumer<f32>>,
    /// Raw input of the channel selected by `probe_channel`, for the
    /// soundcheck.
    pub probe: rtrb::Consumer<f32>,
    /// Channel to probe; `usize::MAX` = off.
    pub probe_channel: Arc<AtomicUsize>,
    pub recorder: Recorder,
    /// Share of the block time the master callback needs (0.0 to 1.0).
    pub load: Arc<Level>,
    /// For the remote guest connections; taken once.
    pub remote: Option<RemoteEnds>,
    /// Bridge numbers of each remote slot's incoming audio.
    pub remote_stats: Vec<Arc<PortStats>>,
    /// The file players' controls.
    pub players: Vec<milkwood_player::Player>,
}

pub fn start(cfg: &StartConfig, meters: Arc<Meters>) -> Result<AudioSystem> {
    let host = cpal::default_host();
    let output = match &cfg.output_device {
        Some(name) => host
            .output_devices()?
            .find(|d| d.name().ok().as_deref() == Some(name.as_str()))
            .ok_or_else(|| anyhow!("output device \"{name}\" not found"))?,
        None => host
            .default_output_device()
            .ok_or_else(|| anyhow!("no output device"))?,
    };
    let output_name = output.name().unwrap_or_else(|_| "<unknown>".into());
    let supported = output
        .default_output_config()
        .context("reading the output device's format")?;
    let sample_rate = supported.sample_rate().0;
    let output_channels = supported.channels() as usize;
    let output_block = fixed_block(supported.buffer_size(), cfg.buffer_frames);
    let mut out_config = supported.config();
    if let Some(block) = output_block {
        out_config.buffer_size = cpal::BufferSize::Fixed(block);
    }

    let errors = Arc::new(Mutex::new(Vec::new()));
    let t0 = Instant::now();
    let mut streams = Vec::new();
    let mut ports = Vec::new();
    let mut inputs = Vec::new();

    for name in &cfg.input_devices {
        let stats = Arc::new(PortStats::default());
        let opened = open_input(
            &host,
            name,
            sample_rate,
            cfg.buffer_frames,
            output_block.unwrap_or(ASSUMED_BLOCK),
            t0,
            stats.clone(),
            errors.clone(),
        );
        match opened {
            Ok(input) => {
                streams.push(input.stream);
                ports.push(InputPort::new(input.consumer, stats.clone()));
                inputs.push(InputStatus {
                    name: name.clone(),
                    channels: input.channels,
                    sample_rate: input.sample_rate,
                    stats,
                    error: None,
                });
            }
            Err(e) => {
                // Keep the slot so the other devices keep their index. A
                // bridge without a producer never primes and stays silent.
                let (_, consumer) = bridge(BridgeConfig::new(1, sample_rate as f64));
                ports.push(InputPort::new(consumer, stats.clone()));
                inputs.push(InputStatus {
                    name: name.clone(),
                    channels: 0,
                    sample_rate: 0,
                    stats,
                    error: Some(format!("{e:#}")),
                });
            }
        }
    }

    let mut remote_ports = Vec::new();
    let mut remote_stats = Vec::new();
    let mut remote_ends = Vec::new();
    for _ in 0..cfg.remote_slots {
        let network = REMOTE_RATE as f64;
        // Incoming: packets arrive in bursts, so the bridge doubles as the
        // jitter buffer and holds 60 ms.
        let (incoming, voice) = bridge(BridgeConfig {
            channels: 1,
            sample_rate: sample_rate as f64,
            input_rate: network,
            capacity_frames: REMOTE_RATE as usize,
            target_fill_frames: (network * 0.060) as usize,
            controller: Default::default(),
        });
        // Outgoing: one engine block plus one 20 ms packet must fit.
        let (feed, outgoing) = bridge(BridgeConfig {
            channels: 1,
            sample_rate: network,
            input_rate: sample_rate as f64,
            capacity_frames: sample_rate as usize,
            target_fill_frames: (sample_rate as f64 * 0.050) as usize,
            controller: Default::default(),
        });
        let stats = Arc::new(PortStats::default());
        remote_ports.push(RemotePort::new(voice, stats.clone(), feed));
        remote_stats.push(stats);
        remote_ends.push((incoming, outgoing));
    }

    let (players, player_ports): (Vec<_>, Vec<_>) = (0..cfg.players)
        .map(|_| milkwood_player::player(sample_rate, milkwood_engine::MAX_BLOCK))
        .unzip();

    let (engine, commands) = milkwood_engine::engine(sample_rate as f32, meters);
    let (tap_tx, tap_rx) = rtrb::RingBuffer::new(sample_rate as usize * 2);
    let (rec_tx, rec_rx) = rtrb::RingBuffer::new(4);
    let (garbage_tx, garbage_rx) = rtrb::RingBuffer::new(4);
    let (probe_tx, probe_rx) = rtrb::RingBuffer::new(sample_rate as usize * 2);
    let probe_channel = Arc::new(AtomicUsize::new(usize::MAX));
    let core = Core::new(engine, ports, tap_tx, rec_rx, garbage_tx)
        .with_probe(Probe {
            tx: probe_tx,
            channel: probe_channel.clone(),
        })
        .with_remote(remote_ports)
        .with_players(player_ports);
    let load = Arc::new(Level::default());

    let out_stream = match supported.sample_format() {
        SampleFormat::F32 => build_output::<f32>(&output, &out_config, core, t0, &errors, &load),
        SampleFormat::I16 => build_output::<i16>(&output, &out_config, core, t0, &errors, &load),
        SampleFormat::U16 => build_output::<u16>(&output, &out_config, core, t0, &errors, &load),
        SampleFormat::I32 => build_output::<i32>(&output, &out_config, core, t0, &errors, &load),
        other => Err(anyhow!("unsupported output sample format {other:?}")),
    }
    .with_context(|| format!("opening output \"{output_name}\""))?;
    out_stream.play().context("starting the output stream")?;
    streams.push(out_stream);

    Ok(AudioSystem {
        _streams: streams,
        sample_rate,
        output_name,
        output_channels,
        output_block,
        inputs,
        errors,
        commands,
        tap: Some(tap_rx),
        probe: probe_rx,
        probe_channel,
        recorder: Recorder::new(rec_tx, garbage_rx, sample_rate),
        load,
        remote: Some(RemoteEnds {
            clock: t0,
            slots: remote_ends,
        }),
        remote_stats,
        players,
    })
}

/// The requested block size if the device accepts it.
fn fixed_block(supported: &SupportedBufferSize, wanted: u32) -> Option<u32> {
    match supported {
        SupportedBufferSize::Range { min, max } if (*min..=*max).contains(&wanted) => Some(wanted),
        _ => None,
    }
}

struct OpenedInput {
    stream: cpal::Stream,
    consumer: milkwood_clockbridge::Consumer,
    channels: usize,
    sample_rate: u32,
}

#[allow(clippy::too_many_arguments)]
fn open_input(
    host: &cpal::Host,
    name: &str,
    engine_rate: u32,
    buffer_frames: u32,
    master_block: u32,
    t0: Instant,
    stats: Arc<PortStats>,
    errors: Arc<Mutex<Vec<String>>>,
) -> Result<OpenedInput> {
    let device = host
        .input_devices()?
        .find(|d| d.name().ok().as_deref() == Some(name))
        .ok_or_else(|| anyhow!("input device not found"))?;
    let mut supported = device
        .default_input_config()
        .context("reading the input device's format")?;
    if supported.sample_rate().0 != engine_rate {
        // Prefer running the device at the engine's rate. If it cannot, the
        // bridge converts the rate as well.
        let wanted = cpal::SampleRate(engine_rate);
        if let Some(range) = device.supported_input_configs()?.find(|r| {
            r.channels() == supported.channels()
                && r.min_sample_rate() <= wanted
                && wanted <= r.max_sample_rate()
        }) {
            supported = range.with_sample_rate(wanted);
        }
    }
    let rate = supported.sample_rate().0;
    let channels = supported.channels() as usize;
    let block = fixed_block(supported.buffer_size(), buffer_frames);
    let mut config = supported.config();
    if let Some(block) = block {
        config.buffer_size = cpal::BufferSize::Fixed(block);
    }

    // The bridge must hold one block of each side, counted in input frames.
    let in_block = block.unwrap_or(ASSUMED_BLOCK) as f64;
    let master_in_frames = master_block as f64 * rate as f64 / engine_rate as f64;
    let target = (in_block + master_in_frames).ceil() as usize + 128;
    let (producer, consumer) = bridge(BridgeConfig {
        input_rate: rate as f64,
        target_fill_frames: target,
        capacity_frames: target * 4,
        ..BridgeConfig::new(channels, engine_rate as f64)
    });

    let stream = match supported.sample_format() {
        SampleFormat::F32 => build_input::<f32>(&device, &config, producer, t0, stats, &errors),
        SampleFormat::I16 => build_input::<i16>(&device, &config, producer, t0, stats, &errors),
        SampleFormat::U16 => build_input::<u16>(&device, &config, producer, t0, stats, &errors),
        SampleFormat::I32 => build_input::<i32>(&device, &config, producer, t0, stats, &errors),
        other => Err(anyhow!("unsupported input sample format {other:?}")),
    }?;
    stream.play().context("starting the input stream")?;
    Ok(OpenedInput {
        stream,
        consumer,
        channels,
        sample_rate: rate,
    })
}

fn error_sink(errors: &Arc<Mutex<Vec<String>>>, what: String) -> impl FnMut(cpal::StreamError) {
    let errors = errors.clone();
    move |e| {
        if let Ok(mut list) = errors.lock() {
            if list.len() < 100 {
                list.push(format!("{what}: {e}"));
            }
        }
    }
}

fn build_input<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut producer: Producer,
    t0: Instant,
    stats: Arc<PortStats>,
    errors: &Arc<Mutex<Vec<String>>>,
) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let mut buf = vec![0.0f32; 8192 * channels];
    let name = device.name().unwrap_or_default();
    let stream = device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            let now = t0.elapsed().as_secs_f64();
            for part in data.chunks(buf.len()) {
                let dst = &mut buf[..part.len()];
                for (d, s) in dst.iter_mut().zip(part) {
                    *d = f32::from_sample(*s);
                }
                producer.push(dst, now);
            }
            stats.overruns.store(producer.overruns(), Ordering::Relaxed);
        },
        error_sink(errors, format!("input \"{name}\"")),
        None,
    )?;
    Ok(stream)
}

fn build_output<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut core: Core,
    t0: Instant,
    errors: &Arc<Mutex<Vec<String>>>,
    load: &Arc<Level>,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let rate = config.sample_rate.0 as f32;
    let mut buf = vec![0.0f32; 8192 * channels];
    let load = load.clone();
    let name = device.name().unwrap_or_default();
    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let started = Instant::now();
            let now = t0.elapsed().as_secs_f64();
            for part in data.chunks_mut(buf.len()) {
                let src = &mut buf[..part.len()];
                core.render(now, src, channels);
                for (d, s) in part.iter_mut().zip(src.iter()) {
                    *d = T::from_sample(*s);
                }
            }
            let block_time = (data.len() / channels) as f32 / rate;
            let used = started.elapsed().as_secs_f32() / block_time;
            // Slow decay, so short spikes stay visible in the UI.
            load.set(used.max(load.get() * 0.98));
        },
        error_sink(errors, format!("output \"{name}\"")),
        None,
    )?;
    Ok(stream)
}
