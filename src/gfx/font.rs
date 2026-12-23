//! The bitmap font and its layout rules.
//!
//! Glyphs are 10 texels high, cover Latin-1 and scale by nearest sampling.
//! Characters outside that range show as `?`.

use super::font_data::{ATLAS_BITS, GLYPH_WIDTHS};
use super::{Rect, Vec2};

pub const ATLAS_SIZE: u32 = 128;
const GLYPH_HEIGHT: f32 = 10.0;
/// Empty texels around every glyph in the atlas.
const GLYPH_GAP: u32 = 1;
const FIRST_CHAR: u32 = 32;
/// Extra space between lines, on top of the font size.
const LINE_GAP: f32 = 2.0;
/// Smallest size [`label_layout`] uses. Anything below is unreadable.
const MIN_LABEL_SIZE: i32 = 10;

/// Center of an opaque white texel in the atlas. Solid shapes sample it, so
/// they share batches with text.
pub const WHITE_TEXEL: Vec2 = Vec2::new(0.5 / ATLAS_SIZE as f32, 0.5 / ATLAS_SIZE as f32);

const GLYPH_COUNT: usize = GLYPH_WIDTHS.len();

/// Atlas position (x, y) of every glyph.
static GLYPH_ORIGINS: [(u8, u8); GLYPH_COUNT] = glyph_origins();

/// Glyphs are packed left to right, wrapping when the next one would not fit.
const fn glyph_origins() -> [(u8, u8); GLYPH_COUNT] {
    let mut origins = [(0, 0); GLYPH_COUNT];
    let mut line = 0;
    let mut x = GLYPH_GAP;
    let mut i = 0;
    while i < GLYPH_COUNT {
        let advance = GLYPH_WIDTHS[i] as u32 + GLYPH_GAP;
        if x + advance >= ATLAS_SIZE {
            line += 1;
            x = GLYPH_GAP;
        }
        let y = GLYPH_GAP + line * (GLYPH_HEIGHT as u32 + GLYPH_GAP);
        origins[i] = (x as u8, y as u8);
        x += advance;
        i += 1;
    }
    origins
}

/// The atlas as RGBA pixels: white, with the glyph shapes in alpha.
pub fn atlas_pixels() -> Vec<u8> {
    let mut pixels = Vec::with_capacity(ATLAS_BITS.len() * 32 * 4);
    for word in ATLAS_BITS {
        for bit in 0..32 {
            let alpha = if word >> bit & 1 != 0 { 255 } else { 0 };
            pixels.extend_from_slice(&[255, 255, 255, alpha]);
        }
    }
    // The gap keeps the first texel clear of every glyph.
    pixels[3] = 255;
    pixels
}

fn glyph_index(ch: char) -> usize {
    let index = (ch as u32).wrapping_sub(FIRST_CHAR) as usize;
    if index < GLYPH_COUNT {
        index
    } else {
        ('?' as u32 - FIRST_CHAR) as usize
    }
}

/// Calls `glyph` with the target rectangle and the atlas rectangle (in
/// texture coordinates) of every visible character of `text`.
pub fn layout(text: &str, pos: Vec2, size: f32, spacing: f32, mut glyph: impl FnMut(Rect, Rect)) {
    let scale = size / GLYPH_HEIGHT;
    let mut x = pos.x;
    let mut y = pos.y;
    for ch in text.chars() {
        if ch == '\n' {
            x = pos.x;
            y += size + LINE_GAP;
            continue;
        }
        let index = glyph_index(ch);
        let width = GLYPH_WIDTHS[index] as f32;
        if ch != ' ' && ch != '\t' {
            let (gx, gy) = GLYPH_ORIGINS[index];
            let texel = 1.0 / ATLAS_SIZE as f32;
            glyph(
                Rect::new(x, y, width * scale, size),
                Rect::new(
                    gx as f32 * texel,
                    gy as f32 * texel,
                    width * texel,
                    GLYPH_HEIGHT * texel,
                ),
            );
        }
        x += width * scale + spacing;
    }
}

/// Size and letter spacing of a label: whole pixels, growing together.
pub fn label_layout(size: i32) -> (f32, f32) {
    let size = size.max(MIN_LABEL_SIZE);
    (size as f32, (size / GLYPH_HEIGHT as i32) as f32)
}

/// Width of the widest line of `text`, without the spacing after its last glyph.
pub fn text_width(text: &str, size: f32, spacing: f32) -> f32 {
    let scale = size / GLYPH_HEIGHT;
    text.split('\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (glyphs, count) = line.chars().fold((0u32, 0u32), |(width, count), ch| {
                (width + GLYPH_WIDTHS[glyph_index(ch)] as u32, count + 1)
            });
            glyphs as f32 * scale + (count - 1) as f32 * spacing
        })
        .fold(0.0, f32::max)
}

/// Width in whole pixels of `text` drawn with [`Canvas::label`](super::Canvas::label).
pub fn label_width(text: &str, size: i32) -> i32 {
    let (size, spacing) = label_layout(size);
    text_width(text, size, spacing) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyphs_stay_inside_the_atlas_and_off_the_white_texel() {
        for (i, &(x, y)) in GLYPH_ORIGINS.iter().enumerate() {
            assert!(x as u32 + GLYPH_WIDTHS[i] as u32 <= ATLAS_SIZE, "glyph {i}");
            assert!(y as u32 + GLYPH_HEIGHT as u32 <= ATLAS_SIZE, "glyph {i}");
            assert!(x > 0 && y > 0);
        }
    }

    /// Every printable ASCII glyph has ink, and the texels around it are clear.
    /// This fails if the packing rule drifts from the data.
    #[test]
    fn glyph_boxes_match_the_bitmap() {
        let pixels = atlas_pixels();
        let ink = |x: u32, y: u32| pixels[((y * ATLAS_SIZE + x) * 4 + 3) as usize] != 0;
        for ch in '!'..='~' {
            let i = glyph_index(ch);
            let (x, y) = (GLYPH_ORIGINS[i].0 as u32, GLYPH_ORIGINS[i].1 as u32);
            let w = GLYPH_WIDTHS[i] as u32;
            let any = (y..y + 10).any(|py| (x..x + w).any(|px| ink(px, py)));
            assert!(any, "{ch:?} is blank");
            for py in y..y + 10 {
                assert!(!ink(x - 1, py), "{ch:?} bleeds left");
                assert!(!ink(x + w, py), "{ch:?} bleeds right");
            }
        }
    }

    #[test]
    fn widths_count_spacing_between_glyphs_only() {
        // 'A' is 5 texels wide in this font.
        let a = GLYPH_WIDTHS[glyph_index('A')] as f32;
        assert_eq!(text_width("", 20.0, 2.0), 0.0);
        assert_eq!(text_width("A", 20.0, 2.0), a * 2.0);
        assert_eq!(text_width("AA", 20.0, 2.0), a * 4.0 + 2.0);
        assert_eq!(text_width("A\nAA", 20.0, 2.0), a * 4.0 + 2.0);
        assert_eq!(label_width("AA", 4), (a * 2.0) as i32 + 1);
    }

    #[test]
    fn unknown_characters_fall_back_to_a_question_mark() {
        assert_eq!(glyph_index('あ'), glyph_index('?'));
        assert_eq!(glyph_index('\u{1}'), glyph_index('?'));
        assert_eq!(glyph_index('ÿ'), GLYPH_COUNT - 1);
    }
}
