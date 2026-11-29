//! Plain-data parameters. Everything here is `Copy`, so it can travel through
//! the lock-free command queue without allocating.

use crate::biquad::FilterKind;
use serde::{Deserialize, Serialize};

/// Most channels a show may have.
pub const MAX_CHANNELS: usize = 64;
/// Channels a new show starts with.
pub const DEFAULT_CHANNELS: usize = 8;
/// Most aux buses a show may have.
pub const MAX_AUX: usize = 16;
/// Aux buses a new show starts with.
pub const DEFAULT_AUX: usize = 2;
/// Largest block the engine processes in one call.
pub const MAX_BLOCK: usize = 1024;
/// Faders and sends at or below this level are fully off.
pub const OFF_DB: f32 = -60.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EqBand {
    pub kind: FilterKind,
    pub freq: f32,
    pub q: f32,
    pub gain_db: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuxSend {
    pub level_db: f32,
    pub pre_fader: bool,
}

impl Default for AuxSend {
    fn default() -> Self {
        Self {
            level_db: OFF_DB,
            pre_fader: true,
        }
    }
}

/// Where a channel takes its audio from: an opened input device and one or
/// two of its channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// Index into the list of opened input devices; [`Source::NO_DEVICE`] = none.
    pub device: u8,
    pub left: u16,
    /// Only used by stereo channels.
    pub right: u16,
}

impl Source {
    pub const NO_DEVICE: u8 = u8::MAX;
    pub const NONE: Source = Source {
        device: Self::NO_DEVICE,
        left: 0,
        right: 1,
    };
}

/// Gate with range: below the threshold the signal is turned down by
/// `range_db`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GateParams {
    pub on: bool,
    pub threshold_db: f32,
    /// How far a closed gate turns the signal down, in dB.
    pub range_db: f32,
    pub attack_ms: f32,
    pub hold_ms: f32,
    pub release_ms: f32,
}

impl Default for GateParams {
    fn default() -> Self {
        Self {
            on: false,
            threshold_db: -50.0,
            range_db: 15.0,
            attack_ms: 2.0,
            hold_ms: 150.0,
            release_ms: 200.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompressorParams {
    pub on: bool,
    pub threshold_db: f32,
    pub ratio: f32,
    pub knee_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub makeup_db: f32,
}

impl Default for CompressorParams {
    fn default() -> Self {
        Self {
            on: false,
            threshold_db: -24.0,
            ratio: 3.0,
            knee_db: 6.0,
            attack_ms: 10.0,
            release_ms: 120.0,
            makeup_db: 0.0,
        }
    }
}

/// Split-band de-esser: the band above `freq_hz` is turned down by up to
/// `range_db` while it is louder than the threshold.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeEsserParams {
    pub on: bool,
    pub freq_hz: f32,
    pub threshold_db: f32,
    pub range_db: f32,
}

impl Default for DeEsserParams {
    fn default() -> Self {
        Self {
            on: false,
            freq_hz: 6_000.0,
            threshold_db: -35.0,
            range_db: 8.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChannelParams {
    pub gain_db: f32,
    pub phase_invert: bool,
    pub hpf_on: bool,
    pub hpf_hz: f32,
    pub eq: [EqBand; 4],
    /// -1.0 = left, 0.0 = centre, 1.0 = right. Balance on stereo channels.
    pub pan: f32,
    pub fader_db: f32,
    pub mute: bool,
    pub pfl: bool,
    pub stereo: bool,
    pub sends: [AuxSend; MAX_AUX],
    pub source: Source,
    #[serde(default)]
    pub gate: GateParams,
    #[serde(default)]
    pub compressor: CompressorParams,
    #[serde(default)]
    pub de_esser: DeEsserParams,
}

impl Default for ChannelParams {
    fn default() -> Self {
        Self {
            gain_db: 0.0,
            phase_invert: false,
            hpf_on: false,
            hpf_hz: 80.0,
            eq: [
                EqBand {
                    kind: FilterKind::LowShelf,
                    freq: 120.0,
                    q: 0.707,
                    gain_db: 0.0,
                },
                EqBand {
                    kind: FilterKind::Peak,
                    freq: 500.0,
                    q: 1.0,
                    gain_db: 0.0,
                },
                EqBand {
                    kind: FilterKind::Peak,
                    freq: 3_000.0,
                    q: 1.0,
                    gain_db: 0.0,
                },
                EqBand {
                    kind: FilterKind::HighShelf,
                    freq: 10_000.0,
                    q: 0.707,
                    gain_db: 0.0,
                },
            ],
            pan: 0.0,
            fader_db: 0.0,
            mute: false,
            pfl: false,
            stereo: false,
            sends: [AuxSend::default(); MAX_AUX],
            source: Source::NONE,
            gate: GateParams::default(),
            compressor: CompressorParams::default(),
            de_esser: DeEsserParams::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MasterParams {
    pub fader_db: f32,
    pub limiter_on: bool,
    /// Limiter ceiling in dBFS (sample peak).
    pub ceiling_db: f32,
}

impl Default for MasterParams {
    fn default() -> Self {
        Self {
            fader_db: 0.0,
            limiter_on: true,
            ceiling_db: -1.0,
        }
    }
}

/// Messages from the control side to the audio thread.
// `Copy` matters more than size here: boxing a variant would mean freeing
// memory on the audio thread.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug)]
pub enum Command {
    SetChannel(usize, ChannelParams),
    /// Grows or shrinks the channel list at its end.
    SetChannelCount(usize),
    /// Removes one channel; the channels after it move up.
    RemoveChannel(usize),
    SetAuxCount(usize),
    SetAuxLevel(usize, f32),
    SetMaster(MasterParams),
}
