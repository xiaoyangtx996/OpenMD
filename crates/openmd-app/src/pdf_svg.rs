//! Minimal SVG renderer for the diagram SVG subset used by OpenMD.
//!
//! The diagram generators (`flowchart_to_svg`, `sequence_to_svg`, and the
//! future gantt/pie/class/state `*_to_svg` functions) only emit this
//! subset:
//!
//! * elements: `<rect>` (incl. `rx`/`ry` rounded corners), `<line>`,
//!   `<circle>`, `<ellipse>`, `<path>` (commands `M`/`L`/`Q`/`C`/`H`/`V`/
//!   `A`, plus `Z`), `<polygon>`, `<polyline>`, `<text>`, `<g>` (only
//!   for `transform`), `<defs>` (skipped) — this covers the scene
//!   diagrams' `scene_to_svg` output (gitGraph / mindmap / journey /
//!   radar / treemap) as well as the older per-kind generators;
//! * attributes: `x`/`y`/`width`/`height`/`fill`/`stroke`/`stroke-width`/
//!   `stroke-dasharray`/`font-size`/`font-weight` (faux-bold: diagram
//!   text uses the regular face, so bold is drawn twice with a hair
//!   offset; body text uses a true bold face — see export.rs)/
//!   `text-anchor`/`transform` (`translate`/`rotate`), also via a
//!   `style="..."` attribute when the presentation attribute is absent.
//!
//! Anything outside the subset is ignored rather than failing, so a
//! diagram that grows a new attribute still renders instead of breaking
//! the export. This module is deliberately dependency-free (hand-rolled
//! tag/attribute scanner) — the SVG here is machine-generated and flat.
//!
//! Coordinate mapping: SVG user units are px (96 dpi). The caller passes
//! `scale` in mm per SVG unit (usually `25.4 / 96`); PDF y grows upwards,
//! so the caller gives the top edge in PDF mm and SVG y is subtracted.

use printpdf::{
    Color, IndirectFontRef, Line, LineDashPattern, Mm, PdfLayerReference, Point, Polygon, Rect as PdfRect,
    Rgb, TextMatrix,
};
use printpdf::path::PaintMode;

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// Width/height of the root `<svg>` element, in SVG units (px).
pub fn svg_dimensions(svg: &str) -> Option<(f32, f32)> {
    let mut p = Parser::new(svg);
    while let Some(tag) = p.next_tag() {
        if tag.name == "svg" {
            let w = tag.attr("width").and_then(parse_len);
            let h = tag.attr("height").and_then(parse_len);
            if let (Some(w), Some(h)) = (w, h) {
                return Some((w, h));
            }
            if let Some(vb) = tag.attr("viewBox") {
                let nums: Vec<f32> = vb
                    .split(|c: char| c == ' ' || c == ',')
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| s.parse().ok())
                    .collect();
                if nums.len() == 4 {
                    return Some((nums[2], nums[3]));
                }
            }
            return None;
        }
    }
    None
}

/// Rough text width estimate in pt, matching the exporter's estimator:
/// CJK glyphs are ~1 em wide, Latin ~0.55 em.
///
/// This is only a rough heuristic (flat 0.55 em for Latin). It is used
/// where real font metrics are unavailable (SVG text anchoring without a
/// loaded font, math layout). Body text uses `FontMetrics` instead: the
/// heuristic underestimates wide capitals (O/M/D/W are ~0.75–0.95 em),
/// which made pieces overlap in headings ("OpenMD v6" rendered as
/// "OpenMDv6").
pub fn text_width_pt(text: &str, size_pt: f32) -> f32 {
    text.chars()
        .map(|c| if (c as u32) >= 0x2E80 { size_pt } else { size_pt * 0.55 })
        .sum()
}

/// Real glyph advances for the font used in the PDF, measured with
/// ttf-parser from the font file bytes. Glyph presence/advances are
/// cached per character: re-parsing the face for every measurement
/// made long formulas (`x+x+...` with thousands of nodes, each
/// measured and drawn separately) superlinearly slow in practice.
pub struct FontMetrics {
    /// Font file bytes, shared (`Arc`) with the copy handed to
    /// printpdf so a 19 MB system CJK TTC is not cloned per export.
    data: std::sync::Arc<[u8]>,
    face_index: u32,
    units_per_em: f32,
    /// char -> (glyph id, advance in em) cache. The glyph id is
    /// what `draw_text` writes to the PDF content stream.
    cache: std::cell::RefCell<std::collections::HashMap<char, (Option<u16>, Option<f32>)>>,
}

impl FontMetrics {
    /// Parse the first usable face of a font file (for a TTC, face 0 —
    /// the same face printpdf/allsorts renders with; Latin/CJK advances
    /// agree across faces). Falls back to the heuristic when unparseable.
    #[cfg(test)]
    pub fn from_bytes(data: Vec<u8>) -> FontMetrics {
        FontMetrics::from_arc(data.into())
    }

    /// Like [`FontMetrics::from_bytes`] but sharing the bytes with
    /// the caller (the PDF exporter hands the same `Arc` to
    /// printpdf as a `Cursor`, avoiding a second copy of a large
    /// system font file).
    pub fn from_arc(data: std::sync::Arc<[u8]>) -> FontMetrics {
        for idx in 0..10u32 {
            let upm = ttf_parser::Face::parse(&data, idx)
                .ok()
                .map(|face| face.units_per_em() as f32);
            if let Some(units_per_em) = upm {
                return FontMetrics {
                    data,
                    face_index: idx,
                    units_per_em,
                    cache: std::cell::RefCell::new(std::collections::HashMap::new()),
                };
            }
        }
        FontMetrics::fallback()
    }

    /// Heuristic-only metrics (used by tests that draw with a builtin
    /// font, where no font file exists).
    pub fn fallback() -> FontMetrics {
        FontMetrics {
            data: std::sync::Arc::from(&[][..]),
            face_index: 0,
            units_per_em: 1000.0,
            cache: std::cell::RefCell::new(std::collections::HashMap::new()),
        }
    }

    #[allow(dead_code)]
    pub fn is_fallback(&self) -> bool {
        self.data.is_empty()
    }

    /// True when the font's cmap has a glyph for `c`. The embedded
    /// subset lacks many math symbols (⟨ ⋃ ⟹ ⌊ …); `pdf_tex` uses
    /// this to substitute a covered approximation instead of
    /// silently rendering blank. Heuristic metrics (no font file)
    /// only claim ASCII.
    pub fn has_glyph(&self, c: char) -> bool {
        if self.data.is_empty() {
            return c.is_ascii() && !c.is_ascii_control();
        }
        self.glyph_info(&[c])[0].0.is_some()
    }

    /// Glyph ids for `text` in this face (characters the face does
    /// not cover are skipped, matching printpdf's old `write_text`
    /// behaviour). Cached per character.
    pub fn glyph_ids(&self, text: &str) -> Vec<u16> {
        let chars: Vec<char> = text.chars().collect();
        self.glyph_info(&chars)
            .into_iter()
            .filter_map(|(gid, _)| gid)
            .collect()
    }

    /// (glyph id, advance in em) for each char, using the cache;
    /// the face is parsed at most once per call, and only when a
    /// character is not yet cached.
    fn glyph_info(&self, chars: &[char]) -> Vec<(Option<u16>, Option<f32>)> {
        let mut out: Vec<Option<(Option<u16>, Option<f32>)>> = {
            let cache = self.cache.borrow();
            chars.iter().map(|c| cache.get(c).copied()).collect()
        };
        if out.iter().any(|o| o.is_none()) {
            let face = ttf_parser::Face::parse(&self.data, self.face_index).ok();
            let mut cache = self.cache.borrow_mut();
            if cache.len() > 65_536 {
                cache.clear();
            }
            for (c, slot) in chars.iter().zip(out.iter_mut()) {
                if slot.is_none() {
                    let info = match &face {
                        Some(face) => match face.glyph_index(*c) {
                            Some(g) => (
                                Some(g.0),
                                face.glyph_hor_advance(g)
                                    .map(|adv| adv as f32 / self.units_per_em),
                            ),
                            None => (None, None),
                        },
                        None => (None, None),
                    };
                    cache.insert(*c, info);
                    *slot = Some(info);
                }
            }
        }
        out.into_iter().map(|o| o.unwrap_or((None, None))).collect()
    }

    /// Width of `text` in pt at `size_pt`, from real glyph advances.
    /// Glyphs missing from the font fall back to the heuristic
    /// (CJK 1 em, Latin 0.55 em).
    pub fn width_pt(&self, text: &str, size: f32) -> f32 {
        if self.data.is_empty() {
            return text_width_pt(text, size);
        }
        let chars: Vec<char> = text.chars().collect();
        self.glyph_info(&chars)
            .iter()
            .zip(chars.iter())
            .map(|((_, adv), c)| match adv {
                Some(adv) => adv * size,
                None => {
                    if (*c as u32) >= 0x2E80 {
                        size
                    } else {
                        size * 0.55
                    }
                }
            })
            .sum()
    }
}


/// Draw `text` at (`x_mm`, `y_mm`) baseline, writing glyph ids
/// directly instead of going through printpdf's `use_text`.
///
/// Why not `use_text`: printpdf 0.7's `write_text` clones the
/// whole `DirectFontRef` on every call (`get_font(..).cloned()`),
/// which clones the embedded font's raw bytes — 19 MB for a
/// system Noto CJK TTC — once per text run. On a long document
/// that memcpy dominated PDF export (measured ~2.5 s for 99 KB
/// of plain text, almost all of it font-byte cloning). Writing
/// the `BT/Tf/Td/Tj/ET` operations ourselves with cached glyph
/// ids avoids the clone entirely; the emitted content stream is
/// the same shape printpdf would have produced.
///
/// `oblique` applies a synthetic-italic shear via the text matrix
/// (for scripts/faces with no true italic, e.g. CJK). `actual_text`
/// wraps the run in an `/ActualText` marked-content span so text
/// extraction yields the logical string even when the drawn
/// glyphs are shaped/reordered (Arabic presentation forms in
/// visual order).
#[allow(clippy::too_many_arguments)]
pub fn draw_text(
    layer: &PdfLayerReference,
    text: &str,
    size_pt: f32,
    x_mm: f32,
    y_mm: f32,
    font: &IndirectFontRef,
    metrics: &FontMetrics,
    oblique: bool,
    actual_text: Option<&str>,
) {
    if text.is_empty() {
        return;
    }
    if metrics.is_fallback() {
        // Built-in font (tests): no glyph ids available, use
        // printpdf's WinAnsi encoding path.
        layer.use_text(text.to_string(), size_pt, Mm(x_mm), Mm(y_mm), font);
        return;
    }
    use printpdf::lopdf::{Dictionary, Object, StringFormat};
    if let Some(actual) = actual_text {
        let mut bytes = vec![0xFE, 0xFF];
        for u in actual.encode_utf16() {
            bytes.extend_from_slice(&u.to_be_bytes());
        }
        let mut dict = Dictionary::new();
        dict.set(
            "ActualText",
            Object::String(bytes, StringFormat::Hexadecimal),
        );
        layer.add_operation(printpdf::lopdf::content::Operation::new(
            "BDC",
            vec![Object::Name(b"Span".to_vec()), Object::Dictionary(dict)],
        ));
    }
    layer.begin_text_section();
    layer.set_font(font, size_pt);
    if oblique {
        // Shear x by tan(12°) of y (synthetic oblique). The text
        // matrix is in unscaled text space, so the shear factor is
        // size-independent; e/f are the baseline origin in pt.
        let mm_to_pt = 72.0 / 25.4;
        layer.set_text_matrix(TextMatrix::Raw([
            1.0,
            0.0,
            0.2126,
            1.0,
            x_mm * mm_to_pt,
            y_mm * mm_to_pt,
        ]));
    } else {
        layer.set_text_cursor(Mm(x_mm), Mm(y_mm));
    }
    layer.write_codepoints(metrics.glyph_ids(text));
    layer.end_text_section();
    if actual_text.is_some() {
        layer.add_operation(printpdf::lopdf::content::Operation::new(
            "EMC",
            vec![],
        ));
    }
}

/// Parse a length like "12", "12.5", "12px" or "100%".
fn parse_len(s: &str) -> Option<f32> {
    let s = s.trim().trim_end_matches("px");
    s.parse::<f32>().ok()
}

/// Parse an SVG paint value (`#rrggbb`, `#rgb`, a few names, or `none`).
fn parse_color(s: &str) -> Option<Rgb> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("none") || s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        let hex = hex.trim();
        let (r, g, b) = match hex.len() {
            3 => {
                let h = |i: usize| u8::from_str_radix(&hex[i..i + 1].repeat(2), 16).ok();
                (h(0)?, h(1)?, h(2)?)
            }
            6 => (
                u8::from_str_radix(&hex[0..2], 16).ok()?,
                u8::from_str_radix(&hex[2..4], 16).ok()?,
                u8::from_str_radix(&hex[4..6], 16).ok()?,
            ),
            _ => return None,
        };
        return Some(Rgb::new(
            r as f32 / 255.0,
            g as f32 / 255.0,
            b as f32 / 255.0,
            None,
        ));
    }
    // A few named colors the generators may emit.
    let (r, g, b) = match s.to_ascii_lowercase().as_str() {
        "black" => (0, 0, 0),
        "white" => (255, 255, 255),
        "red" => (255, 0, 0),
        "green" => (0, 128, 0),
        "blue" => (0, 0, 255),
        "gray" | "grey" => (128, 128, 128),
        "lightgray" | "lightgrey" => (211, 211, 211),
        "yellow" => (255, 255, 0),
        "orange" => (255, 165, 0),
        "purple" => (128, 0, 128),
        _ => return None,
    };
    Some(Rgb::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, None))
}

/// Unescape the XML entities the generators emit in labels.
fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(semi) = rest.find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..semi];
        match ent {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                if let Ok(n) = u32::from_str_radix(&ent[2..], 16) {
                    if let Some(c) = char::from_u32(n) {
                        out.push(c);
                    }
                }
            }
            _ if let Some(num) = ent.strip_prefix('#') => {
                if let Ok(n) = num.parse::<u32>() {
                    if let Some(c) = char::from_u32(n) {
                        out.push(c);
                    }
                }
            }
            _ => {
                out.push('&');
                out.push_str(ent);
                out.push(';');
            }
        }
        rest = &rest[semi + 1..];
    }
    out.push_str(rest);
    out
}

// ---------------------------------------------------------------------------
// 2D affine transform (SVG `transform` attribute)
// ---------------------------------------------------------------------------

/// `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
#[derive(Debug, Clone, Copy)]
struct Transform {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl Transform {
    fn identity() -> Self {
        Transform { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 }
    }

    /// `self` after `other` (apply `other` first, then `self`).
    fn then(self, other: Transform) -> Transform {
        Transform {
            a: self.a * other.a + self.c * other.b,
            b: self.b * other.a + self.d * other.b,
            c: self.a * other.c + self.c * other.d,
            d: self.b * other.c + self.d * other.d,
            e: self.a * other.e + self.c * other.f + self.e,
            f: self.b * other.e + self.d * other.f + self.f,
        }
    }

    fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    /// Uniform scale factor (for stroke widths under a scaled transform).
    fn scale(self) -> f32 {
        ((self.a * self.a + self.b * self.b).sqrt()
            + (self.c * self.c + self.d * self.d).sqrt())
            / 2.0
    }
}

/// Parse `translate(...)`, `rotate(...)`, `scale(...)`, `matrix(...)`.
fn parse_transform(s: &str) -> Transform {
    let mut t = Transform::identity();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Read a function name.
        let start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphabetic()) {
            i += 1;
        }
        if i == start {
            i += 1;
            continue;
        }
        let name = &s[start..i];
        // Read the parenthesised argument list.
        while i < bytes.len() && bytes[i] != b'(' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let close = match s[i..].find(')') {
            Some(c) => i + c,
            None => break,
        };
        let args: Vec<f32> = s[i + 1..close]
            .split(|c: char| c == ' ' || c == ',')
            .filter(|a| !a.is_empty())
            .filter_map(|a| a.parse().ok())
            .collect();
        i = close + 1;
        let local = match name {
            "translate" => Transform {
                e: args.first().copied().unwrap_or(0.0),
                f: args.get(1).copied().unwrap_or(0.0),
                ..Transform::identity()
            },
            "scale" => {
                let sx = args.first().copied().unwrap_or(1.0);
                let sy = args.get(1).copied().unwrap_or(sx);
                Transform { a: sx, d: sy, ..Transform::identity() }
            }
            "rotate" => {
                let ang = args.first().copied().unwrap_or(0.0).to_radians();
                let (sin, cos) = ang.sin_cos();
                let rot = Transform {
                    a: cos,
                    b: sin,
                    c: -sin,
                    d: cos,
                    ..Transform::identity()
                };
                if args.len() >= 3 {
                    // rotate(a, cx, cy) = T(cx,cy) * R * T(-cx,-cy)
                    let (cx, cy) = (args[1], args[2]);
                    let pre = Transform { e: cx, f: cy, ..Transform::identity() };
                    let post = Transform { e: -cx, f: -cy, ..Transform::identity() };
                    pre.then(rot).then(post)
                } else {
                    rot
                }
            }
            "matrix" if args.len() >= 6 => Transform {
                a: args[0],
                b: args[1],
                c: args[2],
                d: args[3],
                e: args[4],
                f: args[5],
            },
            _ => Transform::identity(),
        };
        t = t.then(local);
    }
    t
}

// ---------------------------------------------------------------------------
// Tag scanner
// ---------------------------------------------------------------------------

struct Tag {
    name: String,
    attrs: Vec<(String, String)>,
    self_closing: bool,
    is_end: bool,
}

impl Tag {
    fn attr(&self, name: &str) -> Option<&str> {
        if let Some(v) = self
            .attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
        {
            return Some(v);
        }
        // Fall back to a `style="fill:#fff;stroke:#555"` declaration.
        let style = self.attrs.iter().find(|(n, _)| n == "style")?.1.as_str();
        for decl in style.split(';') {
            if let Some((k, v)) = decl.split_once(':') {
                if k.trim().eq_ignore_ascii_case(name) {
                    return Some(v.trim());
                }
            }
        }
        None
    }

    fn attr_f(&self, name: &str, default: f32) -> f32 {
        self.attr(name).and_then(parse_len).unwrap_or(default)
    }
}

struct Parser<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Parser { s, pos: 0 }
    }

    /// Text up to the next `<`, from the current position.
    fn text_until_tag(&mut self) -> &'a str {
        let start = self.pos;
        match self.s[self.pos..].find('<') {
            Some(i) => {
                self.pos += i;
                &self.s[start..self.pos]
            }
            None => {
                self.pos = self.s.len();
                &self.s[start..]
            }
        }
    }

    /// Next tag, or `None` at end of input. Comments / PIs / doctype are skipped.
    fn next_tag(&mut self) -> Option<Tag> {
        loop {
            let lt = self.s[self.pos..].find('<')? + self.pos;
            // Skip comments, processing instructions, doctype.
            if self.s[lt..].starts_with("<!--") {
                match self.s[lt + 4..].find("-->") {
                    Some(e) => {
                        self.pos = lt + 4 + e + 3;
                        continue;
                    }
                    None => return None,
                }
            }
            if self.s[lt..].starts_with("<?") || self.s[lt..].starts_with("<!") {
                match self.s[lt..].find('>') {
                    Some(e) => {
                        self.pos = lt + e + 1;
                        continue;
                    }
                    None => return None,
                }
            }
            let gt = self.s[lt..].find('>')? + lt;
            let mut inner = &self.s[lt + 1..gt];
            self.pos = gt + 1;
            let mut is_end = false;
            if let Some(rest) = inner.strip_prefix('/') {
                is_end = true;
                inner = rest;
            }
            let mut self_closing = false;
            if inner.ends_with('/') {
                self_closing = true;
                inner = &inner[..inner.len() - 1];
            }
            let inner = inner.trim();
            let name_end = inner
                .find(|c: char| c.is_whitespace())
                .unwrap_or(inner.len());
            let name = inner[..name_end].to_ascii_lowercase();
            let mut attrs = Vec::new();
            let rest = inner[name_end..].trim_start();
            parse_attrs(rest, &mut attrs);
            return Some(Tag { name, attrs, self_closing, is_end });
        }
    }
}

fn parse_attrs(s: &str, out: &mut Vec<(String, String)>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let start = i;
        while i < b.len() && b[i] != b'=' && !(b[i] as char).is_whitespace() {
            i += 1;
        }
        if i == start {
            break;
        }
        let name = s[start..i].to_ascii_lowercase();
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != b'=' {
            // Valueless attribute; treat as empty.
            out.push((name, String::new()));
            continue;
        }
        i += 1;
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            out.push((name, String::new()));
            break;
        }
        let (value, next) = if b[i] == b'"' || b[i] == b'\'' {
            let q = b[i];
            match s[i + 1..].find(q as char) {
                Some(e) => (s[i + 1..i + 1 + e].to_string(), i + 1 + e + 1),
                None => (s[i + 1..].to_string(), s.len()),
            }
        } else {
            let st = i;
            while i < b.len() && !(b[i] as char).is_whitespace() {
                i += 1;
            }
            (s[st..i].to_string(), i)
        };
        out.push((name, value));
        i = next;
    }
}

// ---------------------------------------------------------------------------
// Path data (`d` attribute)
// ---------------------------------------------------------------------------

/// Flatten path commands into point runs. Each run is a subpath; `closed`
/// marks a `Z`. Quadratic/cubic segments are subdivided into line pieces.
fn flatten_path(d: &str) -> Vec<(Vec<(f32, f32)>, bool)> {
    let mut runs: Vec<(Vec<(f32, f32)>, bool)> = Vec::new();
    let mut cur: Vec<(f32, f32)> = Vec::new();
    let mut closed = false;
    let mut cx = 0.0f32;
    let mut cy = 0.0f32;
    let mut start_x = 0.0f32;
    let mut start_y = 0.0f32;

    // Tokenize into commands and numbers.
    #[derive(Debug)]
    enum Tok {
        Cmd(char),
        Num(f32),
    }
    let mut toks: Vec<Tok> = Vec::new();
    let b = d.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i] as char;
        if c.is_ascii_alphabetic() {
            toks.push(Tok::Cmd(c));
            i += 1;
        } else if c == '-' || c == '+' || c == '.' || c.is_ascii_digit() {
            let st = i;
            i += 1;
            while i < b.len() {
                let c2 = b[i] as char;
                if c2.is_ascii_digit() || c2 == '.' || c2 == 'e' || c2 == 'E' {
                    i += 1;
                } else if (c2 == '-' || c2 == '+') && i > st && (b[i - 1] == b'e' || b[i - 1] == b'E') {
                    i += 1;
                } else {
                    break;
                }
            }
            if let Ok(n) = d[st..i].parse::<f32>() {
                toks.push(Tok::Num(n));
            }
        } else {
            i += 1;
        }
    }

    let mut ti = 0;
    let mut cmd = 'M';
    let num = |ti: &mut usize| -> Option<f32> {
        match toks.get(*ti) {
            Some(Tok::Num(n)) => {
                *ti += 1;
                Some(*n)
            }
            _ => None,
        }
    };
    let flush = |cur: &mut Vec<(f32, f32)>, closed: &mut bool, runs: &mut Vec<(Vec<(f32, f32)>, bool)>| {
        if cur.len() >= 2 {
            runs.push((std::mem::take(cur), *closed));
        } else {
            cur.clear();
        }
        *closed = false;
    };

    while ti < toks.len() {
        match toks[ti] {
            Tok::Cmd(c) => {
                cmd = c;
                ti += 1;
                if c == 'Z' || c == 'z' {
                    if !cur.is_empty() {
                        cur.push((start_x, start_y));
                    }
                    closed = true;
                    cx = start_x;
                    cy = start_y;
                    flush(&mut cur, &mut closed, &mut runs);
                    cmd = 'M';
                }
            }
            Tok::Num(_) => {
                let rel = cmd.is_ascii_lowercase();
                match cmd.to_ascii_uppercase() {
                    'M' => {
                        let (Some(x), Some(y)) = (num(&mut ti), num(&mut ti)) else { break };
                        let (x, y) = if rel { (cx + x, cy + y) } else { (x, y) };
                        if !cur.is_empty() {
                            flush(&mut cur, &mut closed, &mut runs);
                        }
                        cx = x;
                        cy = y;
                        start_x = x;
                        start_y = y;
                        cur.push((x, y));
                        cmd = if rel { 'l' } else { 'L' };
                    }
                    'L' => {
                        let (Some(x), Some(y)) = (num(&mut ti), num(&mut ti)) else { break };
                        let (x, y) = if rel { (cx + x, cy + y) } else { (x, y) };
                        cx = x;
                        cy = y;
                        cur.push((x, y));
                    }
                    'H' => {
                        let Some(x) = num(&mut ti) else { break };
                        let x = if rel { cx + x } else { x };
                        cx = x;
                        cur.push((x, cy));
                    }
                    'V' => {
                        let Some(y) = num(&mut ti) else { break };
                        let y = if rel { cy + y } else { y };
                        cy = y;
                        cur.push((cx, y));
                    }
                    'Q' => {
                        let (Some(x1), Some(y1), Some(x2), Some(y2)) =
                            (num(&mut ti), num(&mut ti), num(&mut ti), num(&mut ti))
                        else {
                            break;
                        };
                        let (x1, y1) = if rel { (cx + x1, cy + y1) } else { (x1, y1) };
                        let (x2, y2) = if rel { (cx + x2, cy + y2) } else { (x2, y2) };
                        let (x0, y0) = (cx, cy);
                        for s in 1..=8 {
                            let t = s as f32 / 8.0;
                            let mt = 1.0 - t;
                            cur.push((
                                mt * mt * x0 + 2.0 * mt * t * x1 + t * t * x2,
                                mt * mt * y0 + 2.0 * mt * t * y1 + t * t * y2,
                            ));
                        }
                        cx = x2;
                        cy = y2;
                    }
                    'C' => {
                        // Out-of-contract command, handled anyway so a
                        // future generator using curves still renders.
                        let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x3), Some(y3)) = (
                            num(&mut ti),
                            num(&mut ti),
                            num(&mut ti),
                            num(&mut ti),
                            num(&mut ti),
                            num(&mut ti),
                        ) else {
                            break;
                        };
                        let (x1, y1) = if rel { (cx + x1, cy + y1) } else { (x1, y1) };
                        let (x2, y2) = if rel { (cx + x2, cy + y2) } else { (x2, y2) };
                        let (x3, y3) = if rel { (cx + x3, cy + y3) } else { (x3, y3) };
                        let (x0, y0) = (cx, cy);
                        for s in 1..=8 {
                            let t = s as f32 / 8.0;
                            let mt = 1.0 - t;
                            cur.push((
                                mt * mt * mt * x0
                                    + 3.0 * mt * mt * t * x1
                                    + 3.0 * mt * t * t * x2
                                    + t * t * t * x3,
                                mt * mt * mt * y0
                                    + 3.0 * mt * mt * t * y1
                                    + 3.0 * mt * t * t * y2
                                    + t * t * t * y3,
                            ));
                        }
                        cx = x3;
                        cy = y3;
                    }
                    'A' => {
                        // Elliptical arc: rx ry rotation large-arc sweep x y.
                        let (Some(rx), Some(ry), Some(_rot), Some(large), Some(sweep), Some(x), Some(y)) = (
                            num(&mut ti),
                            num(&mut ti),
                            num(&mut ti),
                            num(&mut ti),
                            num(&mut ti),
                            num(&mut ti),
                            num(&mut ti),
                        ) else {
                            break;
                        };
                        let (x, y) = if rel { (cx + x, cy + y) } else { (x, y) };
                        for p in arc_points(cx, cy, rx.abs(), ry.abs(), large != 0.0, sweep != 0.0, x, y) {
                            cur.push(p);
                        }
                        cx = x;
                        cy = y;
                    }
                    _ => break,
                }
            }
        }
    }
    flush(&mut cur, &mut closed, &mut runs);
    runs
}

/// Sample an SVG elliptical arc (axis-aligned; the x-axis-rotation is
/// ignored — the generators only emit unrotated arcs) from (`x0`,`y0`)
/// to (`x1`,`y1`), excluding the start point, including the end.
fn arc_points(
    x0: f32,
    y0: f32,
    mut rx: f32,
    mut ry: f32,
    large_arc: bool,
    sweep: bool,
    x1: f32,
    y1: f32,
) -> Vec<(f32, f32)> {
    if rx < 0.01 || ry < 0.01 || ((x1 - x0).abs() < 0.01 && (y1 - y0).abs() < 0.01) {
        return vec![(x1, y1)];
    }
    // Endpoint -> centre conversion (SVG spec F.6.5, rotation = 0).
    let (dx, dy) = ((x0 - x1) / 2.0, (y0 - y1) / 2.0);
    let lambda = dx * dx / (rx * rx) + dy * dy / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let num = (rx * rx * ry * ry - rx * rx * dy * dy - ry * ry * dx * dx).max(0.0);
    let den = rx * rx * dy * dy + ry * ry * dx * dx;
    let co = if den > 0.0 { (num / den).sqrt() } else { 0.0 };
    let sign = if large_arc != sweep { 1.0 } else { -1.0 };
    let ccx = sign * co * rx * dy / ry + (x0 + x1) / 2.0;
    let ccy = -sign * co * ry * dx / rx + (y0 + y1) / 2.0;
    let angle = |ux: f32, uy: f32, vx: f32, vy: f32| -> f32 {
        let dot = ux * vx + uy * vy;
        let len = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).sqrt();
        let mut a = (dot / len.max(1e-9)).clamp(-1.0, 1.0).acos();
        if ux * vy - uy * vx < 0.0 {
            a = -a;
        }
        a
    };
    let start = angle(1.0, 0.0, (x0 - ccx) / rx, (y0 - ccy) / ry);
    let mut delta = angle(
        (x0 - ccx) / rx,
        (y0 - ccy) / ry,
        (x1 - ccx) / rx,
        (y1 - ccy) / ry,
    );
    if sweep && delta < 0.0 {
        delta += std::f32::consts::TAU;
    }
    if !sweep && delta > 0.0 {
        delta -= std::f32::consts::TAU;
    }
    let steps = ((delta.abs().to_degrees() / 6.0).ceil() as usize).clamp(2, 72);
    (1..=steps)
        .map(|i| {
            let a = start + delta * (i as f32) / (steps as f32);
            (ccx + rx * a.cos(), ccy + ry * a.sin())
        })
        .collect()
}

/// Parse a `points="x,y x,y ..."` attribute.
fn parse_points(s: &str) -> Vec<(f32, f32)> {
    s.split(|c: char| c == ' ' || c == ',')
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.parse::<f32>().ok())
        .collect::<Vec<f32>>()
        .chunks(2)
        .filter_map(|c| if c.len() == 2 { Some((c[0], c[1])) } else { None })
        .collect()
}

// ---------------------------------------------------------------------------
// Renderer
// ---------------------------------------------------------------------------

/// Drawing context: layer, origin, scale, font, and the transform stack.
struct Ctx<'a> {
    layer: &'a PdfLayerReference,
    font: &'a IndirectFontRef,
    metrics: &'a FontMetrics,
    /// PDF mm of the SVG origin (top-left corner of the diagram).
    x0: f32,
    /// PDF mm of the SVG top edge.
    top: f32,
    /// mm per SVG unit.
    scale: f32,
    /// Transform stack (outermost first); innermost applied first.
    stack: Vec<Transform>,
}

impl<'a> Ctx<'a> {
    fn transform(&self) -> Transform {
        // Compose outermost..innermost: total = outer.then(inner) applied
        // as outer(inner(p)); fold from the outside in.
        let mut t = Transform::identity();
        for local in &self.stack {
            t = t.then(*local);
        }
        t
    }

    /// Map an SVG point to PDF mm (x right, y up from page bottom).
    fn map(&self, x: f32, y: f32) -> (f32, f32) {
        let (tx, ty) = self.transform().apply(x, y);
        (self.x0 + tx * self.scale, self.top - ty * self.scale)
    }

    fn map_pt(&self, x: f32, y: f32) -> Point {
        let (mx, my) = self.map(x, y);
        Point::new(Mm(mx), Mm(my))
    }

    /// Stroke width in pt for a given SVG stroke-width (px).
    fn stroke_pt(&self, w_px: f32) -> f32 {
        (w_px * self.transform().scale() * self.scale / 0.3528).max(0.25)
    }

    fn set_stroke(&self, tag: &Tag) {
        if let Some(c) = tag.attr("stroke").and_then(parse_color) {
            self.layer.set_outline_color(Color::Rgb(c));
        }
        let w = tag.attr_f("stroke-width", 1.0);
        self.layer.set_outline_thickness(self.stroke_pt(w));
        match tag.attr("stroke-dasharray") {
            Some(d) if !d.trim().is_empty() && !d.trim().eq_ignore_ascii_case("none") => {
                let nums: Vec<i64> = d
                    .split(|c: char| c == ' ' || c == ',')
                    .filter(|t| !t.is_empty())
                    .filter_map(|t| t.parse::<f32>().ok())
                    .map(|v| ((v * self.transform().scale() * self.scale / 0.3528) as i64).max(1))
                    .collect();
                if !nums.is_empty() {
                    let dash_1 = nums[0];
                    let gap_1 = nums.get(1).copied().unwrap_or(dash_1);
                    self.layer.set_line_dash_pattern(LineDashPattern {
                        offset: 0,
                        dash_1: Some(dash_1),
                        gap_1: Some(gap_1),
                        dash_2: nums.get(2).copied(),
                        gap_2: nums.get(3).copied(),
                        dash_3: None,
                        gap_3: None,
                    });
                    return;
                }
                self.clear_dash();
            }
            _ => self.clear_dash(),
        }
    }

    fn clear_dash(&self) {
        self.layer.set_line_dash_pattern(LineDashPattern {
            offset: 0,
            dash_1: None,
            gap_1: None,
            dash_2: None,
            gap_2: None,
            dash_3: None,
            gap_3: None,
        });
    }

    /// Fill colour of a shape, if any (`fill` absent defaults to black).
    fn fill(&self, tag: &Tag) -> Option<Rgb> {
        match tag.attr("fill") {
            Some(v) => parse_color(v),
            None => Some(Rgb::new(0.0, 0.0, 0.0, None)),
        }
    }

    /// Paint a point list as a filled and/or stroked shape.
    fn paint_points(&self, pts: &[(f32, f32)], closed: bool, tag: &Tag) {
        if pts.len() < 2 {
            return;
        }
        // `<line>`/`<polyline>` are open shapes: an absent `fill` must
        // not become the SVG default black fill (that would paint a
        // filled blob under a radar/journey polyline).
        let fill = if matches!(tag.name.as_str(), "line" | "polyline") {
            tag.attr("fill").and_then(parse_color)
        } else {
            self.fill(tag)
        };
        let stroke = tag.attr("stroke").and_then(parse_color);
        let mapped: Vec<(Point, bool)> = pts.iter().map(|&(x, y)| (self.map_pt(x, y), false)).collect();
        match (fill, stroke) {
            (Some(f), Some(_)) => {
                self.layer.set_fill_color(Color::Rgb(f));
                self.set_stroke(tag);
                self.layer.add_polygon(Polygon {
                    rings: vec![mapped],
                    mode: PaintMode::FillStroke,
                    winding_order: printpdf::path::WindingOrder::NonZero,
                });
            }
            (Some(f), None) => {
                self.layer.set_fill_color(Color::Rgb(f));
                self.layer.add_polygon(Polygon {
                    rings: vec![mapped],
                    mode: PaintMode::Fill,
                    winding_order: printpdf::path::WindingOrder::NonZero,
                });
            }
            (None, Some(_)) => {
                self.set_stroke(tag);
                self.layer.add_line(Line {
                    points: mapped,
                    is_closed: closed,
                });
            }
            (None, None) => {}
        }
    }

    /// Draw an arrowhead at the end of a polyline, in the direction of its
    /// last segment. `open` draws just the two wings (the `arrow-open`
    /// marker); otherwise a filled triangle.
    fn arrowhead(&self, pts: &[(f32, f32)], stroke_w_px: f32, open: bool, color: Rgb) {
        if pts.len() < 2 {
            return;
        }
        let (x2, y2) = pts[pts.len() - 1];
        let (x1, y1) = pts[pts.len() - 2];
        let (dx, dy) = (x2 - x1, y2 - y1);
        let len = (dx * dx + dy * dy).sqrt();
        if len < 0.01 {
            return;
        }
        let (ux, uy) = (dx / len, dy / len);
        let (px, py) = (-uy, ux);
        let sw = stroke_w_px.max(1.0);
        let tip_len = 9.0 * sw;
        let half_w = 4.5 * sw;
        let (bx, by) = (x2 - ux * tip_len, y2 - uy * tip_len);
        let l = (bx + px * half_w, by + py * half_w);
        let r = (bx - px * half_w, by - py * half_w);
        if open {
            self.layer.set_outline_color(Color::Rgb(color));
            self.layer
                .set_outline_thickness(self.stroke_pt(stroke_w_px));
            self.clear_dash();
            self.layer.add_line(Line {
                points: vec![
                    (self.map_pt(l.0, l.1), false),
                    (self.map_pt(x2, y2), false),
                    (self.map_pt(r.0, r.1), false),
                ],
                is_closed: false,
            });
        } else {
            self.layer.set_fill_color(Color::Rgb(color));
            self.layer.add_polygon(Polygon {
                rings: vec![vec![
                    (self.map_pt(x2, y2), false),
                    (self.map_pt(l.0, l.1), false),
                    (self.map_pt(r.0, r.1), false),
                ]],
                mode: PaintMode::Fill,
                winding_order: printpdf::path::WindingOrder::NonZero,
            });
        }
    }

    fn draw_rect(&self, tag: &Tag) {
        let (x, y) = (tag.attr_f("x", 0.0), tag.attr_f("y", 0.0));
        let (w, h) = (tag.attr_f("width", 0.0), tag.attr_f("height", 0.0));
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        // Rounded corners: printpdf's Rect has no radius, so trace the
        // outline as a polygon (fill + stroke via paint_points).
        // SVG: an absent rx defaults to ry and vice versa.
        let rx = tag.attr_f("rx", tag.attr_f("ry", 0.0)).clamp(0.0, w / 2.0);
        let ry = tag.attr_f("ry", rx).clamp(0.0, h / 2.0);
        if rx > 0.05 && ry > 0.05 {
            let mut pts: Vec<(f32, f32)> = Vec::new();
            // Corner centres, starting top-right, clockwise (SVG y down).
            let corners = [
                (x + w - rx, y + ry, -90.0f32),
                (x + w - rx, y + h - ry, 0.0),
                (x + rx, y + h - ry, 90.0),
                (x + rx, y + ry, 180.0),
            ];
            for (ccx, ccy, start_deg) in corners {
                for i in 0..=4 {
                    let a = (start_deg + i as f32 * 22.5).to_radians();
                    pts.push((ccx + rx * a.cos(), ccy + ry * a.sin()));
                }
            }
            self.paint_points(&pts, true, tag);
            return;
        }
        let (x1, y_top) = self.map(x, y);
        let (x2, y_bot) = self.map(x + w, y + h);
        let (llx, lly) = (x1.min(x2), y_bot.min(y_top));
        let (urx, ury) = (x1.max(x2), y_bot.max(y_top));
        let fill = self.fill(tag);
        let stroke = tag.attr("stroke").and_then(parse_color);
        let mode = match (&fill, &stroke) {
            (Some(_), Some(_)) => PaintMode::FillStroke,
            (Some(_), None) => PaintMode::Fill,
            (None, Some(_)) => PaintMode::Stroke,
            (None, None) => return,
        };
        if let Some(f) = fill {
            self.layer.set_fill_color(Color::Rgb(f));
        }
        if stroke.is_some() {
            self.set_stroke(tag);
        }
        self.layer.add_rect(
            PdfRect::new(Mm(llx), Mm(lly), Mm(urx), Mm(ury)).with_mode(mode),
        );
    }

    fn draw_ellipse(&self, tag: &Tag, circle: bool) {
        let (cx, cy) = (tag.attr_f("cx", 0.0), tag.attr_f("cy", 0.0));
        let (rx, ry) = if circle {
            let r = tag.attr_f("r", 0.0);
            (r, r)
        } else {
            (tag.attr_f("rx", 0.0), tag.attr_f("ry", 0.0))
        };
        if rx <= 0.0 || ry <= 0.0 {
            return;
        }
        let mut pts = Vec::with_capacity(33);
        for i in 0..=32 {
            let a = i as f32 / 32.0 * std::f32::consts::TAU;
            pts.push((cx + rx * a.cos(), cy + ry * a.sin()));
        }
        self.paint_points(&pts, true, tag);
    }

    fn draw_text(&self, tag: &Tag, raw: &str) {
        let text = unescape_xml(raw.trim());
        if text.is_empty() {
            return;
        }
        let size_px = tag.attr_f("font-size", 15.0);
        let size_pt = size_px * 0.75;
        let (mut x, y) = (tag.attr_f("x", 0.0), tag.attr_f("y", 0.0));
        let w_pt = self.metrics.width_pt(&text, size_pt);
        match tag.attr("text-anchor").unwrap_or("start") {
            "middle" => x -= (w_pt * 0.3528) / self.scale / 2.0,
            "end" => x -= (w_pt * 0.3528) / self.scale,
            _ => {}
        }
        match tag.attr("fill") {
            // Explicit `fill="none"` text is invisible; absent fill is
            // the SVG default black.
            Some(v) => match parse_color(v) {
                Some(c) => self.layer.set_fill_color(Color::Rgb(c)),
                None => return,
            },
            None => self
                .layer
                .set_fill_color(Color::Rgb(Rgb::new(0.0, 0.0, 0.0, None))),
        }
        let (px, py) = self.map(x, y);
        draw_text(
            self.layer,
            &text,
            size_pt,
            px,
            py,
            self.font,
            self.metrics,
            false,
            None,
        );
        // `font-weight="bold"`/`700`: only one PDF font is available,
        // so fake it with a second pass offset by a hair (in mm).
        let bold = match tag.attr("font-weight") {
            Some(v) => {
                let v = v.trim();
                v.eq_ignore_ascii_case("bold")
                    || v.eq_ignore_ascii_case("bolder")
                    || v.parse::<f32>().map(|n| n >= 600.0).unwrap_or(false)
            }
            None => false,
        };
        if bold {
            let dx_mm = size_pt * 0.03 * 0.3528;
            draw_text(
                self.layer,
                &text,
                size_pt,
                px + dx_mm,
                py,
                self.font,
                self.metrics,
                false,
                None,
            );
        }
    }
}

/// Draw an SVG document (contract subset) onto `layer`.
///
/// `x_mm` / `top_mm` is the top-left corner in PDF mm, `scale` is mm per
/// SVG unit. Returns the drawn height in mm.
pub fn draw_svg(
    layer: &PdfLayerReference,
    svg: &str,
    x_mm: f32,
    top_mm: f32,
    scale: f32,
    font: &IndirectFontRef,
    metrics: &FontMetrics,
) -> f32 {
    let mut ctx = Ctx { layer, font, metrics, x0: x_mm, top: top_mm, scale, stack: Vec::new() };
    let mut parser = Parser::new(svg);
    // Depth of skipped subtrees (`<defs>` and unknown containers).
    let mut skip_depth: usize = 0;
    // Open `<g>` stack depth, to pop transforms on `</g>`.
    let mut g_depth: usize = 0;
    // Pending `<text>` element: its tag, waiting for its text node.
    let mut pending_text: Option<Tag> = None;

    loop {
        // A `<text>` element's text node comes before its `</text>` tag,
        // so read it before scanning the next tag.
        if let Some(pt) = pending_text.take() {
            let raw = parser.text_until_tag();
            let has_xform = pt.attr("__xform").is_some();
            ctx.draw_text(&pt, raw);
            if has_xform {
                ctx.stack.pop();
            }
            continue;
        }
        let Some(tag) = parser.next_tag() else {
            break;
        };
        if tag.is_end {
            if skip_depth > 0 {
                skip_depth -= 1;
                continue;
            }
            if tag.name == "g" && g_depth > 0 {
                g_depth -= 1;
                ctx.stack.pop();
            }
            continue;
        }
        if skip_depth > 0 {
            if !tag.self_closing {
                skip_depth += 1;
            }
            continue;
        }
        process_tag(&mut ctx, &tag, &mut skip_depth, &mut g_depth, &mut pending_text);
    }
    match svg_dimensions(svg) {
        Some((_, h)) => h * scale,
        None => 0.0,
    }
}

/// Handle one start tag (text nodes are handled by the caller loop).
fn process_tag(
    ctx: &mut Ctx,
    tag: &Tag,
    skip_depth: &mut usize,
    g_depth: &mut usize,
    pending_text: &mut Option<Tag>,
) {
    // Local transform (on any element) is pushed for this element only.
    let local = tag.attr("transform").map(parse_transform);
    match tag.name.as_str() {
        "svg" => {
            if let Some(t) = local {
                ctx.stack.push(t);
            }
        }
        "defs" | "marker" | "clipPath" | "mask" => {
            if !tag.self_closing {
                *skip_depth += 1;
            }
        }
        "g" => {
            let t = local.unwrap_or_else(Transform::identity);
            if !tag.self_closing {
                ctx.stack.push(t);
                *g_depth += 1;
            }
        }
        "rect" => {
            if let Some(t) = local {
                ctx.stack.push(t);
            }
            ctx.draw_rect(tag);
            if local.is_some() {
                ctx.stack.pop();
            }
        }
        "line" => {
            if let Some(t) = local {
                ctx.stack.push(t);
            }
            let pts = vec![
                (tag.attr_f("x1", 0.0), tag.attr_f("y1", 0.0)),
                (tag.attr_f("x2", 0.0), tag.attr_f("y2", 0.0)),
            ];
            ctx.paint_points(&pts, false, tag);
            if let Some(marker) = tag.attr("marker-end") {
                if marker.contains("arrow") {
                    let stroke = tag
                        .attr("stroke")
                        .and_then(parse_color)
                        .unwrap_or_else(|| Rgb::new(0.0, 0.0, 0.0, None));
                    ctx.arrowhead(&pts, tag.attr_f("stroke-width", 1.0), marker.contains("open"), stroke);
                }
            }
            if local.is_some() {
                ctx.stack.pop();
            }
        }
        "circle" => {
            if let Some(t) = local {
                ctx.stack.push(t);
            }
            ctx.draw_ellipse(tag, true);
            if local.is_some() {
                ctx.stack.pop();
            }
        }
        "ellipse" => {
            if let Some(t) = local {
                ctx.stack.push(t);
            }
            ctx.draw_ellipse(tag, false);
            if local.is_some() {
                ctx.stack.pop();
            }
        }
        "polygon" | "polyline" => {
            if let Some(t) = local {
                ctx.stack.push(t);
            }
            let pts = tag.attr("points").map(parse_points).unwrap_or_default();
            if !pts.is_empty() {
                ctx.paint_points(&pts, tag.name == "polygon", tag);
                if tag.name == "polyline" {
                    if let Some(marker) = tag.attr("marker-end") {
                        if marker.contains("arrow") {
                            let stroke = tag
                                .attr("stroke")
                                .and_then(parse_color)
                                .unwrap_or_else(|| Rgb::new(0.0, 0.0, 0.0, None));
                            ctx.arrowhead(&pts, tag.attr_f("stroke-width", 1.0), marker.contains("open"), stroke);
                        }
                    }
                }
            }
            if local.is_some() {
                ctx.stack.pop();
            }
        }
        "path" => {
            if let Some(t) = local {
                ctx.stack.push(t);
            }
            if let Some(d) = tag.attr("d") {
                for (pts, closed) in flatten_path(d) {
                    ctx.paint_points(&pts, closed, tag);
                }
            }
            if local.is_some() {
                ctx.stack.pop();
            }
        }
        "text" => {
            if let Some(t) = local {
                ctx.stack.push(t);
            }
            if tag.self_closing {
                if local.is_some() {
                    ctx.stack.pop();
                }
            } else {
                // The text node follows; the main loop draws it and pops
                // the transform (if any) afterwards. The synthetic
                // `__xform` attribute records that a pop is owed.
                let mut pt = Tag {
                    name: tag.name.clone(),
                    attrs: tag.attrs.clone(),
                    self_closing: false,
                    is_end: false,
                };
                if local.is_some() {
                    pt.attrs.push(("__xform".to_string(), "1".to_string()));
                }
                *pending_text = Some(pt);
            }
        }
        _ => {
            // Unknown element: ignore it (and its subtree if it is a
            // container we do not understand).
            if !tag.self_closing {
                *skip_depth += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_color_hex() {
        assert_eq!(parse_color("#fff"), Some(Rgb::new(1.0, 1.0, 1.0, None)));
        assert_eq!(
            parse_color("#0969da"),
            Some(Rgb::new(0x09 as f32 / 255.0, 0x69 as f32 / 255.0, 0xda as f32 / 255.0, None))
        );
        assert_eq!(parse_color("none"), None);
        assert_eq!(parse_color("black"), Some(Rgb::new(0.0, 0.0, 0.0, None)));
    }

    #[test]
    fn unescape_entities() {
        assert_eq!(unescape_xml("a &amp; b &lt;x&gt; &#65;"), "a & b <x> A");
    }

    #[test]
    fn svg_dimensions_from_root() {
        let svg = "<svg width=\"400\" height=\"300\" viewBox=\"0 0 400 300\"></svg>";
        assert_eq!(svg_dimensions(svg), Some((400.0, 300.0)));
    }

    #[test]
    fn flatten_path_commands() {
        let runs = flatten_path("M0,0 L10,0 H20 V10 Z M30,30 Q35,25 40,30");
        assert_eq!(runs.len(), 2);
        assert!(runs[0].1); // closed by Z
        assert_eq!(runs[0].0.first(), Some(&(0.0, 0.0)));
        assert_eq!(runs[0].0.last(), Some(&(0.0, 0.0)));
        assert!(!runs[1].1);
        assert_eq!(runs[1].0.len(), 9); // M + 8 subdivisions of Q
    }

    #[test]
    fn transform_parse_translate_rotate() {
        let t = parse_transform("translate(10,20) rotate(90)");
        let (x, y) = t.apply(1.0, 0.0);
        // rotate 90° maps (1,0)->(0,1), then translate (10,20)
        assert!((x - 10.0).abs() < 1e-4);
        assert!((y - 21.0).abs() < 1e-4);
    }

    #[test]
    fn flowchart_svg_renders_to_pdf() {
        // End-to-end: build a flowchart SVG via the markdown crate and
        // draw it into a throwaway PDF. Asserts the subset parser accepts
        // the real generator output (polyline, defs, markers, rx).
        use openmd_markdown::diagram::{
            layout_flowchart, parse_diagram, Diagram, flowchart_to_svg,
        };
        let src = "graph TD\n    A[Start] --> B{Decide}\n    B -->|yes| C[Done]\n    B -->|no| D[Retry]\n    D --> B\n";
        let d = parse_diagram("mermaid", src).expect("parse flowchart");
        let Diagram::Flow(flow) = d else { panic!("expected flow") };
        let layout = layout_flowchart(&flow, &|t| {
            t.chars().map(|c| if (c as u32) >= 0x2E80 { 15.0 } else { 8.0 }).sum()
        });
        let svg = flowchart_to_svg(&layout);
        assert!(svg.contains("<polyline"));
        assert!(svg.contains("marker-end"));
        let (doc, page, layer) = printpdf::PdfDocument::new("t", Mm(210.0), Mm(297.0), "L");
        let font = doc.add_builtin_font(printpdf::BuiltinFont::Helvetica).unwrap();
        let layer_ref = doc.get_page(page).get_layer(layer);
        let (w, h) = svg_dimensions(&svg).unwrap();
        assert!(w > 0.0 && h > 0.0);
        let drawn = draw_svg(&layer_ref, &svg, Mm(20.0).0, 277.0, 25.4 / 96.0, &font, &FontMetrics::fallback());
        assert!(drawn > 0.0);
        let mut buf = Vec::new();
        doc.save(&mut std::io::BufWriter::new(&mut buf)).unwrap();
        assert!(buf.len() > 500);
    }

    #[test]
    fn sequence_svg_renders_to_pdf() {
        use openmd_markdown::diagram::{
            layout_sequence, parse_diagram, sequence_to_svg, Diagram,
        };
        let src = "sequenceDiagram\n    Alice->>Bob: Hello\n    Bob-->>Alice: Hi\n";
        let d = parse_diagram("mermaid", src).expect("parse sequence");
        let Diagram::Seq(seq) = d else { panic!("expected seq") };
        let layout = layout_sequence(&seq, &|t| {
            t.chars().map(|c| if (c as u32) >= 0x2E80 { 15.0 } else { 8.0 }).sum()
        });
        let svg = sequence_to_svg(&layout);
        assert!(svg.contains("<line"));
        let (doc, page, layer) = printpdf::PdfDocument::new("t", Mm(210.0), Mm(297.0), "L");
        let font = doc.add_builtin_font(printpdf::BuiltinFont::Helvetica).unwrap();
        let layer_ref = doc.get_page(page).get_layer(layer);
        let drawn = draw_svg(&layer_ref, &svg, Mm(20.0).0, 277.0, 25.4 / 96.0, &font, &FontMetrics::fallback());
        assert!(drawn > 0.0);
        let mut buf = Vec::new();
        doc.save(&mut std::io::BufWriter::new(&mut buf)).unwrap();
        assert!(buf.len() > 500);
    }
    #[test]
    fn scene_diagram_svg_renders_to_pdf() {
        // Every ScenePrim kind -> scene_to_svg -> PDF drawing path.
        use openmd_markdown::diagram::{
            scene_to_svg, SceneAnchor, SceneDiagram, ScenePrim,
        };
        let scene = SceneDiagram {
            title: Some("Scene & <Title>".to_string()),
            theme: None,
            theme_vars: Vec::new(),
            width: 400.0,
            height: 300.0,
            prims: vec![
                ScenePrim::Rect {
                    x: 10.0, y: 40.0, w: 120.0, h: 60.0,
                    fill: "#ddeeff".to_string(), stroke: "#335577".to_string(), rx: 8.0, stroke_width: 3.0,
                },
                ScenePrim::Rect {
                    x: 200.0, y: 40.0, w: 80.0, h: 40.0,
                    fill: "none".to_string(), stroke: "#555555".to_string(), rx: 0.0, stroke_width: 1.5,
                },
                ScenePrim::Line {
                    x1: 10.0, y1: 120.0, x2: 390.0, y2: 120.0,
                    stroke: "#888888".to_string(), width: 1.5, dashed: true,
                },
                ScenePrim::Circle {
                    cx: 60.0, cy: 180.0, r: 24.0,
                    fill: "#ffcc99".to_string(), stroke: "#cc6600".to_string(), stroke_width: 2.5,
                },
                ScenePrim::Polygon {
                    points: vec![(150.0, 150.0), (220.0, 170.0), (190.0, 230.0), (140.0, 210.0)],
                    fill: "#cceecc".to_string(), stroke: "#227722".to_string(), stroke_width: 1.5,
                },
                ScenePrim::Polyline {
                    points: vec![(250.0, 230.0), (300.0, 160.0), (360.0, 210.0)],
                    stroke: "#aa3333".to_string(), width: 2.0, dashed: false,
                },
                ScenePrim::Text {
                    x: 70.0, y: 75.0, text: "start".to_string(), size: 14.0,
                    fill: "#111111".to_string(), anchor: SceneAnchor::Start, bold: false,
                },
                ScenePrim::Text {
                    x: 200.0, y: 260.0, text: "bold middle".to_string(), size: 16.0,
                    fill: "#111111".to_string(), anchor: SceneAnchor::Middle, bold: true,
                },
                ScenePrim::Text {
                    x: 390.0, y: 285.0, text: "end".to_string(), size: 12.0,
                    fill: "#333333".to_string(), anchor: SceneAnchor::End, bold: false,
                },
            ],
        };
        let svg = scene_to_svg(&scene);
        assert!(svg.contains("<svg"), "scene svg: {svg}");
        let (w, h) = svg_dimensions(&svg).expect("scene svg dimensions");
        assert!(w > 0.0 && h > 0.0);
        let (doc, page, layer) = printpdf::PdfDocument::new("t", Mm(210.0), Mm(297.0), "L");
        let font = doc.add_builtin_font(printpdf::BuiltinFont::Helvetica).unwrap();
        let layer_ref = doc.get_page(page).get_layer(layer);
        let drawn = draw_svg(&layer_ref, &svg, Mm(20.0).0, 277.0, 25.4 / 96.0, &font, &FontMetrics::fallback());
        assert!(drawn > 0.0);
        let mut buf = Vec::new();
        doc.save(&mut std::io::BufWriter::new(&mut buf)).unwrap();
        assert!(buf.len() > 500);
    }

    #[test]
    fn scene_svg_subset_features_render() {
        // Hand-written SVG covering the subset scene_to_svg may emit:
        // rounded rect, dashed line/polyline without fill, filled
        // polygon and path (incl. an arc), anchored bold text, and
        // style-attribute presentation.
        let svg = concat!(
            "<svg width=\"400\" height=\"300\" viewBox=\"0 0 400 300\">",
            "<rect x=\"10\" y=\"10\" width=\"120\" height=\"60\" rx=\"10\" fill=\"#ddeeff\" stroke=\"#335577\" stroke-width=\"1.5\"/>",
            "<line x1=\"10\" y1=\"90\" x2=\"390\" y2=\"90\" stroke=\"#888888\" stroke-width=\"1.5\" stroke-dasharray=\"6 4\"/>",
            "<circle cx=\"60\" cy=\"150\" r=\"24\" fill=\"#ffcc99\" stroke=\"#cc6600\"/>",
            "<polygon points=\"150,120 220,140 190,200 140,180\" fill=\"#cceecc\" stroke=\"#227722\"/>",
            "<polyline points=\"250,200 300,130 360,180\" fill=\"none\" stroke=\"#aa3333\" stroke-width=\"2\" stroke-dasharray=\"5 3\"/>",
            "<path d=\"M20,240 L120,240 A30,30 0 0 1 180,240 L260,240 Z\" fill=\"#eeeecc\" stroke=\"#777722\"/>",
            "<text x=\"200\" y=\"40\" text-anchor=\"middle\" font-size=\"16\" font-weight=\"bold\" fill=\"#111111\">Title</text>",
            "<text x=\"390\" y=\"285\" text-anchor=\"end\" font-size=\"12\" style=\"fill:#333333\">end</text>",
            "<text x=\"10\" y=\"285\" font-size=\"12\" fill=\"none\">invisible</text>",
            "</svg>"
        );
        // The arc flattens to a closed run ending back at the start.
        let runs = flatten_path("M20,240 L120,240 A30,30 0 0 1 180,240 L260,240 Z");
        assert_eq!(runs.len(), 1);
        assert!(runs[0].1);
        assert!(runs[0].0.len() > 6, "arc subdivided: {:?}", runs[0].0);
        let (doc, page, layer) = printpdf::PdfDocument::new("t", Mm(210.0), Mm(297.0), "L");
        let font = doc.add_builtin_font(printpdf::BuiltinFont::Helvetica).unwrap();
        let layer_ref = doc.get_page(page).get_layer(layer);
        let drawn = draw_svg(&layer_ref, svg, Mm(20.0).0, 277.0, 25.4 / 96.0, &font, &FontMetrics::fallback());
        assert!(drawn > 0.0);
        let mut buf = Vec::new();
        doc.save(&mut std::io::BufWriter::new(&mut buf)).unwrap();
        assert!(buf.len() > 500);
    }
}
