//! Draws key faces as images: a colored key with two centered lines of text.

use crate::layout::{Face, Tone};
use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use image::{Rgb, RgbImage};

const INK: [u8; 3] = [241, 242, 244];
const INK_MUTED: [u8; 3] = [167, 174, 186];

fn background(tone: Tone) -> [u8; 3] {
    match tone {
        Tone::Idle => [36, 39, 44],
        Tone::Live => [24, 110, 58],
        Tone::Alert => [176, 44, 34],
        Tone::Listen => [168, 108, 12],
    }
}

/// Renders a face for a key of the given size in pixels.
pub fn render(face: &Face, font: &FontRef, width: u32, height: u32) -> RgbImage {
    let mut image = RgbImage::from_pixel(width, height, Rgb(background(face.tone)));
    let size = height as f32;
    if face.detail.is_empty() {
        line(&mut image, font, &face.title, size * 0.26, size * 0.5, INK);
    } else {
        line(&mut image, font, &face.title, size * 0.26, size * 0.36, INK);
        let color = if face.tone == Tone::Idle {
            INK_MUTED
        } else {
            INK
        };
        line(
            &mut image,
            font,
            &face.detail,
            size * 0.20,
            size * 0.68,
            color,
        );
    }
    image
}

fn text_width(font: &FontRef, text: &str, px: f32) -> f32 {
    let scaled = font.as_scaled(PxScale::from(px));
    text.chars()
        .map(|c| scaled.h_advance(scaled.glyph_id(c)))
        .sum()
}

/// Shortens text until it fits, marking the cut with an ellipsis.
fn fit(font: &FontRef, text: &str, px: f32, max_width: f32) -> String {
    if text_width(font, text, px) <= max_width {
        return text.to_string();
    }
    let mut kept: Vec<char> = text.chars().collect();
    while !kept.is_empty() {
        kept.pop();
        let candidate: String = kept.iter().collect::<String>().trim_end().to_string() + "…";
        if text_width(font, &candidate, px) <= max_width {
            return candidate;
        }
    }
    String::new()
}

/// Draws one centered line with its vertical middle at `center_y`.
fn line(image: &mut RgbImage, font: &FontRef, text: &str, px: f32, center_y: f32, color: [u8; 3]) {
    let margin = image.width() as f32 * 0.06;
    let text = fit(font, text, px, image.width() as f32 - 2.0 * margin);
    let scaled = font.as_scaled(PxScale::from(px));
    let mut x = (image.width() as f32 - text_width(font, &text, px)) / 2.0;
    let baseline = center_y + (scaled.ascent() + scaled.descent()) / 2.0;
    for c in text.chars() {
        let id = scaled.glyph_id(c);
        let glyph = id.with_scale_and_position(PxScale::from(px), ab_glyph::point(x, baseline));
        x += scaled.h_advance(id);
        let Some(outline) = font.outline_glyph(glyph) else {
            continue;
        };
        let bounds = outline.px_bounds();
        outline.draw(|gx, gy, coverage| {
            let (px_x, px_y) = (
                bounds.min.x as i32 + gx as i32,
                bounds.min.y as i32 + gy as i32,
            );
            if px_x < 0 || px_y < 0 || px_x >= image.width() as i32 || px_y >= image.height() as i32
            {
                return;
            }
            let pixel = image.get_pixel_mut(px_x as u32, px_y as u32);
            for (channel, target) in pixel.0.iter_mut().zip(color) {
                let mixed = *channel as f32 + (target as f32 - *channel as f32) * coverage.min(1.0);
                *channel = mixed.round() as u8;
            }
        });
    }
}
