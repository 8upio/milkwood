//! The mixer's own controls: level meters, the fader, status pills
//! and the large buttons. They follow two rules: everything that can be
//! operated has a bright outline, and a state is always a shape plus a word.

use crate::theme::*;
use eframe::egui::{self, Color32, Response, RichText, Rounding, Sense, Stroke};
use milkwood_engine::{gain_to_db, OFF_DB};

/// Bottom of the meter scale in dBFS.
const METER_FLOOR: f32 = -60.0;
/// Top of the meter scale in dBFS.
const METER_TOP: f32 = 6.0;
/// From here a level counts as loud, and from `CLIP_DB` as too loud.
const LOUD_DB: f32 = -9.0;
const CLIP_DB: f32 = -1.0;

/// The well a meter or a track sits in.
const WELL: Color32 = Color32::from_rgb(0x15, 0x17, 0x1A);
pub const FAULT_SOFT: Color32 = Color32::from_rgb(0x4A, 0x23, 0x20);
pub const FAULT_TEXT: Color32 = Color32::from_rgb(0xFF, 0xB4, 0xAA);
pub const LIVE_SOFT: Color32 = Color32::from_rgb(0x1C, 0x3A, 0x29);
pub const LIVE_TEXT: Color32 = Color32::from_rgb(0x4A, 0xDE, 0x80);
pub const ATTENTION_SOFT: Color32 = Color32::from_rgb(0x3F, 0x31, 0x15);
pub const ATTENTION_TEXT: Color32 = Color32::from_rgb(0xFF, 0xD0, 0x8A);
pub const ACCENT_TEXT: Color32 = Color32::from_rgb(0xC9, 0xD8, 0xFF);
pub const ON_ACCENT: Color32 = Color32::from_rgb(0x0A, 0x13, 0x30);

/// Width of one bar of a channel meter and of the program meter.
pub const METER_BAR: f32 = 8.0;
pub const PROGRAM_BAR: f32 = 11.0;

/// Space between the bars of a meter.
pub const METER_GAP: f32 = 9.0;

/// Height of ordinary controls.
pub const CONTROL: f32 = 40.0;

fn scale(db: f32) -> f32 {
    ((db - METER_FLOOR) / (METER_TOP - METER_FLOOR)).clamp(0.0, 1.0)
}

/// Position of a linear level on the meter scale, 0.0 to 1.0.
pub fn meter_position(level: f32) -> f32 {
    scale(gain_to_db(level))
}

/// The color that tells how a level is doing.
fn level_color(position: f32) -> Color32 {
    if position >= scale(CLIP_DB) {
        FAULT
    } else if position >= scale(LOUD_DB) {
        ATTENTION
    } else {
        LIVE
    }
}

/// Vertical level meter, one bar per value. The bar is green up to the loud
/// mark, ochre above it and red where it would distort.
pub fn meter(ui: &mut egui::Ui, levels: &[f32], height: f32, bar: f32) {
    // Wide enough that left and right read as two bars.
    let gap = METER_GAP;
    let width = levels.len() as f32 * (bar + gap) - gap;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), Sense::hover());
    let painter = ui.painter();
    let round = bar / 2.0;
    for (i, level) in levels.iter().enumerate() {
        let x = rect.left() + i as f32 * (bar + gap);
        let slot = egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(bar, height));
        painter.rect_filled(slot, Rounding::same(round), WELL);
        painter.rect_stroke(slot, Rounding::same(round), Stroke::new(1.0_f32, LINE));
        let position = meter_position(*level);
        if position <= 0.0 {
            continue;
        }
        let y = |p: f32| rect.bottom() - height * p;
        let filled = egui::Rect::from_min_max(egui::pos2(x, y(position)), slot.max);
        let top = level_color(position);
        // The level ends in a straight edge; only the foot is round.
        let foot = Rounding {
            nw: 0.0,
            ne: 0.0,
            sw: round,
            se: round,
        };
        painter.rect_filled(filled, foot, LIVE);
        // The part above the loud mark takes the warning color.
        let loud = scale(LOUD_DB);
        if position > loud {
            let warm =
                egui::Rect::from_min_max(egui::pos2(x, y(position)), egui::pos2(x + bar, y(loud)));
            painter.rect_filled(warm, Rounding::ZERO, top);
        }
    }
}

/// Horizontal level meter with the same colors.
pub fn meter_horizontal(ui: &mut egui::Ui, level: f32, width: f32, height: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), Sense::hover());
    bar(ui, rect, meter_position(level), None);
}

/// A horizontal bar filled to `part` (0.0 to 1.0) in `color`, or in the
/// level colors if no color is given.
pub fn bar(ui: &egui::Ui, rect: egui::Rect, part: f32, color: Option<Color32>) {
    let painter = ui.painter();
    let round = rect.height() / 2.0;
    painter.rect_filled(rect, Rounding::same(round), WELL);
    painter.rect_stroke(rect, Rounding::same(round), Stroke::new(1.0_f32, LINE));
    if part > 0.0 {
        let mut filled = rect;
        filled.set_width(rect.width() * part.clamp(0.0, 1.0));
        let color = color.unwrap_or_else(|| level_color(part));
        painter.rect_filled(filled, Rounding::same(round), color);
    }
}

/// The channel fader: a bright cap on a dark track, linear in dB from
/// `OFF_DB` to +10. Drag or click to set, double-click for 0 dB.
pub fn fader(ui: &mut egui::Ui, value: &mut f32, height: f32) -> Response {
    const CAP: egui::Vec2 = egui::vec2(44.0, 26.0);
    const TOP_DB: f32 = 10.0;
    let (rect, mut response) =
        ui.allocate_exact_size(egui::vec2(CAP.x, height), Sense::click_and_drag());
    let travel = height - CAP.y;
    let low = rect.bottom() - CAP.y / 2.0;
    if response.double_clicked() {
        *value = 0.0;
        response.mark_changed();
    } else if response.dragged() || response.clicked() {
        if let Some(pointer) = response.interact_pointer_pos() {
            let part = ((low - pointer.y) / travel).clamp(0.0, 1.0);
            *value = OFF_DB + part * (TOP_DB - OFF_DB);
            response.mark_changed();
        }
    }
    let part = ((*value - OFF_DB) / (TOP_DB - OFF_DB)).clamp(0.0, 1.0);
    let center_y = low - part * travel;
    let x = rect.center().x;

    let painter = ui.painter();
    let track = egui::Rect::from_min_max(
        egui::pos2(x - 3.0, rect.top() + CAP.y / 2.0),
        egui::pos2(x + 3.0, low),
    );
    painter.rect_filled(track, Rounding::same(3.0), WELL);
    painter.rect_stroke(
        track,
        Rounding::same(3.0),
        Stroke::new(1.0_f32, LINE_STRONG),
    );
    let open = egui::Rect::from_min_max(egui::pos2(x - 3.0, center_y), track.max);
    painter.rect_filled(open, Rounding::same(3.0), ACCENT);
    // 0 dB mark beside the track.
    let zero = low - (-OFF_DB / (TOP_DB - OFF_DB)) * travel;
    painter.hline(
        egui::Rangef::new(rect.left() + 4.0, rect.left() + 12.0),
        zero,
        Stroke::new(1.5_f32, LINE_STRONG),
    );

    let cap = egui::Rect::from_center_size(egui::pos2(x, center_y), CAP);
    let shadow = Color32::from_black_alpha(110);
    painter.rect_filled(
        cap.translate(egui::vec2(0.0, 2.0)),
        Rounding::same(7.0),
        shadow,
    );
    painter.rect_filled(cap, Rounding::same(7.0), INK);
    let edge = if response.has_focus() || response.dragged() {
        Stroke::new(2.0_f32, ACCENT)
    } else {
        Stroke::new(1.5_f32, Color32::from_rgb(0x0E, 0x0F, 0x11))
    };
    painter.rect_stroke(cap, Rounding::same(7.0), edge);
    painter.hline(
        egui::Rangef::new(x - 11.0, x + 11.0),
        center_y,
        Stroke::new(2.0_f32, GROUND),
    );
    response
}

/// What a status pill says with its shape and color.
#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    /// On, audible: green dot.
    Live,
    /// Off or muted: grey ring, outlined pill.
    Off,
    /// Needs a look: ochre ring.
    Attention,
    /// Failed or too much: red square.
    Fault,
    /// Fine, nothing happening: ink dot.
    Ready,
}

/// A status pill: a shape and one or two words.
pub fn pill(ui: &mut egui::Ui, text: &str, tone: Tone) {
    let (fill, ink, edge) = match tone {
        Tone::Live => (LIVE_SOFT, LIVE_TEXT, LIVE_SOFT),
        Tone::Off => (Color32::TRANSPARENT, INK_MUTED, LINE_STRONG),
        Tone::Attention => (ATTENTION_SOFT, ATTENTION_TEXT, ATTENTION_SOFT),
        Tone::Fault => (FAULT_SOFT, FAULT_TEXT, FAULT_SOFT),
        Tone::Ready => (SUB, INK, SUB),
    };
    // Painted by hand, so the shape always comes first, whatever the
    // direction of the row the pill sits in.
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(13.0), ink);
    let size = egui::vec2(galley.size().x + 35.0, 26.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, Rounding::same(13.0), fill);
    painter.rect_stroke(rect, Rounding::same(13.0), Stroke::new(1.5_f32, edge));
    let mark = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 14.0, rect.center().y),
        egui::vec2(8.0, 8.0),
    );
    match tone {
        Tone::Live => {
            painter.circle_filled(mark.center(), 4.0, LIVE);
        }
        Tone::Off => {
            painter.circle_stroke(mark.center(), 3.0, Stroke::new(2.0_f32, INK_MUTED));
        }
        Tone::Attention => {
            painter.circle_stroke(mark.center(), 3.0, Stroke::new(2.0_f32, ATTENTION));
        }
        Tone::Fault => {
            painter.rect_filled(mark, Rounding::same(2.0), FAULT);
        }
        Tone::Ready => {
            painter.circle_filled(mark.center(), 4.0, INK);
        }
    }
    let at = egui::pos2(rect.left() + 25.0, rect.center().y - galley.size().y / 2.0);
    painter.galley(at, galley, ink);
}

/// An ordinary control: dark fill, bright outline.
pub fn button(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_owned()).strong())
        .fill(SUB)
        .stroke(Stroke::new(1.5_f32, LINE_STRONG))
        .rounding(Rounding::same(10.0))
        .min_size(egui::vec2(0.0, CONTROL))
}

/// The one main action of a view, in the accent color.
pub fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(
        RichText::new(text.to_owned())
            .strong()
            .size(16.0)
            .color(ON_ACCENT),
    )
    .fill(ACCENT)
    .stroke(Stroke::NONE)
    .rounding(Rounding::same(10.0))
    .min_size(egui::vec2(0.0, 44.0))
}

/// A button that stays pressed: `on` fills it softly and outlines it in
/// `color`.
pub fn toggle(
    ui: &mut egui::Ui,
    on: bool,
    text: &str,
    size: egui::Vec2,
    soft: Color32,
    color: Color32,
    ink: Color32,
) -> Response {
    let label = RichText::new(text)
        .strong()
        .color(if on { ink } else { INK });
    let button = egui::Button::new(label)
        .fill(if on { soft } else { SUB })
        .stroke(Stroke::new(1.5_f32, if on { color } else { LINE_STRONG }))
        .rounding(Rounding::same(10.0));
    ui.add_sized(size, button)
}

/// The round play button of a player. Green while it plays.
pub fn play_button(ui: &mut egui::Ui, playing: bool, enabled: bool) -> Response {
    let size = 52.0;
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), sense);
    let painter = ui.painter();
    let center = rect.center();
    let ink = if !enabled {
        LINE_STRONG
    } else if playing {
        Color32::from_rgb(0x0B, 0x24, 0x14)
    } else {
        INK
    };
    if playing {
        painter.circle_filled(center, size / 2.0, LIVE);
    } else {
        let fill = if response.hovered() { LINE } else { SUB };
        painter.circle_filled(center, size / 2.0, fill);
        let edge = if enabled { LINE_STRONG } else { LINE };
        painter.circle_stroke(center, size / 2.0, Stroke::new(1.5_f32, edge));
    }
    if playing {
        for dx in [-6.0, 3.0] {
            let bar = egui::Rect::from_min_size(
                egui::pos2(center.x + dx, center.y - 8.0),
                egui::vec2(4.0, 16.0),
            );
            painter.rect_filled(bar, Rounding::same(1.0), ink);
        }
    } else {
        let points = vec![
            egui::pos2(center.x - 5.0, center.y - 9.0),
            egui::pos2(center.x + 9.0, center.y),
            egui::pos2(center.x - 5.0, center.y + 9.0),
        ];
        painter.add(egui::Shape::convex_polygon(points, ink, Stroke::NONE));
    }
    response.on_hover_text(if playing { "Pause" } else { "Play" })
}

/// A card: the unit things are grouped in.
pub fn card() -> egui::Frame {
    egui::Frame::none()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, LINE))
        .rounding(Rounding::same(14.0))
        .inner_margin(14.0)
}

/// A labelled slider row for the detail panels: label, slider, value.
pub fn slider_row(ui: &mut egui::Ui, label: &str, slider: egui::Slider<'_>) -> Response {
    ui.horizontal(|ui| {
        ui.add_sized(
            [84.0, 24.0],
            egui::Label::new(RichText::new(label).color(INK_MUTED)).truncate(),
        );
        ui.spacing_mut().slider_width = (ui.available_width() - 92.0).max(80.0);
        ui.add(slider)
    })
    .inner
}

/// Section heading with a plain-language note beside it.
pub fn section(ui: &mut egui::Ui, title: &str, note: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).strong().size(15.0));
        ui.label(RichText::new(note).color(INK_MUTED).size(13.0));
    });
}

/// A slider for a level in dB.
pub fn db_slider(value: &mut f32, low: f32, high: f32) -> egui::Slider<'_> {
    egui::Slider::new(value, low..=high).suffix(" dB")
}

/// A slider for a time in milliseconds, finer at the short end.
pub fn ms_slider(value: &mut f32, low: f32, high: f32) -> egui::Slider<'_> {
    egui::Slider::new(value, low..=high)
        .logarithmic(true)
        .suffix(" ms")
}
