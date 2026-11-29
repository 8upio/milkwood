//! Colors and visuals. Dark theme after the Voxio Crosspoint Neo tokens.

use eframe::egui::{self, Color32, Rounding, Stroke};

pub const GROUND: Color32 = Color32::from_rgb(0x1B, 0x1D, 0x21);
pub const SURFACE: Color32 = Color32::from_rgb(0x24, 0x27, 0x2C);
pub const SUB: Color32 = Color32::from_rgb(0x2D, 0x30, 0x36);
pub const LINE: Color32 = Color32::from_rgb(0x38, 0x3C, 0x44);
pub const LINE_STRONG: Color32 = Color32::from_rgb(0x76, 0x7E, 0x8D);
pub const INK: Color32 = Color32::from_rgb(0xF1, 0xF2, 0xF4);
pub const INK_MUTED: Color32 = Color32::from_rgb(0xA7, 0xAE, 0xBA);
pub const ACCENT: Color32 = Color32::from_rgb(0x7E, 0xA2, 0xFF);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(0x22, 0x2E, 0x4E);
pub const LIVE: Color32 = Color32::from_rgb(0x3D, 0xCB, 0x72);
pub const ATTENTION: Color32 = Color32::from_rgb(0xF6, 0xAD, 0x3C);
pub const FAULT: Color32 = Color32::from_rgb(0xFF, 0x7A, 0x6B);

/// One color per input device, so a strip shows where its audio comes from.
pub const WIRES: [Color32; 4] = [
    Color32::from_rgb(0x45, 0xC2, 0xCF),
    Color32::from_rgb(0xFF, 0x82, 0xAE),
    Color32::from_rgb(0xC7, 0x9B, 0xF2),
    Color32::from_rgb(0xA9, 0xB6, 0xC4),
];

pub fn apply(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = GROUND;
    v.window_fill = SURFACE;
    v.extreme_bg_color = SUB;
    v.faint_bg_color = SURFACE;
    v.override_text_color = Some(INK);
    v.selection.bg_fill = Color32::from_rgb(0x3D, 0x5F, 0xC4);
    // Sliders show how far they are open, like the faders.
    v.slider_trailing_fill = true;
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    v.hyperlink_color = ACCENT;

    let rounding = Rounding::same(5.0);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, INK);
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.rounding = rounding;
        // Everything that can be operated has an outline that is easy to see.
        w.bg_stroke = Stroke::new(1.5_f32, LINE_STRONG);
        w.fg_stroke = Stroke::new(1.5_f32, INK);
        w.weak_bg_fill = SUB;
        w.bg_fill = SUB;
    }
    // The rail of a slider: visible on cards and panels.
    v.widgets.inactive.bg_fill = Color32::from_rgb(0x4A, 0x4F, 0x59);
    v.widgets.hovered.weak_bg_fill = LINE;
    v.widgets.hovered.bg_stroke = Stroke::new(1.5_f32, INK);
    v.widgets.active.weak_bg_fill = ACCENT_SOFT;
    v.widgets.active.bg_stroke = Stroke::new(1.5_f32, ACCENT);
    ctx.set_visuals(v);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 7.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.interact_size.y = 28.0;
    style.spacing.icon_width = 20.0;
    for (text, size) in [
        (egui::TextStyle::Body, 15.0),
        (egui::TextStyle::Button, 15.0),
        (egui::TextStyle::Monospace, 14.0),
        (egui::TextStyle::Small, 12.5),
        (egui::TextStyle::Heading, 22.0),
    ] {
        if let Some(font) = style.text_styles.get_mut(&text) {
            font.size = size;
        }
    }
    ctx.set_style(style);
}
