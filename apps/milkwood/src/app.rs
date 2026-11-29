//! The mixer window.

use crate::planner::Planner;
use crate::planner::{PlannerAction, RemoteView};
use crate::reading::Language;
use crate::show::{
    guest_device, guest_slot, new_aux, new_channel, player_device, player_index, Show, PLAYERS,
};
use crate::theme::{self, *};
use crate::widgets::{self, Tone, CONTROL};
use eframe::egui::{self, Color32, RichText, Rounding, Sense, Stroke};
use milkwood_audio::soundcheck::{self, Report, QUIET_SECONDS, SPEAK_SECONDS};
use milkwood_audio::{AudioSystem, DeviceList, LoudnessMeter, StartConfig, TrackSpec};
use milkwood_engine::{
    gain_to_db, ChannelParams, Command, MasterParams, Meters, Source, DEFAULT_AUX,
    DEFAULT_CHANNELS, MAX_AUX, MAX_CHANNELS, OFF_DB,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const STRIP_WIDTH: f32 = 150.0;
/// Content width of the right column.
const SIDE_WIDTH: f32 = 290.0;
/// The shortest a fader gets; it grows with the window.
const FADER_MIN: f32 = 180.0;

pub struct MilkwoodApp {
    show: Show,
    show_path: String,
    meters: Arc<Meters>,
    devices: DeviceList,
    audio: Option<Running>,
    status: String,
    /// Channel whose soundcheck button was pressed this frame.
    check_request: Option<usize>,
    check: Option<Check>,
    check_result: Option<CheckResult>,
    /// Language of the text to read during the soundcheck.
    reading_language: Language,
    /// Counts the soundchecks, so each gets another text.
    reading_turn: usize,
    view: View,
    /// The panel open at the right edge.
    drawer: Drawer,
    /// Fader length that fills the room the window leaves, found from
    /// the last frame.
    fader_height: f32,
    planner: Planner,
    remote: milkwood_remote::Remote,
    deck: milkwood_streamdeck::Deck,
    /// Server and token the remote side is online with.
    remote_account: Option<(String, String)>,
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Mixer,
    Planner,
}

/// The side panel next to the mixer.
#[derive(Clone, Copy, PartialEq)]
enum Drawer {
    Closed,
    /// Engine, clocks, limiter, aux buses, files.
    Tech,
    /// Simple sound settings of a channel.
    Sound(usize),
    /// All parameters of a channel.
    Expert(usize),
}

/// A soundcheck in progress: the raw input of one channel is being collected.
struct Check {
    channel: usize,
    started: Instant,
    samples: Vec<f32>,
    rate: u32,
}

/// A finished soundcheck, shown until the user keeps or undoes it.
struct CheckResult {
    channel: usize,
    name: String,
    report: Report,
    before: ChannelParams,
}

/// A running audio setup plus a mirror of what the engine was last told, so
/// each frame only sends what changed.
struct Running {
    system: AudioSystem,
    loudness: LoudnessMeter,
    input_names: Vec<String>,
    output_device: Option<String>,
    buffer_frames: u32,
    sent_channels: Vec<ChannelParams>,
    sent_aux_count: usize,
    sent_aux_levels: [f32; MAX_AUX],
    sent_master: MasterParams,
}

impl MilkwoodApp {
    pub fn new(cc: &eframe::CreationContext<'_>, show_path: String, files: Vec<PathBuf>) -> Self {
        theme::apply(&cc.egui_ctx);
        let devices = milkwood_audio::list_devices();
        let mut status = String::new();
        let show = if Path::new(&show_path).exists() {
            match Show::load(Path::new(&show_path)) {
                Ok(show) => show,
                Err(e) => {
                    status = format!("Could not open the show: {e:#}");
                    Show::default()
                }
            }
        } else {
            first_show(&devices)
        };
        let mut app = Self {
            show,
            show_path,
            meters: Arc::new(Meters::default()),
            devices,
            audio: None,
            status,
            check_request: None,
            check: None,
            check_result: None,
            reading_language: Language::of_system(),
            reading_turn: 0,
            view: View::Mixer,
            drawer: Drawer::Closed,
            fader_height: FADER_MIN,
            planner: Planner::new(&cc.egui_ctx),
            remote: milkwood_remote::Remote::start(),
            deck: milkwood_streamdeck::Deck::start(label_font()),
            remote_account: None,
        };
        app.start_audio();
        for (index, file) in files.iter().take(PLAYERS).enumerate() {
            app.load_player(index, file);
        }
        app
    }

    fn start_audio(&mut self) {
        self.remote.set_audio(None);
        // Players belong to the audio system: note where they are, so they
        // come back cued at the same place.
        let resume: Vec<Option<(PathBuf, f64)>> = match &self.audio {
            Some(run) => run
                .system
                .players
                .iter()
                .map(|p| {
                    let status = p.status();
                    status.path.map(|path| (path, status.position))
                })
                .collect(),
            None => self
                .show
                .player_files
                .iter()
                .map(|file| file.as_ref().map(|f| (PathBuf::from(f), 0.0)))
                .collect(),
        };
        self.audio = None;
        self.check = None;
        let input_names = self.show.input_devices();
        let config = StartConfig {
            output_device: self.show.output_device.clone(),
            input_devices: input_names.clone(),
            buffer_frames: self.show.buffer_frames,
            remote_slots: milkwood_remote::SLOTS,
            players: PLAYERS,
        };
        match milkwood_audio::start(&config, self.meters.clone()) {
            Ok(mut system) => {
                let Some(tap) = system.tap.take() else {
                    return;
                };
                let loudness = LoudnessMeter::spawn(tap, system.sample_rate);
                if let Some(ends) = system.remote.take() {
                    self.remote.set_audio(Some(milkwood_remote::Audio {
                        clock: ends.clock,
                        slots: ends
                            .slots
                            .into_iter()
                            .map(|(incoming, outgoing)| milkwood_remote::SlotAudio {
                                incoming,
                                outgoing,
                            })
                            .collect(),
                    }));
                }
                for (player, resume) in system.players.iter().zip(resume) {
                    if let Some((path, position)) = resume {
                        player.load(&path);
                        if position > 0.0 {
                            player.seek(position);
                        }
                    }
                }
                self.audio = Some(Running {
                    system,
                    loudness,
                    input_names,
                    output_device: self.show.output_device.clone(),
                    buffer_frames: self.show.buffer_frames,
                    sent_channels: vec![ChannelParams::default(); DEFAULT_CHANNELS],
                    sent_aux_count: DEFAULT_AUX,
                    sent_aux_levels: [0.0; MAX_AUX],
                    sent_master: MasterParams::default(),
                });
                if self.status.starts_with("Audio is off") {
                    self.status.clear();
                }
            }
            Err(e) => self.status = format!("Audio is off: {e:#}"),
        }
    }

    /// Brings the engine in line with the show. Restarts the streams when the
    /// set of devices changed.
    fn sync(&mut self) {
        let Some(run) = &mut self.audio else {
            return;
        };
        if run.input_names != self.show.input_devices()
            || run.output_device != self.show.output_device
            || run.buffer_frames != self.show.buffer_frames
        {
            if run.system.recorder.is_recording() {
                // Never interrupt a recording; apply the change afterwards.
                return;
            }
            self.start_audio();
        }
        let Some(run) = &mut self.audio else {
            return;
        };
        let tx = &mut run.system.commands;

        let count = self.show.channels.len();
        if run.sent_channels.len() != count && tx.push(Command::SetChannelCount(count)).is_ok() {
            run.sent_channels.resize(count, ChannelParams::default());
        }
        for (i, (cfg, sent)) in self
            .show
            .channels
            .iter()
            .zip(run.sent_channels.iter_mut())
            .enumerate()
        {
            let mut params = cfg.params;
            params.source.device = match cfg.device.as_deref() {
                None => Source::NO_DEVICE,
                Some(name) => match (guest_slot(name), player_index(name)) {
                    (Some(slot), _) => milkwood_audio::REMOTE_BASE + slot as u8,
                    (_, Some(index)) => milkwood_audio::PLAYER_BASE + index as u8,
                    _ => run
                        .input_names
                        .iter()
                        .position(|n| n == name)
                        .map_or(Source::NO_DEVICE, |i| i as u8),
                },
            };
            let name = cfg.device.as_deref().unwrap_or_default();
            if guest_slot(name).is_some() {
                params.source.left = 0;
                params.stereo = false;
            }
            if player_index(name).is_some() {
                params.stereo = true;
            }
            if *sent != params && tx.push(Command::SetChannel(i, params)).is_ok() {
                *sent = params;
            }
        }

        let aux_count = self.show.aux.len();
        if run.sent_aux_count != aux_count && tx.push(Command::SetAuxCount(aux_count)).is_ok() {
            run.sent_aux_count = aux_count;
        }
        for (i, aux) in self.show.aux.iter().enumerate() {
            if run.sent_aux_levels[i] != aux.level_db
                && tx.push(Command::SetAuxLevel(i, aux.level_db)).is_ok()
            {
                run.sent_aux_levels[i] = aux.level_db;
            }
        }
        if run.sent_master != self.show.master
            && tx.push(Command::SetMaster(self.show.master)).is_ok()
        {
            run.sent_master = self.show.master;
        }
    }

    /// The channel each remote guest slot is on.
    fn guest_channels(&self) -> [Option<usize>; milkwood_remote::SLOTS] {
        let mut channels = [None; milkwood_remote::SLOTS];
        for (index, cfg) in self.show.channels.iter().enumerate() {
            if let Some(slot) = cfg.device.as_deref().and_then(guest_slot) {
                channels[slot].get_or_insert(index);
            }
        }
        channels
    }

    /// Keeps the guest connections in line with the account and tells the
    /// guests whether they are on air and recorded.
    fn sync_remote(&mut self) {
        let account = self.planner.account();
        if account != self.remote_account {
            match &account {
                Some((server, token)) => self.remote.connect(server, token),
                None => self.remote.disconnect(),
            }
            self.remote_account = account;
        }
        let recording = self
            .audio
            .as_ref()
            .is_some_and(|run| run.system.recorder.is_recording());
        let flags = &self.remote.flags;
        flags.recording.store(recording, Ordering::Relaxed);
        for (slot, channel) in self.guest_channels().iter().enumerate() {
            let open = channel.is_some_and(|ch| {
                let p = &self.show.channels[ch].params;
                !p.mute && p.fader_db > milkwood_engine::OFF_DB && self.audio.is_some()
            });
            flags.on_air[slot].store(open, Ordering::Relaxed);
        }
    }

    /// Loads a file into a player. Without a channel that takes the player
    /// as its source, it plays straight to the listeners.
    fn load_player(&mut self, index: usize, path: &Path) {
        let Some(run) = &self.audio else {
            self.status = "Start audio before loading a file.".into();
            return;
        };
        let Some(player) = run.system.players.get(index) else {
            return;
        };
        player.load(path);
        self.show.player_files.resize(PLAYERS, None);
        self.show.player_files[index] = Some(path.to_string_lossy().into_owned());
        let device = player_device(index);
        self.status = match self.player_route(index) {
            Some(channel) => format!("{device} plays through {channel}."),
            None => format!(
                "{device} plays straight to the listeners. For a fader, choose it as the source of a channel."
            ),
        };
    }

    /// The name of the first channel that has this player as its source.
    fn player_route(&self, index: usize) -> Option<String> {
        let device = player_device(index);
        self.show
            .channels
            .iter()
            .find(|c| c.device.as_deref() == Some(device.as_str()))
            .map(|c| c.name.clone())
    }

    fn toggle_player(&mut self, index: usize) {
        if let Some(player) = self
            .audio
            .as_ref()
            .and_then(|run| run.system.players.get(index))
        {
            if player.status().playing {
                player.pause();
            } else {
                player.play();
            }
        }
    }

    /// The two file players, side by side.
    fn players(&mut self, ui: &mut egui::Ui) {
        let statuses: Vec<milkwood_audio::PlayerStatus> = match &self.audio {
            Some(run) => run.system.players.iter().map(|p| p.status()).collect(),
            None => Vec::new(),
        };
        // A file dropped on the window goes to the first player that is
        // not playing.
        let dropped: Option<PathBuf> = ui
            .ctx()
            .input(|i| i.raw.dropped_files.first().and_then(|f| f.path.clone()));
        if let Some(path) = dropped {
            let target = statuses.iter().position(|s| !s.playing).unwrap_or(0);
            self.load_player(target, &path);
        }

        let routes: Vec<Option<String>> = (0..PLAYERS).map(|i| self.player_route(i)).collect();
        let mut load = None;
        ui.columns(PLAYERS, |columns| {
            for (index, ui) in columns.iter_mut().enumerate() {
                widgets::card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let (Some(status), Some(player)) = (
                        statuses.get(index),
                        self.audio
                            .as_ref()
                            .and_then(|run| run.system.players.get(index)),
                    ) else {
                        ui.label(RichText::new(player_device(index)).color(INK_MUTED));
                        ui.label(RichText::new("Audio is off.").color(INK_MUTED));
                        return;
                    };
                    let loaded = status.path.is_some();
                    ui.horizontal(|ui| {
                        if widgets::play_button(ui, status.playing, loaded).clicked() {
                            if status.playing {
                                player.pause();
                            } else {
                                player.play();
                            }
                        }
                        ui.add_space(4.0);
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(player_device(index))
                                        .color(INK_MUTED)
                                        .size(13.0),
                                );
                                ui.label(
                                    RichText::new(match &routes[index] {
                                        Some(channel) => format!("on {channel}"),
                                        None => "straight to listeners".into(),
                                    })
                                    .color(INK_MUTED)
                                    .size(13.0),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.add(widgets::button("Load")).clicked() {
                                            load = Some(index);
                                        }
                                        if loaded {
                                            if ui.add(widgets::button("Eject")).clicked() {
                                                player.eject();
                                                if let Some(file) =
                                                    self.show.player_files.get_mut(index)
                                                {
                                                    *file = None;
                                                }
                                            }
                                            if ui.add(widgets::button("To start")).clicked() {
                                                player.stop();
                                            }
                                        }
                                        let time = |seconds: f64| {
                                            let s = seconds.max(0.0) as u64;
                                            format!("{}:{:02}", s / 60, s % 60)
                                        };
                                        // The last ten seconds stand out.
                                        let ending = status.playing
                                            && status.remaining().is_some_and(|l| l < 10.0);
                                        let clock = match status.remaining() {
                                            Some(left) => format!("-{}", time(left)),
                                            None => time(status.position),
                                        };
                                        if loaded {
                                            ui.label(
                                                RichText::new(clock)
                                                    .monospace()
                                                    .size(18.0)
                                                    .strong()
                                                    .color(if ending { ATTENTION } else { INK }),
                                            );
                                        }
                                        let title = if loaded {
                                            status.title.as_str()
                                        } else {
                                            "Empty. Load a file or drop one on the window."
                                        };
                                        ui.with_layout(
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(title)
                                                            .strong()
                                                            .size(16.0)
                                                            .color(if loaded {
                                                                INK
                                                            } else {
                                                                INK_MUTED
                                                            }),
                                                    )
                                                    .truncate(),
                                                );
                                            },
                                        );
                                    },
                                );
                            });
                            // The bar shows the position and takes clicks to jump.
                            let (rect, bar) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 10.0),
                                Sense::click_and_drag(),
                            );
                            let duration = status.duration.filter(|d| *d > 0.0);
                            let done = duration.map_or(0.0, |d| (status.position / d) as f32);
                            let ending =
                                status.playing && status.remaining().is_some_and(|l| l < 10.0);
                            let color = if ending { ATTENTION } else { ACCENT };
                            widgets::bar(ui, rect, done, Some(color));
                            if let Some(duration) = duration {
                                if bar.clicked() || bar.drag_stopped() {
                                    if let Some(at) = bar.interact_pointer_pos() {
                                        let part =
                                            ((at.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
                                        player.seek(part as f64 * duration);
                                    }
                                }
                            }
                            if let Some(error) = &status.error {
                                ui.colored_label(FAULT, error);
                            }
                        });
                    });
                });
            }
        });
        if let Some(index) = load {
            let picked = rfd::FileDialog::new()
                .set_title(format!("Load a file into {}", player_device(index)))
                .add_filter(
                    "Audio",
                    &["mp3", "wav", "flac", "m4a", "aac", "ogg", "aif", "aiff"],
                )
                .pick_file();
            if let Some(path) = picked {
                self.load_player(index, &path);
            }
        }
    }

    /// Shows the mixer on the Stream Deck and carries out what was pressed.
    fn sync_deck(&mut self) {
        while let Some(event) = self.deck.poll() {
            use milkwood_streamdeck::Event;
            match event {
                Event::ToggleMute(ch) => {
                    if let Some(c) = self.show.channels.get_mut(ch) {
                        c.params.mute = !c.params.mute;
                    }
                }
                Event::TogglePfl(ch) => {
                    if let Some(c) = self.show.channels.get_mut(ch) {
                        c.params.pfl = !c.params.pfl;
                    }
                }
                Event::Fader(ch, delta) => {
                    if let Some(c) = self.show.channels.get_mut(ch) {
                        c.params.fader_db =
                            (c.params.fader_db + delta).clamp(milkwood_engine::OFF_DB, 10.0);
                    }
                }
                Event::ToggleRecord => self.toggle_recording(),
                Event::TogglePlayer(index) => self.toggle_player(index),
            }
        }
        let recording = self
            .audio
            .as_ref()
            .is_some_and(|run| run.system.recorder.is_recording());
        self.deck.show(milkwood_streamdeck::Surface {
            channels: self
                .show
                .channels
                .iter()
                .map(|c| milkwood_streamdeck::Channel {
                    name: c.name.clone(),
                    muted: c.params.mute,
                    pfl: c.params.pfl,
                    fader_db: c.params.fader_db,
                })
                .collect(),
            players: self
                .audio
                .iter()
                .flat_map(|run| run.system.players.iter())
                .map(|p| {
                    let status = p.status();
                    milkwood_streamdeck::PlayerState {
                        loaded: status.path.is_some(),
                        playing: status.playing,
                        remaining: status.remaining().map(|s| s as u32),
                    }
                })
                .collect(),
            recording,
        });
    }

    /// Puts a connected guest on a new channel, fader down.
    fn guest_to_channel(&mut self, slot: usize, name: &str) {
        if self.guest_channels()[slot].is_some() || self.show.channels.len() >= MAX_CHANNELS {
            return;
        }
        let mut channel = new_channel(self.show.channels.len() + 1);
        channel.name = name.to_string();
        channel.device = Some(guest_device(slot));
        self.show.channels.push(channel);
        self.status = format!(
            "{name} is on channel {}. Raise the fader to put them on air.",
            self.show.channels.len()
        );
    }

    fn remove_channel(&mut self, index: usize) {
        // Channel numbers shift, so a running or finished check no longer fits.
        self.cancel_check();
        self.check_result = None;
        if let Some(run) = &mut self.audio {
            if run.system.recorder.is_recording() {
                self.status = "Stop the recording before removing a channel.".into();
                return;
            }
            if index < run.sent_channels.len()
                && run
                    .system
                    .commands
                    .push(Command::RemoveChannel(index))
                    .is_ok()
            {
                run.sent_channels.remove(index);
            }
        }
        self.show.channels.remove(index);
    }

    fn toggle_recording(&mut self) {
        let Some(run) = &mut self.audio else {
            self.status = "Audio is off, nothing to record.".into();
            return;
        };
        if run.system.recorder.is_recording() {
            self.status = match run.system.recorder.stop() {
                Ok(Some(dir)) => format!("Recording saved to {}", dir.display()),
                Ok(None) => String::new(),
                Err(e) => format!("Recording failed: {e:#}"),
            };
            return;
        }
        let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
        let dir = PathBuf::from(&self.show.recording_dir).join(stamp);
        let tracks: Vec<TrackSpec> = self
            .show
            .channels
            .iter()
            .map(|c| TrackSpec {
                name: c.name.clone(),
                stereo: c.params.stereo,
            })
            .collect();
        self.status = match run.system.recorder.start(&dir, &tracks) {
            Ok(()) => format!("Recording to {}", dir.display()),
            Err(e) => format!("Could not start recording: {e:#}"),
        };
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.show.name)
                    .desired_width(240.0)
                    .frame(false)
                    .font(egui::TextStyle::Heading),
            );
            let clock = chrono::Local::now().format("%H:%M:%S").to_string();
            ui.label(RichText::new(clock).monospace().size(26.0).strong());
            ui.add_space(8.0);

            let waiting = self.planner.guests_waiting();
            let planner = if waiting > 0 {
                format!("Planner, {waiting} waiting")
            } else {
                "Planner".to_string()
            };
            ui.spacing_mut().item_spacing.x = 2.0;
            for (view, label) in [(View::Mixer, "Mixer".to_string()), (View::Planner, planner)] {
                let on = self.view == view;
                let text = RichText::new(label)
                    .strong()
                    .color(if on { GROUND } else { INK });
                let button = egui::Button::new(text)
                    .fill(if on { INK } else { SUB })
                    .stroke(Stroke::new(1.5_f32, LINE_STRONG))
                    .rounding(Rounding::same(8.0))
                    .min_size(egui::vec2(0.0, 36.0));
                if ui.add(button).clicked() {
                    self.view = view;
                }
            }
            ui.spacing_mut().item_spacing.x = 10.0;

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let recording = self
                    .audio
                    .as_ref()
                    .and_then(|r| r.system.recorder.elapsed());
                let record = match recording {
                    Some(t) => {
                        let s = t.as_secs();
                        let label = format!(
                            "Stop recording  {:02}:{:02}:{:02}",
                            s / 3600,
                            s / 60 % 60,
                            s % 60
                        );
                        egui::Button::new(
                            RichText::new(label)
                                .strong()
                                .size(16.0)
                                .color(Color32::from_rgb(0x2A, 0x0B, 0x07)),
                        )
                        .fill(FAULT)
                        .stroke(Stroke::NONE)
                        .rounding(Rounding::same(10.0))
                        .min_size(egui::vec2(0.0, 44.0))
                    }
                    None => widgets::primary("Start recording"),
                };
                if ui.add(record).clicked() {
                    self.toggle_recording();
                }

                let open = self.drawer == Drawer::Tech;
                let tech = widgets::toggle(
                    ui,
                    open,
                    "Technical details",
                    egui::vec2(150.0, CONTROL),
                    ACCENT_SOFT,
                    ACCENT,
                    widgets::ACCENT_TEXT,
                );
                if tech.clicked() {
                    self.drawer = if open { Drawer::Closed } else { Drawer::Tech };
                }

                if let Some(deck) = self.deck.connected() {
                    widgets::pill(ui, &deck, Tone::Ready);
                }
                match &self.audio {
                    Some(run) => {
                        let errors = run.system.errors.lock().map_or(0, |e| e.len());
                        let dropped = run.system.recorder.dropped_frames();
                        if dropped > 0 {
                            widgets::pill(ui, "Recording lost audio", Tone::Fault);
                        } else if errors > 0 {
                            widgets::pill(ui, "Audio problem", Tone::Fault);
                        } else {
                            widgets::pill(ui, "Audio ready", Tone::Ready);
                        }
                    }
                    None => {
                        if ui.add(widgets::button("Start audio")).clicked() {
                            self.start_audio();
                        }
                        widgets::pill(ui, "Audio off", Tone::Attention);
                    }
                }
            });
        });
        if !self.status.is_empty() {
            ui.label(RichText::new(&self.status).color(INK_MUTED));
        }
    }

    /// The drawer with everything a normal show does not need: engine,
    /// clocks, limiter, aux buses, files.
    fn technical(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Technical details");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(widgets::button("Close")).clicked() {
                    self.drawer = Drawer::Closed;
                }
            });
        });
        ui.label(
            RichText::new(
                "You do not need any of this for a normal show. It is here when something sounds wrong.",
            )
            .color(INK_MUTED),
        );
        ui.add_space(10.0);

        // ---- Audio engine --------------------------------------------------
        widgets::section(ui, "Audio engine", "");
        egui::Grid::new("engine")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Output").color(INK_MUTED));
                let selected = self
                    .show
                    .output_device
                    .clone()
                    .unwrap_or_else(|| "System default".into());
                egui::ComboBox::from_id_salt("output-device")
                    .selected_text(selected)
                    .width(250.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.show.output_device, None, "System default");
                        for d in &self.devices.outputs {
                            ui.selectable_value(
                                &mut self.show.output_device,
                                Some(d.name.clone()),
                                format!("{} ({} ch)", d.name, d.channels),
                            );
                        }
                    });
                ui.end_row();
                ui.label(RichText::new("Block size").color(INK_MUTED));
                egui::ComboBox::from_id_salt("buffer")
                    .selected_text(format!("{} frames", self.show.buffer_frames))
                    .show_ui(ui, |ui| {
                        for frames in [64, 128, 256, 512, 1024] {
                            ui.selectable_value(
                                &mut self.show.buffer_frames,
                                frames,
                                format!("{frames} frames"),
                            );
                        }
                    });
                ui.end_row();
                if let Some(run) = &self.audio {
                    ui.label(RichText::new("Clock master").color(INK_MUTED));
                    ui.label(format!(
                        "{}, {} outputs",
                        run.system.output_name, run.system.output_channels
                    ));
                    ui.end_row();
                    ui.label(RichText::new("Sample rate").color(INK_MUTED));
                    ui.monospace(format!("{} Hz", run.system.sample_rate));
                    ui.end_row();
                    ui.label(RichText::new("Load").color(INK_MUTED));
                    let load = run.system.load.get() * 100.0;
                    ui.label(
                        RichText::new(format!("{load:.0} %"))
                            .monospace()
                            .color(if load > 50.0 { ATTENTION } else { INK }),
                    );
                    ui.end_row();
                }
            });
        ui.horizontal(|ui| {
            if ui.add(widgets::button("Rescan devices")).clicked() {
                self.devices = milkwood_audio::list_devices();
            }
            let label = if self.audio.is_some() {
                "Restart audio"
            } else {
                "Start audio"
            };
            if ui.add(widgets::button(label)).clicked() {
                self.start_audio();
            }
        });

        // ---- Devices and clocks -------------------------------------------
        ui.add_space(14.0);
        widgets::section(ui, "Devices and clocks", "");
        self.device_table(ui);

        // ---- Program protection -------------------------------------------
        ui.add_space(14.0);
        widgets::section(ui, "Program protection", "");
        let loud = self.audio.as_ref().map(|r| r.loudness.values.clone());
        let lufs = |v: Option<f32>| match v {
            Some(v) if v.is_finite() => format!("{v:.1}"),
            _ => "–".to_string(),
        };
        egui::Grid::new("protection")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Limiter").color(INK_MUTED));
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.show.master.limiter_on, "On, ceiling");
                    ui.add(
                        egui::DragValue::new(&mut self.show.master.ceiling_db)
                            .speed(0.1)
                            .range(-12.0..=0.0)
                            .suffix(" dB"),
                    );
                });
                ui.end_row();
                ui.label(RichText::new("Holding back").color(INK_MUTED));
                let reduction = -gain_to_db(self.meters.limiter_gain.get());
                ui.label(
                    RichText::new(format!("{:.1} dB", reduction.max(0.0)))
                        .monospace()
                        .color(if reduction > 0.1 { ATTENTION } else { INK }),
                );
                ui.end_row();
                ui.label(RichText::new("Loudness target").color(INK_MUTED));
                ui.add(
                    egui::DragValue::new(&mut self.show.loudness_target)
                        .speed(0.1)
                        .range(-30.0..=-9.0)
                        .suffix(" LUFS"),
                );
                ui.end_row();
                for (label, value, unit) in [
                    (
                        "Momentary",
                        loud.as_ref().map(|l| l.momentary.get()),
                        "LUFS",
                    ),
                    (
                        "Short-term",
                        loud.as_ref().map(|l| l.short_term.get()),
                        "LUFS",
                    ),
                    (
                        "Integrated",
                        loud.as_ref().map(|l| l.integrated.get()),
                        "LUFS",
                    ),
                    (
                        "True peak",
                        loud.as_ref().map(|l| l.true_peak.get()),
                        "dBTP",
                    ),
                ] {
                    ui.label(RichText::new(label).color(INK_MUTED));
                    ui.monospace(format!("{} {unit}", lufs(value)));
                    ui.end_row();
                }
            });
        if ui
            .add(widgets::button("Reset loudness measurement"))
            .clicked()
        {
            if let Some(l) = &loud {
                l.reset();
            }
        }

        // ---- Aux buses -----------------------------------------------------
        ui.add_space(14.0);
        widgets::section(ui, "Aux buses", "Extra mixes on further outputs");
        let out_channels = self.audio.as_ref().map_or(0, |r| r.system.output_channels);
        for (i, aux) in self.show.aux.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut aux.name).desired_width(100.0));
                ui.add(
                    egui::DragValue::new(&mut aux.level_db)
                        .speed(0.2)
                        .range(OFF_DB..=10.0)
                        .suffix(" dB"),
                );
                widgets::meter_horizontal(ui, self.meters.aux[i].get(), 70.0, 8.0);
                let first = 3 + 2 * i;
                let route = if first < out_channels {
                    format!("outputs {} and {}", first, first + 1)
                } else {
                    "no free output pair".to_string()
                };
                ui.label(RichText::new(route).small().color(INK_MUTED));
            });
        }
        ui.horizontal(|ui| {
            let room = self.show.aux.len() < MAX_AUX;
            if ui
                .add_enabled(room, widgets::button("Add aux bus"))
                .clicked()
            {
                self.show.aux.push(new_aux(self.show.aux.len() + 1));
            }
            if ui
                .add_enabled(!self.show.aux.is_empty(), widgets::button("Remove last"))
                .clicked()
            {
                self.show.aux.pop();
            }
        });

        // ---- Files ---------------------------------------------------------
        ui.add_space(14.0);
        widgets::section(ui, "Files", "");
        egui::Grid::new("files")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Show file").color(INK_MUTED));
                ui.add(egui::TextEdit::singleline(&mut self.show_path).desired_width(250.0));
                ui.end_row();
                ui.label(RichText::new("Recordings").color(INK_MUTED));
                ui.add(
                    egui::TextEdit::singleline(&mut self.show.recording_dir).desired_width(250.0),
                );
                ui.end_row();
            });
        ui.horizontal(|ui| {
            if ui.add(widgets::button("Save show")).clicked() {
                self.status = match self.show.save(Path::new(&self.show_path)) {
                    Ok(()) => format!("Show saved to {}", self.show_path),
                    Err(e) => format!("Could not save the show: {e:#}"),
                };
            }
            if ui.add(widgets::button("Open show")).clicked() {
                match Show::load(Path::new(&self.show_path)) {
                    Ok(show) => {
                        self.show = show;
                        self.status = format!("Opened {}", self.show_path);
                        self.start_audio();
                    }
                    Err(e) => self.status = format!("Could not open the show: {e:#}"),
                }
            }
        });
    }

    /// Per device: how far its clock runs off, how full its buffer is and
    /// how often audio was lost.
    fn device_table(&self, ui: &mut egui::Ui) {
        let Some(run) = &self.audio else {
            ui.label(RichText::new("Audio is off.").color(INK_MUTED));
            return;
        };
        let remote = self.remote.status();
        if run.system.inputs.is_empty() && remote.slots.iter().all(Option::is_none) {
            ui.label(RichText::new("No input devices in use.").color(INK_MUTED));
        } else {
            egui::Grid::new("inputs")
                .num_columns(5)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    for head in ["Device", "Drift", "Buffer", "Dropouts", "Overruns"] {
                        ui.label(RichText::new(head).color(INK_MUTED).small());
                    }
                    ui.end_row();
                    let count = |ui: &mut egui::Ui, n: u64| {
                        ui.label(RichText::new(n.to_string()).monospace().color(if n > 0 {
                            ATTENTION
                        } else {
                            INK
                        }));
                    };
                    for (i, input) in run.system.inputs.iter().enumerate() {
                        ui.horizontal(|ui| {
                            swatch(ui, WIRES[i % WIRES.len()]);
                            let name: String = input.name.chars().take(24).collect();
                            ui.label(name).on_hover_text(format!(
                                "{}, {} channels, {} Hz",
                                input.name, input.channels, input.sample_rate
                            ));
                        });
                        if let Some(error) = &input.error {
                            ui.colored_label(FAULT, format!("Failed: {error}"));
                            ui.end_row();
                            continue;
                        }
                        ui.monospace(format!("{:+.1} ppm", input.stats.drift_ppm.get()));
                        let ms = input.stats.fill_frames.get() / input.sample_rate.max(1) as f32
                            * 1000.0;
                        ui.monospace(format!("{ms:.1} ms"));
                        count(ui, input.stats.underruns.load(Ordering::Relaxed));
                        count(ui, input.stats.overruns.load(Ordering::Relaxed));
                        ui.end_row();
                    }
                    for (slot, guest) in remote.slots.iter().enumerate() {
                        let (Some(guest), Some(stats)) = (guest, run.system.remote_stats.get(slot))
                        else {
                            continue;
                        };
                        ui.label(format!("{}, remote guest {}", guest.name, slot + 1));
                        ui.monospace(format!("{:+.1} ppm", stats.drift_ppm.get()));
                        let ms =
                            stats.fill_frames.get() / milkwood_audio::REMOTE_RATE as f32 * 1000.0;
                        ui.monospace(format!("{ms:.1} ms"));
                        count(ui, stats.underruns.load(Ordering::Relaxed));
                        ui.monospace("-");
                        ui.end_row();
                    }
                });
        }
        if let Ok(errors) = run.system.errors.lock() {
            if let Some(last) = errors.last() {
                ui.colored_label(
                    FAULT,
                    format!("{} stream errors, last: {last}", errors.len()),
                );
            }
        }
    }

    /// The right column: what goes out, in plain words, and who is connected.
    fn listeners(&mut self, ui: &mut egui::Ui) {
        widgets::card().show(ui, |ui| {
            ui.set_width(SIDE_WIDTH - 44.0);
            let integrated = self
                .audio
                .as_ref()
                .map(|r| r.loudness.values.integrated.get())
                .filter(|v| v.is_finite());
            let target = self.show.loudness_target;
            ui.horizontal(|ui| {
                ui.label(RichText::new("What listeners hear").strong().size(17.0));
            });
            match integrated {
                None => widgets::pill(ui, "No sound yet", Tone::Off),
                Some(v) if v > target + 2.0 => widgets::pill(ui, "Too loud", Tone::Fault),
                Some(v) if v < target - 3.0 => widgets::pill(ui, "Too quiet", Tone::Attention),
                Some(_) => widgets::pill(ui, "Loudness fits", Tone::Live),
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                widgets::meter(
                    ui,
                    &[self.meters.program[0].get(), self.meters.program[1].get()],
                    170.0,
                    widgets::PROGRAM_BAR,
                );
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    let number = integrated.map_or("–".to_string(), |v| format!("{v:.1}"));
                    ui.label(RichText::new(number).monospace().size(40.0).strong());
                    ui.label(
                        RichText::new(format!("LUFS, aim for {target:.0}"))
                            .color(INK_MUTED)
                            .size(13.0),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "Keep the bars in the green. If they turn orange at the top, pull a fader down a little.",
                        )
                        .color(INK_MUTED)
                        .size(13.5),
                    );
                });
            });
            ui.add_space(8.0);
            ui.label(RichText::new("Overall volume").color(INK_MUTED).size(13.0));
            ui.spacing_mut().slider_width = ui.available_width() - 70.0;
            ui.add(
                egui::Slider::new(&mut self.show.master.fader_db, OFF_DB..=10.0)
                    .custom_formatter(|v, _| db_text(v as f32))
                    .suffix(" dB"),
            );
        });

        ui.add_space(10.0);
        let mut bring_in = None;
        widgets::card().show(ui, |ui| {
            ui.set_width(SIDE_WIDTH - 44.0);
            ui.label(RichText::new("Guests").strong().size(17.0));
            let status = self.remote.status();
            let channels = self.guest_channels();
            let mut any = false;
            for (slot, guest) in status.slots.iter().enumerate() {
                let Some(guest) = guest else {
                    continue;
                };
                any = true;
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&guest.name).strong());
                        match (guest.connected, channels[slot]) {
                            (false, _) => widgets::pill(ui, "Connecting", Tone::Attention),
                            (true, Some(ch)) => {
                                widgets::pill(ui, &format!("On channel {}", ch + 1), Tone::Live)
                            }
                            (true, None) => widgets::pill(ui, "Waiting backstage", Tone::Attention),
                        }
                    });
                    if guest.connected && channels[slot].is_none() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(widgets::button("Bring in")).clicked() {
                                bring_in = Some((slot, guest.name.clone()));
                            }
                        });
                    }
                });
                ui.add_space(4.0);
            }
            if !any {
                let text = if self.planner.connected() {
                    "Nobody is connected. Invite guests in the Planner."
                } else {
                    "Sign in under Planner to invite guests."
                };
                ui.label(RichText::new(text).color(INK_MUTED).size(13.5));
            }
        });
        if let Some((slot, name)) = bring_in {
            self.guest_to_channel(slot, &name);
        }
    }

    fn strips(&mut self, ui: &mut egui::Ui) {
        let titles: Vec<String> = match &self.audio {
            Some(run) => run
                .system
                .players
                .iter()
                .map(|p| p.status().title)
                .collect(),
            None => Vec::new(),
        };
        // Room for the strips, less the scroll bar under them.
        let room_y = ui.available_height() - 14.0;
        let mut strip_height = None;
        egui::ScrollArea::horizontal()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    for i in 0..self.show.channels.len() {
                        ui.push_id(i, |ui| {
                            let selected = matches!(
                                self.drawer,
                                Drawer::Sound(ch) | Drawer::Expert(ch) if ch == i
                            );
                            let mut frame = widgets::card().inner_margin(12.0);
                            if selected {
                                frame = frame.stroke(Stroke::new(2.0_f32, ACCENT));
                            }
                            let card = frame.show(ui, |ui| {
                                ui.set_width(STRIP_WIDTH);
                                ui.vertical(|ui| self.strip(ui, i, &titles));
                            });
                            strip_height = Some(card.response.rect.height());
                        });
                    }
                    let room = self.show.channels.len() < MAX_CHANNELS;
                    let add = egui::Button::new(RichText::new("Add a channel").color(INK_MUTED))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::new(1.5_f32, LINE_STRONG))
                        .rounding(Rounding::same(14.0));
                    if ui
                        .add_enabled(room, add.min_size(egui::vec2(120.0, 120.0)))
                        .clicked()
                    {
                        let index = self.show.channels.len();
                        self.show.channels.push(new_channel(index + 1));
                        self.drawer = Drawer::Sound(index);
                    }
                });
            });
        // Everything in a strip but the fader keeps its size, so the fader
        // takes what is left.
        if let Some(height) = strip_height {
            let rest = height - self.fader_height;
            let fit = (room_y - rest).max(FADER_MIN).round();
            if fit != self.fader_height {
                self.fader_height = fit;
                ui.ctx().request_repaint();
            }
        }
    }

    /// One channel in the simple view: who it is, how loud, on or off.
    fn strip(&mut self, ui: &mut egui::Ui, index: usize, player_titles: &[String]) {
        let checking = self.check.as_ref().is_some_and(|c| c.channel == index);
        let guests = self.remote.status().slots;
        let fader_height = self.fader_height;
        let cfg = &mut self.show.channels[index];
        let full = ui.available_width();

        ui.add(
            egui::TextEdit::singleline(&mut cfg.name)
                .desired_width(full)
                .frame(false)
                .font(egui::FontId::proportional(17.0)),
        );
        let source = source_text(cfg.device.as_deref(), &guests, player_titles);
        ui.add(egui::Label::new(RichText::new(source).color(INK_MUTED).size(13.0)).truncate());

        let p = &mut cfg.params;
        if checking {
            widgets::pill(ui, "Soundcheck", Tone::Attention);
        } else if cfg.device.is_none() {
            widgets::pill(ui, "No source", Tone::Attention);
        } else if p.mute {
            widgets::pill(ui, "Muted", Tone::Off);
        } else if p.fader_db <= OFF_DB {
            widgets::pill(ui, "Closed", Tone::Off);
        } else {
            widgets::pill(ui, "On air", Tone::Live);
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let post = &self.meters.channel_post[index];
            let meters = 2.0 * widgets::METER_BAR + widgets::METER_GAP;
            ui.add_space((full - meters - 18.0 - 44.0) / 2.0);
            widgets::meter(
                ui,
                &[post[0].get(), post[1].get()],
                fader_height,
                widgets::METER_BAR,
            );
            ui.add_space(10.0);
            widgets::fader(ui, &mut p.fader_db, fader_height);
        });
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(format!("{} dB", db_text(p.fader_db)))
                    .monospace()
                    .size(14.0),
            );
        });

        let mute = widgets::toggle(
            ui,
            p.mute,
            if p.mute { "Unmute" } else { "Mute" },
            egui::vec2(full, 46.0),
            widgets::FAULT_SOFT,
            FAULT,
            widgets::FAULT_TEXT,
        );
        if mute.clicked() {
            p.mute = !p.mute;
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let half = egui::vec2((full - 8.0) / 2.0, CONTROL);
            let listen = widgets::toggle(
                ui,
                p.pfl,
                if p.pfl { "Listening" } else { "Listen" },
                half,
                ACCENT_SOFT,
                ACCENT,
                widgets::ACCENT_TEXT,
            )
            .on_hover_text("Hear this channel alone on your headphones. Listeners do not notice.");
            if listen.clicked() {
                p.pfl = !p.pfl;
            }
            let sound = ui
                .add_sized(half, widgets::button("Sound"))
                .on_hover_text("Source, soundcheck, tone and helpers");
            if sound.clicked() {
                self.drawer = match self.drawer {
                    Drawer::Sound(ch) if ch == index => Drawer::Closed,
                    _ => Drawer::Sound(index),
                };
            }
        });
    }

    /// The simple sound panel of a channel: source, soundcheck, tone, helpers.
    fn sound_panel(&mut self, ui: &mut egui::Ui, index: usize) {
        if index >= self.show.channels.len() {
            self.drawer = Drawer::Closed;
            return;
        }
        let checking = self
            .check
            .as_ref()
            .filter(|c| c.channel == index)
            .map(|c| c.started.elapsed().as_secs_f32());
        let devices = &self.devices;
        let guests = self.remote.status().slots;
        let cfg = &mut self.show.channels[index];
        let mut close = false;
        ui.horizontal(|ui| {
            ui.add(
                egui::Label::new(RichText::new(format!("Sound of {}", cfg.name)).heading())
                    .truncate(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.add(widgets::button("Close")).clicked();
            });
        });
        ui.add_space(8.0);

        // ---- Source --------------------------------------------------------
        ui.label(RichText::new("Source").strong());
        egui::ComboBox::from_id_salt("device")
            .selected_text(match cfg.device.as_deref() {
                None => "Nothing chosen".to_string(),
                Some(name) => match guest_slot(name) {
                    Some(slot) => match &guests[slot] {
                        Some(guest) => format!("{}, remote guest", guest.name),
                        None => format!("{name}, not connected"),
                    },
                    None => name.to_string(),
                },
            })
            .width(ui.available_width() - 8.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut cfg.device, None, "Nothing");
                for d in &devices.inputs {
                    ui.selectable_value(
                        &mut cfg.device,
                        Some(d.name.clone()),
                        format!("{} ({} ch)", d.name, d.channels),
                    );
                }
                for index in 0..PLAYERS {
                    let name = player_device(index);
                    ui.selectable_value(&mut cfg.device, Some(name.clone()), name);
                }
                for (slot, guest) in guests.iter().enumerate() {
                    if let Some(guest) = guest {
                        ui.selectable_value(
                            &mut cfg.device,
                            Some(guest_device(slot)),
                            format!("{}, remote guest", guest.name),
                        );
                    }
                }
            });
        let p = &mut cfg.params;
        let width = cfg
            .device
            .as_ref()
            .and_then(|name| devices.inputs.iter().find(|d| &d.name == name))
            .map_or(1, |d| d.channels.max(1));
        if width > 1 {
            ui.horizontal(|ui| {
                // Shown 1-based, stored 0-based.
                let mut left = p.source.left.min(width - 1) + 1;
                ui.add(
                    egui::DragValue::new(&mut left)
                        .range(1..=width)
                        .prefix("Input "),
                );
                p.source.left = left - 1;
                if p.stereo {
                    let mut right = p.source.right.min(width - 1) + 1;
                    ui.add(
                        egui::DragValue::new(&mut right)
                            .range(1..=width)
                            .prefix("and "),
                    );
                    p.source.right = right - 1;
                }
                ui.checkbox(&mut p.stereo, "Stereo");
            });
        }

        // ---- Soundcheck ----------------------------------------------------
        ui.add_space(12.0);
        let mut request_check = false;
        egui::Frame::none()
            .fill(ACCENT_SOFT)
            .rounding(Rounding::same(10.0))
            .inner_margin(12.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width() - 24.0);
                match checking {
                    Some(elapsed) => {
                        let total = SPEAK_SECONDS + QUIET_SECONDS;
                        ui.label(RichText::new("Soundcheck is running").strong());
                        ui.add(egui::ProgressBar::new(elapsed / total).desired_height(8.0));
                    }
                    None => {
                        ui.label(
                            "Let Milkwood set this channel. Talk normally for nine seconds, then stay quiet for three.",
                        );
                        ui.add_space(4.0);
                        let run = widgets::primary("Run soundcheck");
                        request_check = ui
                            .add_sized([ui.available_width(), 44.0], run)
                            .clicked();
                    }
                }
            });

        // ---- Level and tone ------------------------------------------------
        ui.add_space(12.0);
        ui.label(RichText::new("Microphone level").strong());
        widgets::meter_horizontal(
            ui,
            self.meters.channel_pre[index].get(),
            ui.available_width(),
            10.0,
        );
        widgets::slider_row(
            ui,
            "Level",
            egui::Slider::new(&mut p.gain_db, -20.0..=60.0).suffix(" dB"),
        );
        ui.add_space(8.0);
        ui.label(RichText::new("Tone").strong());
        for (band, label) in [(0, "Bass"), (1, "Middle"), (3, "Treble")] {
            let slider = egui::Slider::new(&mut p.eq[band].gain_db, -12.0..=12.0).suffix(" dB");
            if widgets::slider_row(ui, label, slider).double_clicked() {
                p.eq[band].gain_db = 0.0;
            }
        }

        // ---- Helpers -------------------------------------------------------
        ui.add_space(8.0);
        ui.label(RichText::new("Helpers").strong());
        for (value, title, detail) in [
            (
                &mut p.hpf_on,
                "Remove rumble",
                "Cuts deep noise like traffic and table bumps.",
            ),
            (
                &mut p.compressor.on,
                "Even out loudness",
                "Quiet words come up, loud ones come down.",
            ),
            (
                &mut p.gate.on,
                "Quiet between sentences",
                "Lowers the room noise while nobody speaks.",
            ),
            (
                &mut p.de_esser.on,
                "Soften sharp S sounds",
                "Takes the hiss out of S and SH.",
            ),
        ] {
            ui.separator();
            ui.horizontal(|ui| {
                ui.checkbox(value, "");
                ui.vertical(|ui| {
                    ui.label(RichText::new(title).strong());
                    ui.label(RichText::new(detail).color(INK_MUTED).size(13.0));
                });
            });
        }

        ui.add_space(12.0);
        let wide = egui::vec2(ui.available_width(), CONTROL);
        let expert = ui.add_sized(wide, widgets::button("Expert settings"));
        let mut remove = false;
        ui.add_space(4.0);
        let danger =
            egui::Button::new(RichText::new("Remove this channel").color(widgets::FAULT_TEXT))
                .fill(Color32::TRANSPARENT)
                .stroke(Stroke::new(1.5_f32, FAULT))
                .rounding(Rounding::same(10.0));
        if ui.add_sized(wide, danger).clicked() {
            remove = true;
        }

        if request_check {
            self.check_request = Some(index);
        }
        if expert.clicked() {
            self.drawer = Drawer::Expert(index);
        }
        if close {
            self.drawer = Drawer::Closed;
        }
        if remove {
            self.drawer = Drawer::Closed;
            self.remove_channel(index);
        }
    }

    /// Every parameter of a channel, in the order the signal passes them.
    fn expert_panel(&mut self, ui: &mut egui::Ui, index: usize) {
        if index >= self.show.channels.len() {
            self.drawer = Drawer::Closed;
            return;
        }
        let aux_names: Vec<String> = self.show.aux.iter().map(|a| a.name.clone()).collect();
        let reduction = -gain_to_db(self.meters.channel_compressor[index].get());
        let cfg = &mut self.show.channels[index];
        let mut next = None;
        ui.horizontal(|ui| {
            ui.add(
                egui::Label::new(RichText::new(format!("Expert settings, {}", cfg.name)).heading())
                    .truncate(),
            );
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("Signal path from top to bottom").color(INK_MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(widgets::button("Close")).clicked() {
                    next = Some(Drawer::Closed);
                }
                if ui.add(widgets::button("Simple view")).clicked() {
                    next = Some(Drawer::Sound(index));
                }
            });
        });
        let p = &mut cfg.params;
        let stage = |ui: &mut egui::Ui, body: &mut dyn FnMut(&mut egui::Ui)| {
            ui.add_space(8.0);
            egui::Frame::none()
                .fill(Color32::from_rgb(0x1F, 0x22, 0x26))
                .stroke(Stroke::new(1.0_f32, LINE))
                .rounding(Rounding::same(10.0))
                .inner_margin(12.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    body(ui);
                });
        };
        use widgets::{db_slider as db, ms_slider as ms};

        stage(ui, &mut |ui| {
            widgets::section(ui, "Input", "Level and rumble filter");
            widgets::slider_row(ui, "Gain", db(&mut p.gain_db, -20.0, 60.0));
            ui.horizontal(|ui| {
                ui.checkbox(&mut p.hpf_on, "High-pass");
                ui.checkbox(&mut p.phase_invert, "Invert polarity");
            });
            widgets::slider_row(
                ui,
                "High-pass",
                egui::Slider::new(&mut p.hpf_hz, 20.0..=400.0)
                    .logarithmic(true)
                    .suffix(" Hz"),
            );
            let pan = widgets::slider_row(ui, "Pan", egui::Slider::new(&mut p.pan, -1.0..=1.0));
            if pan.double_clicked() {
                p.pan = 0.0;
            }
        });
        stage(ui, &mut |ui| {
            ui.horizontal(|ui| {
                widgets::section(ui, "Gate", "Quiet between sentences");
                ui.checkbox(&mut p.gate.on, "On");
            });
            widgets::slider_row(ui, "Threshold", db(&mut p.gate.threshold_db, -80.0, 0.0));
            widgets::slider_row(ui, "Range", db(&mut p.gate.range_db, 0.0, 60.0));
            widgets::slider_row(ui, "Attack", ms(&mut p.gate.attack_ms, 0.1, 100.0));
            widgets::slider_row(ui, "Hold", ms(&mut p.gate.hold_ms, 1.0, 1000.0));
            widgets::slider_row(ui, "Release", ms(&mut p.gate.release_ms, 5.0, 2000.0));
        });
        stage(ui, &mut |ui| {
            widgets::section(ui, "Equalizer", "Tone, four bands");
            for (band, label) in
                p.eq.iter_mut()
                    .zip(["Low shelf", "Low mid", "High mid", "High shelf"])
            {
                widgets::slider_row(ui, label, db(&mut band.gain_db, -15.0, 15.0));
                widgets::slider_row(
                    ui,
                    "at",
                    egui::Slider::new(&mut band.freq, 30.0..=18_000.0)
                        .logarithmic(true)
                        .suffix(" Hz"),
                );
            }
        });
        stage(ui, &mut |ui| {
            ui.horizontal(|ui| {
                widgets::section(ui, "Compressor", "Evens out loudness");
                ui.checkbox(&mut p.compressor.on, "On");
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("Reducing by").color(INK_MUTED));
                let (rect, _) = ui.allocate_exact_size(
                    egui::vec2((ui.available_width() - 76.0).max(40.0), 8.0),
                    Sense::hover(),
                );
                widgets::bar(
                    ui,
                    rect,
                    (reduction / 20.0).clamp(0.0, 1.0),
                    Some(ATTENTION),
                );
                ui.monospace(format!("{:.1} dB", reduction.max(0.0)));
            });
            widgets::slider_row(
                ui,
                "Threshold",
                db(&mut p.compressor.threshold_db, -60.0, 0.0),
            );
            widgets::slider_row(
                ui,
                "Ratio",
                egui::Slider::new(&mut p.compressor.ratio, 1.0..=20.0)
                    .logarithmic(true)
                    .suffix(" : 1"),
            );
            widgets::slider_row(ui, "Knee", db(&mut p.compressor.knee_db, 0.0, 24.0));
            widgets::slider_row(ui, "Attack", ms(&mut p.compressor.attack_ms, 0.1, 200.0));
            widgets::slider_row(ui, "Release", ms(&mut p.compressor.release_ms, 5.0, 2000.0));
            widgets::slider_row(ui, "Make-up", db(&mut p.compressor.makeup_db, 0.0, 24.0));
        });
        stage(ui, &mut |ui| {
            ui.horizontal(|ui| {
                widgets::section(ui, "De-esser", "Softens sharp S");
                ui.checkbox(&mut p.de_esser.on, "On");
            });
            widgets::slider_row(
                ui,
                "Frequency",
                egui::Slider::new(&mut p.de_esser.freq_hz, 2_000.0..=12_000.0)
                    .logarithmic(true)
                    .suffix(" Hz"),
            );
            widgets::slider_row(
                ui,
                "Threshold",
                db(&mut p.de_esser.threshold_db, -60.0, 0.0),
            );
            widgets::slider_row(ui, "Range", db(&mut p.de_esser.range_db, 0.0, 24.0));
        });
        stage(ui, &mut |ui| {
            widgets::section(ui, "Sends", "To headphones and extra outputs");
            if aux_names.is_empty() {
                ui.label(
                    RichText::new("No aux buses. Add one under Technical details.")
                        .color(INK_MUTED),
                );
            }
            for (send, name) in p.sends.iter_mut().zip(&aux_names) {
                widgets::slider_row(
                    ui,
                    name,
                    egui::Slider::new(&mut send.level_db, OFF_DB..=10.0)
                        .custom_formatter(|v, _| db_text(v as f32))
                        .suffix(" dB"),
                );
                ui.checkbox(&mut send.pre_fader, "Before the fader")
                    .on_hover_text("The send keeps its level when the fader moves");
            }
        });
        if let Some(drawer) = next {
            self.drawer = drawer;
        }
    }

    fn cancel_check(&mut self) {
        if self.check.take().is_some() {
            if let Some(run) = &self.audio {
                run.system
                    .probe_channel
                    .store(usize::MAX, Ordering::Relaxed);
            }
        }
    }

    /// Runs the soundcheck: start on request, collect the input while it
    /// runs, analyze and apply at the end, then show the result.
    fn soundcheck(&mut self, ctx: &egui::Context) {
        if let Some(index) = self.check_request.take() {
            let has_input = self
                .show
                .channels
                .get(index)
                .is_some_and(|c| c.device.is_some());
            if self.check.is_some() {
                self.status = "Another soundcheck is still running.".into();
            } else if !has_input {
                self.status = "Pick an input for this channel before the soundcheck.".into();
            } else if let Some(run) = &mut self.audio {
                while run.system.probe.pop().is_ok() {}
                run.system.probe_channel.store(index, Ordering::Relaxed);
                self.check_result = None;
                self.reading_turn = self.reading_turn.wrapping_add(1);
                let rate = run.system.sample_rate;
                self.check = Some(Check {
                    channel: index,
                    started: Instant::now(),
                    samples: Vec::with_capacity(rate as usize * 13),
                    rate,
                });
            } else {
                self.status = "Audio is off. Start it before the soundcheck.".into();
            }
        }

        let mut done = false;
        if let (Some(check), Some(run)) = (&mut self.check, &mut self.audio) {
            while let Ok(sample) = run.system.probe.pop() {
                check.samples.push(sample);
            }
            if check.started.elapsed().as_secs_f32() >= SPEAK_SECONDS + QUIET_SECONDS {
                run.system
                    .probe_channel
                    .store(usize::MAX, Ordering::Relaxed);
                done = true;
            }
        }
        if done {
            if let Some(check) = self.check.take() {
                let report = soundcheck::analyze(&check.samples, check.rate);
                if let Some(cfg) = self.show.channels.get_mut(check.channel) {
                    let before = cfg.params;
                    if let Some(set) = &report.settings {
                        cfg.params.gain_db = set.gain_db;
                        cfg.params.hpf_on = true;
                        cfg.params.hpf_hz = set.hpf_hz;
                        cfg.params.eq = set.eq;
                        cfg.params.gate = set.gate;
                        cfg.params.compressor = set.compressor;
                        cfg.params.de_esser = set.de_esser;
                    }
                    self.check_result = Some(CheckResult {
                        channel: check.channel,
                        name: cfg.name.clone(),
                        report,
                        before,
                    });
                }
            }
        }

        // While it runs: one clear instruction and a countdown.
        let mut cancel = false;
        if let Some(check) = &self.check {
            let elapsed = check.started.elapsed().as_secs_f32();
            let speaking = elapsed < SPEAK_SECONDS;
            let left = if speaking {
                SPEAK_SECONDS - elapsed
            } else {
                SPEAK_SECONDS + QUIET_SECONDS - elapsed
            };
            let name = self
                .show
                .channels
                .get(check.channel)
                .map_or(String::new(), |c| c.name.clone());
            let level = self.meters.channel_pre[check.channel].get();
            egui::Window::new("soundcheck-running")
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, -40.0])
                .frame(dialog_frame())
                .show(ctx, |ui| {
                    ui.set_width(460.0);
                    ui.label(RichText::new(format!("Soundcheck for {name}")).heading());
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let (ring, _) =
                            ui.allocate_exact_size(egui::vec2(108.0, 108.0), Sense::hover());
                        let color = if speaking { LIVE } else { ACCENT };
                        let painter = ui.painter();
                        painter.circle_stroke(ring.center(), 46.0, Stroke::new(6.0_f32, color));
                        painter.text(
                            ring.center(),
                            egui::Align2::CENTER_CENTER,
                            format!("{:.0}", left.max(0.0).ceil()),
                            egui::FontId::monospace(40.0),
                            INK,
                        );
                        ui.add_space(10.0);
                        ui.vertical(|ui| {
                            let (title, detail) = if speaking {
                                (
                                    "Talk now, in your normal voice",
                                    "Read the lines below, or say what you had for breakfast. Stay at the distance you will keep in the show.",
                                )
                            } else {
                                (
                                    "Now stay quiet",
                                    "Milkwood listens to the room: hum, hiss, a computer fan.",
                                )
                            };
                            ui.label(RichText::new(title).strong().size(19.0));
                            ui.label(RichText::new(detail).color(INK_MUTED));
                        });
                    });
                    if speaking {
                        // Lines that bring the sounds a check has to hear:
                        // pops, hissing s, the dark and the nasal ones.
                        ui.add_space(10.0);
                        widgets::card().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(self.reading_language.text(self.reading_turn))
                                    .size(18.0)
                                    .color(INK),
                            );
                        });
                        ui.horizontal(|ui| {
                            for language in Language::ALL {
                                ui.selectable_value(
                                    &mut self.reading_language,
                                    language,
                                    language.name(),
                                );
                            }
                        });
                    }
                    ui.add_space(10.0);
                    widgets::meter_horizontal(ui, level, ui.available_width(), 14.0);
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if speaking {
                            widgets::pill(ui, "1. Talk", Tone::Live);
                            widgets::pill(ui, "2. Stay quiet", Tone::Off);
                        } else {
                            widgets::pill(ui, "1. Talk", Tone::Ready);
                            widgets::pill(ui, "2. Stay quiet", Tone::Live);
                        }
                        widgets::pill(ui, "3. Result", Tone::Off);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            cancel = ui.add(widgets::button("Cancel")).clicked();
                        });
                    });
                });
        }
        if cancel {
            self.cancel_check();
        }

        // `Some(true)` keeps the new settings, `Some(false)` restores the old.
        let mut close = None;
        let mut again = None;
        if let Some(result) = &self.check_result {
            let report = &result.report;
            egui::Window::new("soundcheck-result")
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, -40.0])
                .frame(dialog_frame())
                .show(ctx, |ui| {
                    ui.set_width(480.0);
                    let row = |ui: &mut egui::Ui, good: bool, title: &str, detail: &str, value: String| {
                        ui.separator();
                        ui.horizontal(|ui| {
                            let (mark, _) =
                                ui.allocate_exact_size(egui::vec2(10.0, 10.0), Sense::hover());
                            if good {
                                ui.painter().circle_filled(mark.center(), 5.0, LIVE);
                            } else {
                                ui.painter().rect_filled(mark, Rounding::same(2.0), ATTENTION);
                            }
                            ui.vertical(|ui| {
                                ui.set_width(330.0);
                                ui.label(RichText::new(title).strong());
                                if !detail.is_empty() {
                                    ui.label(RichText::new(detail).color(INK_MUTED).size(13.0));
                                }
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| ui.monospace(value),
                            );
                        });
                    };
                    let Some(set) = &report.settings else {
                        ui.label(RichText::new("That did not work").heading());
                        for finding in &report.findings {
                            row(ui, false, &finding.advice(), "", String::new());
                        }
                        ui.label("Nothing was changed.");
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.add(widgets::button("Close")).clicked() {
                                close = Some(true);
                            }
                            if ui.add(widgets::primary("Try again")).clicked() {
                                again = Some(result.channel);
                            }
                        });
                        return;
                    };
                    ui.label(RichText::new(format!("{} is set up", result.name)).heading());
                    ui.label(
                        RichText::new(
                            "This is what Milkwood heard and changed. Listen with the Listen button before you keep it.",
                        )
                        .color(INK_MUTED),
                    );
                    ui.add_space(4.0);
                    let change = set.gain_db - result.before.gain_db;
                    let (title, detail) = if change > 1.0 {
                        ("Level raised", "Your voice was quiet. It now sits where it should.")
                    } else if change < -1.0 {
                        ("Level lowered", "Your voice was loud. It now sits where it should.")
                    } else {
                        ("Level fits", "Nothing to correct.")
                    };
                    row(ui, true, title, detail, format!("{:+.0} dB", set.gain_db));
                    row(
                        ui,
                        true,
                        "Rumble filter on",
                        "Deep noise below your voice is cut.",
                        format!("{:.0} Hz", set.hpf_hz),
                    );
                    let moved = set.eq.iter().filter(|b| b.gain_db != 0.0).count();
                    if moved > 0 {
                        row(
                            ui,
                            true,
                            "Tone corrected",
                            "Evened out where your voice was boomy, dull or sharp.",
                            format!("{moved} bands"),
                        );
                    }
                    row(
                        ui,
                        true,
                        "Loudness evened out",
                        "Loud words are held back a little.",
                        format!("{:.0} : 1", set.compressor.ratio),
                    );
                    if set.gate.on {
                        row(
                            ui,
                            true,
                            "Quiet between sentences",
                            "The room noise is lowered while you do not speak.",
                            format!("{:.0} dB", set.gate.threshold_db),
                        );
                    }
                    if set.de_esser.on {
                        row(
                            ui,
                            true,
                            "Sharp S softened",
                            "",
                            format!("{:.0} dB", set.de_esser.threshold_db),
                        );
                    }
                    for finding in &report.findings {
                        row(ui, false, &finding.advice(), "", String::new());
                    }
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!(
                            "Measured: voice {:.0} dBFS, peaks {:.0} dBFS, room {:.0} dBFS",
                            report.speech_db, report.peak_db, report.noise_db
                        ))
                        .color(INK_MUTED)
                        .size(12.5),
                    );
                    ui.add_space(8.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(widgets::primary("Keep settings")).clicked() {
                            close = Some(true);
                        }
                        if ui.add(widgets::button("Check again")).clicked() {
                            again = Some(result.channel);
                        }
                        if ui.add(widgets::button("Undo")).clicked() {
                            close = Some(false);
                        }
                    });
                });
        }
        if let Some(channel) = again {
            // A new check starts from the settings before this one.
            close = Some(false);
            self.check_request = Some(channel);
        }
        if let Some(keep) = close {
            if let Some(result) = self.check_result.take() {
                if let (false, Some(cfg)) = (keep, self.show.channels.get_mut(result.channel)) {
                    cfg.params.gain_db = result.before.gain_db;
                    cfg.params.hpf_on = result.before.hpf_on;
                    cfg.params.hpf_hz = result.before.hpf_hz;
                    cfg.params.eq = result.before.eq;
                    cfg.params.gate = result.before.gate;
                    cfg.params.compressor = result.before.compressor;
                    cfg.params.de_esser = result.before.de_esser;
                }
            }
        }
    }
}

impl eframe::App for MilkwoodApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::TopBottomPanel::top("header")
            .frame(egui::Frame::none().fill(GROUND).inner_margin(12.0))
            .show(ctx, |ui| self.header(ui));
        self.planner.poll(ctx);
        self.sync_remote();
        self.sync_deck();
        if self.view == View::Planner {
            // The mixer keeps running underneath.
            let view = RemoteView {
                status: self.remote.status(),
                channels: self.guest_channels(),
            };
            if let Some(PlannerAction::ToChannel { slot, name }) = self.planner.ui(ctx, &view) {
                self.guest_to_channel(slot, &name);
            }
            self.soundcheck(ctx);
            self.sync();
            ctx.request_repaint_after(Duration::from_millis(250));
            return;
        }
        egui::TopBottomPanel::bottom("players")
            .frame(egui::Frame::none().fill(GROUND).inner_margin(12.0))
            .show(ctx, |ui| self.players(ui));
        if self.drawer != Drawer::Closed {
            let width = match self.drawer {
                Drawer::Expert(_) => 440.0,
                Drawer::Tech => 460.0,
                _ => 360.0,
            };
            egui::SidePanel::right("drawer")
                .exact_width(width)
                .frame(
                    egui::Frame::none()
                        .fill(SURFACE)
                        .stroke(Stroke::new(1.5_f32, LINE_STRONG))
                        .inner_margin(18.0),
                )
                .show(ctx, |ui| {
                    // Each panel keeps its own scroll position.
                    let id = match self.drawer {
                        Drawer::Expert(_) => "expert",
                        Drawer::Tech => "tech",
                        _ => "sound",
                    };
                    egui::ScrollArea::vertical()
                        .id_salt(id)
                        .show(ui, |ui| match self.drawer {
                            Drawer::Tech => self.technical(ui),
                            Drawer::Sound(index) => self.sound_panel(ui, index),
                            Drawer::Expert(index) => self.expert_panel(ui, index),
                            Drawer::Closed => {}
                        });
                });
        }
        egui::SidePanel::right("program")
            .exact_width(SIDE_WIDTH + 24.0)
            .frame(egui::Frame::none().fill(GROUND).inner_margin(12.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.listeners(ui));
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(GROUND).inner_margin(12.0))
            .show(ctx, |ui| self.strips(ui));

        self.soundcheck(ctx);
        self.sync();
        // Meters and the clock need a steady redraw.
        ctx.request_repaint_after(Duration::from_millis(33));
    }
}

/// A first show: the default input's first two channels on channels 1 and 2.
fn first_show(devices: &DeviceList) -> Show {
    let mut show = Show::default();
    let default = devices
        .default_input
        .as_ref()
        .and_then(|name| devices.inputs.iter().find(|d| &d.name == name));
    if let Some(device) = default {
        for ch in 0..device.channels.min(2) as usize {
            show.channels[ch].device = Some(device.name.clone());
            show.channels[ch].params.source.left = ch as u16;
        }
    }
    show
}

fn db_text(db: f32) -> String {
    if db <= OFF_DB {
        "-∞".to_string()
    } else {
        format!("{db:+.1}")
    }
}

fn swatch(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), Sense::hover());
    ui.painter().rect_filled(rect, Rounding::same(3.0), color);
}

/// The frame of the soundcheck dialogs.
fn dialog_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(SURFACE)
        .stroke(Stroke::new(1.5_f32, LINE_STRONG))
        .rounding(Rounding::same(14.0))
        .inner_margin(22.0)
        .shadow(egui::epaint::Shadow {
            offset: egui::vec2(0.0, 18.0),
            blur: 50.0,
            spread: 0.0,
            color: Color32::from_black_alpha(150),
        })
}

/// What a channel listens to, in a few words.
fn source_text(
    device: Option<&str>,
    guests: &[Option<milkwood_remote::Guest>],
    player_titles: &[String],
) -> String {
    let Some(name) = device else {
        return "Choose a source under Sound".to_string();
    };
    if let Some(slot) = guest_slot(name) {
        return match guests.get(slot).and_then(Option::as_ref) {
            Some(_) => "Guest, remote".to_string(),
            None => "Guest, not connected".to_string(),
        };
    }
    if let Some(index) = player_index(name) {
        return match player_titles.get(index).filter(|t| !t.is_empty()) {
            Some(title) => title.clone(),
            None => "Player, empty".to_string(),
        };
    }
    name.to_string()
}

/// The UI's text font, for labels drawn outside egui (Stream Deck keys).
fn label_font() -> Vec<u8> {
    let fonts = egui::FontDefinitions::default();
    fonts
        .families
        .get(&egui::FontFamily::Proportional)
        .and_then(|names| names.first())
        .and_then(|name| fonts.font_data.get(name))
        .map(|data| data.font.to_vec())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use milkwood_streamdeck::layout::{Face, Tone};

    #[test]
    fn stream_deck_keys_are_drawn_with_the_ui_font() {
        let bytes = super::label_font();
        let font = ab_glyph::FontRef::try_from_slice(&bytes).expect("a usable font");
        let face = Face {
            title: "A very long channel name".into(),
            detail: "Muted".into(),
            tone: Tone::Alert,
        };
        let image = milkwood_streamdeck::render::render(&face, &font, 72, 72);
        // Red key, light text inside, nothing drawn over the corners.
        assert_eq!(image.get_pixel(0, 0).0, [176, 44, 34]);
        let bright = image.pixels().filter(|p| p.0[1] > 200).count();
        assert!(bright > 40, "no text on the key ({bright} bright pixels)");
        let blank = milkwood_streamdeck::render::render(&Face::blank(), &font, 72, 72);
        assert!(blank.pixels().all(|p| p.0 == [36, 39, 44]));
        if let Ok(dir) = std::env::var("MILKWOOD_KEY_PREVIEW") {
            let mut ppm = b"P6 72 72 255\n".to_vec();
            ppm.extend_from_slice(image.as_raw());
            std::fs::write(format!("{dir}/key.ppm"), ppm).unwrap();
        }
    }
}
