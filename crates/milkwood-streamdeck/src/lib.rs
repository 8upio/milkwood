//! Elgato Stream Deck as a control surface: mute, PFL, the file players and
//! record on keys that show the mixer's state, faders on the dials of a Stream Deck +.
//!
//! The deck is driven directly over USB HID; Elgato's own software is not
//! needed and must not be running, because only one program can hold the
//! device. A thread waits for a deck, also one plugged in later, draws the
//! keys and reports presses. What the keys do is in [`layout`].

pub mod layout;
pub mod render;

pub use layout::{Channel, Event, PlayerState, Surface};

use ab_glyph::FontRef;
use elgato_streamdeck::{
    list_devices, new_hidapi, refresh_device_list, StreamDeck, StreamDeckInput,
};
use layout::{Face, Layout};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BRIGHTNESS: u8 = 60;
const SEARCH_EVERY: Duration = Duration::from_secs(2);
/// Longest wait for input, which is also how soon a mixer change shows.
const POLL: Duration = Duration::from_millis(30);

/// Handle to the deck thread. Dropping it ends the thread.
pub struct Deck {
    surface: Arc<Mutex<Surface>>,
    name: Arc<Mutex<Option<String>>>,
    events: Receiver<Event>,
}

impl Deck {
    /// Starts looking for a deck. `font` is a TrueType or OpenType font for
    /// the key labels.
    pub fn start(font: Vec<u8>) -> Self {
        let surface = Arc::new(Mutex::new(Surface::default()));
        let name = Arc::new(Mutex::new(None));
        let (tx, events) = channel();
        let worker = Worker {
            surface: surface.clone(),
            name: name.clone(),
            tx,
        };
        std::thread::Builder::new()
            .name("milkwood-streamdeck".into())
            .spawn(move || worker.run(font))
            .expect("starting the Stream Deck thread");
        Self {
            surface,
            name,
            events,
        }
    }

    /// Tells the deck what the mixer looks like now.
    pub fn show(&self, surface: Surface) {
        if let Ok(mut current) = self.surface.lock() {
            if *current != surface {
                *current = surface;
            }
        }
    }

    /// The next thing the user did on the deck.
    pub fn poll(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }

    /// The connected deck's name, like "Stream Deck MK.2".
    pub fn connected(&self) -> Option<String> {
        self.name.lock().ok().and_then(|n| n.clone())
    }
}

struct Worker {
    surface: Arc<Mutex<Surface>>,
    name: Arc<Mutex<Option<String>>>,
    tx: Sender<Event>,
}

/// The app is gone: time to stop.
struct Closed;

impl Worker {
    fn run(self, font: Vec<u8>) {
        let Ok(font) = FontRef::try_from_slice(&font) else {
            return;
        };
        let Ok(mut hid) = new_hidapi() else {
            return;
        };
        loop {
            let _ = refresh_device_list(&mut hid);
            let found = list_devices(&hid).into_iter().next();
            if let Some((kind, serial)) = found {
                if let Ok(deck) = StreamDeck::connect(&hid, kind, &serial) {
                    let name = deck.product().unwrap_or_else(|_| "Stream Deck".into());
                    self.set_name(Some(name));
                    let ended = self.serve(&deck, &font);
                    self.set_name(None);
                    if ended.is_err() {
                        let _ = deck.reset();
                        return;
                    }
                }
            }
            // No deck, or it was unplugged: look again shortly, unless the
            // app has dropped its handle.
            let waited = Instant::now();
            while waited.elapsed() < SEARCH_EVERY {
                if Arc::strong_count(&self.surface) == 1 {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    fn set_name(&self, name: Option<String>) {
        if let Ok(mut current) = self.name.lock() {
            *current = name;
        }
    }

    /// Runs one deck until it is unplugged (`Ok`) or the app closes (`Err`).
    fn serve(&self, deck: &StreamDeck, font: &FontRef) -> Result<(), Closed> {
        let kind = deck.kind();
        let layout = Layout::new(kind.column_count() as usize, kind.row_count() as usize);
        let (width, height) = kind.key_image_format().size;
        let keys = kind.key_count() as usize;
        let _ = deck.set_brightness(BRIGHTNESS);

        let mut page = 0;
        let mut shown: Vec<Option<Face>> = vec![None; keys];
        let mut held = vec![false; keys];
        let mut dials_held = vec![false; kind.encoder_count() as usize];
        loop {
            let surface = match self.surface.lock() {
                Ok(surface) => surface.clone(),
                Err(_) => return Err(Closed),
            };
            page = page.min(layout.pages(surface.channels.len()) - 1);

            // Redraw only the keys whose face changed.
            if kind.is_visual() {
                let mut drew = false;
                for (key, slot) in shown.iter_mut().enumerate() {
                    let face = layout.face(key, page, &surface);
                    if slot.as_ref() == Some(&face) {
                        continue;
                    }
                    let image = render::render(&face, font, width as u32, height as u32);
                    if deck.set_button_image(key as u8, image.into()).is_err() {
                        return Ok(());
                    }
                    *slot = Some(face);
                    drew = true;
                }
                if drew && deck.flush().is_err() {
                    return Ok(());
                }
            }

            let mut events = Vec::new();
            match deck.read_input(Some(POLL)) {
                Ok(StreamDeckInput::ButtonStateChange(states)) => {
                    for (key, down) in states.iter().copied().enumerate().take(keys) {
                        if down && !held[key] {
                            let (next, event) = layout.press(key, page, &surface);
                            page = next;
                            events.extend(event);
                        }
                        held[key] = down;
                    }
                }
                Ok(StreamDeckInput::EncoderTwist(steps)) => {
                    for (dial, steps) in steps.iter().copied().enumerate() {
                        events.extend(layout.twist(dial, steps, page, &surface));
                    }
                }
                Ok(StreamDeckInput::EncoderStateChange(states)) => {
                    for (dial, down) in states.iter().copied().enumerate() {
                        if let Some(was) = dials_held.get_mut(dial) {
                            if down && !*was {
                                events.extend(layout.dial_press(dial, page, &surface));
                            }
                            *was = down;
                        }
                    }
                }
                Ok(_) => {}
                // Unplugged.
                Err(_) => return Ok(()),
            }
            for event in events {
                self.tx.send(event).map_err(|_| Closed)?;
            }
        }
    }
}
