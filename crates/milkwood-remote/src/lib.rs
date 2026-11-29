//! Remote guests: the mixer's end of the guest connection.
//!
//! One thread does everything: it keeps the signaling WebSocket to the
//! server, answers each guest's WebRTC offer, decodes the guest's Opus audio
//! into a clock bridge that the engine reads like an input device, and
//! encodes the feed the engine provides (mix-minus) back to the guest. The
//! protocol is described in `docs/remote-protocol.md`.
//!
//! Guests occupy numbered slots. The audio side creates the bridges for all
//! slots up front, so nothing is allocated on the audio thread when a guest
//! arrives.

mod peer;
mod signal;
mod stun;

use milkwood_clockbridge::{Consumer, Producer};
use peer::Peer;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Guests that can be connected at once.
pub const SLOTS: usize = 8;
/// Sample rate of everything this crate exchanges with the audio side.
pub const RATE: u32 = 48_000;
/// One Opus frame: 20 ms.
pub const FRAME: usize = 960;

/// The audio side of one slot, both mono at [`RATE`].
pub struct SlotAudio {
    /// The guest's voice, toward the engine.
    pub incoming: Producer,
    /// What the guest hears, from the engine.
    pub outgoing: Consumer,
}

/// The bridges of all slots and the clock their timestamps use.
pub struct Audio {
    pub clock: Instant,
    pub slots: Vec<SlotAudio>,
}

/// A connected (or connecting) guest, for the UI.
#[derive(Clone, Debug, PartialEq)]
pub struct Guest {
    pub invite_id: String,
    pub name: String,
    /// Audio is flowing.
    pub connected: bool,
    /// The guest muted the microphone on their side.
    pub muted: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// The signaling connection to the server is up.
    pub online: bool,
    pub slots: [Option<Guest>; SLOTS],
    pub error: Option<String>,
}

/// What the mixer tells the guests. Written by the UI, read by the thread.
#[derive(Default)]
pub struct Flags {
    /// Per slot: the guest's channel is open on the program.
    pub on_air: [AtomicBool; SLOTS],
    pub recording: AtomicBool,
}

enum Command {
    Connect { server: String, token: String },
    Disconnect,
    Audio(Option<Audio>),
}

/// Handle to the remote thread. Dropping it ends all guest connections.
pub struct Remote {
    tx: Sender<Command>,
    status: Arc<Mutex<Status>>,
    pub flags: Arc<Flags>,
}

impl Remote {
    pub fn start() -> Self {
        let (tx, rx) = channel();
        let status = Arc::new(Mutex::new(Status::default()));
        let flags = Arc::new(Flags::default());
        let worker = Worker::new(rx, status.clone(), flags.clone());
        std::thread::Builder::new()
            .name("milkwood-remote".into())
            .spawn(move || worker.run())
            .expect("starting the remote thread");
        Self { tx, status, flags }
    }

    /// Goes online at `server` (like `https://studio.example`) with a login
    /// token or studio key. Guests can connect from then on.
    pub fn connect(&self, server: &str, token: &str) {
        let _ = self.tx.send(Command::Connect {
            server: server.to_string(),
            token: token.to_string(),
        });
    }

    pub fn disconnect(&self) {
        let _ = self.tx.send(Command::Disconnect);
    }

    /// Hands over the bridges of a (re)started audio system, or `None` when
    /// audio stops.
    pub fn set_audio(&self, audio: Option<Audio>) {
        let _ = self.tx.send(Command::Audio(audio));
    }

    pub fn status(&self) -> Status {
        self.status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }
}

struct Worker {
    rx: Receiver<Command>,
    status: Arc<Mutex<Status>>,
    flags: Arc<Flags>,
    signal: signal::Signal,
    peers: Vec<Peer>,
    /// Name and invitation of the guests the server announced, by peer id.
    known: HashMap<String, (String, String)>,
    audio: Option<Audio>,
    stun_server: Option<std::net::SocketAddr>,
}

impl Worker {
    fn new(rx: Receiver<Command>, status: Arc<Mutex<Status>>, flags: Arc<Flags>) -> Self {
        Self {
            rx,
            status,
            flags,
            signal: signal::Signal::default(),
            peers: Vec::new(),
            known: HashMap::new(),
            audio: None,
            stun_server: None,
        }
    }

    fn run(mut self) {
        str0m::crypto::from_feature_flags().install_process_default();
        loop {
            loop {
                match self.rx.try_recv() {
                    Ok(Command::Connect { server, token }) => self.signal.connect(&server, &token),
                    Ok(Command::Disconnect) => {
                        self.signal.disconnect();
                        self.peers.clear();
                        self.known.clear();
                    }
                    Ok(Command::Audio(audio)) => self.audio = audio,
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                }
            }

            let now = Instant::now();
            for message in self.signal.poll(now) {
                self.on_signal(message);
            }

            let recording = self.flags.recording.load(Ordering::Relaxed);
            let mut outbox = Vec::new();
            for peer in &mut self.peers {
                let slot_audio = self
                    .audio
                    .as_mut()
                    .and_then(|a| Some((a.clock, a.slots.get_mut(peer.slot)?)));
                let on_air = self.flags.on_air[peer.slot].load(Ordering::Relaxed);
                peer.tick(now, slot_audio, on_air, recording, &mut outbox);
            }
            for (peer_id, data) in outbox {
                self.signal
                    .send(json!({ "type": "signal", "to": peer_id, "data": data }));
            }
            self.peers.retain(|p| p.alive());
            self.publish();

            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn on_signal(&mut self, mut message: Value) {
        let remember = |known: &mut HashMap<String, (String, String)>, guest: &Value| {
            if let Some(id) = guest["peer_id"].as_str() {
                known.insert(
                    id.to_string(),
                    (
                        guest["invite_id"].as_str().unwrap_or_default().to_string(),
                        guest["guest_name"].as_str().unwrap_or("Guest").to_string(),
                    ),
                );
            }
        };
        match message["type"].as_str().unwrap_or_default() {
            "hello" => {
                self.stun_server = stun::server_from(&message["ice_servers"]);
                for guest in message["guests"].as_array().into_iter().flatten() {
                    remember(&mut self.known, guest);
                }
            }
            "guest_joined" => remember(&mut self.known, &message),
            "guest_left" => {
                // The audio connection ends by itself if the guest is gone.
                if let Some(id) = message["peer_id"].as_str() {
                    self.known.remove(id);
                }
            }
            "signal" => {
                let from = message["from"].as_str().unwrap_or_default().to_string();
                let data = message["data"].take();
                if data["description"]["type"] == "offer" {
                    self.on_offer(from, &data["description"]);
                } else if let Some(candidate) = data["candidate"]["candidate"].as_str() {
                    if let Some(peer) = self.peers.iter_mut().find(|p| p.peer_id == from) {
                        peer.add_remote_candidate(candidate);
                    }
                }
            }
            _ => {}
        }
    }

    fn on_offer(&mut self, from: String, description: &Value) {
        let (invite_id, name) = self
            .known
            .get(&from)
            .cloned()
            .unwrap_or_else(|| (String::new(), "Guest".to_string()));
        // A new offer replaces the guest's earlier connection and keeps its
        // slot, so the channel it is on stays the same.
        let previous = self
            .peers
            .iter()
            .position(|p| p.peer_id == from || (!invite_id.is_empty() && p.invite_id == invite_id));
        let slot = match previous {
            Some(index) => self.peers.remove(index).slot,
            None => match (0..SLOTS).find(|s| self.peers.iter().all(|p| p.slot != *s)) {
                Some(slot) => slot,
                None => return,
            },
        };
        match Peer::answer(
            from.clone(),
            invite_id,
            name,
            slot,
            description,
            self.stun_server,
        ) {
            Ok((peer, answer)) => {
                self.signal.send(json!({
                    "type": "signal",
                    "to": from,
                    "data": { "description": answer },
                }));
                self.peers.push(peer);
            }
            Err(e) => self.set_error(format!("A guest could not be connected: {e:#}")),
        }
    }

    fn set_error(&self, text: String) {
        if let Ok(mut status) = self.status.lock() {
            status.error = Some(text);
        }
    }

    fn publish(&mut self) {
        let mut slots: [Option<Guest>; SLOTS] = Default::default();
        for peer in &self.peers {
            slots[peer.slot] = Some(Guest {
                invite_id: peer.invite_id.clone(),
                name: peer.name.clone(),
                connected: peer.connected,
                muted: peer.muted,
            });
        }
        if let Ok(mut status) = self.status.lock() {
            status.online = self.signal.online();
            if let Some(error) = self.signal.take_error() {
                status.error = Some(error);
            } else if status.online && self.peers.iter().any(|p| p.connected) {
                status.error = None;
            }
            status.slots = slots;
        }
    }
}
