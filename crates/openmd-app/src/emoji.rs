//! Colour emoji rendering.
//!
//! egui/epaint shapes text from font outlines, and colour emoji
//! fonts (CBDT/sbix) have no outlines — registering one as a
//! text fallback renders nothing, which is why emoji used to
//! show as monochrome line glyphs from the outline emoji font.
//! Instead, emoji characters in prose spans are drawn as small
//! images: the PNG strike is extracted from the system colour
//! emoji font (Noto Color Emoji / Segoe UI Emoji / Apple Color
//! Emoji) via ttf-parser's raster-image API, decoded once, and
//! cached as an egui texture per character. When no colour
//! emoji font exists, callers fall back to the text glyph.

use std::cell::RefCell;
use std::collections::HashMap;

/// Is this character an emoji we should try to draw in colour?
/// Covers the pictographic blocks plus the common dingbat /
/// symbol ranges that colour fonts carry. Text symbols that
/// happen to live in these ranges (e.g. U+2764 heart) simply
/// miss in the colour font and fall back to text.
pub fn is_emoji_char(c: char) -> bool {
    matches!(c,
        '\u{1f000}'..='\u{1faff}'
        | '\u{2600}'..='\u{27bf}'
        | '\u{2b00}'..='\u{2bff}'
    )
}

/// Candidate colour-emoji font files, most common first.
const FONT_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
    "/usr/share/fonts/noto/NotoColorEmoji.ttf",
    "/usr/share/fonts/truetype/noto-color-emoji/NotoColorEmoji.ttf",
    "/System/Library/Fonts/Apple Color Emoji.ttc",
    "C:\\Windows\\Fonts\\seguiemj.ttf",
];

thread_local! {
    /// Raw colour-emoji font bytes, loaded once (None = no
    /// colour font on this system; do not retry every frame).
    static FONT_BYTES: RefCell<Option<Option<Vec<u8>>>> = const { RefCell::new(None) };
    /// Decoded textures per character (None = not in font).
    static TEXTURES: RefCell<HashMap<char, Option<egui::TextureHandle>>> =
        RefCell::new(HashMap::new());
}

fn font_bytes() -> Option<Vec<u8>> {
    FONT_BYTES.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(
                FONT_CANDIDATES
                    .iter()
                    .find_map(|path| std::fs::read(path).ok()),
            );
        }
        slot.clone().flatten()
    })
}

/// Colour texture for one emoji character, if the system
/// colour emoji font has it.
pub fn emoji_texture(ctx: &egui::Context, c: char) -> Option<egui::TextureHandle> {
    if let Some(hit) = TEXTURES.with(|cell| cell.borrow().get(&c).cloned()) {
        return hit;
    }
    let texture = load_emoji_texture(ctx, c);
    TEXTURES.with(|cell| {
        cell.borrow_mut().insert(c, texture.clone());
    });
    texture
}

fn load_emoji_texture(ctx: &egui::Context, c: char) -> Option<egui::TextureHandle> {
    let bytes = font_bytes()?;
    // TTC collections (Apple Color Emoji): try the first faces.
    for index in 0..4 {
        let Ok(face) = ttf_parser::Face::parse(&bytes, index) else {
            break;
        };
        let Some(glyph) = face.glyph_index(c) else {
            continue;
        };
        let Some(raster) = face.glyph_raster_image(glyph, 128) else {
            continue;
        };
        if raster.format != ttf_parser::RasterImageFormat::PNG {
            continue;
        }
        let img = image::load_from_memory(raster.data).ok()?;
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        if w == 0 || h == 0 {
            continue;
        }
        let color = egui::ColorImage::from_rgba_unmultiplied(
            [w as usize, h as usize],
            rgba.as_raw(),
        );
        return Some(ctx.load_texture(
            format!("emoji-{c}"),
            color,
            egui::TextureOptions::LINEAR,
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_char_ranges() {
        assert!(is_emoji_char('😊'));
        assert!(is_emoji_char('🚀'));
        assert!(is_emoji_char('❤'));
        assert!(!is_emoji_char('a'));
        assert!(!is_emoji_char('中'));
        assert!(!is_emoji_char('→'));
    }
}
