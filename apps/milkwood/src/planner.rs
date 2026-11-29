//! The show planner: sign-in, shows, rundown, guests and backstage. All of
//! its data lives on the server; this view reads and writes it through
//! [`crate::cloud`].

use crate::cloud::{
    Account, Cloud, Event, Invite, Item, Presence, Request, Session, ShowDetail, StudioInfo,
};
use crate::theme::*;
use chrono::TimeZone;
use eframe::egui::{self, RichText};
use std::time::{Duration, Instant};

/// How often the backstage is refreshed.
const PRESENCE_EVERY: Duration = Duration::from_secs(3);

const KINDS: [(&str, &str); 8] = [
    ("talk", "Talk"),
    ("interview", "Interview"),
    ("music", "Music"),
    ("jingle", "Jingle"),
    ("news", "News"),
    ("ad", "Ad"),
    ("break", "Break"),
    ("other", "Other"),
];

fn kind_label(kind: &str) -> &'static str {
    KINDS
        .iter()
        .find(|(id, _)| *id == kind)
        .map_or("Other", |(_, label)| label)
}

#[derive(Default)]
struct LoginForm {
    server: String,
    email: String,
    password: String,
    key: String,
    use_key: bool,
    busy: bool,
}

/// A rundown row: what the server holds and what is being typed.
struct Row {
    saved: Item,
    edit: Item,
    duration: String,
}

impl Row {
    fn new(item: Item) -> Self {
        Self {
            duration: format_duration(item.duration_s),
            edit: item.clone(),
            saved: item,
        }
    }
}

/// The show being edited.
struct Editor {
    saved: Session,
    title: String,
    notes: String,
    start: String,
    minutes: String,
    rows: Vec<Row>,
    invites: Vec<Invite>,
    new_guest: String,
    confirm_delete: bool,
}

impl Editor {
    fn new(show: ShowDetail) -> Self {
        let mut editor = Self {
            saved: Session::default(),
            title: String::new(),
            notes: String::new(),
            start: String::new(),
            minutes: String::new(),
            rows: Vec::new(),
            invites: Vec::new(),
            new_guest: String::new(),
            confirm_delete: false,
        };
        editor.load_session(show.session);
        editor.rows = show.items.into_iter().map(Row::new).collect();
        editor.invites = show.invites;
        editor
    }

    fn load_session(&mut self, session: Session) {
        self.title = session.title.clone();
        self.notes = session.notes.clone();
        self.start = session.starts_at.map(format_time).unwrap_or_default();
        self.minutes = match (session.starts_at, session.ends_at) {
            (Some(start), Some(end)) => ((end - start) / 60).to_string(),
            _ => String::new(),
        };
        self.saved = session;
        // Times are edited to the minute: compare against what the form can say.
        if let Some(shown) = self.session_from_form() {
            self.saved = shown;
        }
    }

    /// Takes the server's state, but keeps text that is still being typed.
    fn refresh(&mut self, show: ShowDetail) {
        if self.session_from_form().as_ref() == Some(&self.saved) {
            self.load_session(show.session);
        } else {
            self.saved = show.session;
        }
        let mut old = std::mem::take(&mut self.rows);
        self.rows = show
            .items
            .into_iter()
            .map(
                |item| match old.iter().position(|r| r.saved.id == item.id) {
                    Some(i) if old[i].edit != old[i].saved => {
                        let mut row = old.swap_remove(i);
                        row.saved = item;
                        row
                    }
                    _ => Row::new(item),
                },
            )
            .collect();
        self.invites = show.invites;
    }

    /// The session as the form describes it, or `None` if the form has an
    /// error (see [`Editor::form_error`]).
    fn session_from_form(&self) -> Option<Session> {
        let starts_at = match self.start.trim() {
            "" => None,
            text => Some(parse_time(text)?),
        };
        let ends_at = match (starts_at, self.minutes.trim()) {
            (Some(start), text) if !text.is_empty() => {
                let minutes: i64 = text.parse().ok().filter(|m| (1..=1440).contains(m))?;
                Some(start + minutes * 60)
            }
            _ => None,
        };
        Some(Session {
            id: self.saved.id.clone(),
            title: self.title.trim().to_string(),
            notes: self.notes.clone(),
            starts_at,
            ends_at,
        })
    }

    fn form_error(&self) -> Option<&'static str> {
        if self.title.trim().is_empty() {
            Some("The show needs a title.")
        } else if !self.start.trim().is_empty() && parse_time(self.start.trim()).is_none() {
            Some("Write the start like 2026-12-01 20:00.")
        } else if self.session_from_form().is_none() {
            Some("The length is a number of minutes, up to 1440.")
        } else {
            None
        }
    }
}

/// What the planner needs to know about the guest connections.
pub struct RemoteView {
    pub status: milkwood_remote::Status,
    /// The mixer channel each guest slot is on.
    pub channels: [Option<usize>; milkwood_remote::SLOTS],
}

pub enum PlannerAction {
    /// Put the guest in this slot on a mixer channel.
    ToChannel { slot: usize, name: String },
}

pub struct Planner {
    cloud: Cloud,
    account: Option<Account>,
    info: StudioInfo,
    login: LoginForm,
    shows: Vec<Session>,
    selected: Option<String>,
    editor: Option<Editor>,
    message: Option<(String, bool)>,
    last_presence: Instant,
}

impl Planner {
    pub fn new(ctx: &egui::Context) -> Self {
        let wake = ctx.clone();
        let cloud = Cloud::start(move || wake.request_repaint());
        let mut login = LoginForm::default();
        if let Some(account) = Account::load() {
            login.server = account.server.clone();
            login.busy = true;
            cloud.send(Request::Resume(account));
        }
        Self {
            cloud,
            account: None,
            info: StudioInfo::default(),
            login,
            shows: Vec::new(),
            selected: None,
            editor: None,
            message: None,
            last_presence: Instant::now(),
        }
    }

    pub fn connected(&self) -> bool {
        self.account.is_some()
    }

    /// Server address and token of the sign-in.
    pub fn account(&self) -> Option<(String, String)> {
        self.account
            .as_ref()
            .map(|a| (a.server.clone(), a.token.clone()))
    }

    /// Guests in the backstage, across all shows.
    pub fn guests_waiting(&self) -> usize {
        self.info.guests_online.len()
    }

    fn say(&mut self, text: impl Into<String>) {
        self.message = Some((text.into(), false));
    }

    /// Takes in what the worker reported. Runs every frame, also while the
    /// mixer view is shown, so the backstage count stays current.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Some(event) = self.cloud.poll() {
            match event {
                Event::Connected(account, info) => {
                    self.login = LoginForm {
                        server: account.server.clone(),
                        ..LoginForm::default()
                    };
                    self.account = Some(account);
                    self.info = info;
                    self.message = None;
                }
                Event::Disconnected => {
                    self.account = None;
                    self.info = StudioInfo::default();
                    self.shows.clear();
                    self.selected = None;
                    self.editor = None;
                    self.login.busy = false;
                }
                Event::Presence(info) => self.info = info,
                Event::Shows(shows) => {
                    self.shows = shows;
                    if self.selected.is_none() {
                        if let Some(first) = self.shows.first() {
                            self.select(first.id.clone());
                        }
                    }
                }
                Event::Show(show) => {
                    if self.selected.as_deref() == Some(&show.session.id) {
                        match &mut self.editor {
                            Some(editor) if editor.saved.id == show.session.id => {
                                editor.refresh(show)
                            }
                            _ => self.editor = Some(Editor::new(show)),
                        }
                    }
                }
                Event::Created(id) => {
                    self.selected = Some(id);
                    self.editor = None;
                }
                Event::Deleted(id) => {
                    if self.selected.as_deref() == Some(&id) {
                        self.selected = None;
                        self.editor = None;
                    }
                }
                Event::Link { invite_id, url } => {
                    ctx.copy_text(url.clone());
                    if let Some(account) = &mut self.account {
                        account.links.insert(invite_id, url);
                    }
                    self.say("The invitation link is in the clipboard. Send it to your guest.");
                }
                Event::Error(text) => {
                    self.login.busy = false;
                    self.message = Some((text, true));
                }
            }
        }
        if self.connected() && self.last_presence.elapsed() >= PRESENCE_EVERY {
            self.last_presence = Instant::now();
            self.cloud.send(Request::Presence);
        }
    }

    fn select(&mut self, id: String) {
        self.cloud.send(Request::Show(id.clone()));
        self.selected = Some(id);
        self.editor = None;
    }

    pub fn ui(&mut self, ctx: &egui::Context, remote: &RemoteView) -> Option<PlannerAction> {
        if !self.connected() {
            egui::CentralPanel::default()
                .frame(egui::Frame::none().fill(GROUND).inner_margin(12.0))
                .show(ctx, |ui| self.sign_in(ui));
            return None;
        }
        let mut action = None;
        egui::SidePanel::left("shows")
            .exact_width(260.0)
            .frame(egui::Frame::none().fill(SURFACE).inner_margin(14.0))
            .show(ctx, |ui| self.show_list(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(GROUND).inner_margin(16.0))
            .show(ctx, |ui| {
                self.message_line(ui);
                if !remote.status.online {
                    let text = remote.status.error.as_deref().unwrap_or("Connecting");
                    ui.colored_label(
                        ATTENTION,
                        format!("Guests cannot connect right now. {text}"),
                    );
                    ui.add_space(8.0);
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| action = self.show_editor(ui, remote));
            });
        action
    }

    fn message_line(&mut self, ui: &mut egui::Ui) {
        let mut dismiss = false;
        if let Some((text, is_error)) = &self.message {
            ui.horizontal(|ui| {
                ui.colored_label(if *is_error { FAULT } else { LIVE }, text);
                dismiss = ui.small_button("Dismiss").clicked();
            });
            ui.add_space(8.0);
        }
        if dismiss {
            self.message = None;
        }
    }

    fn sign_in(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(60.0);
            ui.set_max_width(360.0);
            ui.heading("Connect to your studio account");
            ui.label(
                RichText::new(
                    "The planner keeps shows, rundowns and guest invitations on a Milkwood server.",
                )
                .color(INK_MUTED),
            );
            ui.add_space(16.0);

            let field = |ui: &mut egui::Ui, label: &str, value: &mut String, secret: bool| {
                ui.label(RichText::new(label).color(INK_MUTED));
                let edit = egui::TextEdit::singleline(value)
                    .password(secret)
                    .desired_width(f32::INFINITY);
                let response = ui.add(edit);
                ui.add_space(8.0);
                response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
            };
            let form = &mut self.login;
            let mut submit = false;
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                submit |= field(ui, "Server address", &mut form.server, false);
                if form.use_key {
                    submit |= field(ui, "Studio key", &mut form.key, true);
                } else {
                    submit |= field(ui, "Email", &mut form.email, false);
                    submit |= field(ui, "Password", &mut form.password, true);
                }
            });
            let ready = !form.server.trim().is_empty()
                && if form.use_key {
                    !form.key.trim().is_empty()
                } else {
                    !form.email.trim().is_empty() && !form.password.is_empty()
                };
            let label = if form.busy { "Connecting" } else { "Connect" };
            let button = egui::Button::new(RichText::new(label).strong().color(GROUND))
                .fill(ACCENT)
                .min_size(egui::vec2(360.0, 36.0));
            submit |= ui.add_enabled(ready && !form.busy, button).clicked();
            if submit && ready && !form.busy {
                form.busy = true;
                let request = if form.use_key {
                    Request::ConnectKey {
                        server: form.server.clone(),
                        key: std::mem::take(&mut form.key),
                    }
                } else {
                    Request::Login {
                        server: form.server.clone(),
                        email: form.email.clone(),
                        // The password leaves the form as soon as it is sent.
                        password: std::mem::take(&mut form.password),
                    }
                };
                self.message = None;
                self.cloud.send(request);
            }
            ui.add_space(8.0);
            let other = if self.login.use_key {
                "Sign in with email and password"
            } else {
                "Use a studio key instead"
            };
            if ui.link(other).clicked() {
                self.login.use_key = !self.login.use_key;
            }
            if let Some((text, is_error)) = &self.message {
                ui.add_space(12.0);
                ui.colored_label(if *is_error { FAULT } else { LIVE }, text);
            }
        });
    }

    fn show_list(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Shows").strong());
        ui.add_space(6.0);
        if ui
            .add_sized([232.0, 30.0], egui::Button::new("New show"))
            .clicked()
        {
            self.cloud.send(Request::CreateShow {
                title: "Untitled show".into(),
            });
        }
        ui.add_space(8.0);

        let mut pick = None;
        egui::TopBottomPanel::bottom("account")
            .frame(egui::Frame::none())
            .show_inside(ui, |ui| {
                ui.separator();
                ui.label(RichText::new(&self.info.studio.name).strong());
                let server = self.account.as_ref().map_or("", |a| a.server.as_str());
                ui.label(RichText::new(server).color(INK_MUTED).small());
                ui.label(
                    RichText::new(format!(
                        "Plan {}, up to {} guests at once",
                        self.info.studio.plan.replace('_', " "),
                        self.info.entitlements.max_concurrent_guests
                    ))
                    .color(INK_MUTED)
                    .small(),
                );
                if ui.button("Sign out").clicked() {
                    self.cloud.send(Request::Logout);
                }
            });
        egui::ScrollArea::vertical().show(ui, |ui| {
            if self.shows.is_empty() {
                ui.label(RichText::new("No shows yet.").color(INK_MUTED));
            }
            for show in &self.shows {
                let selected = self.selected.as_deref() == Some(&show.id);
                let waiting = self
                    .info
                    .guests_online
                    .iter()
                    .filter(|g| g.session_id == show.id)
                    .count();
                let when = show
                    .starts_at
                    .map(format_time)
                    .unwrap_or_else(|| "No date".into());
                let mut text = format!("{}\n{when}", show.title);
                if waiting > 0 {
                    text += &format!(", {waiting} in the backstage");
                }
                let button = egui::SelectableLabel::new(selected, text);
                let wide = egui::Layout::top_down_justified(egui::Align::Min);
                let clicked = ui
                    .allocate_ui_with_layout(egui::vec2(232.0, 44.0), wide, |ui| ui.add(button))
                    .inner
                    .clicked();
                if clicked && !selected {
                    pick = Some(show.id.clone());
                }
            }
        });
        if let Some(id) = pick {
            self.select(id);
        }
    }

    fn show_editor(&mut self, ui: &mut egui::Ui, remote: &RemoteView) -> Option<PlannerAction> {
        let mut action = None;
        let Some(editor) = &mut self.editor else {
            let text = if self.selected.is_some() {
                "Loading the show"
            } else {
                "Create a show to plan its rundown and invite guests."
            };
            ui.label(RichText::new(text).color(INK_MUTED));
            return None;
        };
        let cloud = &self.cloud;
        let session_id = editor.saved.id.clone();
        ui.set_max_width(900.0);

        // ---- Show ----------------------------------------------------------
        ui.add(
            egui::TextEdit::singleline(&mut editor.title)
                .font(egui::TextStyle::Heading)
                .desired_width(520.0),
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Start").color(INK_MUTED));
            ui.add(
                egui::TextEdit::singleline(&mut editor.start)
                    .hint_text("2026-12-01 20:00")
                    .desired_width(150.0),
            );
            ui.label(RichText::new("Length in minutes").color(INK_MUTED));
            ui.add(egui::TextEdit::singleline(&mut editor.minutes).desired_width(50.0));
        });
        ui.label(
            RichText::new(
                "With a start and length, guest links open 15 minutes before and close 30 minutes after the show.",
            )
            .color(INK_MUTED)
            .small(),
        );
        ui.add_space(6.0);
        ui.add(
            egui::TextEdit::multiline(&mut editor.notes)
                .hint_text("Notes for the show")
                .desired_rows(3)
                .desired_width(520.0),
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let error = editor.form_error();
            let changed = editor.session_from_form().as_ref() != Some(&editor.saved);
            let save = egui::Button::new("Save show");
            if ui.add_enabled(changed && error.is_none(), save).clicked() {
                if let Some(session) = editor.session_from_form() {
                    cloud.send(Request::SaveShow(session));
                }
            }
            if let Some(error) = error {
                ui.colored_label(ATTENTION, error);
            } else if changed {
                ui.label(RichText::new("Not saved yet").color(ATTENTION));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if editor.confirm_delete {
                    if ui.button("Keep it").clicked() {
                        editor.confirm_delete = false;
                    }
                    let delete = egui::Button::new(
                        RichText::new("Delete show and guest links").color(GROUND),
                    )
                    .fill(FAULT);
                    if ui.add(delete).clicked() {
                        cloud.send(Request::DeleteShow(session_id.clone()));
                    }
                } else if ui.button("Delete show").clicked() {
                    editor.confirm_delete = true;
                }
            });
        });

        // ---- Guests and backstage -----------------------------------------
        ui.add_space(20.0);
        ui.label(RichText::new("Guests and backstage").strong());
        ui.label(
            RichText::new(
                "Each guest gets a personal link to the guest studio. Guests who opened it connect and wait in the backstage until you put them on a channel.",
            )
            .color(INK_MUTED)
            .small(),
        );
        ui.add_space(6.0);
        let links = self.account.as_ref().map(|a| &a.links);
        let online: &[Presence] = &self.info.guests_online;
        let mut copied = false;
        for invite in editor.invites.iter().filter(|i| !i.revoked) {
            let here = online.iter().any(|g| g.invite_id == invite.id);
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().circle_filled(
                    rect.center(),
                    5.0,
                    if here { LIVE } else { LINE_STRONG },
                );
                let cell = egui::Layout::left_to_right(egui::Align::Center);
                ui.allocate_ui_with_layout(egui::vec2(200.0, 20.0), cell, |ui| {
                    ui.set_min_width(200.0);
                    ui.add(egui::Label::new(RichText::new(&invite.guest_name).strong()).truncate());
                });
                let slot = remote
                    .status
                    .slots
                    .iter()
                    .position(|g| g.as_ref().is_some_and(|g| g.invite_id == invite.id));
                let guest = slot.and_then(|s| remote.status.slots[s].as_ref());
                let (state, color) = match guest {
                    Some(g) if g.connected && g.muted => ("Connected, muted", ATTENTION),
                    Some(g) if g.connected => ("Connected", LIVE),
                    Some(_) => ("Connecting", ATTENTION),
                    None if here => ("In the backstage", LIVE),
                    None => ("Not here yet", INK_MUTED),
                };
                ui.allocate_ui_with_layout(egui::vec2(130.0, 20.0), cell, |ui| {
                    ui.set_min_width(130.0);
                    ui.label(RichText::new(state).color(color));
                });
                if let (Some(slot), Some(g)) = (slot, guest.filter(|g| g.connected)) {
                    match remote.channels[slot] {
                        Some(channel) => {
                            ui.label(
                                RichText::new(format!("On channel {}", channel + 1))
                                    .color(INK_MUTED),
                            );
                        }
                        None => {
                            if ui
                                .button("Put on a channel")
                                .on_hover_text("Adds a mixer channel for this guest, fader down.")
                                .clicked()
                            {
                                action = Some(PlannerAction::ToChannel {
                                    slot,
                                    name: g.name.clone(),
                                });
                            }
                        }
                    }
                }
                match links.and_then(|l| l.get(&invite.id)) {
                    Some(url) => {
                        if ui.button("Copy link").clicked() {
                            ui.ctx().copy_text(url.clone());
                            copied = true;
                        }
                    }
                    None => {
                        ui.label(
                            RichText::new("Link made on another device")
                                .color(INK_MUTED)
                                .small(),
                        );
                    }
                }
                if ui
                    .button("New link")
                    .on_hover_text("Makes a fresh link. The old one stops working.")
                    .clicked()
                {
                    cloud.send(Request::NewLink {
                        session: session_id.clone(),
                        id: invite.id.clone(),
                    });
                }
                if ui.button("Remove").clicked() {
                    cloud.send(Request::RemoveGuest {
                        session: session_id.clone(),
                        id: invite.id.clone(),
                    });
                }
            });
        }
        ui.horizontal(|ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut editor.new_guest)
                    .hint_text("Guest's name")
                    .desired_width(210.0),
            );
            let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let ready = !editor.new_guest.trim().is_empty();
            if (ui.add_enabled(ready, egui::Button::new("Invite")).clicked() || enter) && ready {
                cloud.send(Request::AddGuest {
                    session: session_id.clone(),
                    name: std::mem::take(&mut editor.new_guest).trim().to_string(),
                });
            }
        });

        // ---- Rundown -------------------------------------------------------
        ui.add_space(20.0);
        let total: i64 = editor.rows.iter().map(|r| r.edit.duration_s).sum();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Rundown").strong());
            ui.label(RichText::new(format!("{} planned", format_duration(total))).color(INK_MUTED));
            if let (Some(start), Some(end)) = (editor.saved.starts_at, editor.saved.ends_at) {
                let slack = end - start - total;
                if slack < 0 {
                    ui.colored_label(ATTENTION, format!("{} over", format_duration(-slack)));
                } else {
                    ui.label(
                        RichText::new(format!("{} open", format_duration(slack))).color(INK_MUTED),
                    );
                }
            }
        });
        ui.add_space(6.0);

        let guests: Vec<(String, String)> = editor
            .invites
            .iter()
            .filter(|i| !i.revoked)
            .map(|i| (i.id.clone(), i.guest_name.clone()))
            .collect();
        let count = editor.rows.len();
        let mut clock = editor.saved.starts_at;
        let mut swap = None;
        for (index, row) in editor.rows.iter_mut().enumerate() {
            let mut commit = false;
            ui.push_id(&row.saved.id, |ui| {
                ui.horizontal(|ui| {
                    let at = match clock {
                        Some(t) => format_clock(t),
                        None => format!("{}", index + 1),
                    };
                    ui.add_sized(
                        [64.0, 20.0],
                        egui::Label::new(RichText::new(at).monospace().color(INK_MUTED)),
                    );
                    egui::ComboBox::from_id_salt("kind")
                        .width(96.0)
                        .selected_text(kind_label(&row.edit.kind))
                        .show_ui(ui, |ui| {
                            for (id, label) in KINDS {
                                commit |= ui
                                    .selectable_value(&mut row.edit.kind, id.to_string(), label)
                                    .changed();
                            }
                        });
                    let title = ui.add(
                        egui::TextEdit::singleline(&mut row.edit.title)
                            .hint_text("Title")
                            .desired_width(260.0),
                    );
                    commit |= title.lost_focus();
                    let duration = ui
                        .add(egui::TextEdit::singleline(&mut row.duration).desired_width(52.0))
                        .on_hover_text("Length as minutes:seconds");
                    if duration.lost_focus() {
                        match parse_duration(&row.duration) {
                            Some(seconds) => row.edit.duration_s = seconds,
                            None => row.duration = format_duration(row.edit.duration_s),
                        }
                        commit = true;
                    }
                    let guest_name = row
                        .edit
                        .invite_id
                        .as_ref()
                        .and_then(|id| guests.iter().find(|(g, _)| g == id))
                        .map_or("No guest", |(_, name)| name.as_str());
                    egui::ComboBox::from_id_salt("guest")
                        .width(130.0)
                        .selected_text(guest_name)
                        .show_ui(ui, |ui| {
                            commit |= ui
                                .selectable_value(&mut row.edit.invite_id, None, "No guest")
                                .changed();
                            for (id, name) in &guests {
                                commit |= ui
                                    .selectable_value(
                                        &mut row.edit.invite_id,
                                        Some(id.clone()),
                                        name,
                                    )
                                    .changed();
                            }
                        });
                    if ui.add_enabled(index > 0, egui::Button::new("Up")).clicked() {
                        swap = Some((index, index - 1));
                    }
                    if ui
                        .add_enabled(index + 1 < count, egui::Button::new("Down"))
                        .clicked()
                    {
                        swap = Some((index, index + 1));
                    }
                    if ui.button("Remove").clicked() {
                        cloud.send(Request::DeleteItem {
                            session: session_id.clone(),
                            id: row.saved.id.clone(),
                        });
                    }
                });
            });
            if commit && row.edit != row.saved && !row.edit.title.trim().is_empty() {
                cloud.send(Request::SaveItem {
                    session: session_id.clone(),
                    item: row.edit.clone(),
                });
            }
            clock = clock.map(|t| t + row.edit.duration_s);
        }
        if let Some((a, b)) = swap {
            editor.rows.swap(a, b);
            cloud.send(Request::OrderItems {
                session: session_id.clone(),
                ids: editor.rows.iter().map(|r| r.saved.id.clone()).collect(),
            });
        }
        if editor.rows.is_empty() {
            ui.label(RichText::new("Nothing planned yet.").color(INK_MUTED));
        }
        ui.add_space(4.0);
        if ui.button("Add item").clicked() {
            cloud.send(Request::AddItem {
                session: session_id,
                item: Item {
                    kind: "talk".into(),
                    title: "New item".into(),
                    duration_s: 180,
                    ..Item::default()
                },
            });
        }

        if copied {
            self.say("The invitation link is in the clipboard.");
        }
        action
    }
}

/// `m:ss`, or `h:mm:ss` from an hour on.
pub fn format_duration(seconds: i64) -> String {
    let s = seconds.max(0);
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Reads `m:ss`, `h:mm:ss` or plain minutes.
pub fn parse_duration(text: &str) -> Option<i64> {
    let parts: Vec<i64> = text
        .trim()
        .split(':')
        .map(|p| p.trim().parse::<i64>().ok().filter(|n| *n >= 0))
        .collect::<Option<_>>()?;
    let seconds = match parts[..] {
        [m] => m * 60,
        [m, s] if s < 60 => m * 60 + s,
        [h, m, s] if m < 60 && s < 60 => h * 3600 + m * 60 + s,
        _ => return None,
    };
    (seconds <= 86_400).then_some(seconds)
}

const TIME_FORMAT: &str = "%Y-%m-%d %H:%M";

fn format_time(unix: i64) -> String {
    match chrono::Local.timestamp_opt(unix, 0).single() {
        Some(time) => time.format(TIME_FORMAT).to_string(),
        None => String::new(),
    }
}

fn format_clock(unix: i64) -> String {
    match chrono::Local.timestamp_opt(unix, 0).single() {
        Some(time) => time.format("%H:%M:%S").to_string(),
        None => String::new(),
    }
}

/// Local time `YYYY-MM-DD HH:MM` to Unix seconds.
fn parse_time(text: &str) -> Option<i64> {
    let naive = chrono::NaiveDateTime::parse_from_str(text, TIME_FORMAT).ok()?;
    Some(
        chrono::Local
            .from_local_datetime(&naive)
            .earliest()?
            .timestamp(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_and_print() {
        assert_eq!(parse_duration("3"), Some(180));
        assert_eq!(parse_duration("1:30"), Some(90));
        assert_eq!(parse_duration("1:02:03"), Some(3723));
        assert_eq!(parse_duration("1:75"), None);
        assert_eq!(parse_duration("soon"), None);
        assert_eq!(format_duration(90), "1:30");
        assert_eq!(format_duration(3723), "1:02:03");
    }

    #[test]
    fn times_survive_a_round_trip() {
        let unix = parse_time("2026-12-01 20:00").unwrap();
        assert_eq!(format_time(unix), "2026-12-01 20:00");
        assert_eq!(parse_time("tomorrow"), None);
    }

    #[test]
    fn typing_is_kept_when_the_server_state_arrives() {
        let item = |title: &str| Item {
            id: "itm_1".into(),
            kind: "talk".into(),
            title: title.into(),
            ..Item::default()
        };
        let show = |title: &str| ShowDetail {
            session: Session {
                id: "ses_1".into(),
                title: "Show".into(),
                ..Session::default()
            },
            items: vec![item(title)],
            invites: Vec::new(),
        };
        let mut editor = Editor::new(show("Opener"));
        // Untouched rows follow the server.
        editor.refresh(show("Cold open"));
        assert_eq!(editor.rows[0].edit.title, "Cold open");
        // A row being typed in is left alone.
        editor.rows[0].edit.title = "Cold open with".into();
        editor.refresh(show("Cold open"));
        assert_eq!(editor.rows[0].edit.title, "Cold open with");
    }
}
