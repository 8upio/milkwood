//! The show: everything the user sets up, saved as one JSON file.

use anyhow::{Context, Result};
use milkwood_engine::{ChannelParams, MasterParams, DEFAULT_AUX, DEFAULT_CHANNELS, OFF_DB};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Serialize, Deserialize)]
pub struct ChannelCfg {
    pub name: String,
    /// Input device by name. Stable fingerprints will replace the name once
    /// the platform backends read serial numbers.
    pub device: Option<String>,
    pub params: ChannelParams,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AuxCfg {
    pub name: String,
    pub level_db: f32,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Show {
    pub name: String,
    /// `None` = system default.
    pub output_device: Option<String>,
    pub buffer_frames: u32,
    pub channels: Vec<ChannelCfg>,
    pub aux: Vec<AuxCfg>,
    pub master: MasterParams,
    /// Integrated loudness to aim for, in LUFS.
    pub loudness_target: f32,
    pub recording_dir: String,
    /// The file loaded in each player, to bring it back with the show.
    #[serde(default)]
    pub player_files: Vec<Option<String>>,
}

impl Default for Show {
    fn default() -> Self {
        Self {
            name: "New show".into(),
            output_device: None,
            buffer_frames: 256,
            channels: (1..=DEFAULT_CHANNELS).map(new_channel).collect(),
            aux: (1..=DEFAULT_AUX).map(new_aux).collect(),
            master: MasterParams::default(),
            loudness_target: -16.0,
            recording_dir: "recordings".into(),
            player_files: Vec::new(),
        }
    }
}

/// A new channel starts with its fader down, so adding an open microphone
/// never feeds back into the speakers.
pub fn new_channel(number: usize) -> ChannelCfg {
    ChannelCfg {
        name: format!("Ch {number}"),
        device: None,
        params: ChannelParams {
            fader_db: OFF_DB,
            ..Default::default()
        },
    }
}

/// Device name that puts a remote guest slot on a channel.
pub fn guest_device(slot: usize) -> String {
    format!("Remote guest {}", slot + 1)
}

/// The slot a device name stands for, if it names a remote guest.
pub fn guest_slot(device: &str) -> Option<usize> {
    let number: usize = device.strip_prefix("Remote guest ")?.parse().ok()?;
    (1..=milkwood_remote::SLOTS)
        .contains(&number)
        .then(|| number - 1)
}

/// File players in the mixer.
pub const PLAYERS: usize = 2;

/// Device name that puts a file player on a channel: "Player A", "Player B".
pub fn player_device(index: usize) -> String {
    format!("Player {}", (b'A' + index as u8) as char)
}

/// The player a device name stands for.
pub fn player_index(device: &str) -> Option<usize> {
    (0..PLAYERS).find(|i| player_device(*i) == device)
}

pub fn new_aux(number: usize) -> AuxCfg {
    AuxCfg {
        name: format!("Aux {number}"),
        level_db: 0.0,
    }
}

impl Show {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    }

    /// Input devices the channels use, in order of first use.
    pub fn input_devices(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for name in self.channels.iter().filter_map(|c| c.device.as_ref()) {
            // Remote guests are not devices to open.
            let virtual_source = guest_slot(name).is_some() || player_index(name).is_some();
            if !virtual_source && !names.contains(name) {
                names.push(name.clone());
            }
        }
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_channels_are_not_input_devices() {
        let mut show = Show::default();
        show.channels.push(new_channel(1));
        show.channels[0].device = Some(guest_device(2));
        assert_eq!(guest_slot("Remote guest 3"), Some(2));
        assert_eq!(guest_slot("Remote guest 9"), None);
        assert_eq!(guest_slot("USB microphone"), None);
        assert!(!show.input_devices().contains(&guest_device(2)));
        show.channels[0].device = Some(player_device(1));
        assert_eq!(player_index("Player B"), Some(1));
        assert_eq!(player_index("Player C"), None);
        assert!(show.input_devices().is_empty());
    }

    #[test]
    fn older_show_files_without_dynamics_still_open() {
        let mut value = serde_json::to_value(Show::default()).unwrap();
        for channel in value["channels"].as_array_mut().unwrap() {
            let params = channel["params"].as_object_mut().unwrap();
            params.remove("gate");
            params.remove("compressor");
            params.remove("de_esser");
        }
        let show: Show = serde_json::from_value(value).unwrap();
        assert!(!show.channels[0].params.compressor.on);
    }

    #[test]
    fn show_survives_a_round_trip() {
        let mut show = Show::default();
        show.channels[0].device = Some("Scarlett 2i2".into());
        show.channels[0].params.sends[3].level_db = -6.0;
        let text = serde_json::to_string(&show).unwrap();
        let back: Show = serde_json::from_str(&text).unwrap();
        assert_eq!(back.channels.len(), DEFAULT_CHANNELS);
        assert_eq!(back.channels[0].params, show.channels[0].params);
        assert_eq!(back.input_devices(), vec!["Scarlett 2i2".to_string()]);
    }
}
