//! Device discovery and stable identity.
//!
//! The spec requires that a device lands on the same channel after a restart,
//! even with several identical devices. [`identity`] builds a fingerprint in
//! stages: vendor/product plus serial if the serial is unique, else plus the
//! USB port path, else the device is ambiguous and the user has to choose.
//!
//! Reading serials and port paths is platform specific (IORegistry on macOS,
//! device instance IDs on Windows, udev on Linux) and not implemented yet;
//! [`enumerate`] currently fills only what cpal exposes.

pub mod identity;

use anyhow::Result;
use cpal::traits::{DeviceTrait, HostTrait};

pub use identity::{resolve, DeviceKey, Fingerprint, Resolution};

/// One audio device as seen by the host API.
#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub host: String,
    pub name: String,
    pub inputs: u16,
    pub outputs: u16,
    pub default_sample_rate: Option<u32>,
    /// Platform data used for the fingerprint. Empty until the platform
    /// backends exist.
    pub key: DeviceKey,
}

/// Lists all devices of the default host.
pub fn enumerate() -> Result<Vec<DeviceInfo>> {
    let host = cpal::default_host();
    let host_name = host.id().name().to_string();
    let mut out = Vec::new();
    for dev in host.devices()? {
        let name = dev.name().unwrap_or_else(|_| "<unknown>".into());
        let inputs = dev
            .default_input_config()
            .map(|c| c.channels())
            .unwrap_or(0);
        let outputs = dev
            .default_output_config()
            .map(|c| c.channels())
            .unwrap_or(0);
        let default_sample_rate = dev
            .default_input_config()
            .or_else(|_| dev.default_output_config())
            .map(|c| c.sample_rate().0)
            .ok();
        out.push(DeviceInfo {
            host: host_name.clone(),
            key: DeviceKey {
                name: name.clone(),
                ..DeviceKey::default()
            },
            name,
            inputs,
            outputs,
            default_sample_rate,
        });
    }
    Ok(out)
}
