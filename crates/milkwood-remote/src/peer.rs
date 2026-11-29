//! One guest: a WebRTC connection (str0m), a UDP socket, and the Opus codec
//! between the network and the slot's clock bridges.

use crate::{stun, SlotAudio, FRAME, RATE};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};
use str0m::change::SdpOffer;
use str0m::channel::ChannelId;
use str0m::format::Codec;
use str0m::media::{Frequency, MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};

const FRAME_TIME: Duration = Duration::from_millis(20);
/// A guest that never completes the connection is dropped after this.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest Opus packet: 120 ms.
const MAX_DECODED: usize = 5760;

pub struct Peer {
    pub peer_id: String,
    pub invite_id: String,
    pub name: String,
    pub slot: usize,
    pub connected: bool,
    pub muted: bool,
    rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    started: Instant,
    failed: bool,
    /// Pending STUN request for the socket's public address.
    stun: Option<[u8; 12]>,
    audio: Option<(Mid, Pt)>,
    control: Option<ChannelId>,
    /// The state last sent to the guest: on air, recording.
    sent_state: Option<(bool, bool)>,
    decoder: opus::Decoder,
    encoder: opus::Encoder,
    next_frame: Instant,
    rtp_time: u64,
    pcm: Vec<f32>,
    packet: Vec<u8>,
    datagram: Vec<u8>,
}

/// The address this machine uses toward the internet. No packet is sent.
fn local_ip() -> IpAddr {
    UdpSocket::bind("0.0.0.0:0")
        .and_then(|probe| {
            probe.connect("192.0.2.1:9")?;
            probe.local_addr()
        })
        .map(|address| address.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

impl Peer {
    /// Accepts a guest's offer. Returns the peer and the answer to send back.
    pub fn answer(
        peer_id: String,
        invite_id: String,
        name: String,
        slot: usize,
        offer: &Value,
        stun_server: Option<SocketAddr>,
    ) -> Result<(Self, Value)> {
        let offer: SdpOffer =
            serde_json::from_value(offer.clone()).context("the offer is not valid")?;
        let now = Instant::now();
        let mut rtc = RtcConfig::new().build(now);

        let socket = UdpSocket::bind(SocketAddr::new(local_ip(), 0))
            .or_else(|_| UdpSocket::bind("127.0.0.1:0"))
            .context("opening a UDP socket")?;
        socket.set_nonblocking(true)?;
        let local = socket.local_addr()?;
        rtc.add_local_candidate(Candidate::host(local, "udp")?);

        // Ask for the public address; the answer arrives in `tick`.
        let stun = stun_server.and_then(|server| {
            // Twelve unpredictable bytes from the standard library's seeded hasher.
            use std::hash::{BuildHasher, Hasher};
            let mut id = [0u8; 12];
            for chunk in id.chunks_mut(8) {
                let random = std::collections::hash_map::RandomState::new()
                    .build_hasher()
                    .finish();
                chunk.copy_from_slice(&random.to_le_bytes()[..chunk.len()]);
            }
            socket.send_to(&stun::binding_request(id), server).ok()?;
            Some(id)
        });

        let answer = rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| anyhow!("the offer was refused: {e}"))?;

        let mut encoder = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Audio)?;
        encoder.set_bitrate(opus::Bitrate::Bits(64_000))?;
        encoder.set_inband_fec(true)?;
        encoder.set_packet_loss_perc(5)?;

        let peer = Self {
            peer_id,
            invite_id,
            name,
            slot,
            connected: false,
            muted: false,
            rtc,
            socket,
            local,
            started: now,
            failed: false,
            stun,
            audio: None,
            control: None,
            sent_state: None,
            decoder: opus::Decoder::new(RATE, opus::Channels::Mono)?,
            encoder,
            next_frame: now,
            rtp_time: 0,
            pcm: vec![0.0; MAX_DECODED],
            packet: vec![0; 1500],
            datagram: vec![0; 2000],
        };
        Ok((peer, serde_json::to_value(answer)?))
    }

    pub fn add_remote_candidate(&mut self, candidate: &str) {
        // Candidates this side cannot use (mDNS names, TCP) are skipped.
        if let Ok(candidate) = Candidate::from_sdp_string(candidate) {
            self.rtc.add_remote_candidate(candidate);
        }
    }

    pub fn alive(&self) -> bool {
        !self.failed
            && self.rtc.is_alive()
            && (self.connected || self.started.elapsed() < CONNECT_TIMEOUT)
    }

    /// Moves everything forward: network in, WebRTC, audio both ways, state
    /// to the guest. `outbox` collects signaling for the guest.
    pub fn tick(
        &mut self,
        now: Instant,
        mut audio: Option<(Instant, &mut SlotAudio)>,
        on_air: bool,
        recording: bool,
        outbox: &mut Vec<(String, Value)>,
    ) {
        if let Err(e) = self.pump(now, &mut audio, outbox) {
            let _ = e;
            self.failed = true;
            return;
        }
        if self.connected {
            self.send_audio(now, &mut audio);
            self.send_state(on_air, recording);
        }
    }

    fn pump(
        &mut self,
        now: Instant,
        audio: &mut Option<(Instant, &mut SlotAudio)>,
        outbox: &mut Vec<(String, Value)>,
    ) -> Result<()> {
        loop {
            match self.socket.recv_from(&mut self.datagram) {
                Ok((n, source)) => {
                    let data = &self.datagram[..n];
                    if let Some(public) = self.stun.and_then(|id| stun::mapped_address(data, id)) {
                        self.stun = None;
                        if public != self.local {
                            let candidate = Candidate::server_reflexive(public, self.local, "udp")?;
                            let line = candidate.to_sdp_string();
                            if self.rtc.add_local_candidate(candidate).is_some() {
                                let data = json!({
                                    "candidate": { "candidate": line, "sdpMLineIndex": 0 }
                                });
                                outbox.push((self.peer_id.clone(), data));
                            }
                        }
                        continue;
                    }
                    let Ok(contents) = data.try_into() else {
                        continue;
                    };
                    let receive = Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: self.local,
                        contents,
                    };
                    self.rtc.handle_input(Input::Receive(now, receive))?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                // An ICMP error from an earlier send: not about this socket.
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                Err(e) => return Err(e.into()),
            }
        }
        self.rtc.handle_input(Input::Timeout(now))?;

        loop {
            match self.rtc.poll_output()? {
                Output::Timeout(_) => break,
                Output::Transmit(transmit) => {
                    let _ = self
                        .socket
                        .send_to(&transmit.contents, transmit.destination);
                }
                Output::Event(event) => self.on_event(event, audio),
            }
        }
        Ok(())
    }

    fn on_event(&mut self, event: Event, audio: &mut Option<(Instant, &mut SlotAudio)>) {
        match event {
            Event::IceConnectionStateChange(state) => match state {
                IceConnectionState::Connected | IceConnectionState::Completed => {
                    if !self.connected {
                        self.connected = true;
                        self.next_frame = Instant::now();
                    }
                }
                IceConnectionState::Disconnected => self.failed = true,
                _ => {}
            },
            Event::MediaAdded(media) if media.kind == MediaKind::Audio => {
                let pt = self.rtc.writer(media.mid).and_then(|writer| {
                    writer
                        .payload_params()
                        .find(|p| p.spec().codec == Codec::Opus)
                        .map(|p| p.pt())
                });
                if let Some(pt) = pt {
                    self.audio = Some((media.mid, pt));
                }
            }
            Event::MediaData(data) => {
                if data.params.spec().codec != Codec::Opus {
                    return;
                }
                let Some((clock, slot)) = audio else {
                    return;
                };
                let now_s = clock.elapsed().as_secs_f64();
                // A packet went missing: let the decoder conceal one frame.
                if !data.contiguous {
                    if let Ok(n) = self
                        .decoder
                        .decode_float(&[], &mut self.pcm[..FRAME], false)
                    {
                        slot.incoming.push(&self.pcm[..n], now_s);
                    }
                }
                if let Ok(n) = self.decoder.decode_float(&data.data, &mut self.pcm, false) {
                    slot.incoming.push(&self.pcm[..n], now_s);
                }
            }
            Event::ChannelOpen(id, label) if label == "control" => {
                self.control = Some(id);
                self.sent_state = None;
            }
            Event::ChannelData(data) if Some(data.id) == self.control => {
                if let Ok(message) = serde_json::from_slice::<Value>(&data.data) {
                    if message["type"] == "mute" {
                        self.muted = message["muted"].as_bool().unwrap_or(false);
                    }
                }
            }
            Event::ChannelClose(id) if Some(id) == self.control => self.control = None,
            _ => {}
        }
    }

    /// Sends the frames that are due, one per 20 ms.
    fn send_audio(&mut self, now: Instant, audio: &mut Option<(Instant, &mut SlotAudio)>) {
        let Some((mid, pt)) = self.audio else {
            return;
        };
        // After a stall, do not send a burst of old frames.
        if now.duration_since(self.next_frame) > 5 * FRAME_TIME {
            self.next_frame = now;
        }
        while self.next_frame <= now {
            let frame = &mut self.pcm[..FRAME];
            match audio {
                Some((clock, slot)) => slot.outgoing.pull(frame, clock.elapsed().as_secs_f64()),
                None => frame.fill(0.0),
            }
            if let Ok(n) = self.encoder.encode_float(frame, &mut self.packet) {
                if let Some(writer) = self.rtc.writer(mid) {
                    let time = MediaTime::new(self.rtp_time, Frequency::FORTY_EIGHT_KHZ);
                    if writer.write(pt, now, time, &self.packet[..n]).is_err() {
                        self.failed = true;
                    }
                }
            }
            self.rtp_time += FRAME as u64;
            self.next_frame += FRAME_TIME;
        }
    }

    fn send_state(&mut self, on_air: bool, recording: bool) {
        let Some(id) = self.control else {
            return;
        };
        if self.sent_state == Some((on_air, recording)) {
            return;
        }
        let message = json!({ "type": "state", "on_air": on_air, "recording": recording });
        if let Some(mut channel) = self.rtc.channel(id) {
            if channel.write(false, message.to_string().as_bytes()).is_ok() {
                self.sent_state = Some((on_air, recording));
            }
        }
    }
}
