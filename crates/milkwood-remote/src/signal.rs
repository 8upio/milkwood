//! The mixer's signaling connection: a WebSocket to the server, polled
//! without blocking. Connecting happens on a helper thread, because name
//! lookup and the TLS handshake can take a while and the remote thread must
//! keep sending audio meanwhile.

use serde_json::{json, Value};
use std::net::TcpStream;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

const PING_EVERY: Duration = Duration::from_secs(25);

#[derive(Default)]
pub struct Signal {
    /// Where to connect; `None` = stay offline.
    target: Option<String>,
    socket: Option<Socket>,
    connecting: Option<Receiver<Result<Socket, String>>>,
    retry_at: Option<Instant>,
    failures: u32,
    last_ping: Option<Instant>,
    error: Option<String>,
}

impl Signal {
    pub fn connect(&mut self, server: &str, token: &str) {
        let base = server
            .trim_end_matches('/')
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        let version = env!("CARGO_PKG_VERSION");
        self.target = Some(format!(
            "{base}/api/v1/signal?key={token}&platform=mixer&version={version}"
        ));
        self.socket = None;
        self.connecting = None;
        self.retry_at = None;
        self.failures = 0;
    }

    pub fn disconnect(&mut self) {
        self.target = None;
        self.socket = None;
        self.connecting = None;
    }

    pub fn online(&self) -> bool {
        self.socket.is_some()
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    pub fn send(&mut self, message: Value) {
        if let Some(socket) = &mut self.socket {
            // `write` only queues; `poll` flushes.
            let _ = socket.write(Message::text(message.to_string()));
        }
    }

    fn lost(&mut self, now: Instant, why: String) {
        self.socket = None;
        self.failures += 1;
        let wait = Duration::from_secs(1 << self.failures.min(4));
        self.retry_at = Some(now + wait);
        self.error = Some(why);
    }

    /// Advances the connection and returns the messages that arrived.
    pub fn poll(&mut self, now: Instant) -> Vec<Value> {
        let mut messages = Vec::new();
        let Some(target) = self.target.clone() else {
            return messages;
        };

        if self.socket.is_none() {
            match &self.connecting {
                Some(pending) => match pending.try_recv() {
                    Ok(Ok(socket)) => {
                        self.socket = Some(socket);
                        self.connecting = None;
                        self.failures = 0;
                        self.last_ping = Some(now);
                    }
                    Ok(Err(why)) => {
                        self.connecting = None;
                        self.lost(now, why);
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.connecting = None;
                        self.lost(now, "The server cannot be reached.".into());
                    }
                },
                None if self.retry_at.map_or(true, |at| now >= at) => {
                    let (tx, rx) = channel();
                    self.connecting = Some(rx);
                    std::thread::spawn(move || {
                        let _ = tx.send(open(&target));
                    });
                }
                None => {}
            }
            return messages;
        }

        let mut failure = None;
        if let Some(socket) = &mut self.socket {
            if self.last_ping.map_or(true, |at| now - at >= PING_EVERY) {
                self.last_ping = Some(now);
                let _ = socket.write(Message::text(json!({ "type": "ping" }).to_string()));
            }
            loop {
                match socket.read() {
                    Ok(Message::Text(text)) => {
                        if let Ok(value) = serde_json::from_str::<Value>(text.as_str()) {
                            if value["type"] == "replaced" {
                                failure =
                                    Some("Another mixer connected with this account.".to_string());
                            }
                            messages.push(value);
                        }
                    }
                    Ok(Message::Close(_)) => {
                        failure = Some("The server closed the connection.".to_string());
                        break;
                    }
                    Ok(_) => {}
                    Err(tungstenite::Error::Io(e))
                        if e.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        break
                    }
                    Err(_) => {
                        failure = Some("The connection to the server was lost.".to_string());
                        break;
                    }
                }
            }
            match socket.flush() {
                Ok(()) => {}
                Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) if failure.is_none() => {
                    failure = Some("The connection to the server was lost.".to_string());
                }
                Err(_) => {}
            }
        }
        if let Some(why) = failure {
            // Replaced by another mixer: do not fight over the place.
            if why.starts_with("Another mixer") {
                self.target = None;
            }
            self.lost(now, why);
        }
        messages
    }
}

/// Connects (blocking) and switches the socket to non-blocking reads.
fn open(url: &str) -> Result<Socket, String> {
    let (socket, _) = tungstenite::connect(url).map_err(|e| match e {
        tungstenite::Error::Http(response) if response.status() == 401 => {
            "The server did not accept the sign-in.".to_string()
        }
        _ => "The server cannot be reached.".to_string(),
    })?;
    let tcp = match socket.get_ref() {
        MaybeTlsStream::Plain(tcp) => tcp,
        MaybeTlsStream::Rustls(tls) => tls.get_ref(),
        _ => return Err("Unsupported connection type.".into()),
    };
    tcp.set_nonblocking(true)
        .map_err(|e| format!("The connection could not be set up: {e}"))?;
    let _ = tcp.set_nodelay(true);
    Ok(socket)
}
