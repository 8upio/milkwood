//! Real-time mix engine.
//!
//! [`Engine::process`] runs on the audio thread: no allocation, no locks, no
//! I/O. All buffers are allocated up front for [`MAX_CHANNELS`] channels and
//! [`MAX_AUX`] aux buses. Parameter changes arrive as [`Command`]s through a
//! lock-free queue and are smoothed, so fader moves never click.
//!
//! Per block the caller fills the channel inputs ([`Engine::input_mut`]),
//! calls [`Engine::process`] and reads the buses.

pub mod biquad;
mod dynamics;
mod limiter;
pub mod meter;
pub mod params;
pub mod smooth;
mod strip;

pub use biquad::FilterKind;
pub use meter::Meters;
pub use params::*;

use limiter::Limiter;
use meter::peak;
use smooth::Smoothed;
use std::sync::Arc;
use strip::Strip;

/// Converts decibels to a linear gain factor.
#[inline]
pub fn db_to_gain(db: f32) -> f32 {
    if db <= -120.0 {
        0.0
    } else {
        10f32.powf(db / 20.0)
    }
}

/// Converts a linear gain factor to decibels (floor at -120 dB).
#[inline]
pub fn gain_to_db(gain: f32) -> f32 {
    if gain <= 1e-6 {
        -120.0
    } else {
        20.0 * gain.log10()
    }
}

type Stereo = [Vec<f32>; 2];

fn stereo_buf() -> Stereo {
    [vec![0.0; MAX_BLOCK], vec![0.0; MAX_BLOCK]]
}

pub struct Engine {
    sample_rate: f32,
    strips: Vec<Strip>,
    count: usize,
    aux_count: usize,
    inputs: Vec<Stereo>,
    pre: Vec<Stereo>,
    post: Vec<Stereo>,
    /// Sum of all channels before the master fader and limiter.
    sum: Stereo,
    /// Sound that joins the sum without a channel of its own.
    direct: Stereo,
    program: Stereo,
    aux: Vec<Stereo>,
    pfl: Stereo,
    pfl_active: bool,
    aux_gain: [f32; MAX_AUX],
    aux_prev: [f32; MAX_AUX],
    master: MasterParams,
    master_gain: Smoothed,
    limiter: Limiter,
    meters: Arc<Meters>,
    held: Held,
    commands: rtrb::Consumer<Command>,
}

/// Decaying meter values kept on the audio thread.
struct Held {
    pre: [f32; MAX_CHANNELS],
    post: [[f32; 2]; MAX_CHANNELS],
    aux: [f32; MAX_AUX],
    program: [f32; 2],
}

/// Creates an engine and the sending end of its command queue.
pub fn engine(sample_rate: f32, meters: Arc<Meters>) -> (Engine, rtrb::Producer<Command>) {
    let (tx, rx) = rtrb::RingBuffer::new(2048);
    let engine = Engine {
        sample_rate,
        strips: (0..MAX_CHANNELS).map(|_| Strip::new(sample_rate)).collect(),
        count: DEFAULT_CHANNELS,
        aux_count: DEFAULT_AUX,
        inputs: (0..MAX_CHANNELS).map(|_| stereo_buf()).collect(),
        pre: (0..MAX_CHANNELS).map(|_| stereo_buf()).collect(),
        post: (0..MAX_CHANNELS).map(|_| stereo_buf()).collect(),
        sum: stereo_buf(),
        direct: stereo_buf(),
        program: stereo_buf(),
        aux: (0..MAX_AUX).map(|_| stereo_buf()).collect(),
        pfl: stereo_buf(),
        pfl_active: false,
        aux_gain: [1.0; MAX_AUX],
        aux_prev: [1.0; MAX_AUX],
        master: MasterParams::default(),
        master_gain: Smoothed::new(1.0, sample_rate, 10.0),
        limiter: Limiter::new(sample_rate),
        meters,
        held: Held {
            pre: [0.0; MAX_CHANNELS],
            post: [[0.0; 2]; MAX_CHANNELS],
            aux: [0.0; MAX_AUX],
            program: [0.0; 2],
        },
        commands: rx,
    };
    (engine, tx)
}

impl Engine {
    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }

    pub fn channel_count(&self) -> usize {
        self.count
    }

    pub fn aux_count(&self) -> usize {
        self.aux_count
    }

    pub fn channel_params(&self, channel: usize) -> &ChannelParams {
        &self.strips[channel].params
    }

    /// Input buffers of one channel, [`MAX_BLOCK`] frames each. Mono channels
    /// read only the left one.
    pub fn input_mut(&mut self, channel: usize) -> (&mut [f32], &mut [f32]) {
        let [l, r] = &mut self.inputs[channel];
        (l, r)
    }

    /// Applies all pending commands. Called by [`Engine::process`]; call it
    /// directly to learn the channel layout before filling the inputs.
    pub fn apply_commands(&mut self) {
        while let Ok(command) = self.commands.pop() {
            match command {
                Command::SetChannel(i, p) => {
                    if i < MAX_CHANNELS {
                        self.strips[i].set_params(p);
                    }
                }
                Command::SetChannelCount(n) => {
                    let n = n.min(MAX_CHANNELS);
                    for strip in &mut self.strips[self.count.min(n)..n] {
                        strip.reset();
                    }
                    self.count = n;
                }
                Command::RemoveChannel(i) => {
                    if i < self.count {
                        self.strips[i..self.count].rotate_left(1);
                        self.count -= 1;
                    }
                }
                Command::SetAuxCount(n) => self.aux_count = n.min(MAX_AUX),
                Command::SetAuxLevel(i, db) => {
                    if i < MAX_AUX {
                        self.aux_gain[i] = if db <= OFF_DB { 0.0 } else { db_to_gain(db) };
                    }
                }
                Command::SetMaster(m) => {
                    self.master = m;
                    self.master_gain.set(if m.fader_db <= OFF_DB {
                        0.0
                    } else {
                        db_to_gain(m.fader_db)
                    });
                }
            }
        }
    }

    /// Sound that goes straight to the program sum, before the master
    /// fader and limiter, without a channel. The caller fills it for every
    /// block; it stays as it is between blocks.
    pub fn direct_mut(&mut self) -> (&mut [f32], &mut [f32]) {
        let [left, right] = &mut self.direct;
        (left, right)
    }

    /// Mixes `n` frames (at most [`MAX_BLOCK`]).
    pub fn process(&mut self, n: usize) {
        debug_assert!(n <= MAX_BLOCK);
        self.apply_commands();

        for side in 0..2 {
            self.sum[side][..n].copy_from_slice(&self.direct[side][..n]);
            self.pfl[side][..n].fill(0.0);
        }
        for bus in &mut self.aux[..self.aux_count] {
            bus[0][..n].fill(0.0);
            bus[1][..n].fill(0.0);
        }

        // Meters fall by about 20 dB per 0.8 s.
        let decay = (-(n as f32) / (self.sample_rate * 0.35)).exp();
        let mut any_pfl = false;

        for ch in 0..self.count {
            let strip = &mut self.strips[ch];
            strip.process(n, &self.inputs[ch], &mut self.pre[ch], &mut self.post[ch]);
            let params = strip.params;
            self.meters.channel_compressor[ch].set(strip.compressor_gain);

            for side in 0..2 {
                add(&mut self.sum[side][..n], &self.post[ch][side][..n]);
            }
            for a in 0..self.aux_count {
                let g1 = strip.send_gain[a];
                let g0 = std::mem::replace(&mut strip.send_prev[a], g1);
                if g0 == 0.0 && g1 == 0.0 {
                    continue;
                }
                let src = if params.sends[a].pre_fader {
                    &self.pre[ch]
                } else {
                    &self.post[ch]
                };
                for (dst, src) in self.aux[a].iter_mut().zip(src.iter()) {
                    add_ramp(&mut dst[..n], &src[..n], g0, g1);
                }
            }
            if params.pfl {
                any_pfl = true;
                for side in 0..2 {
                    add(&mut self.pfl[side][..n], &self.pre[ch][side][..n]);
                }
            }

            let pre_peak = peak(&self.pre[ch][0][..n]).max(peak(&self.pre[ch][1][..n]));
            self.held.pre[ch] = pre_peak.max(self.held.pre[ch] * decay);
            self.meters.channel_pre[ch].set(self.held.pre[ch]);
            for side in 0..2 {
                let p = peak(&self.post[ch][side][..n]);
                self.held.post[ch][side] = p.max(self.held.post[ch][side] * decay);
                self.meters.channel_post[ch][side].set(self.held.post[ch][side]);
            }
        }
        self.pfl_active = any_pfl;

        for a in 0..self.aux_count {
            let g1 = self.aux_gain[a];
            let g0 = std::mem::replace(&mut self.aux_prev[a], g1);
            for side in 0..2 {
                scale_ramp(&mut self.aux[a][side][..n], g0, g1);
            }
            let p = peak(&self.aux[a][0][..n]).max(peak(&self.aux[a][1][..n]));
            self.held.aux[a] = p.max(self.held.aux[a] * decay);
            self.meters.aux[a].set(self.held.aux[a]);
        }

        for i in 0..n {
            let g = self.master_gain.tick();
            self.program[0][i] = self.sum[0][i] * g;
            self.program[1][i] = self.sum[1][i] * g;
        }
        let limiter_gain = if self.master.limiter_on {
            let [l, r] = &mut self.program;
            self.limiter
                .process(&mut l[..n], &mut r[..n], db_to_gain(self.master.ceiling_db))
        } else {
            1.0
        };
        self.meters.limiter_gain.set(limiter_gain);
        for side in 0..2 {
            let p = peak(&self.program[side][..n]);
            self.held.program[side] = p.max(self.held.program[side] * decay);
            self.meters.program[side].set(self.held.program[side]);
        }
    }

    /// Program bus after master fader and limiter.
    pub fn program(&self) -> (&[f32], &[f32]) {
        (&self.program[0], &self.program[1])
    }

    /// What the operator hears: the PFL bus while any PFL is on, else program.
    pub fn monitor(&self) -> (&[f32], &[f32]) {
        if self.pfl_active {
            (&self.pfl[0], &self.pfl[1])
        } else {
            self.program()
        }
    }

    pub fn aux(&self, index: usize) -> (&[f32], &[f32]) {
        (&self.aux[index][0], &self.aux[index][1])
    }

    /// One channel after EQ, before the fader. Used for recording.
    pub fn channel_pre(&self, channel: usize) -> (&[f32], &[f32]) {
        (&self.pre[channel][0], &self.pre[channel][1])
    }

    /// Mix-minus (N-1) for one channel: everything on the program sum except
    /// that channel, before master fader and limiter.
    pub fn mix_minus(&self, channel: usize, n: usize, left: &mut [f32], right: &mut [f32]) {
        for i in 0..n {
            left[i] = self.sum[0][i] - self.post[channel][0][i];
            right[i] = self.sum[1][i] - self.post[channel][1][i];
        }
    }
}

fn add(dst: &mut [f32], src: &[f32]) {
    for (d, s) in dst.iter_mut().zip(src) {
        *d += *s;
    }
}

fn add_ramp(dst: &mut [f32], src: &[f32], g0: f32, g1: f32) {
    let step = (g1 - g0) / dst.len().max(1) as f32;
    let mut g = g0;
    for (d, s) in dst.iter_mut().zip(src) {
        g += step;
        *d += *s * g;
    }
}

fn scale_ramp(buf: &mut [f32], g0: f32, g1: f32) {
    if g0 == 1.0 && g1 == 1.0 {
        return;
    }
    let step = (g1 - g0) / buf.len().max(1) as f32;
    let mut g = g0;
    for s in buf.iter_mut() {
        g += step;
        *s *= g;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;
    const N: usize = 256;

    fn setup() -> (Engine, rtrb::Producer<Command>, Arc<Meters>) {
        let meters = Arc::new(Meters::default());
        let (e, tx) = engine(SR, meters.clone());
        (e, tx, meters)
    }

    /// Feeds a constant `value` into `channel` and runs long enough for all
    /// smoothing to settle.
    fn run(e: &mut Engine, feeds: &[(usize, f32)]) {
        for _ in 0..200 {
            for &(ch, value) in feeds {
                let (l, r) = e.input_mut(ch);
                l[..N].fill(value);
                r[..N].fill(value);
            }
            e.process(N);
        }
    }

    #[test]
    fn db_roundtrip() {
        for db in [-60.0f32, -6.0, 0.0, 6.0] {
            assert!((gain_to_db(db_to_gain(db)) - db).abs() < 1e-3);
        }
    }

    #[test]
    fn mono_channel_lands_centred_on_program() {
        let (mut e, mut tx, meters) = setup();
        tx.push(Command::SetMaster(MasterParams {
            limiter_on: false,
            ..Default::default()
        }))
        .unwrap();
        run(&mut e, &[(0, 0.5)]);
        let (l, r) = e.program();
        let expected = 0.5 * std::f32::consts::FRAC_1_SQRT_2;
        assert!((l[N - 1] - expected).abs() < 1e-3);
        assert!((r[N - 1] - expected).abs() < 1e-3);
        assert!((meters.program[0].get() - expected).abs() < 1e-3);
    }

    #[test]
    fn mute_silences_program_and_sends() {
        let (mut e, mut tx, _) = setup();
        let mut p = ChannelParams {
            mute: true,
            ..Default::default()
        };
        p.sends[0].level_db = 0.0;
        tx.push(Command::SetChannel(0, p)).unwrap();
        run(&mut e, &[(0, 0.5)]);
        assert!(e.program().0[N - 1].abs() < 1e-6);
        assert!(e.aux(0).0[N - 1].abs() < 1e-6);
    }

    #[test]
    fn pre_fader_send_ignores_the_fader() {
        let (mut e, mut tx, _) = setup();
        let mut p = ChannelParams {
            fader_db: OFF_DB,
            ..Default::default()
        };
        p.sends[0] = AuxSend {
            level_db: 0.0,
            pre_fader: true,
        };
        p.sends[1] = AuxSend {
            level_db: 0.0,
            pre_fader: false,
        };
        tx.push(Command::SetChannel(0, p)).unwrap();
        run(&mut e, &[(0, 0.5)]);
        assert!(e.program().0[N - 1].abs() < 1e-6);
        assert!((e.aux(0).0[N - 1] - 0.5).abs() < 1e-3, "pre-fader send");
        assert!(e.aux(1).0[N - 1].abs() < 1e-6, "post-fader send");
    }

    #[test]
    fn limiter_holds_the_ceiling() {
        let (mut e, _tx, meters) = setup();
        // Four channels at full scale sum to well above 0 dBFS.
        run(&mut e, &[(0, 1.0), (1, 1.0), (2, 1.0), (3, 1.0)]);
        let ceiling = db_to_gain(-1.0);
        let (l, _) = e.program();
        assert!(l[..N].iter().all(|s| s.abs() <= ceiling + 1e-6));
        assert!(meters.limiter_gain.get() < 0.5);
    }

    #[test]
    fn pfl_replaces_the_monitor() {
        let (mut e, mut tx, _) = setup();
        tx.push(Command::SetChannel(
            1,
            ChannelParams {
                pfl: true,
                fader_db: OFF_DB,
                ..Default::default()
            },
        ))
        .unwrap();
        run(&mut e, &[(0, 0.25), (1, 0.5)]);
        assert!((e.monitor().0[N - 1] - 0.5).abs() < 1e-3);
        assert!(e.program().0[N - 1] > 0.1);
    }

    #[test]
    fn mix_minus_leaves_out_its_channel() {
        let (mut e, _tx, _) = setup();
        run(&mut e, &[(0, 0.2), (1, 0.4)]);
        let (mut l, mut r) = (vec![0.0; N], vec![0.0; N]);
        e.mix_minus(1, N, &mut l, &mut r);
        let expected = 0.2 * std::f32::consts::FRAC_1_SQRT_2;
        assert!((l[N - 1] - expected).abs() < 1e-3);
    }

    #[test]
    fn removing_a_channel_moves_the_rest_up() {
        let (mut e, mut tx, _) = setup();
        tx.push(Command::SetChannel(
            1,
            ChannelParams {
                gain_db: 6.0,
                ..Default::default()
            },
        ))
        .unwrap();
        tx.push(Command::RemoveChannel(0)).unwrap();
        e.process(N);
        assert_eq!(e.channel_count(), DEFAULT_CHANNELS - 1);
        assert_eq!(e.channel_params(0).gain_db, 6.0);
    }

    #[test]
    fn channel_and_aux_limits_are_enforced() {
        let (mut e, mut tx, _) = setup();
        tx.push(Command::SetChannelCount(1000)).unwrap();
        tx.push(Command::SetAuxCount(1000)).unwrap();
        e.process(N);
        assert_eq!(e.channel_count(), MAX_CHANNELS);
        assert_eq!(e.aux_count(), MAX_AUX);
    }

    #[test]
    fn stereo_channel_keeps_its_sides_apart() {
        let (mut e, mut tx, _) = setup();
        tx.push(Command::SetChannel(
            0,
            ChannelParams {
                stereo: true,
                ..Default::default()
            },
        ))
        .unwrap();
        tx.push(Command::SetMaster(MasterParams {
            limiter_on: false,
            ..Default::default()
        }))
        .unwrap();
        for _ in 0..200 {
            let (l, r) = e.input_mut(0);
            l[..N].fill(0.3);
            r[..N].fill(-0.1);
            e.process(N);
        }
        let (l, r) = e.program();
        assert!((l[N - 1] - 0.3).abs() < 1e-3);
        assert!((r[N - 1] + 0.1).abs() < 1e-3);
    }
}
