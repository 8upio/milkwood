//! The render core: everything that happens per block on the audio thread.

use milkwood_clockbridge::{Consumer, Producer};
use milkwood_engine::meter::Level;
use milkwood_engine::{Engine, MAX_BLOCK};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

/// Live numbers of one input device, read by the UI.
#[derive(Default)]
pub struct PortStats {
    /// Measured clock offset against the master, in ppm.
    pub drift_ppm: Level,
    /// Frames waiting in the bridge.
    pub fill_frames: Level,
    pub underruns: AtomicU64,
    pub overruns: AtomicU64,
}

/// One opened input device as seen from the master callback.
pub struct InputPort {
    consumer: Consumer,
    scratch: Vec<f32>,
    stats: Arc<PortStats>,
}

impl InputPort {
    pub fn new(consumer: Consumer, stats: Arc<PortStats>) -> Self {
        let scratch = vec![0.0; MAX_BLOCK * consumer.channels()];
        Self {
            consumer,
            scratch,
            stats,
        }
    }
}

/// `Source::device` values from here on address remote guests instead of
/// input devices: slot `n` is device `REMOTE_BASE + n`.
pub const REMOTE_BASE: u8 = 200;

/// `Source::device` values from here on address the file players: player
/// `n` is device `PLAYER_BASE + n`. Players are always stereo.
pub const PLAYER_BASE: u8 = 230;

/// One remote guest slot as seen from the master callback: the guest's voice
/// comes in like an input device, and a feed goes back.
pub struct RemotePort {
    input: InputPort,
    /// What the guest hears: mono, at the engine's rate.
    feed: Producer,
}

impl RemotePort {
    pub fn new(consumer: Consumer, stats: Arc<PortStats>, feed: Producer) -> Self {
        Self {
            input: InputPort::new(consumer, stats),
            feed,
        }
    }
}

/// Where the audio thread writes frames for the recorder. One frame is
/// program left/right followed by every recorded channel (one or two samples).
pub struct RecSink {
    pub tx: rtrb::Producer<f32>,
    pub channels: usize,
    /// Bit `n` set: channel `n` is recorded in stereo.
    pub stereo_mask: u64,
    pub width: usize,
    /// Frames lost because the writer thread fell behind.
    pub dropped: Arc<AtomicU64>,
}

pub enum RecCmd {
    Start(RecSink),
    Stop,
}

/// Sends the raw input of one channel to the control side, for the
/// soundcheck. `channel` selects it; any value past the last channel is off.
pub struct Probe {
    pub tx: rtrb::Producer<f32>,
    pub channel: Arc<AtomicUsize>,
}

pub struct Core {
    engine: Engine,
    inputs: Vec<InputPort>,
    /// Program bus, interleaved stereo, for the loudness meter.
    tap: rtrb::Producer<f32>,
    rec_cmd: rtrb::Consumer<RecCmd>,
    rec: Option<RecSink>,
    /// Finished sinks go back to the control side, so their memory is not
    /// freed on the audio thread.
    garbage: rtrb::Producer<RecSink>,
    probe: Option<Probe>,
    remote: Vec<RemotePort>,
    players: Vec<milkwood_player::PlayerPort>,
    feed_scratch: [Vec<f32>; 3],
}

impl Core {
    pub fn new(
        engine: Engine,
        inputs: Vec<InputPort>,
        tap: rtrb::Producer<f32>,
        rec_cmd: rtrb::Consumer<RecCmd>,
        garbage: rtrb::Producer<RecSink>,
    ) -> Self {
        Self {
            engine,
            inputs,
            tap,
            rec_cmd,
            rec: None,
            garbage,
            probe: None,
            remote: Vec::new(),
            players: Vec::new(),
            feed_scratch: std::array::from_fn(|_| vec![0.0; MAX_BLOCK]),
        }
    }

    pub fn with_probe(mut self, probe: Probe) -> Self {
        self.probe = Some(probe);
        self
    }

    /// Adds the slots for remote guests.
    pub fn with_remote(mut self, remote: Vec<RemotePort>) -> Self {
        self.remote = remote;
        self
    }

    /// Adds the file players.
    pub fn with_players(mut self, players: Vec<milkwood_player::PlayerPort>) -> Self {
        self.players = players;
        self
    }

    /// Fills `out` (interleaved, `out_channels` wide). `now` is the time of
    /// this callback in seconds on the clock the input callbacks use.
    ///
    /// Output layout: monitor on channels 1/2, aux bus `n` on the following
    /// pairs as far as the device has channels.
    pub fn render(&mut self, now: f64, out: &mut [f32], out_channels: usize) {
        while let Ok(cmd) = self.rec_cmd.pop() {
            let old = match cmd {
                RecCmd::Start(sink) => self.rec.replace(sink),
                RecCmd::Stop => self.rec.take(),
            };
            if let Some(old) = old {
                let _ = self.garbage.push(old);
            }
        }

        let rate = self.engine.sample_rate() as f64;
        let mut done = 0usize;
        for chunk in out.chunks_mut(MAX_BLOCK * out_channels) {
            let n = chunk.len() / out_channels;
            let t = now + done as f64 / rate;
            self.render_block(t, chunk, out_channels, n);
            done += n;
        }

        let remote = self.remote.iter().map(|r| &r.input);
        for port in self.inputs.iter().chain(remote) {
            port.stats.drift_ppm.set(port.consumer.drift_ppm() as f32);
            port.stats
                .fill_frames
                .set(port.consumer.fill_frames() as f32);
            port.stats
                .underruns
                .store(port.consumer.underruns(), Ordering::Relaxed);
        }
    }

    fn render_block(&mut self, now: f64, out: &mut [f32], out_channels: usize, n: usize) {
        let remote = self.remote.iter_mut().map(|r| &mut r.input);
        for port in self.inputs.iter_mut().chain(remote) {
            let width = port.consumer.channels();
            port.consumer.pull(&mut port.scratch[..n * width], now);
        }

        // Players run whether or not a channel listens, so the time shown
        // in the UI is the time that passed.
        for player in &mut self.players {
            player.render(n);
        }

        self.engine.apply_commands();
        // Bit `i` is set once a channel takes player `i` as its source.
        let mut on_fader = 0u32;
        for ch in 0..self.engine.channel_count() {
            let params = *self.engine.channel_params(ch);
            let (left, right) = self.engine.input_mut(ch);
            let device = params.source.device;
            if let Some((index, player)) = device
                .checked_sub(PLAYER_BASE)
                .and_then(|index| Some((index, self.players.get(index as usize)?)))
            {
                on_fader |= 1 << index;
                let block = player.last(n);
                pick(block, 2, 0, &mut left[..n]);
                pick(block, 2, 1, &mut right[..n]);
                continue;
            }
            let port = match device.checked_sub(REMOTE_BASE) {
                Some(slot) if device < PLAYER_BASE => {
                    self.remote.get(slot as usize).map(|r| &r.input)
                }
                Some(_) => None,
                None => self.inputs.get(device as usize),
            };
            match port {
                Some(port) => {
                    let width = port.consumer.channels();
                    pick(&port.scratch, width, params.source.left, &mut left[..n]);
                    if params.stereo {
                        pick(&port.scratch, width, params.source.right, &mut right[..n]);
                    }
                }
                None => {
                    left[..n].fill(0.0);
                    right[..n].fill(0.0);
                }
            }
        }
        // A player no fader has goes straight to the listeners; one on a
        // fader is heard through that fader alone.
        let (left, right) = self.engine.direct_mut();
        left[..n].fill(0.0);
        right[..n].fill(0.0);
        for (index, player) in self.players.iter().enumerate() {
            if on_fader >> index & 1 == 1 {
                continue;
            }
            for (i, frame) in player.last(n).chunks_exact(2).enumerate() {
                left[i] += frame[0];
                right[i] += frame[1];
            }
        }
        if let Some(probe) = &mut self.probe {
            let ch = probe.channel.load(Ordering::Relaxed);
            if ch < self.engine.channel_count() && probe.tx.slots() >= n {
                let stereo = self.engine.channel_params(ch).stereo;
                let (left, right) = self.engine.input_mut(ch);
                for i in 0..n {
                    let sample = if stereo {
                        0.5 * (left[i] + right[i])
                    } else {
                        left[i]
                    };
                    let _ = probe.tx.push(sample);
                }
            }
        }
        self.engine.process(n);
        self.feed_remote(now, n);

        out.fill(0.0);
        let (ml, mr) = self.engine.monitor();
        for (i, frame) in out.chunks_exact_mut(out_channels).enumerate() {
            if out_channels == 1 {
                frame[0] = 0.5 * (ml[i] + mr[i]);
            } else {
                frame[0] = ml[i];
                frame[1] = mr[i];
            }
        }
        for a in 0..self.engine.aux_count() {
            let base = 2 + 2 * a;
            if base + 1 >= out_channels {
                break;
            }
            let (al, ar) = self.engine.aux(a);
            for (i, frame) in out.chunks_exact_mut(out_channels).enumerate() {
                frame[base] = al[i];
                frame[base + 1] = ar[i];
            }
        }

        let (pl, pr) = self.engine.program();
        if self.tap.slots() >= 2 * n {
            for i in 0..n {
                let _ = self.tap.push(pl[i]);
                let _ = self.tap.push(pr[i]);
            }
        }

        if let Some(rec) = &mut self.rec {
            if rec.tx.slots() >= rec.width * n {
                let live = self.engine.channel_count();
                for i in 0..n {
                    let _ = rec.tx.push(pl[i]);
                    let _ = rec.tx.push(pr[i]);
                    for ch in 0..rec.channels {
                        let stereo = rec.stereo_mask >> ch & 1 == 1;
                        let (l, r) = if ch < live {
                            let (cl, cr) = self.engine.channel_pre(ch);
                            (cl[i], cr[i])
                        } else {
                            (0.0, 0.0)
                        };
                        let _ = rec.tx.push(l);
                        if stereo {
                            let _ = rec.tx.push(r);
                        }
                    }
                }
            } else {
                rec.dropped.fetch_add(n as u64, Ordering::Relaxed);
            }
        }
    }
}

impl Core {
    /// Sends every remote guest what they should hear: the program without
    /// their own voice (mix-minus) if they are on a channel, else the program.
    fn feed_remote(&mut self, now: f64, n: usize) {
        let [mono, left, right] = &mut self.feed_scratch;
        for (slot, port) in self.remote.iter_mut().enumerate() {
            let device = REMOTE_BASE + slot as u8;
            let channel = (0..self.engine.channel_count())
                .find(|ch| self.engine.channel_params(*ch).source.device == device);
            match channel {
                Some(ch) => self.engine.mix_minus(ch, n, left, right),
                None => {
                    let (pl, pr) = self.engine.program();
                    left[..n].copy_from_slice(&pl[..n]);
                    right[..n].copy_from_slice(&pr[..n]);
                }
            }
            for i in 0..n {
                mono[i] = 0.5 * (left[i] + right[i]);
            }
            port.feed.push(&mono[..n], now);
        }
    }
}

/// Copies one channel out of an interleaved buffer; silence if the device has
/// no such channel.
fn pick(interleaved: &[f32], width: usize, channel: u16, dst: &mut [f32]) {
    let channel = channel as usize;
    if channel >= width {
        dst.fill(0.0);
        return;
    }
    for (d, frame) in dst.iter_mut().zip(interleaved.chunks_exact(width)) {
        *d = frame[channel];
    }
}
