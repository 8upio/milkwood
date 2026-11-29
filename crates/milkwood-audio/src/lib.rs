//! Audio I/O for Milkwood.
//!
//! [`core::Core`] is the part that runs inside the master device's callback:
//! it pulls every input device through its clock bridge, runs the engine and
//! writes the outputs. It knows nothing about cpal, so it is tested without
//! hardware. [`system`] wires it to real devices.

pub mod bwf;
pub mod core;
pub mod loudness;
pub mod recorder;
pub mod soundcheck;
pub mod system;

pub use crate::core::{Core, InputPort, PortStats, RemotePort, PLAYER_BASE, REMOTE_BASE};
pub use loudness::{Loudness, LoudnessMeter};
pub use milkwood_player::{Player, Status as PlayerStatus};
pub use recorder::{Recorder, TrackSpec};
pub use system::{
    list_devices, start, AudioSystem, DeviceEntry, DeviceList, InputStatus, RemoteEnds,
    StartConfig, REMOTE_RATE,
};
