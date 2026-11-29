//! The mixer's connection to a Milkwood server: account and show planner data.
//!
//! All requests run on one worker thread, in order, so the UI never waits on
//! the network. The UI sends a [`Request`] and later finds [`Event`]s in the
//! queue. After every change to a show the worker reads the show back, so
//! the UI always displays what the server holds.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

/// The saved sign-in. Holds a token, never the password.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Account {
    pub server: String,
    pub token: String,
    /// Invitation links by invitation id. The server shows a link only once,
    /// so the mixer keeps the ones it created.
    #[serde(default)]
    pub links: HashMap<String, String>,
}

impl Account {
    fn path() -> Option<PathBuf> {
        // MILKWOOD_CONFIG_DIR moves the file, for tests and portable setups.
        let dir = match std::env::var_os("MILKWOOD_CONFIG_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => dirs::config_dir()?.join("milkwood"),
        };
        Some(dir.join("account.json"))
    }

    pub fn load() -> Option<Self> {
        let text = std::fs::read_to_string(Self::path()?).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path().context("no configuration folder on this system")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, serde_json::to_string_pretty(self)?)?;
        // The token is a credential: readable by the user only.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    pub fn forget() {
        if let Some(path) = Self::path() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Studio {
    pub name: String,
    pub plan: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Entitlements {
    pub max_concurrent_guests: u32,
}

/// A guest who has the guest studio open right now.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Presence {
    pub invite_id: String,
    pub session_id: String,
    pub guest_name: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct StudioInfo {
    pub studio: Studio,
    pub entitlements: Entitlements,
    pub guests_online: Vec<Presence>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Session {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub notes: String,
    pub starts_at: Option<i64>,
    pub ends_at: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Item {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub duration_s: i64,
    #[serde(default)]
    pub notes: String,
    pub invite_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Invite {
    pub id: String,
    pub guest_name: String,
    pub revoked: bool,
}

/// A show with its rundown and guests.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ShowDetail {
    pub session: Session,
    pub items: Vec<Item>,
    pub invites: Vec<Invite>,
}

pub enum Request {
    Login {
        server: String,
        email: String,
        password: String,
    },
    /// Connect with a studio API key instead of email and password.
    ConnectKey {
        server: String,
        key: String,
    },
    /// Use a saved sign-in.
    Resume(Account),
    Logout,
    /// Studio, plan and who is in the backstage.
    Presence,
    Show(String),
    CreateShow {
        title: String,
    },
    SaveShow(Session),
    DeleteShow(String),
    AddItem {
        session: String,
        item: Item,
    },
    SaveItem {
        session: String,
        item: Item,
    },
    DeleteItem {
        session: String,
        id: String,
    },
    OrderItems {
        session: String,
        ids: Vec<String>,
    },
    AddGuest {
        session: String,
        name: String,
    },
    RemoveGuest {
        session: String,
        id: String,
    },
    /// A fresh link for a guest; the old one stops working.
    NewLink {
        session: String,
        id: String,
    },
}

pub enum Event {
    Connected(Account, StudioInfo),
    /// Signed out, or the server no longer accepts the sign-in.
    Disconnected,
    Presence(StudioInfo),
    Shows(Vec<Session>),
    Show(ShowDetail),
    /// A show was created; the UI selects it.
    Created(String),
    Deleted(String),
    /// A new invitation link, to be copied for the host.
    Link {
        invite_id: String,
        url: String,
    },
    Error(String),
}

/// Handle to the worker thread.
pub struct Cloud {
    tx: Sender<Request>,
    rx: Receiver<Event>,
}

impl Cloud {
    /// Starts the worker. `wake` is called after every event, so the UI can
    /// repaint.
    pub fn start(wake: impl Fn() + Send + 'static) -> Self {
        let (tx, requests) = channel::<Request>();
        let (events, rx) = channel::<Event>();
        std::thread::Builder::new()
            .name("milkwood-cloud".into())
            .spawn(move || {
                let mut worker = Worker::new();
                for request in requests {
                    for event in worker.handle(request) {
                        if events.send(event).is_err() {
                            return;
                        }
                    }
                    wake();
                }
            })
            .expect("starting the cloud thread");
        Self { tx, rx }
    }

    pub fn send(&self, request: Request) {
        let _ = self.tx.send(request);
    }

    pub fn poll(&self) -> Option<Event> {
        self.rx.try_recv().ok()
    }
}

/// Turns what the user typed into a server address: adds the scheme and
/// drops a trailing slash. Plain `http` only for this machine.
pub fn normalize_server(input: &str) -> String {
    let input = input.trim().trim_end_matches('/');
    if input.contains("://") {
        return input.to_string();
    }
    let local = input.starts_with("localhost") || input.starts_with("127.0.0.1");
    format!("{}://{input}", if local { "http" } else { "https" })
}

/// A request the server refused, with its message for people.
#[derive(Debug)]
struct Refused {
    status: u16,
    message: String,
}

pub struct Worker {
    agent: ureq::Agent,
    account: Option<Account>,
}

impl Default for Worker {
    fn default() -> Self {
        Self::new()
    }
}

impl Worker {
    pub fn new() -> Self {
        Self {
            agent: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(10))
                .user_agent(concat!("milkwood/", env!("CARGO_PKG_VERSION")))
                .build(),
            account: None,
        }
    }

    fn call(
        &self,
        server: &str,
        token: Option<&str>,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Refused> {
        let mut request = self.agent.request(method, &format!("{server}{path}"));
        if let Some(token) = token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        let result = match body {
            Some(body) => request.send_json(body),
            None => request.call(),
        };
        match result {
            Ok(response) if response.status() == 204 => Ok(Value::Null),
            Ok(response) => response.into_json().map_err(|_| Refused {
                status: 0,
                message: "The server sent an answer the mixer does not understand.".into(),
            }),
            Err(ureq::Error::Status(status, response)) => {
                let body: Value = response.into_json().unwrap_or(Value::Null);
                let message = body["error"]["message"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("The server answered with status {status}."));
                Err(Refused { status, message })
            }
            Err(ureq::Error::Transport(_)) => Err(Refused {
                status: 0,
                message: format!("{server} cannot be reached."),
            }),
        }
    }

    /// A call with the current sign-in.
    fn api(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value, Refused> {
        let account = self.account.as_ref().ok_or(Refused {
            status: 401,
            message: "Not connected to a server.".into(),
        })?;
        self.call(&account.server, Some(&account.token), method, path, body)
    }

    fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Refused> {
        serde_json::from_value(value).map_err(|_| Refused {
            status: 0,
            message: "The server sent an answer the mixer does not understand.".into(),
        })
    }

    fn show(&self, id: &str) -> Result<Event, Refused> {
        let value = self.api("GET", &format!("/api/v1/sessions/{id}"), None)?;
        Ok(Event::Show(Self::parse(value)?))
    }

    fn shows(&self) -> Result<Event, Refused> {
        let mut value = self.api("GET", "/api/v1/sessions", None)?;
        Ok(Event::Shows(Self::parse(value["sessions"].take())?))
    }

    /// Remembers a link the server just created.
    fn keep_link(&mut self, reply: &Value) -> Option<Event> {
        let invite_id = reply["invite"]["id"].as_str()?.to_string();
        let url = reply["url"].as_str()?.to_string();
        if let Some(account) = &mut self.account {
            account.links.insert(invite_id.clone(), url.clone());
            let _ = account.save();
        }
        Some(Event::Link { invite_id, url })
    }

    fn connect(&mut self, account: Account) -> Result<Vec<Event>, Refused> {
        let info = self.call(
            &account.server,
            Some(&account.token),
            "GET",
            "/api/v1/studio",
            None,
        )?;
        let info: StudioInfo = Self::parse(info)?;
        self.account = Some(account.clone());
        let mut events = vec![Event::Connected(account, info)];
        events.push(self.shows()?);
        Ok(events)
    }

    fn item_body(item: &Item) -> Value {
        json!({
            "kind": item.kind,
            "title": item.title,
            "duration_s": item.duration_s,
            "notes": item.notes,
            "invite_id": item.invite_id,
        })
    }

    fn run(&mut self, request: Request) -> Result<Vec<Event>, Refused> {
        match request {
            Request::Login {
                server,
                email,
                password,
            } => {
                let server = normalize_server(&server);
                let device = format!("Mixer on {}", host_name());
                let body = json!({ "email": email, "password": password, "device": device });
                let reply = self.call(&server, None, "POST", "/api/v1/auth/login", Some(body))?;
                let token = reply["token"].as_str().unwrap_or_default().to_string();
                let account = Account {
                    server,
                    token,
                    links: HashMap::new(),
                };
                let events = self.connect(account.clone())?;
                if let Err(e) = account.save() {
                    return Ok(with_error(
                        events,
                        anyhow!("The sign-in was not saved: {e}"),
                    ));
                }
                Ok(events)
            }
            Request::ConnectKey { server, key } => {
                let account = Account {
                    server: normalize_server(&server),
                    token: key.trim().to_string(),
                    links: HashMap::new(),
                };
                let events = self.connect(account.clone())?;
                if let Err(e) = account.save() {
                    return Ok(with_error(
                        events,
                        anyhow!("The sign-in was not saved: {e}"),
                    ));
                }
                Ok(events)
            }
            Request::Resume(account) => self.connect(account),
            Request::Logout => {
                // Studio keys are not tokens; the server ignores them here.
                let _ = self.api("POST", "/api/v1/auth/logout", None);
                self.account = None;
                Account::forget();
                Ok(vec![Event::Disconnected])
            }
            Request::Presence => {
                let info = self.api("GET", "/api/v1/studio", None)?;
                Ok(vec![Event::Presence(Self::parse(info)?)])
            }
            Request::Show(id) => Ok(vec![self.show(&id)?]),
            Request::CreateShow { title } => {
                let body = json!({ "title": title });
                let reply = self.api("POST", "/api/v1/sessions", Some(body))?;
                let id = reply["session"]["id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                Ok(vec![
                    self.shows()?,
                    Event::Created(id.clone()),
                    self.show(&id)?,
                ])
            }
            Request::SaveShow(session) => {
                let body = json!({
                    "title": session.title,
                    "notes": session.notes,
                    "starts_at": session.starts_at,
                    "ends_at": session.ends_at,
                });
                let path = format!("/api/v1/sessions/{}", session.id);
                self.api("PUT", &path, Some(body))?;
                Ok(vec![self.shows()?, self.show(&session.id)?])
            }
            Request::DeleteShow(id) => {
                self.api("DELETE", &format!("/api/v1/sessions/{id}"), None)?;
                Ok(vec![Event::Deleted(id), self.shows()?])
            }
            Request::AddItem { session, item } => {
                let path = format!("/api/v1/sessions/{session}/items");
                self.api("POST", &path, Some(Self::item_body(&item)))?;
                Ok(vec![self.show(&session)?])
            }
            Request::SaveItem { session, item } => {
                let path = format!("/api/v1/items/{}", item.id);
                self.api("PUT", &path, Some(Self::item_body(&item)))?;
                Ok(vec![self.show(&session)?])
            }
            Request::DeleteItem { session, id } => {
                self.api("DELETE", &format!("/api/v1/items/{id}"), None)?;
                Ok(vec![self.show(&session)?])
            }
            Request::OrderItems { session, ids } => {
                let path = format!("/api/v1/sessions/{session}/items/order");
                self.api("PUT", &path, Some(json!({ "ids": ids })))?;
                Ok(vec![self.show(&session)?])
            }
            Request::AddGuest { session, name } => {
                let path = format!("/api/v1/sessions/{session}/invites");
                let reply = self.api("POST", &path, Some(json!({ "guest_name": name })))?;
                let mut events: Vec<Event> = self.keep_link(&reply).into_iter().collect();
                events.push(self.show(&session)?);
                Ok(events)
            }
            Request::RemoveGuest { session, id } => {
                self.api("DELETE", &format!("/api/v1/invites/{id}"), None)?;
                if let Some(account) = &mut self.account {
                    account.links.remove(&id);
                    let _ = account.save();
                }
                Ok(vec![self.show(&session)?])
            }
            Request::NewLink { session, id } => {
                let reply = self.api("POST", &format!("/api/v1/invites/{id}/link"), None)?;
                let mut events: Vec<Event> = self.keep_link(&reply).into_iter().collect();
                events.push(self.show(&session)?);
                Ok(events)
            }
        }
    }

    pub fn handle(&mut self, request: Request) -> Vec<Event> {
        let background = matches!(request, Request::Presence);
        let resume = matches!(request, Request::Resume(_));
        match self.run(request) {
            Ok(events) => events,
            // The sign-in no longer works: back to the sign-in form.
            Err(refused) if refused.status == 401 && (self.account.is_some() || resume) => {
                self.account = None;
                Account::forget();
                vec![
                    Event::Disconnected,
                    Event::Error("Your sign-in has expired. Sign in again.".into()),
                ]
            }
            // A failed background poll is not worth a message every time.
            Err(refused) if background && refused.status == 0 => Vec::new(),
            Err(refused) => vec![Event::Error(refused.message)],
        }
    }
}

fn with_error(mut events: Vec<Event>, error: anyhow::Error) -> Vec<Event> {
    events.push(Event::Error(error.to_string()));
    events
}

fn host_name() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "this computer".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_addresses_are_completed() {
        assert_eq!(
            normalize_server(" studio.example.com/ "),
            "https://studio.example.com"
        );
        assert_eq!(normalize_server("localhost:8080"), "http://localhost:8080");
        assert_eq!(
            normalize_server("http://10.0.0.5:8080"),
            "http://10.0.0.5:8080"
        );
    }
}

