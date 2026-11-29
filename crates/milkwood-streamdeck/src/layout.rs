//! What each key of a Stream Deck does and shows. No hardware in here, so
//! all of it can be tested.
//!
//! The layout adapts to the size of the deck. One page holds as many
//! channels as the deck has columns:
//!
//! ```text
//! 5 x 3 (Stream Deck, MK.2)                3 x 2 (Mini)   8 x 4 (XL)
//! [Mute 1][Mute 2] ... [Mute 5]            [Mute 1..3]    [Mute 1..8]
//! [PFL 1 ][PFL 2 ] ... [PFL 5 ]            [<][>][Rec]    [PFL 1..8]
//! [  <   ][  >   ][Player A][Player B][ Rec ]                        [        ]
//!                                                         [<][>][A][B]..[Rec]
//! ```
//!
//! Dials (Stream Deck +) are faders: turning moves the channel's level,
//! pressing mutes.

/// One channel as the deck sees it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Channel {
    pub name: String,
    pub muted: bool,
    pub pfl: bool,
    /// Fader position in dB, for the dials.
    pub fader_db: f32,
}

/// The mixer state the deck displays. The app replaces it every frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Surface {
    pub channels: Vec<Channel>,
    pub players: Vec<PlayerState>,
    pub recording: bool,
}

/// A file player as the deck sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlayerState {
    pub loaded: bool,
    pub playing: bool,
    /// Whole seconds left, if the file's length is known.
    pub remaining: Option<u32>,
}

/// What pressing a key means on the current page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Mute(usize),
    Pfl(usize),
    /// Play or pause a file player.
    Player(usize),
    Record,
    PreviousPage,
    NextPage,
    Nothing,
}

/// Something the user did on the deck, for the mixer to carry out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    ToggleMute(usize),
    TogglePfl(usize),
    ToggleRecord,
    TogglePlayer(usize),
    /// Move a channel's fader by this many dB.
    Fader(usize, f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    /// Nothing assigned, or a navigation key.
    Idle,
    /// A channel that is open.
    Live,
    /// A muted channel, or recording in progress.
    Alert,
    /// Pre-fader listening is on.
    Listen,
}

/// What a key shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    pub title: String,
    pub detail: String,
    pub tone: Tone,
}

impl Face {
    fn new(title: impl Into<String>, detail: impl Into<String>, tone: Tone) -> Self {
        Self {
            title: title.into(),
            detail: detail.into(),
            tone,
        }
    }

    pub fn blank() -> Self {
        Self::new("", "", Tone::Idle)
    }
}

/// dB per step of a dial.
pub const DIAL_STEP_DB: f32 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub columns: usize,
    pub rows: usize,
}

impl Layout {
    pub fn new(columns: usize, rows: usize) -> Self {
        Self {
            columns: columns.max(1),
            rows: rows.max(1),
        }
    }

    pub fn keys(&self) -> usize {
        self.columns * self.rows
    }

    /// Pages needed for this many channels, at least one.
    pub fn pages(&self, channels: usize) -> usize {
        channels.div_ceil(self.columns).max(1)
    }

    /// The channel in a column of a page.
    fn channel(&self, page: usize, column: usize) -> usize {
        page * self.columns + column
    }

    /// The function of a key (numbered from the top left) on a page. A deck
    /// with a single row has no room for anything but mute keys.
    pub fn action(&self, key: usize, page: usize) -> Action {
        if key >= self.keys() {
            return Action::Nothing;
        }
        let (row, column) = (key / self.columns, key % self.columns);
        let channel = self.channel(page, column);
        let last = self.rows - 1;
        if self.rows >= 2 && row == last {
            return match column {
                0 => Action::PreviousPage,
                1 => Action::NextPage,
                c if c == self.columns - 1 => Action::Record,
                // Between the page keys and Record: the players.
                c => Action::Player(c - 2),
            };
        }
        match row {
            0 => Action::Mute(channel),
            1 => Action::Pfl(channel),
            _ => Action::Nothing,
        }
    }

    /// What a key shows for the given mixer state.
    pub fn face(&self, key: usize, page: usize, surface: &Surface) -> Face {
        let pages = self.pages(surface.channels.len());
        match self.action(key, page) {
            Action::Mute(ch) => match surface.channels.get(ch) {
                Some(c) if c.muted => Face::new(&c.name, "Muted", Tone::Alert),
                Some(c) => Face::new(&c.name, "On", Tone::Live),
                None => Face::blank(),
            },
            Action::Pfl(ch) => match surface.channels.get(ch) {
                Some(c) if c.pfl => Face::new("PFL", &c.name, Tone::Listen),
                Some(c) => Face::new("PFL", &c.name, Tone::Idle),
                None => Face::blank(),
            },
            Action::Player(index) => match surface.players.get(index) {
                Some(player) => {
                    let name = format!("Player {}", (b'A' + index as u8) as char);
                    let left = player
                        .remaining
                        .map(|s| format!("-{}:{:02}", s / 60, s % 60));
                    match (player.loaded, player.playing) {
                        (false, _) => Face::new(name, "Empty", Tone::Idle),
                        (true, true) => {
                            Face::new(name, left.unwrap_or_else(|| "Playing".into()), Tone::Live)
                        }
                        (true, false) => Face::new(name, "Play", Tone::Idle),
                    }
                }
                None => Face::blank(),
            },
            Action::Record if surface.recording => Face::new("Recording", "Stop", Tone::Alert),
            Action::Record => Face::new("Record", "", Tone::Idle),
            Action::PreviousPage if pages > 1 => {
                Face::new("Back", format!("Page {} of {pages}", page + 1), Tone::Idle)
            }
            Action::NextPage if pages > 1 => {
                Face::new("Next", format!("Page {} of {pages}", page + 1), Tone::Idle)
            }
            _ => Face::blank(),
        }
    }

    /// Handles a key press: returns the page to show next and, if the press
    /// concerns the mixer, the event for it.
    pub fn press(&self, key: usize, page: usize, surface: &Surface) -> (usize, Option<Event>) {
        let pages = self.pages(surface.channels.len());
        let exists = |ch: usize| ch < surface.channels.len();
        match self.action(key, page) {
            Action::Mute(ch) if exists(ch) => (page, Some(Event::ToggleMute(ch))),
            Action::Pfl(ch) if exists(ch) => (page, Some(Event::TogglePfl(ch))),
            Action::Record => (page, Some(Event::ToggleRecord)),
            Action::Player(index) if surface.players.get(index).is_some_and(|p| p.loaded) => {
                (page, Some(Event::TogglePlayer(index)))
            }
            Action::NextPage => ((page + 1) % pages, None),
            Action::PreviousPage => ((page + pages - 1) % pages, None),
            _ => (page, None),
        }
    }

    /// A dial was turned by `steps` (positive = clockwise).
    pub fn twist(&self, dial: usize, steps: i8, page: usize, surface: &Surface) -> Option<Event> {
        let channel = self.channel(page, dial);
        (dial < self.columns && channel < surface.channels.len() && steps != 0)
            .then_some(Event::Fader(channel, steps as f32 * DIAL_STEP_DB))
    }

    /// A dial was pressed.
    pub fn dial_press(&self, dial: usize, page: usize, surface: &Surface) -> Option<Event> {
        let channel = self.channel(page, dial);
        (dial < self.columns && channel < surface.channels.len())
            .then_some(Event::ToggleMute(channel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn surface(channels: usize) -> Surface {
        Surface {
            channels: (1..=channels)
                .map(|n| Channel {
                    name: format!("Ch {n}"),
                    ..Channel::default()
                })
                .collect(),
            players: vec![PlayerState::default(); 2],
            recording: false,
        }
    }

    #[test]
    fn a_standard_deck_has_mute_pfl_and_a_control_row() {
        let deck = Layout::new(5, 3);
        assert_eq!(deck.action(0, 0), Action::Mute(0));
        assert_eq!(deck.action(4, 0), Action::Mute(4));
        assert_eq!(deck.action(5, 0), Action::Pfl(0));
        assert_eq!(deck.action(10, 0), Action::PreviousPage);
        assert_eq!(deck.action(11, 0), Action::NextPage);
        assert_eq!(deck.action(12, 0), Action::Player(0));
        assert_eq!(deck.action(13, 0), Action::Player(1));
        assert_eq!(deck.action(14, 0), Action::Record);
        // The second page continues with channel 6.
        assert_eq!(deck.action(0, 1), Action::Mute(5));
        assert_eq!(deck.action(99, 0), Action::Nothing);
    }

    #[test]
    fn small_and_large_decks_fit_too() {
        let mini = Layout::new(3, 2);
        assert_eq!(mini.action(2, 0), Action::Mute(2));
        assert_eq!(
            [mini.action(3, 0), mini.action(4, 0), mini.action(5, 0)],
            [Action::PreviousPage, Action::NextPage, Action::Record]
        );
        let xl = Layout::new(8, 4);
        assert_eq!(xl.action(15, 0), Action::Pfl(7));
        assert_eq!(xl.action(16, 0), Action::Nothing);
        assert_eq!(xl.action(31, 0), Action::Record);
        assert_eq!(xl.action(26, 0), Action::Player(0));
        // A pedal: three keys, all mute.
        let pedal = Layout::new(3, 1);
        assert_eq!(pedal.action(2, 0), Action::Mute(2));
    }

    #[test]
    fn presses_become_events_and_pages_wrap() {
        let deck = Layout::new(5, 3);
        let mixer = surface(8);
        assert_eq!(deck.pages(8), 2);
        assert_eq!(deck.press(1, 0, &mixer), (0, Some(Event::ToggleMute(1))));
        assert_eq!(deck.press(7, 1, &mixer), (1, Some(Event::TogglePfl(7))));
        assert_eq!(deck.press(14, 0, &mixer), (0, Some(Event::ToggleRecord)));
        assert_eq!(deck.press(11, 0, &mixer), (1, None));
        assert_eq!(deck.press(11, 1, &mixer), (0, None));
        assert_eq!(deck.press(10, 0, &mixer), (1, None));
        // Channel 9 and 10 do not exist on page two.
        assert_eq!(deck.press(3, 1, &mixer), (1, None));
        assert_eq!(deck.face(3, 1, &mixer), Face::blank());
    }

    #[test]
    fn faces_follow_the_mixer() {
        let deck = Layout::new(5, 3);
        let mut mixer = surface(3);
        assert_eq!(deck.face(0, 0, &mixer), Face::new("Ch 1", "On", Tone::Live));
        mixer.channels[0].muted = true;
        mixer.channels[1].pfl = true;
        mixer.recording = true;
        assert_eq!(deck.face(0, 0, &mixer).tone, Tone::Alert);
        assert_eq!(
            deck.face(6, 0, &mixer),
            Face::new("PFL", "Ch 2", Tone::Listen)
        );
        assert_eq!(deck.face(14, 0, &mixer).title, "Recording");
        // One page only: the page keys stay dark.
        assert_eq!(deck.face(10, 0, &mixer), Face::blank());
    }

    #[test]
    fn players_start_from_the_deck() {
        let deck = Layout::new(5, 3);
        let mut mixer = surface(2);
        // An empty player does nothing.
        assert_eq!(deck.press(12, 0, &mixer), (0, None));
        assert_eq!(
            deck.face(12, 0, &mixer),
            Face::new("Player A", "Empty", Tone::Idle)
        );
        mixer.players[0] = PlayerState {
            loaded: true,
            playing: false,
            remaining: Some(185),
        };
        assert_eq!(deck.press(12, 0, &mixer), (0, Some(Event::TogglePlayer(0))));
        assert_eq!(deck.face(12, 0, &mixer).detail, "Play");
        mixer.players[0].playing = true;
        assert_eq!(
            deck.face(12, 0, &mixer),
            Face::new("Player A", "-3:05", Tone::Live)
        );
        // An XL has room for more players than exist: those keys stay dark.
        assert_eq!(Layout::new(8, 4).face(28, 0, &mixer), Face::blank());
    }

    #[test]
    fn dials_are_faders() {
        let plus = Layout::new(4, 2);
        let mixer = surface(6);
        assert_eq!(plus.twist(1, -3, 0, &mixer), Some(Event::Fader(1, -3.0)));
        assert_eq!(plus.twist(1, 2, 1, &mixer), Some(Event::Fader(5, 2.0)));
        assert_eq!(plus.twist(3, 1, 1, &mixer), None);
        assert_eq!(plus.dial_press(0, 1, &mixer), Some(Event::ToggleMute(4)));
    }
}
