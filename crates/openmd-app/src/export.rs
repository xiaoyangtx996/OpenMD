//! Export: HTML (via the markdown library) and PDF (printpdf).
//!
//! PDF fonts: prefer a system CJK font when one exists so Chinese renders
//! with full coverage; otherwise use the embedded Noto Sans CJK SC subset
//! (`fonts/NotoSansCJKsc-subset.otf`, ASCII + punctuation + ~6900
//! Hanzi + Greek/math symbols), so Chinese still renders on
//! machines without CJK fonts. Bold/italic/Arabic/Hebrew faces are
//! loaded additionally when the document needs them (see
//! `PdfFonts` below), with per-character fallback so styled or
//! script text is never silently dropped.
//!
//! PDF layout (v6): themed colours from `theme.rs` tokens, vector diagrams
//! via the small SVG renderer in `pdf_svg`, real TeX layout via `pdf_tex`,
//! styled callouts, embedded images, and pagination control (headings
//! keep with the following block; code blocks and tables move as a whole
//! when they fit on one page).

use crate::pdf_svg;
use crate::pdf_tex;
use crate::theme::{github_theme, ThemeTokens};
use openmd_markdown::{
    Align, Block, BlockKind, CalloutKind, Extensions, ImageRef, InlineSpan, ParsedDoc,
};
use std::collections::HashMap;
use printpdf::{
    Color, ColorBits, ColorSpace, Image as PdfImage, ImageFilter, ImageTransform, ImageXObject,
    IndirectFontRef, Line, Mm, PdfDocument, PdfDocumentReference, PdfLayerIndex,
    PdfLayerReference, PdfPageIndex, Point, Px, Rect as PdfRect, Rgb,
};
use printpdf::path::PaintMode;
use std::path::{Path, PathBuf};

/// Embedded CJK subset font (see `fonts/README.md` for provenance and
/// regeneration). Used when no system CJK font is available.
pub(crate) static EMBEDDED_CJK_FONT: &[u8] = include_bytes!("../fonts/NotoSansCJKsc-subset.otf");

/// Default page geometry is A4 with 20 mm margins; see PdfOptions.
/// Millimetres per point.
const MM_PER_PT: f32 = 0.3528;
/// Millimetres per SVG unit (96 dpi).
const MM_PER_PX: f32 = 25.4 / 96.0;

// ---------------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------------

/// Candidate font files, best first. Note: DroidSansFallbackFull.ttf is
/// deliberately NOT listed — under printpdf it renders CJK but drops ASCII
/// text (verified 2026-12-10), producing broken output.
fn cjk_font_candidates() -> Vec<&'static str> {
    vec![
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
    ]
}

fn latin_font_candidates() -> Vec<&'static str> {
    vec![
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    ]
}

/// Where the PDF font comes from.
pub enum PdfFontSource {
    System(PathBuf),
    Embedded,
}

/// Pick the PDF font: a system CJK font when one exists (full coverage),
/// else a system Latin font, else the embedded CJK subset. With
/// `no_system_fonts`, system fonts are skipped entirely (test hook for the
/// embedded-subset fallback; also set via `OPENMD_PDF_NO_SYSTEM_FONTS=1`).
pub fn pick_pdf_font_source(no_system_fonts: bool) -> PdfFontSource {
    if !no_system_fonts {
        let mut cjk: Vec<(u64, PathBuf)> = cjk_font_candidates()
            .into_iter()
            .filter_map(|c| {
                let p = Path::new(c);
                std::fs::metadata(p).ok().map(|m| (m.len(), p.to_path_buf()))
            })
            .collect();
        cjk.sort();
        if let Some((_, p)) = cjk.into_iter().next() {
            return PdfFontSource::System(p);
        }
        if let Some(p) = latin_font_candidates()
            .into_iter()
            .find(|c| Path::new(c).exists())
        {
            return PdfFontSource::System(PathBuf::from(p));
        }
    }
    PdfFontSource::Embedded
}

/// First existing candidate font path (system fonts only). Kept for
/// callers that only care about system fonts.
#[allow(dead_code)]
pub fn pick_pdf_font() -> Option<PathBuf> {
    match pick_pdf_font_source(false) {
        PdfFontSource::System(p) => Some(p),
        PdfFontSource::Embedded => None,
    }
}

// ---------------------------------------------------------------------------
// Additional faces: bold / italic / Arabic / Hebrew
// ---------------------------------------------------------------------------
//
// The PDF exporter used to embed exactly one face (regular), so
// **bold**, *italic* and ~~strike~~ rendered with no styling at all
// and Arabic/Hebrew text — absent from the CJK/Latin face — was
// silently dropped. `PdfFonts` holds the regular face plus the
// extra faces the document actually needs (determined by a
// pre-scan, so a plain document pays no extra font loading or
// subsetting): a true bold face (system CJK/Latin bold, else the
// embedded Noto CJK Bold subset), a true italic face when the
// system has one (synthetic oblique otherwise, and always for
// CJK), and Arabic/Hebrew script faces. Per-character fallback
// chains guarantee a character missing from a styled face falls
// back to a face that has it instead of vanishing; a character no
// loaded face covers is drawn as a visible box and reported in
// the export warning, never silently blank.

/// Which embedded face a text piece is drawn with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
enum FaceKind {
    #[default]
    Regular,
    Bold,
    Italic,
    BoldItalic,
    Arabic,
    ArabicBold,
    Hebrew,
    HebrewBold,
}

impl FaceKind {
    /// Fallback chain for this face, best first. The regular face
    /// is always last and always loaded.
    fn chain(self) -> &'static [FaceKind] {
        use FaceKind::*;
        match self {
            Regular => &[Regular],
            Bold => &[Bold, Regular],
            Italic => &[Italic, Regular],
            BoldItalic => &[BoldItalic, Bold, Italic, Regular],
            Arabic => &[Arabic, Regular],
            ArabicBold => &[ArabicBold, Arabic, Regular],
            Hebrew => &[Hebrew, Regular],
            HebrewBold => &[HebrewBold, Hebrew, Regular],
        }
    }

    /// True when this face is a genuine italic/oblique face (so no
    /// synthetic shear is needed on top).
    fn is_true_italic(self) -> bool {
        matches!(self, FaceKind::Italic | FaceKind::BoldItalic)
    }
}

/// One loaded face: printpdf reference + measurement metrics.
struct FaceSlot {
    font: IndirectFontRef,
    metrics: pdf_svg::FontMetrics,
}

/// All faces embedded in one PDF export.
struct PdfFonts {
    slots: HashMap<FaceKind, FaceSlot>,
    /// Characters no loaded face could draw (drawn as boxes);
    /// surfaced as an export warning instead of silent blanks.
    missing: std::cell::RefCell<std::collections::BTreeSet<char>>,
}

impl PdfFonts {
    fn slot(&self, kind: FaceKind) -> Option<&FaceSlot> {
        self.slots.get(&kind)
    }

    fn metrics(&self, kind: FaceKind) -> &pdf_svg::FontMetrics {
        // Regular is always present; styled faces fall back to it
        // for measurement when they were not loaded.
        match self.slots.get(&kind) {
            Some(s) => &s.metrics,
            None => &self.slots[&FaceKind::Regular].metrics,
        }
    }

    fn font(&self, kind: FaceKind) -> &IndirectFontRef {
        match self.slots.get(&kind) {
            Some(s) => &s.font,
            None => &self.slots[&FaceKind::Regular].font,
        }
    }

    fn has_glyph(&self, kind: FaceKind, c: char) -> bool {
        self.slot(kind).is_some_and(|s| s.metrics.has_glyph(c))
    }

    /// Resolve the face to draw `c` with, given the wanted styled
    /// face: the first face in its fallback chain that is loaded
    /// and actually covers the character. `None` when no loaded
    /// face covers it (caller draws a visible box + records it).
    fn resolve(&self, want: FaceKind, c: char) -> Option<FaceKind> {
        want.chain()
            .iter()
            .copied()
            .find(|k| self.has_glyph(*k, c))
    }

    fn note_missing(&self, c: char) {
        self.missing.borrow_mut().insert(c);
    }

    fn missing_warning(&self) -> Option<String> {
        let missing = self.missing.borrow();
        if missing.is_empty() {
            return None;
        }
        let sample: String = missing.iter().take(12).collect();
        Some(format!(
            "{} character(s) have no glyph in the available PDF fonts and were drawn as boxes: {sample}",
            missing.len()
        ))
    }
}

/// Script of a character for face selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Script {
    Arabic,
    Hebrew,
    Other,
}

fn script_of(c: char) -> Script {
    match c as u32 {
        // Arabic, Arabic Supplement/Extended, presentation forms.
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF
        | 0xFE70..=0xFEFF => Script::Arabic,
        // Hebrew + alphabetic presentation forms.
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => Script::Hebrew,
        _ => Script::Other,
    }
}

fn is_rtl_char(c: char) -> bool {
    script_of(c) != Script::Other
}

/// The wanted face for a character with the given emphasis.
/// Arabic/Hebrew have no italic tradition: italic RTL text uses
/// the script face with synthetic oblique.
fn wanted_face(c: char, bold: bool, italic: bool) -> FaceKind {
    match script_of(c) {
        Script::Arabic => {
            if bold { FaceKind::ArabicBold } else { FaceKind::Arabic }
        }
        Script::Hebrew => {
            if bold { FaceKind::HebrewBold } else { FaceKind::Hebrew }
        }
        Script::Other => match (bold, italic) {
            (true, true) => FaceKind::BoldItalic,
            (true, false) => FaceKind::Bold,
            (false, true) => FaceKind::Italic,
            (false, false) => FaceKind::Regular,
        },
    }
}

/// Extra faces a document needs, from the pre-scan.
#[derive(Debug, Default, Clone)]
struct FaceNeeds {
    bold: bool,
    italic: bool,
    bold_italic: bool,
    arabic: bool,
    arabic_bold: bool,
    hebrew: bool,
    hebrew_bold: bool,
    /// Every non-RTL character the regular face may be asked to
    /// draw (emoji excluded: they take the bitmap/box path).
    /// Used to pick the embedded subset over a ~19 MB system TTC
    /// when it covers the whole document.
    charset: std::collections::HashSet<char>,
    /// Characters from math spans/blocks (plain-text form plus raw
    /// source). Tracked apart from `charset` because the TeX
    /// renderer draws them through `pdf_glyph_fallback` (₁ -> 1,
    /// ∼ -> ∽, …), so coverage may be satisfied by the fallback
    /// glyphs; prose characters get no such exemption.
    math_charset: std::collections::HashSet<char>,
    has_math: bool,
    /// Math that failed to parse: rendered glyphs unknown, so
    /// the embedded-subset shortcut is unsafe.
    math_unknown: bool,
}

impl FaceNeeds {
    fn note_span(&mut self, span: &InlineSpan, force_bold: bool) {
        if span.math {
            self.has_math = true;
            // Collect the characters the TeX renderer will draw
            // (plain-text form: \\sim -> ∼, \\alpha -> α, x_1 -> x₁)
            // into math_charset; the coverage check maps them
            // through pdf_glyph_fallback, matching what is drawn.
            match openmd_markdown::tex::parse_tex(&span.text) {
                Ok(doc) => {
                    for c in openmd_markdown::tex::tex_to_plain(&doc).chars() {
                        self.note_math_char(c);
                    }
                }
                Err(_) => self.math_unknown = true,
            }
            for c in span.text.chars() {
                self.note_math_char(c);
            }
            return;
        }
        if let Some(img) = &span.image {
            // The alt text is drawn in the placeholder label when
            // the image cannot be embedded, so it needs the same
            // face/charset coverage as body text.
            self.note_text(&img.alt, false);
            return;
        }
        let bold = span.bold || force_bold;
        if bold {
            self.bold = true;
        }
        if span.italic {
            self.italic = true;
            if bold {
                self.bold_italic = true;
            }
        }
        for c in span.text.chars() {
            self.note_char(c);
            match script_of(c) {
                Script::Arabic => {
                    self.arabic = true;
                    if bold {
                        self.arabic_bold = true;
                    }
                }
                Script::Hebrew => {
                    self.hebrew = true;
                    if bold {
                        self.hebrew_bold = true;
                    }
                }
                Script::Other => {}
            }
        }
    }

    fn note_char(&mut self, c: char) {
        if c.is_control()
            || is_emoji_char(c)
            || matches!(c, '\u{200c}' | '\u{200d}' | '\u{fe0f}')
            || script_of(c) != Script::Other
        {
            return;
        }
        self.charset.insert(c);
    }

    fn note_math_char(&mut self, c: char) {
        if c.is_control()
            || is_emoji_char(c)
            || matches!(c, '\u{200c}' | '\u{200d}' | '\u{fe0f}')
            || script_of(c) != Script::Other
        {
            return;
        }
        self.math_charset.insert(c);
    }

    fn note_text(&mut self, text: &str, bold: bool) {
        if bold {
            self.bold = true;
        }
        for c in text.chars() {
            self.note_char(c);
            match script_of(c) {
                Script::Arabic => {
                    self.arabic = true;
                    if bold {
                        self.arabic_bold = true;
                    }
                }
                Script::Hebrew => {
                    self.hebrew = true;
                    if bold {
                        self.hebrew_bold = true;
                    }
                }
                Script::Other => {}
            }
        }
    }

    fn note_block(&mut self, block: &Block) {
        // Headings and definition terms render bold; callout
        // labels render bold too.
        let heading = matches!(block.kind, BlockKind::Heading(_));
        for span in &block.spans {
            self.note_span(span, heading);
        }
        if let BlockKind::Callout { title, .. } = &block.kind {
            self.bold = true;
            if let Some(t) = title {
                self.note_text(t, true);
            }
        }
        if matches!(block.kind, BlockKind::DefinitionList) {
            self.bold = true;
        }
        // Code/diagram blocks draw their literal source (code
        // lines / diagram labels / fallback lines), which lives
        // in `source`, not in spans. Scan it too: Arabic/Hebrew
        // only inside a code block must still load the script
        // faces, and a rare character only inside a code block
        // must still enter the charset, or the embedded-subset
        // shortcut would box a glyph the system font can draw.
        // Fence/container characters in the raw source are
        // harmless extra coverage.
        if matches!(
            block.kind,
            BlockKind::CodeBlock { .. } | BlockKind::Diagram { .. }
        ) {
            self.note_text(&block.source, false);
        }
        if let BlockKind::Math { tex } = &block.kind {
            self.has_math = true;
            match openmd_markdown::tex::parse_tex(tex) {
                Ok(doc) => {
                    for c in openmd_markdown::tex::tex_to_plain(&doc).chars() {
                        self.note_math_char(c);
                    }
                }
                Err(_) => self.math_unknown = true,
            }
            for c in tex.chars() {
                self.note_math_char(c);
            }
        }
        for (ri, row) in block.rows.iter().enumerate() {
            for cell in row {
                for span in cell {
                    // Table header row renders bold.
                    self.note_span(span, ri == 0);
                }
            }
        }
        for item in &block.items {
            for span in &item.spans {
                self.note_span(span, false);
            }
            for child in &item.children {
                self.note_block(child);
            }
        }
        for child in &block.children {
            self.note_block(child);
        }
    }
}

fn scan_face_needs(
    parsed: &ParsedDoc,
    header: &str,
    footer: &str,
    title: &str,
) -> FaceNeeds {
    let mut needs = FaceNeeds::default();
    for block in &parsed.blocks {
        needs.note_block(block);
    }
    for footnote in &parsed.footnotes {
        for span in &footnote.spans {
            needs.note_span(span, false);
        }
    }
    // Heading texts also appear in the TOC / outline.
    for h in &parsed.headings {
        needs.note_text(&h.text, true);
    }
    needs.note_text(header, false);
    needs.note_text(footer, false);
    // The {title} expansion is drawn in the furniture too; its
    // characters are not in the template (and may not be in any
    // heading), so scan them when a template actually uses it.
    if header.contains("{title}") || footer.contains("{title}") {
        needs.note_text(title, false);
    }
    needs
}

/// Candidate files for a styled/script face, best first. Sibling
/// files of the regular face come first (same family), then the
/// usual distro locations. With `no_system_fonts` there are no
/// candidates: bold falls back to the embedded subset and
/// Arabic/Hebrew become visible boxes + a warning.
fn face_candidates(
    kind: FaceKind,
    regular: &PdfFontSource,
    no_system_fonts: bool,
) -> Vec<PathBuf> {
    if no_system_fonts {
        return Vec::new();
    }
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    if let PdfFontSource::System(reg) = regular {
        if let (Some(dir), Some(name)) = (reg.parent(), reg.file_name()) {
            let name = name.to_string_lossy();
            let sibling = match kind {
                FaceKind::Bold => Some(name.replace("Regular", "Bold")),
                FaceKind::Italic => Some(
                    name.replace("Regular", "Italic")
                        .replace("Sans.ttf", "Sans-Oblique.ttf"),
                ),
                FaceKind::BoldItalic => Some(
                    name.replace("Regular", "BoldItalic")
                        .replace("Sans-Bold.ttf", "Sans-BoldOblique.ttf"),
                ),
                _ => None,
            };
            if let Some(s) = sibling {
                if s != name {
                    push(dir.join(s));
                }
            }
        }
    }
    let known: &[&str] = match kind {
        FaceKind::Regular => &[],
        FaceKind::Bold => &[
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Bold.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Bold.otf",
            "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
        ],
        FaceKind::Italic => &[
            "/usr/share/fonts/truetype/noto/NotoSans-Italic.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Italic.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Oblique.ttf",
        ],
        FaceKind::BoldItalic => &[
            "/usr/share/fonts/truetype/noto/NotoSans-BoldItalic.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-BoldItalic.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-BoldOblique.ttf",
        ],
        FaceKind::Arabic => &[
            "/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoNaskhArabic-Regular.ttf",
            "/System/Library/Fonts/Supplemental/NotoSansArabic.ttc",
        ],
        FaceKind::ArabicBold => &[
            "/usr/share/fonts/truetype/noto/NotoSansArabic-Bold.ttf",
            "/usr/share/fonts/truetype/noto/NotoNaskhArabic-Bold.ttf",
            "/System/Library/Fonts/Supplemental/NotoSansArabic.ttc",
        ],
        FaceKind::Hebrew => &[
            "/usr/share/fonts/truetype/noto/NotoSansHebrew-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSerifHebrew-Regular.ttf",
            "/System/Library/Fonts/Supplemental/NotoSansHebrew.ttc",
        ],
        FaceKind::HebrewBold => &[
            "/usr/share/fonts/truetype/noto/NotoSansHebrew-Bold.ttf",
            "/usr/share/fonts/truetype/noto/NotoSerifHebrew-Bold.ttf",
            "/System/Library/Fonts/Supplemental/NotoSansHebrew.ttc",
        ],
    };
    for k in known {
        push(PathBuf::from(k));
    }
    out
}

/// Probe character a usable face must cover.
fn face_probe(kind: FaceKind) -> char {
    match kind {
        FaceKind::Arabic | FaceKind::ArabicBold => '\u{0627}',
        FaceKind::Hebrew | FaceKind::HebrewBold => '\u{05d0}',
        _ => 'A',
    }
}

/// Load one face into the document from raw font bytes. Returns
/// `None` when the bytes do not parse or do not cover the probe
/// glyph (the fallback chain then covers the text).
fn load_face(
    doc: &PdfDocumentReference,
    kind: FaceKind,
    bytes: Vec<u8>,
) -> Option<FaceSlot> {
    let scrubbed: std::sync::Arc<[u8]> = scrub_radical_cmap(&bytes).into();
    drop(bytes);
    let metrics = pdf_svg::FontMetrics::from_arc(scrubbed.clone());
    if metrics.is_fallback() || !metrics.has_glyph(face_probe(kind)) {
        return None;
    }
    let font = doc
        .add_external_font_with_subsetting(std::io::Cursor::new(scrubbed), true)
        .ok()?;
    Some(FaceSlot { font, metrics })
}

/// Load the first usable candidate for `kind`; bold additionally
/// falls back to the embedded Noto CJK Bold subset so `**bold**`
/// and headings are truly bold even with no system bold face
/// (characters outside its 3500-Hanzi coverage fall back to the
/// regular face per character, never blank).
fn load_styled_face(
    doc: &PdfDocumentReference,
    kind: FaceKind,
    regular: &PdfFontSource,
    no_system_fonts: bool,
) -> Option<FaceSlot> {
    // Bold prefers the embedded subset (873 KB, 3500 Hanzi +
    // Latin): loading the ~20 MB system CJK Bold TTC dominated
    // export time for every document with a heading. Characters
    // outside the subset fall back to the regular face per
    // character (see fonts/README.md), never blank. System
    // candidates remain as fallback if the subset fails to load.
    if kind == FaceKind::Bold {
        if let Some(slot) = load_face(
            doc,
            kind,
            crate::cjk_fonts::EMBEDDED_CJK_BOLD.to_vec(),
        ) {
            return Some(slot);
        }
    }
    for path in face_candidates(kind, regular, no_system_fonts) {
        if let Ok(bytes) = std::fs::read(&path) {
            if let Some(slot) = load_face(doc, kind, bytes) {
                return Some(slot);
            }
        }
    }
    None
}

/// Remove CJK radical codepoint mappings (U+2E80..=U+2FD5: CJK
/// Radicals Supplement + Kangxi Radicals) from a font's cmap, in place.
///
/// Why: system CJK fonts (Noto Sans CJK) map both 一 (U+4E00) and its
/// Kangxi radical twin ⼀ (U+2F00) to the same glyph. printpdf/allsorts
/// subsetting builds the PDF ToUnicode map by reversing the cmap, and
/// the radical codepoint wins, so copied/searched PDF text comes out
/// as radical codepoints instead of the ideographs the document
/// contains. Scrubbing the radical entries before handing the font to
/// printpdf leaves only the ideograph mapping, so ToUnicode is right.
/// (A document that literally contains radical codepoints would lose
/// those glyphs in PDF export; they are vanishingly rare in Markdown
/// prose, and the trade is documented in the README.)
///
/// Handles TTC collections and cmap formats 4 and 12, editing bytes in
/// place (table checksums go stale; printpdf/allsorts ignore them).
/// Anything unrecognized is returned unchanged.
pub fn scrub_radical_cmap(font: &[u8]) -> Vec<u8> {
    const LO: u32 = 0x2E80;
    const HI: u32 = 0x2FD5;
    fn be16(b: &[u8], o: usize) -> Option<u16> {
        b.get(o..o + 2).map(|s| u16::from_be_bytes([s[0], s[1]]))
    }
    fn be32(b: &[u8], o: usize) -> Option<u32> {
        b.get(o..o + 4)
            .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn put16(b: &mut [u8], o: usize, v: u16) {
        if let Some(s) = b.get_mut(o..o + 2) {
            s.copy_from_slice(&v.to_be_bytes());
        }
    }
    fn put32(b: &mut [u8], o: usize, v: u32) {
        if let Some(s) = b.get_mut(o..o + 4) {
            s.copy_from_slice(&v.to_be_bytes());
        }
    }

    fn scrub_face(b: &mut [u8], face: usize) {
        let Some(ntables) = be16(b, face + 4) else { return };
        let mut cmap: Option<(usize, usize)> = None;
        for i in 0..ntables as usize {
            let rec = face + 12 + i * 16;
            if b.get(rec..rec + 4) == Some(b"cmap".as_slice()) {
                if let (Some(off), Some(len)) = (be32(b, rec + 8), be32(b, rec + 12)) {
                    cmap = Some((off as usize, len as usize));
                }
            }
        }
        let Some((coff, _clen)) = cmap else { return };
        let Some(nsub) = be16(b, coff + 2) else { return };
        // Collect subtable offsets first (shared subtables scrubbed
        // twice is harmless: zeroing/trimming is idempotent).
        let mut subs: Vec<usize> = Vec::new();
        for i in 0..nsub as usize {
            if let Some(off) = be32(b, coff + 4 + i * 8 + 4) {
                subs.push(coff + off as usize);
            }
        }
        for sub in subs {
            match be16(b, sub) {
                Some(4) => scrub_format4(b, sub),
                Some(12) => scrub_format12(b, sub),
                _ => {}
            }
        }
    }

    fn scrub_format12(b: &mut [u8], sub: usize) {
        let Some(ngroups) = be32(b, sub + 12) else { return };
        for g in 0..ngroups as usize {
            let rec = sub + 16 + g * 12;
            let (Some(start), Some(end), Some(gid)) =
                (be32(b, rec), be32(b, rec + 4), be32(b, rec + 8))
            else {
                return;
            };
            if end < LO || start > HI {
                continue;
            }
            if start >= LO && end <= HI {
                // Whole group inside the radical range: point it at
                // .notdef so the glyph's reverse mapping is the
                // ideograph entry elsewhere in the cmap.
                put32(b, rec + 8, 0);
            } else if start < LO && end <= HI {
                put32(b, rec + 4, LO - 1); // trim tail
            } else if start >= LO && end > HI {
                // Trim head; glyphs are sequential from startGlyph.
                put32(b, rec, HI + 1);
                put32(b, rec + 8, gid + (HI + 1 - start));
            }
            // A group spanning the whole radical range cannot be split
            // in place; left as-is (not seen in Noto CJK).
        }
    }

    fn scrub_format4(b: &mut [u8], sub: usize) {
        let Some(seg_x2) = be16(b, sub + 6) else { return };
        let seg = (seg_x2 / 2) as usize;
        let end_off = sub + 14;
        let start_off = end_off + 2 * seg + 2;
        let delta_off = start_off + 2 * seg;
        let range_off = delta_off + 2 * seg;
        for i in 0..seg {
            let (Some(start), Some(end)) = (
                be16(b, start_off + i * 2),
                be16(b, end_off + i * 2),
            ) else {
                return;
            };
            let (start, end) = (start as u32, end as u32);
            if end < LO || start > HI {
                continue;
            }
            let Some(range) = be16(b, range_off + i * 2) else { return };
            if range != 0 {
                // Zero the glyphIdArray entries for radical codepoints.
                let lo = start.max(LO);
                let hi = end.min(HI);
                for cp in lo..=hi {
                    let addr = range_off + i * 2 + range as usize + 2 * (cp - start) as usize;
                    put16(b, addr, 0);
                }
            } else if start < LO && end <= HI {
                put16(b, end_off + i * 2, (LO - 1) as u16);
            } else if start >= LO && end > HI {
                put16(b, start_off + i * 2, (HI + 1) as u16);
            } else if start >= LO && end <= HI {
                // Delta-mapped segment fully inside: collapse it onto
                // codepoint 0 (unmapped in practice).
                put16(b, start_off + i * 2, 0);
                put16(b, end_off + i * 2, 0);
            }
        }
    }

    let mut out = font.to_vec();
    if out.get(0..4) == Some(b"ttcf".as_slice()) {
        if let Some(n) = be32(&out, 8) {
            let faces: Vec<usize> = (0..n as usize)
                .filter_map(|i| be32(&out, 12 + i * 4).map(|o| o as usize))
                .collect();
            for face in faces {
                scrub_face(&mut out, face);
            }
        }
    } else {
        scrub_face(&mut out, 0);
    }
    out
}

/// Whether the picked PDF font can render CJK. True when a system CJK
/// font exists, and also true when only the embedded subset is used —
/// the subset covers ~6900 Hanzi (GB2312 + name characters).
#[allow(dead_code)]
pub fn pdf_font_is_cjk() -> bool {
    match pick_pdf_font_source(false) {
        PdfFontSource::System(p) => p.to_string_lossy().contains("CJK"),
        PdfFontSource::Embedded => true,
    }
}

// ---------------------------------------------------------------------------
// Radical codepoints + emoji in PDF text
// ---------------------------------------------------------------------------

/// Map literal CJK radical codepoints (U+2E80–U+2FD5) to their
/// equivalent ideographs for PDF drawing. The font cmap scrub
/// ([`scrub_radical_cmap`]) removes the radical mappings so
/// ToUnicode extraction yields ideographs; without this mapping a
/// document that literally contains radical characters would draw
/// blanks. The equivalent ideograph shares the radical's glyph in
/// CJK fonts, so it renders identically and extracts as the
/// ideograph.
fn pdf_radical_map(text: &str) -> std::borrow::Cow<'_, str> {
    if !text
        .chars()
        .any(|c| ('\u{2e80}'..='\u{2fd5}').contains(&c))
    {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(
        text.chars()
            .map(|c| {
                let cp = c as u32;
                if (0x2E80..=0x2FD5).contains(&cp) {
                    if let Ok(idx) =
                        RADICAL_EQUIVALENT.binary_search_by_key(&cp, |e| e.0)
                    {
                        if let Some(mapped) =
                            char::from_u32(RADICAL_EQUIVALENT[idx].1)
                        {
                            return mapped;
                        }
                    }
                }
                c
            })
            .collect(),
    )
}

/// True for characters that should render as emoji when the PDF
/// font has no glyph for them (pictographs, dingbats, symbols).
fn is_emoji_char(c: char) -> bool {
    matches!(c as u32,
        0x1F000..=0x1FAFF
        | 0x2600..=0x27BF
        | 0x2B00..=0x2BFF
        | 0x203C | 0x2049 | 0x3030 | 0x303D | 0x3297 | 0x3299)
}

/// Emoji modifiers / joiners that produce no piece of their own
/// (the base emoji piece already rendered; ZWJ sequences render
/// as their component emoji side by side).
fn is_emoji_modifier(c: char) -> bool {
    matches!(c as u32, 0xFE0E | 0xFE0F | 0x200D | 0x1F3FB..=0x1F3FF)
}

/// Monochrome dingbat equivalents for common emoji, used when no
/// colour-emoji font is available but the PDF font covers the
/// dingbat (checked by the caller).
fn emoji_dingbat(c: char) -> Option<char> {
    Some(match c {
        '⭐' | '🌟' => '★',
        '❤' | '💔' | '🧡' | '💛' | '💚' | '💙' | '💜' | '🖤' | '🤍' => '♥',
        '✅' | '✔' => '✓',
        '❌' | '✖' => '✗',
        '⚠' => '⚠',
        '☀' => '☀',
        '☁' => '☁',
        '☂' => '☂',
        '❄' => '❄',
        '⚡' => '⚡',
        '✈' => '✈',
        '☕' => '☕',
        '✏' => '✏',
        '✂' => '✂',
        '☎' => '☎',
        '♻' => '♻',
        '⚙' => '⚙',
        '⚖' => '⚖',
        '☮' => '☮',
        '☯' => '☯',
        '♠' => '♠',
        '♣' => '♣',
        '♥' => '♥',
        '♦' => '♦',
        '☺' | '😀' | '😁' | '😊' | '🙂' => '☺',
        '☹' | '😢' | '😭' | '🙁' => '☹',
        '🔥' => '♨',
        '💡' => '☀',
        '📌' => '⚑',
        '🚩' => '⚑',
        '🎵' | '🎶' => '♪',
        '🔔' => '♪',
        '✉' | '📧' | '📩' => '✉',
        '🔒' | '🔓' => '⚿',
        _ => return None,
    })
}

/// Colour-emoji font bytes (CBDT format: Noto Color Emoji and
/// friends), loaded once. `None` when no CBDT font is installed
/// (Windows COLR / macOS sbix fonts are not parsed; those
/// platforms fall back to dingbats / a visible box).
fn emoji_font_bytes() -> Option<&'static [u8]> {
    use std::sync::OnceLock;
    static FONT: OnceLock<Option<&'static [u8]>> = OnceLock::new();
    *FONT.get_or_init(|| {
        const CANDIDATES: &[&str] = &[
            "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
            "/usr/share/fonts/noto/NotoColorEmoji.ttf",
            "/usr/local/share/fonts/NotoColorEmoji.ttf",
        ];
        for path in CANDIDATES {
            if let Ok(bytes) = std::fs::read(path) {
                if bytes.len() <= 64 * 1024 * 1024
                    && sfnt_table(&bytes, b"CBDT").is_some()
                {
                    return Some(Box::leak(bytes.into_boxed_slice()));
                }
            }
        }
        None
    })
}

/// (offset, length) of an sfnt table, or `None`.
fn sfnt_table(font: &[u8], tag: &[u8; 4]) -> Option<(usize, usize)> {
    let be16 = |o: usize| -> Option<usize> {
        font.get(o..o + 2)
            .map(|s| u16::from_be_bytes([s[0], s[1]]) as usize)
    };
    let be32 = |o: usize| -> Option<usize> {
        font.get(o..o + 4)
            .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize)
    };
    let num_tables = be16(4)?;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        if font.get(rec..rec + 4) == Some(tag.as_slice()) {
            return Some((be32(rec + 8)?, be32(rec + 12)?));
        }
    }
    None
}

/// Glyph id for `cp` from the font's cmap (format 12 preferred,
/// format 4 fallback).
fn cmap_glyph_id(font: &[u8], cp: u32) -> Option<u16> {
    let be16 = |o: usize| -> Option<usize> {
        font.get(o..o + 2)
            .map(|s| u16::from_be_bytes([s[0], s[1]]) as usize)
    };
    let be32 = |o: usize| -> Option<usize> {
        font.get(o..o + 4)
            .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize)
    };
    let (cmap, _) = sfnt_table(font, b"cmap")?;
    let num = be16(cmap + 2)?;
    let mut format4: Option<usize> = None;
    for i in 0..num {
        let sub = cmap + be32(cmap + 4 + i * 8 + 4)?;
        match be16(sub) {
            Some(12) => {
                let groups = be32(sub + 12)?;
                for g in 0..groups {
                    let rec = sub + 16 + g * 12;
                    let (start, end, gid) =
                        (be32(rec)?, be32(rec + 4)?, be32(rec + 8)?);
                    if (start..=end).contains(&(cp as usize)) {
                        return u16::try_from(gid + cp as usize - start).ok();
                    }
                }
                return None;
            }
            Some(4) => format4 = Some(sub),
            _ => {}
        }
    }
    let sub = format4?;
    if cp > 0xFFFF {
        return None;
    }
    let seg_x2 = be16(sub + 6)?;
    let seg = seg_x2 / 2;
    let end_off = sub + 14;
    let start_off = end_off + 2 * seg + 2;
    let delta_off = start_off + 2 * seg;
    let range_off = delta_off + 2 * seg;
    for i in 0..seg {
        let (start, end) = (be16(start_off + i * 2)?, be16(end_off + i * 2)?);
        if (start..=end).contains(&(cp as usize)) {
            let range = be16(range_off + i * 2)?;
            if range == 0 {
                let delta = be16(delta_off + i * 2)? as u16;
                return Some((cp as u16).wrapping_add(delta));
            }
            let addr = range_off + i * 2 + range + 2 * (cp as usize - start);
            let gid = be16(addr)?;
            if gid == 0 {
                return None;
            }
            let delta = be16(delta_off + i * 2)? as u16;
            return Some((gid as u16).wrapping_add(delta));
        }
    }
    None
}

/// Extract the PNG bitmap for `c` from a CBDT colour-emoji font
/// (CBLC index formats 1/2/3, CBDT image formats 17/18/19 — the
/// combination Noto Color Emoji ships).
fn cbdt_emoji_png(font: &[u8], c: char) -> Option<Vec<u8>> {
    let be16 = |o: usize| -> Option<usize> {
        font.get(o..o + 2)
            .map(|s| u16::from_be_bytes([s[0], s[1]]) as usize)
    };
    let be32 = |o: usize| -> Option<usize> {
        font.get(o..o + 4)
            .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize)
    };
    let gid = cmap_glyph_id(font, c as u32)? as usize;
    if gid == 0 {
        return None;
    }
    let (cblc, _) = sfnt_table(font, b"CBLC")?;
    let (cbdt, _) = sfnt_table(font, b"CBDT")?;
    let num_sizes = be32(cblc + 4)?;
    for strike in 0..num_sizes {
        let rec = cblc + 8 + strike * 48;
        let array_off = be32(rec)?;
        let num_sub = be32(rec + 8)?;
        let start_gid = be16(rec + 40)?;
        let end_gid = be16(rec + 42)?;
        if !(start_gid..=end_gid).contains(&gid) {
            continue;
        }
        let array = cblc + array_off;
        for sub_i in 0..num_sub {
            let entry = array + sub_i * 8;
            let first = be16(entry)?;
            let last = be16(entry + 2)?;
            if !(first..=last).contains(&gid) {
                continue;
            }
            let sub = array + be32(entry + 4)?;
            let index_format = be16(sub)?;
            let image_format = be16(sub + 2)?;
            let image_data_off = be32(sub + 4)?;
            let glyph_off = match index_format {
                1 => be32(sub + 8 + (gid - first) * 4)?,
                2 => {
                    let image_size = be32(sub + 8)?;
                    (gid - first) * image_size
                }
                3 => be16(sub + 8 + (gid - first) * 2)?,
                _ => return None,
            };
            let data = cbdt + image_data_off + glyph_off;
            let png_off = match image_format {
                17 => data + 5,
                18 => data + 8,
                19 => data,
                _ => return None,
            };
            let len = be32(png_off)?;
            let png = font.get(png_off + 4..png_off + 4 + len)?;
            if png.starts_with(b"\x89PNG\r\n\x1a\n") {
                return Some(png.to_vec());
            }
            return None;
        }
    }
    None
}

/// Cached colour-emoji PNG for `c` (process-wide; extraction is
/// a few table walks but the same emoji repeats).
fn emoji_png(c: char) -> Option<std::sync::Arc<Vec<u8>>> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<
        std::sync::Mutex<HashMap<char, Option<std::sync::Arc<Vec<u8>>>>>,
    > = OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    if let Ok(map) = cache.lock() {
        if let Some(hit) = map.get(&c) {
            return hit.clone();
        }
    }
    let png = emoji_font_bytes()
        .and_then(|font| cbdt_emoji_png(font, c))
        .map(std::sync::Arc::new);
    if let Ok(mut map) = cache.lock() {
        map.insert(c, png.clone());
    }
    png
}

// ---------------------------------------------------------------------------
// Parallel remote-image prefetch for PDF export
// ---------------------------------------------------------------------------

/// Fetch `urls` with bounded parallelism (8 at a time): a document
/// with N slow remote images waits ~one timeout, not N. The
/// fetcher is injected for tests.
fn parallel_fetch_map<F>(
    urls: &[String],
    fetch: F,
) -> HashMap<String, Option<Vec<u8>>>
where
    F: Fn(&str) -> Option<Vec<u8>> + Sync,
{
    let mut out = HashMap::new();
    for chunk in urls.chunks(8) {
        let results: Vec<(String, Option<Vec<u8>>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|url| {
                    let fetch = &fetch;
                    scope.spawn(move || (url.clone(), fetch(url)))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| (String::new(), None)))
                .collect()
        });
        for (url, bytes) in results {
            if !url.is_empty() {
                out.insert(url, bytes);
            }
        }
    }
    out
}

/// Every remote image URL a document will need (direct http(s)
/// images and relative images under an http(s) root-url),
/// de-duplicated, in document order.
fn collect_remote_image_urls(
    blocks: &[Block],
    root_url: Option<&str>,
    doc_dir: Option<&Path>,
) -> Vec<String> {
    fn from_spans(
        spans: &[InlineSpan],
        root_url: Option<&str>,
        doc_dir: Option<&Path>,
        out: &mut Vec<String>,
    ) {
        for span in spans {
            let Some(img) = &span.image else { continue };
            let url = &img.url;
            if crate::images::is_http_url(url) {
                if !out.contains(url) {
                    out.push(url.clone());
                }
            } else if let Some(remote) =
                crate::images::ImageCache::resolve_remote_url(root_url, url)
            {
                // Mirror load_image_bytes: a document-relative file
                // shadows the remote root for ordinary relative paths.
                let local_shadow = !url.starts_with('/')
                    && doc_dir.is_some_and(|d| {
                        d.join(url.split(['#', '?']).next().unwrap_or(url))
                            .is_file()
                    });
                if !local_shadow && !out.contains(&remote) {
                    out.push(remote);
                }
            }
        }
    }
    fn walk(
        blocks: &[Block],
        root_url: Option<&str>,
        doc_dir: Option<&Path>,
        out: &mut Vec<String>,
    ) {
        for block in blocks {
            from_spans(&block.spans, root_url, doc_dir, out);
            for row in &block.rows {
                for cell in row {
                    from_spans(cell, root_url, doc_dir, out);
                }
            }
            walk(&block.children, root_url, doc_dir, out);
            for item in &block.items {
                from_spans(&item.spans, root_url, doc_dir, out);
                walk(&item.children, root_url, doc_dir, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(blocks, root_url, doc_dir, &mut out);
    out
}
/// Radical codepoint -> equivalent ideograph (same glyph in
/// CJK fonts; Kangxi from Unicode compatibility decomposition,
/// Radicals Supplement from shared-glyph equivalents).
static RADICAL_EQUIVALENT: &[(u32, u32)] = &[
    (0x2E80, 0x4E36), (0x2E81, 0x5382), (0x2E82, 0x4E5B), (0x2E83, 0x4E5A), (0x2E84, 0x4E59), (0x2E85, 0x4EBB),
    (0x2E86, 0x5182), (0x2E87, 0x20628), (0x2E88, 0x5200), (0x2E89, 0x5202), (0x2E8A, 0x535C), (0x2E8B, 0x353E),
    (0x2E8C, 0x5C0F), (0x2E8D, 0x2D544), (0x2E8E, 0x5140), (0x2E8F, 0x5C23), (0x2E90, 0x5C22), (0x2E91, 0x5C22),
    (0x2E92, 0x5DF3), (0x2E93, 0x5E7A), (0x2E94, 0x5F51), (0x2E95, 0x5F51), (0x2E96, 0x5FC4), (0x2E97, 0x5FC3),
    (0x2E98, 0x624C), (0x2E99, 0x6535), (0x2E9A, 0x624B), (0x2E9B, 0x65E1), (0x2E9C, 0x65E5), (0x2E9D, 0x6708),
    (0x2E9E, 0x6B7A), (0x2E9F, 0x6BCD), (0x2EA0, 0x6C11), (0x2EA1, 0x6C35), (0x2EA2, 0x6C34), (0x2EA3, 0x706C),
    (0x2EA4, 0xFA49), (0x2EA5, 0x722B), (0x2EA6, 0x4E2C), (0x2EA7, 0x725B), (0x2EA8, 0x72AD), (0x2EA9, 0x248E9),
    (0x2EAA, 0x758B), (0x2EAB, 0x7F52), (0x2EAC, 0x793A), (0x2EAD, 0x793B), (0x2EAE, 0x25AD7), (0x2EAF, 0x7CF9),
    (0x2EB0, 0x7E9F), (0x2EB1, 0x7F53), (0x2EB2, 0x7F52), (0x2EB3, 0x7F51), (0x2EB4, 0x7F51), (0x2EB5, 0x7F51),
    (0x2EB6, 0x7F8A), (0x2EB7, 0x7F8A), (0x2EB8, 0x7F8A), (0x2EB9, 0x8002), (0x2EBA, 0x8080), (0x2EBB, 0x807F),
    (0x2EBC, 0x8089), (0x2EBD, 0x26951), (0x2EBE, 0x8279), (0x2EBF, 0xFA5E), (0x2EC0, 0xFA5D), (0x2EC1, 0x864E),
    (0x2EC2, 0x8864), (0x2EC3, 0x8980), (0x2EC4, 0x897F), (0x2EC5, 0x89C1), (0x2EC6, 0x89D2), (0x2EC7, 0x278B2),
    (0x2EC8, 0x8BA0), (0x2EC9, 0x8D1D), (0x2ECA, 0x27FB7), (0x2ECB, 0x8F66), (0x2ECC, 0xFA66), (0x2ECD, 0x8FB6),
    (0x2ECE, 0x8FB6), (0x2ECF, 0x9091), (0x2ED0, 0x9485), (0x2ED1, 0x9577), (0x2ED2, 0x9578), (0x2ED3, 0x957F),
    (0x2ED4, 0x95E8), (0x2ED5, 0x28E0F), (0x2ED6, 0x961D), (0x2ED7, 0x96E8), (0x2ED8, 0x9752), (0x2ED9, 0x97E6),
    (0x2EDA, 0x9875), (0x2EDB, 0x98CE), (0x2EDC, 0x98DE), (0x2EDD, 0x98DF), (0x2EDE, 0x2967F), (0x2EDF, 0x98E0),
    (0x2EE0, 0x9963), (0x2EE1, 0x29810), (0x2EE2, 0x9A6C), (0x2EE3, 0x9AA8), (0x2EE4, 0x9B3C), (0x2EE5, 0x9C7C),
    (0x2EE6, 0x9E1F), (0x2EE7, 0x5364), (0x2EE8, 0x9EA6), (0x2EE9, 0x9EC4), (0x2EEA, 0x9EFE), (0x2EEB, 0x6589),
    (0x2EEC, 0x9F50), (0x2EED, 0x6B6F), (0x2EEE, 0x9F7F), (0x2EEF, 0x7ADC), (0x2EF0, 0x9F99), (0x2EF1, 0x9F9F),
    (0x2EF2, 0x4E80), (0x2EF3, 0x9F9F), (0x2F00, 0x4E00), (0x2F01, 0x4E28), (0x2F02, 0x4E36), (0x2F03, 0x4E3F),
    (0x2F04, 0x4E59), (0x2F05, 0x4E85), (0x2F06, 0x4E8C), (0x2F07, 0x4EA0), (0x2F08, 0x4EBA), (0x2F09, 0x513F),
    (0x2F0A, 0x5165), (0x2F0B, 0x516B), (0x2F0C, 0x5182), (0x2F0D, 0x5196), (0x2F0E, 0x51AB), (0x2F0F, 0x51E0),
    (0x2F10, 0x51F5), (0x2F11, 0x5200), (0x2F12, 0x529B), (0x2F13, 0x52F9), (0x2F14, 0x5315), (0x2F15, 0x531A),
    (0x2F16, 0x5338), (0x2F17, 0x5341), (0x2F18, 0x535C), (0x2F19, 0x5369), (0x2F1A, 0x5382), (0x2F1B, 0x53B6),
    (0x2F1C, 0x53C8), (0x2F1D, 0x53E3), (0x2F1E, 0x56D7), (0x2F1F, 0x571F), (0x2F20, 0x58EB), (0x2F21, 0x5902),
    (0x2F22, 0x590A), (0x2F23, 0x5915), (0x2F24, 0x5927), (0x2F25, 0x5973), (0x2F26, 0x5B50), (0x2F27, 0x5B80),
    (0x2F28, 0x5BF8), (0x2F29, 0x5C0F), (0x2F2A, 0x5C22), (0x2F2B, 0x5C38), (0x2F2C, 0x5C6E), (0x2F2D, 0x5C71),
    (0x2F2E, 0x5DDB), (0x2F2F, 0x5DE5), (0x2F30, 0x5DF1), (0x2F31, 0x5DFE), (0x2F32, 0x5E72), (0x2F33, 0x5E7A),
    (0x2F34, 0x5E7F), (0x2F35, 0x5EF4), (0x2F36, 0x5EFE), (0x2F37, 0x5F0B), (0x2F38, 0x5F13), (0x2F39, 0x5F50),
    (0x2F3A, 0x5F61), (0x2F3B, 0x5F73), (0x2F3C, 0x5FC3), (0x2F3D, 0x6208), (0x2F3E, 0x6236), (0x2F3F, 0x624B),
    (0x2F40, 0x652F), (0x2F41, 0x6534), (0x2F42, 0x6587), (0x2F43, 0x6597), (0x2F44, 0x65A4), (0x2F45, 0x65B9),
    (0x2F46, 0x65E0), (0x2F47, 0x65E5), (0x2F48, 0x66F0), (0x2F49, 0x6708), (0x2F4A, 0x6728), (0x2F4B, 0x6B20),
    (0x2F4C, 0x6B62), (0x2F4D, 0x6B79), (0x2F4E, 0x6BB3), (0x2F4F, 0x6BCB), (0x2F50, 0x6BD4), (0x2F51, 0x6BDB),
    (0x2F52, 0x6C0F), (0x2F53, 0x6C14), (0x2F54, 0x6C34), (0x2F55, 0x706B), (0x2F56, 0x722A), (0x2F57, 0x7236),
    (0x2F58, 0x723B), (0x2F59, 0x723F), (0x2F5A, 0x7247), (0x2F5B, 0x7259), (0x2F5C, 0x725B), (0x2F5D, 0x72AC),
    (0x2F5E, 0x7384), (0x2F5F, 0x7389), (0x2F60, 0x74DC), (0x2F61, 0x74E6), (0x2F62, 0x7518), (0x2F63, 0x751F),
    (0x2F64, 0x7528), (0x2F65, 0x7530), (0x2F66, 0x758B), (0x2F67, 0x7592), (0x2F68, 0x7676), (0x2F69, 0x767D),
    (0x2F6A, 0x76AE), (0x2F6B, 0x76BF), (0x2F6C, 0x76EE), (0x2F6D, 0x77DB), (0x2F6E, 0x77E2), (0x2F6F, 0x77F3),
    (0x2F70, 0x793A), (0x2F71, 0x79B8), (0x2F72, 0x79BE), (0x2F73, 0x7A74), (0x2F74, 0x7ACB), (0x2F75, 0x7AF9),
    (0x2F76, 0x7C73), (0x2F77, 0x7CF8), (0x2F78, 0x7F36), (0x2F79, 0x7F51), (0x2F7A, 0x7F8A), (0x2F7B, 0x7FBD),
    (0x2F7C, 0x8001), (0x2F7D, 0x800C), (0x2F7E, 0x8012), (0x2F7F, 0x8033), (0x2F80, 0x807F), (0x2F81, 0x8089),
    (0x2F82, 0x81E3), (0x2F83, 0x81EA), (0x2F84, 0x81F3), (0x2F85, 0x81FC), (0x2F86, 0x820C), (0x2F87, 0x821B),
    (0x2F88, 0x821F), (0x2F89, 0x826E), (0x2F8A, 0x8272), (0x2F8B, 0x8278), (0x2F8C, 0x864D), (0x2F8D, 0x866B),
    (0x2F8E, 0x8840), (0x2F8F, 0x884C), (0x2F90, 0x8863), (0x2F91, 0x897E), (0x2F92, 0x898B), (0x2F93, 0x89D2),
    (0x2F94, 0x8A00), (0x2F95, 0x8C37), (0x2F96, 0x8C46), (0x2F97, 0x8C55), (0x2F98, 0x8C78), (0x2F99, 0x8C9D),
    (0x2F9A, 0x8D64), (0x2F9B, 0x8D70), (0x2F9C, 0x8DB3), (0x2F9D, 0x8EAB), (0x2F9E, 0x8ECA), (0x2F9F, 0x8F9B),
    (0x2FA0, 0x8FB0), (0x2FA1, 0x8FB5), (0x2FA2, 0x9091), (0x2FA3, 0x9149), (0x2FA4, 0x91C6), (0x2FA5, 0x91CC),
    (0x2FA6, 0x91D1), (0x2FA7, 0x9577), (0x2FA8, 0x9580), (0x2FA9, 0x961C), (0x2FAA, 0x96B6), (0x2FAB, 0x96B9),
    (0x2FAC, 0x96E8), (0x2FAD, 0x9751), (0x2FAE, 0x975E), (0x2FAF, 0x9762), (0x2FB0, 0x9769), (0x2FB1, 0x97CB),
    (0x2FB2, 0x97ED), (0x2FB3, 0x97F3), (0x2FB4, 0x9801), (0x2FB5, 0x98A8), (0x2FB6, 0x98DB), (0x2FB7, 0x98DF),
    (0x2FB8, 0x9996), (0x2FB9, 0x9999), (0x2FBA, 0x99AC), (0x2FBB, 0x9AA8), (0x2FBC, 0x9AD8), (0x2FBD, 0x9ADF),
    (0x2FBE, 0x9B25), (0x2FBF, 0x9B2F), (0x2FC0, 0x9B32), (0x2FC1, 0x9B3C), (0x2FC2, 0x9B5A), (0x2FC3, 0x9CE5),
    (0x2FC4, 0x9E75), (0x2FC5, 0x9E7F), (0x2FC6, 0x9EA5), (0x2FC7, 0x9EBB), (0x2FC8, 0x9EC3), (0x2FC9, 0x9ECD),
    (0x2FCA, 0x9ED1), (0x2FCB, 0x9EF9), (0x2FCC, 0x9EFD), (0x2FCD, 0x9F0E), (0x2FCE, 0x9F13), (0x2FCF, 0x9F20),
    (0x2FD0, 0x9F3B), (0x2FD1, 0x9F4A), (0x2FD2, 0x9F52), (0x2FD3, 0x9F8D), (0x2FD4, 0x9F9C), (0x2FD5, 0x9FA0),
];

// ---------------------------------------------------------------------------
// Options + resolved theme
// ---------------------------------------------------------------------------

/// Options for a PDF export.
#[derive(Debug, Clone)]
pub struct PdfOptions {
    /// Directory the document lives in, for resolving relative image paths.
    pub doc_dir: Option<PathBuf>,
    /// Theme whose tokens colour the PDF.
    pub theme: ThemeTokens,
    /// Honour the theme (`config.pdf_include_styles`); when false, render
    /// plain black-on-white.
    pub include_styles: bool,
    /// Skip system fonts and use the embedded CJK subset (test hook).
    pub no_system_fonts: bool,
    /// Page size name: A4/A5/Letter/Legal (unknown = A4).
    pub page_size: String,
    /// Margin in mm, clamped 5..=50 (and to a quarter page).
    pub margin_mm: f32,
    pub page_numbers: bool,
    /// Header/footer templates: {title} {page} {pages}.
    pub header: String,
    pub footer: String,
}

impl PdfOptions {
    pub fn page_w(&self) -> f32 { page_size_mm(&self.page_size).0 }
    pub fn page_h(&self) -> f32 { page_size_mm(&self.page_size).1 }
    pub fn margin(&self) -> f32 {
        // A NaN/inf margin from a hand-edited config must not
        // poison every coordinate in the export.
        let margin = if self.margin_mm.is_finite() { self.margin_mm } else { 20.0 };
        margin.clamp(5.0, 50.0).min(self.page_w() / 4.0).min(self.page_h() / 4.0)
    }
    pub fn content_w(&self) -> f32 { self.page_w() - 2.0 * self.margin() }
    pub fn content_h(&self) -> f32 { self.page_h() - 2.0 * self.margin() }
}

/// Page dimensions in mm for a size name.
pub fn page_size_mm(name: &str) -> (f32, f32) {
    match name.trim().to_ascii_lowercase().as_str() {
        "a5" => (148.0, 210.0),
        "letter" => (215.9, 279.4),
        "legal" => (215.9, 355.6),
        _ => (210.0, 297.0), // A4
    }
}

impl Default for PdfOptions {
    fn default() -> Self {
        PdfOptions {
            doc_dir: None,
            theme: github_theme(),
            include_styles: true,
            no_system_fonts: std::env::var_os("OPENMD_PDF_NO_SYSTEM_FONTS").is_some(),
            page_size: "A4".to_string(),
            margin_mm: 20.0,
            page_numbers: false,
            header: String::new(),
            footer: String::new(),
        }
    }
}

/// Colours actually used while drawing (theme tokens, or plain black/white
/// when styles are disabled). `Rgb` is `Clone` but not `Copy`, so callers
/// clone values out of this struct.
#[derive(Debug, Clone)]
struct PdfTheme {
    bg: Rgb,
    text: Rgb,
    muted: Rgb,
    heading: Rgb,
    link: Rgb,
    code_bg: Rgb,
    code_text: Rgb,
    border: Rgb,
    quote_bar: Rgb,
    quote_bg: Rgb,
    highlight: Rgb,
    dark: bool,
}

fn rgb(c: egui::Color32) -> Rgb {
    Rgb::new(c.r() as f32 / 255.0, c.g() as f32 / 255.0, c.b() as f32 / 255.0, None)
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    Rgb::new(
        a.r * t + b.r * (1.0 - t),
        a.g * t + b.g * (1.0 - t),
        a.b * t + b.b * (1.0 - t),
        None,
    )
}

impl PdfTheme {
    fn from_tokens(t: &ThemeTokens, include_styles: bool) -> PdfTheme {
        if !include_styles {
            let black = Rgb::new(0.0, 0.0, 0.0, None);
            let white = Rgb::new(1.0, 1.0, 1.0, None);
            let grey = Rgb::new(0.85, 0.85, 0.85, None);
            return PdfTheme {
                bg: white.clone(),
                text: black.clone(),
                muted: Rgb::new(0.4, 0.4, 0.4, None),
                heading: black.clone(),
                link: black.clone(),
                code_bg: grey,
                code_text: black.clone(),
                border: Rgb::new(0.6, 0.6, 0.6, None),
                quote_bar: Rgb::new(0.6, 0.6, 0.6, None),
                quote_bg: white,
                highlight: Rgb::new(1.0, 1.0, 0.7, None),
                dark: false,
            };
        }
        PdfTheme {
            bg: rgb(t.bg),
            text: rgb(t.text),
            muted: rgb(t.muted),
            heading: rgb(t.heading),
            link: rgb(t.link),
            code_bg: rgb(t.code_bg),
            code_text: rgb(t.code_text),
            border: rgb(t.border),
            quote_bar: rgb(t.quote_bar),
            quote_bg: rgb(t.quote_bg),
            highlight: rgb(t.highlight),
            dark: t.dark,
        }
    }
}

/// Accent colour for a callout kind. Same GitHub-alert inspired palette
/// as the in-app renderer (`render.rs` `callout_accent`).
fn callout_accent(kind: CalloutKind, dark: bool) -> Rgb {
    let hex = kind.accent().trim_start_matches('#');
    let parse = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0);
    let (r, g, b) = (parse(0), parse(2), parse(4));
    let mix = |c: u8| {
        if dark {
            (c as u16 + (255 - c as u16) / 2) as u8
        } else {
            c
        }
    };
    Rgb::new(
        mix(r) as f32 / 255.0,
        mix(g) as f32 / 255.0,
        mix(b) as f32 / 255.0,
        None,
    )
}

// ---------------------------------------------------------------------------
// HTML export syntax highlighting
// ---------------------------------------------------------------------------

/// Syntax-highlight fenced code blocks in exported HTML with
/// syntect (the same engine + themes as the editor), turning
/// `<pre><code class="language-rust">…</code></pre>` into coloured
/// `<span style="color:…">` runs. Unknown languages and plain
/// blocks stay untouched; the code text is escaped exactly as
/// before, so highlighting cannot inject markup.
fn highlight_html_code_blocks(html: &str, tokens: &ThemeTokens) -> String {
    // v15: the process-wide syntect sets shared with the editor
    // renderer (render.rs) — export used to load duplicate
    // OnceLock copies and recompile every language's regexes.
    // Code colours come from the theme tokens, exactly as in
    // the preview (no stock InspiredGitHub/base16 palette).
    let syntaxes = crate::render::syntax_set();
    let theme_owned = crate::render::code_theme_for(tokens);
    let theme = &theme_owned;

    fn unescape_html(text: &str) -> std::borrow::Cow<'_, str> {
        if !text.contains('&') {
            return std::borrow::Cow::Borrowed(text);
        }
        std::borrow::Cow::Owned(
            text.replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&#39;", "'")
                .replace("&amp;", "&"),
        )
    }
    fn escape_html_into(text: &str, out: &mut String) {
        // Run-based byte scan; plain runs copy as one push_str.
        // Control characters (NUL, ESC, …) from code samples must
        // not reach the exported HTML raw: ASCII controls are
        // single bytes, C1 controls are the two-byte C2 80..=9F
        // sequences — both are dropped, exactly as the old
        // per-char `is_control` filter did.
        let bytes = text.as_bytes();
        let mut start = 0;
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            let replacement = match b {
                b'&' => Some("&amp;"),
                b'<' => Some("&lt;"),
                b'>' => Some("&gt;"),
                b'"' => Some("&quot;"),
                _ => None,
            };
            if let Some(replacement) = replacement {
                out.push_str(&text[start..i]);
                out.push_str(replacement);
                i += 1;
                start = i;
            } else if (b < 0x20 && !matches!(b, b'\n' | b'\t' | b'\r')) || b == 0x7f {
                out.push_str(&text[start..i]);
                i += 1;
                start = i;
            } else if b == 0xc2
                && bytes
                    .get(i + 1)
                    .is_some_and(|&n| (0x80..=0x9f).contains(&n))
            {
                out.push_str(&text[start..i]);
                i += 2;
                start = i;
            } else {
                i += 1;
            }
        }
        out.push_str(&text[start..]);
    }

    // One fenced block to highlight: byte ranges into `html`.
    // `head` is the `<pre><code class="language-…">` opener,
    // copied verbatim; only the code body is replaced.
    struct Job {
        head: std::ops::Range<usize>,
        code: std::ops::Range<usize>,
        syntax: &'static syntect::parsing::SyntaxReference,
    }
    // Split the document into verbatim segments and highlight
    // jobs, in order. Unknown languages stay verbatim.
    enum Seg {
        Raw(std::ops::Range<usize>),
        Job(usize),
    }
    let mut segs: Vec<Seg> = Vec::new();
    let mut jobs: Vec<Job> = Vec::new();
    let mut pos = 0usize;
    loop {
        let Some(rel) = html[pos..].find("<pre><code class=\"language-") else {
            break;
        };
        let start = pos + rel;
        let after = start + "<pre><code class=\"language-".len();
        let Some(lang_end_rel) = html[after..].find("\">") else {
            break;
        };
        let lang = &html[after..after + lang_end_rel];
        let code_start = after + lang_end_rel + 2;
        let Some(code_end_rel) = html[code_start..].find("</code></pre>") else {
            break;
        };
        let code_end = code_start + code_end_rel;
        let syntax = syntaxes
            .find_syntax_by_token(lang)
            .or_else(|| syntaxes.find_syntax_by_extension(lang));
        let Some(syntax) = syntax else {
            // Unknown language: copy through unchanged (the
            // segment stays part of the surrounding raw run).
            pos = code_end + "</code></pre>".len();
            continue;
        };
        jobs.push(Job {
            head: start..code_start,
            code: code_start..code_end,
            syntax,
        });
        segs.push(Seg::Job(jobs.len() - 1));
        pos = code_end + "</code></pre>".len();
    }
    if jobs.is_empty() {
        return html.to_string();
    }
    // Rebuild the raw segments between jobs from their ranges:
    // everything not covered by a job (head+code+closer) is raw.
    let mut ordered: Vec<Seg> = Vec::with_capacity(segs.len() * 2 + 1);
    let mut cursor = 0usize;
    for seg in segs {
        if let Seg::Job(i) = seg {
            let job = &jobs[i];
            if job.head.start > cursor {
                ordered.push(Seg::Raw(cursor..job.head.start));
            }
            cursor = job.code.end + "</code></pre>".len();
            ordered.push(Seg::Job(i));
        }
    }
    if cursor < html.len() {
        ordered.push(Seg::Raw(cursor..html.len()));
    }

    // Highlight one job into a fresh, pre-sized buffer. Runs are
    // appended directly (no per-run format!/escape allocations).
    let highlight_one = |job: &Job| -> String {
        use std::fmt::Write as _;
        let code = unescape_html(&html[job.code.clone()]);
        // Span markup roughly doubles code size; pre-size so the
        // buffer does not grow-copy through the block.
        let mut out = String::with_capacity(code.len() * 2 + 1024);
        let mut hl = syntect::easy::HighlightLines::new(job.syntax, theme);
        for line in syntect::util::LinesWithEndings::from(code.as_ref()) {
            match hl.highlight_line(line, syntaxes) {
                Ok(runs) => {
                    for (style, text) in runs {
                        if text.is_empty() {
                            continue;
                        }
                        let fg = style.foreground;
                        let _ = write!(
                            out,
                            "<span style=\"color:#{:02x}{:02x}{:02x}",
                            fg.r, fg.g, fg.b
                        );
                        if style
                            .font_style
                            .contains(syntect::highlighting::FontStyle::BOLD)
                        {
                            out.push_str(";font-weight:bold");
                        }
                        if style
                            .font_style
                            .contains(syntect::highlighting::FontStyle::ITALIC)
                        {
                            out.push_str(";font-style:italic");
                        }
                        if style
                            .font_style
                            .contains(syntect::highlighting::FontStyle::UNDERLINE)
                        {
                            out.push_str(";text-decoration:underline");
                        }
                        out.push_str("\">");
                        escape_html_into(text, &mut out);
                        out.push_str("</span>");
                    }
                }
                Err(_) => escape_html_into(line, &mut out),
            }
        }
        out
    };

    // Parallelise across blocks (v15): highlighting dominated
    // HTML export of code-heavy documents (code1m: 6.28 s
    // single-threaded). Blocks are independent; results are
    // spliced back in document order. Small exports stay
    // single-threaded — thread spawn would cost more than it
    // saves. A worker panic falls back to highlighting that
    // partition on this thread rather than failing the export.
    let total_code: usize = jobs.iter().map(|j| j.code.len()).sum();
    // Capped at 4: syntect interns scopes through a global
    // mutex, so beyond a few threads contention eats the
    // gain (measured on code1m: 1 thread 5.61 s, 2 threads
    // 4.34 s, 4 threads 4.97 s in this environment).
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(4);
    let mut highlighted: Vec<String> = vec![String::new(); jobs.len()];
    if threads < 2 || jobs.len() < 2 || total_code < 64 * 1024 {
        for (i, job) in jobs.iter().enumerate() {
            highlighted[i] = highlight_one(job);
        }
    } else {
        // Contiguous partitions balanced by code bytes, so a
        // document whose first block is huge does not strand
        // one thread with most of the work.
        let target = total_code.div_ceil(threads);
        let mut parts: Vec<std::ops::Range<usize>> = Vec::new();
        let mut from = 0usize;
        let mut acc = 0usize;
        for (i, job) in jobs.iter().enumerate() {
            acc += job.code.len();
            if acc >= target && i + 1 < jobs.len() && parts.len() + 1 < threads {
                parts.push(from..i + 1);
                from = i + 1;
                acc = 0;
            }
        }
        parts.push(from..jobs.len());
        let results: Vec<Vec<String>> = std::thread::scope(|scope| {
            let handles: Vec<_> = parts
                .iter()
                .map(|part| {
                    let jobs = &jobs;
                    let highlight_one = &highlight_one;
                    scope.spawn(move || {
                        jobs[part.clone()]
                            .iter()
                            .map(|job| highlight_one(job))
                            .collect::<Vec<String>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .zip(parts.iter())
                .map(|(h, part)| match h.join() {
                    Ok(done) => done,
                    Err(_) => jobs[part.clone()]
                        .iter()
                        .map(|job| highlight_one(job))
                        .collect(),
                })
                .collect()
        });
        for (part, done) in parts.iter().zip(results) {
            for (slot, text) in highlighted[part.clone()].iter_mut().zip(done) {
                *slot = text;
            }
        }
    }

    let mut out = String::with_capacity(html.len() + total_code);
    for seg in &ordered {
        match seg {
            Seg::Raw(range) => out.push_str(&html[range.clone()]),
            Seg::Job(i) => {
                out.push_str(&html[jobs[*i].head.clone()]);
                out.push_str(&highlighted[*i]);
                out.push_str("</code></pre>");
            }
        }
    }
    out
}

/// Export a single-file HTML document via the markdown library,
/// with syntect syntax highlighting on fenced code blocks (the
/// same engine and token colours as the editor).
/// `parsed` is accepted for API stability and currently unused.
#[allow(dead_code)]
pub fn export_html_doc(
    title: &str,
    text: &str,
    ext: &Extensions,
    css: &str,
    _parsed: &ParsedDoc,
    tokens: &ThemeTokens,
) -> String {
    let html = openmd_markdown::export_html(title, text, ext, css);
    highlight_html_code_blocks(&html, tokens)
}

pub fn export_html_doc_with_options(
    title: &str,
    text: &str,
    ext: &Extensions,
    css: &str,
    opts: &openmd_markdown::HtmlExportOptions,
    tokens: &ThemeTokens,
    highlight: bool,
) -> String {
    let html = openmd_markdown::export_html_with_options(title, text, ext, css, opts);
    // "HTML (without styles)" must not inject inline highlight
    // spans either — plain means plain.
    let html = if highlight {
        highlight_html_code_blocks(&html, tokens)
    } else {
        html
    };
    // Code line numbers ride on the CSS assembled by
    // `html_export_css`: its marker comment asks for per-line spans
    // here (CSS counters alone cannot number raw text lines).
    if css.contains(CODE_LINE_NUMBERS_MARKER) {
        add_code_line_numbers(&html)
    } else {
        html
    }
}

/// Marker `html_export_css` embeds when code line numbers are on;
/// `export_html_doc_with_options` turns it into line spans.
const CODE_LINE_NUMBERS_MARKER: &str = "/*openmd-code-line-numbers*/";

/// Styled-export CSS: the theme stylesheet plus the effective
/// typography (theme token first, user setting as fallback —
/// the preview's definition), first-line indent and code line
/// numbers.
pub fn html_export_css(
    tokens: &ThemeTokens,
    config: &crate::config::Config,
) -> String {
    fn num(v: f32) -> String {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
    // Theme first, config fallback — the same definition the
    // preview uses (ThemeTokens::effective_*), so exported
    // typography matches what is on screen.
    let font_size = num(tokens.effective_font_size(config.font_size).clamp(8.0, 48.0));
    let line_height = num(
        tokens
            .effective_line_height(config.line_height)
            .clamp(1.0, 2.5),
    );
    let family = match tokens.effective_font_family(config.default_font_family.as_str()) {
        "serif" => "Georgia, \"Times New Roman\", \"Songti SC\", \"SimSun\", serif",
        "sansSerif" => "Helvetica, Arial, \"PingFang SC\", \"Microsoft YaHei\", sans-serif",
        "monospace" => "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
        _ => "-apple-system, \"Segoe UI\", Helvetica, Arial, \"PingFang SC\", \"Microsoft YaHei\", sans-serif",
    };
    let mut css = crate::theme::theme_css(tokens);
    css.push_str(&format!(
        "body {{ font-size: {font_size}px; line-height: {line_height}; font-family: {family}; }}\n"
    ));
    if config.first_line_indent {
        css.push_str("p { text-indent: 2em; }\n");
    }
    if config.code_line_numbers {
        css.push_str(CODE_LINE_NUMBERS_MARKER);
        css.push_str(
            "\npre { padding-left: 4.2em; }\
             \npre code { counter-reset: openmd-code-line; }\
             \n.code-line { position: relative; }\
             \n.code-line::before { counter-increment: openmd-code-line; content: counter(openmd-code-line); position: absolute; left: -3.4em; width: 2.6em; text-align: right; opacity: 0.45; user-select: none; }\n",
        );
    }
    css
}

/// Wrap every line of every `<pre><code …>…</code></pre>` block in
/// `<span class="code-line">…</span>` so the CSS counter in
/// `html_export_css` can number it. Highlight `<span>` runs that
/// contain the newline are closed before the line span ends and
/// reopened on the next line, so the markup stays well-formed and
/// copy-paste keeps the newlines.
fn add_code_line_numbers(html: &str) -> String {
    let mut out = String::with_capacity(html.len() + 1024);
    let mut rest = html;
    loop {
        let Some(pre_at) = rest.find("<pre><code") else {
            out.push_str(rest);
            break;
        };
        // Search for the end of the `<code …>` tag, not the first
        // `>` after `<pre` (that is `<pre>`'s own close; starting
        // there wrapped the `<code …>` tag itself in the first
        // line span — illegal nesting).
        let code_tag_at = pre_at + "<pre><code".len();
        let Some(tag_end_rel) = rest[code_tag_at..].find('>') else {
            out.push_str(rest);
            break;
        };
        let code_start = code_tag_at + tag_end_rel + 1;
        let Some(code_end_rel) = rest[code_start..].find("</code></pre>") else {
            out.push_str(rest);
            break;
        };
        let code_end = code_start + code_end_rel;
        out.push_str(&rest[..code_start]);
        let code = &rest[code_start..code_end];
        // Split into lines, tracking open inline tags so a span
        // crossing a newline is closed/reopened around the break.
        let mut open_tags: Vec<String> = Vec::new();
        let mut line_open = false;
        let mut i = 0usize;
        let bytes = code.as_bytes();
        while i < code.len() {
            if bytes[i] == b'<' {
                if let Some(gt_rel) = code[i..].find('>') {
                    let tag = &code[i..i + gt_rel + 1];
                    if !line_open {
                        out.push_str("<span class=\"code-line\">");
                        line_open = true;
                    }
                    // Only highlight <span> runs can appear here
                    // (code text is escaped); track just those.
                    if tag.starts_with("</span") {
                        open_tags.pop();
                    } else if tag.starts_with("<span") && !tag.ends_with("/>") {
                        open_tags.push(tag.to_string());
                    }
                    out.push_str(tag);
                    i += gt_rel + 1;
                    continue;
                }
            }
            if bytes[i] == b'\n' {
                // Close open inline tags, then the line span. A
                // trailing newline (end of the code block) does not
                // start a new numbered line.
                for _ in &open_tags {
                    out.push_str("</span>");
                }
                if line_open {
                    out.push_str("</span>");
                    line_open = false;
                }
                out.push('\n');
                i += 1;
                if i < code.len() {
                    out.push_str("<span class=\"code-line\">");
                    line_open = true;
                    for tag in &open_tags {
                        out.push_str(tag);
                    }
                } else {
                    // Trailing newline: the inline tags were just
                    // closed above and are not reopened, so the
                    // final close-out must not emit them again.
                    open_tags.clear();
                }
                continue;
            }
            if !line_open {
                out.push_str("<span class=\"code-line\">");
                line_open = true;
            }
            // Copy one UTF-8 char.
            let ch_len = code[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            out.push_str(&code[i..i + ch_len]);
            i += ch_len;
        }
        for _ in &open_tags {
            out.push_str("</span>");
        }
        if line_open {
            out.push_str("</span>");
        }
        out.push_str("</code></pre>");
        rest = &rest[code_end + "</code></pre>".len()..];
    }
    out
}

/// How HTML export treats local images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HtmlImageMode {
    /// Inline as data: URIs (single shareable file).
    Embed,
    /// Copy into `<stem>_assets/` beside the HTML and rewrite src.
    Copy,
    /// Keep src, rewritten relative to the HTML file when the
    /// resolved image (doc dir / typora-root-url) can be expressed.
    Keep,
}

impl HtmlImageMode {
    pub fn from_config(s: &str) -> HtmlImageMode {
        match s.trim().to_ascii_lowercase().as_str() {
            "copy" => HtmlImageMode::Copy,
            "keep" => HtmlImageMode::Keep,
            _ => HtmlImageMode::Embed,
        }
    }
}

fn image_mime(path: &Path, bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) { return "image/png"; }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) { return "image/jpeg"; }
    if bytes.starts_with(b"GIF8") { return "image/gif"; }
    if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    if crate::images::is_svg_bytes(bytes) { return "image/svg+xml"; }
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        _ => "image/png",
    }
}

/// Relative path from directory `from` to `to` (both absolute-ish),
/// with `../` segments; `None` when they share no root.
pub fn relative_path(from: &Path, to: &Path) -> Option<PathBuf> {
    let from = normalized_path(from);
    let to = normalized_path(to);
    let fc: Vec<_> = from.components().collect();
    let tc: Vec<_> = to.components().collect();
    let mut i = 0;
    while i < fc.len() && i < tc.len() && fc[i] == tc[i] { i += 1; }
    if i == 0 { return None; }
    let mut out = PathBuf::new();
    for _ in i..fc.len() { out.push(".."); }
    for c in &tc[i..] { out.push(c.as_os_str()); }
    Some(out)
}

/// Rewrite every local `<img src>` in exported HTML per `mode`.
/// Resolution honours the document directory and `typora-root-url`
/// (the same resolver GUI/PDF use), percent-decoding included.
/// Remote/data/anchor srcs and unresolvable files are left alone
/// (a warning is collected for the latter). Returns warnings.
pub fn rewrite_html_images(
    html: &str,
    doc_dir: Option<&Path>,
    root_url: Option<&str>,
    out_path: &Path,
    mode: HtmlImageMode,
) -> (String, Vec<String>) {
    use base64::Engine;
    let mut warnings = Vec::new();
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    let assets_dir = out_path.parent().map(|d| {
        let stem = out_path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "document".into());
        d.join(format!("{stem}_assets"))
    });
    let mut copied: HashMap<PathBuf, String> = HashMap::new();
    // Parse one <img> tag at a time. A malformed tag (no src,
    // unquoted/unterminated value, `src=` text inside another
    // attribute) is copied through and skipped — it must not
    // abort rewriting of every later image, and a following
    // tag's src must never be stolen for this one.
    loop {
        let Some(img_at) = find_ci(rest, "<img") else { break };
        // Tag-name boundary: <image>/<imgfoo> are not <img>.
        let after_name = rest.as_bytes().get(img_at + 4).copied();
        if !matches!(after_name, Some(b) if b.is_ascii_whitespace() || b == b'/' || b == b'>') {
            out.push_str(&rest[..img_at + 4]);
            rest = &rest[img_at + 4..];
            continue;
        }
        // End of this tag, respecting quoted attribute values.
        let tag_end = {
            let bytes = rest.as_bytes();
            let mut quote: Option<u8> = None;
            let mut i = img_at + 4;
            let mut end = None;
            while i < bytes.len() {
                match (quote, bytes[i]) {
                    (Some(q), b) if b == q => quote = None,
                    (None, b'"') => quote = Some(b'"'),
                    (None, b'\'') => quote = Some(b'\''),
                    (None, b'>') => { end = Some(i + 1); break; }
                    _ => {}
                }
                i += 1;
            }
            end
        };
        let Some(tag_end) = tag_end else {
            // Unterminated tag: copy the rest verbatim.
            break;
        };
        let tag = &rest[img_at..tag_end];
        // Find a real src attribute inside this tag only:
        // attribute-name boundary, optional spaces around '=',
        // quoted or unquoted value. Returns (value range within
        // `rest`, quote char if quoted).
        let src_span = {
            let bytes = tag.as_bytes();
            let mut i = 4usize;
            let mut found = None;
            while i < bytes.len() {
                // Skip whitespace and stray slashes between attrs.
                while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
                    i += 1;
                }
                if i >= bytes.len() || bytes[i] == b'>' {
                    break;
                }
                let name_start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && bytes[i] != b'='
                    && bytes[i] != b'>'
                    && bytes[i] != b'/'
                {
                    i += 1;
                }
                let name = &tag[name_start..i];
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let mut value: Option<(usize, usize, Option<u8>)> = None;
                if i < bytes.len() && bytes[i] == b'=' {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                        let quote = bytes[i];
                        let vstart = i + 1;
                        match tag[vstart..].find(quote as char) {
                            Some(rel) => {
                                value = Some((vstart, vstart + rel, Some(quote)));
                                i = vstart + rel + 1;
                            }
                            None => {
                                i = bytes.len();
                            }
                        }
                    } else {
                        let vstart = i;
                        while i < bytes.len()
                            && !bytes[i].is_ascii_whitespace()
                            && bytes[i] != b'>'
                        {
                            i += 1;
                        }
                        // A trailing '/' before '>' is the
                        // self-closing marker, not part of the URL.
                        let mut vend = i;
                        if vend > vstart && bytes[vend - 1] == b'/' && tag[vend..].starts_with('>') {
                            vend -= 1;
                        }
                        if vend > vstart {
                            value = Some((vstart, vend, None));
                        }
                    }
                }
                if name.eq_ignore_ascii_case("src") {
                    found = value.map(|(a, b, q)| (img_at + a, img_at + b, q));
                    break;
                }
                if i == name_start {
                    i += 1; // malformed attribute: guarantee progress
                }
            }
            found
        };
        let Some((val_start, val_end, _quote)) = src_span else {
            out.push_str(&rest[..tag_end]);
            rest = &rest[tag_end..];
            continue;
        };
        let src = rest[val_start..val_end].replace("&amp;", "&");
        out.push_str(&rest[..val_start]);
        let lower = src.to_ascii_lowercase();
        let remote = lower.starts_with("http://") || lower.starts_with("https://")
            || lower.starts_with("data:") || src.starts_with('#');
        let mut replacement: Option<String> = None;
        if !remote {
            match crate::images::ImageCache::resolve(doc_dir, root_url, &src) {
                Some(path) if path.is_file() => {
                    replacement = match mode {
                        HtmlImageMode::Embed => match std::fs::read(&path) {
                            Ok(bytes) if bytes.len() > 64 * 1024 * 1024 => {
                                warnings.push(format!("image too large to embed: {src}"));
                                None
                            }
                            // Extension + magic must agree: a
                            // document must not embed arbitrary
                            // local files by calling them images.
                            Ok(bytes) if !crate::images::validate_image_bytes(Some(&path), &bytes) => {
                                warnings.push(format!("not an image, not embedded: {src}"));
                                None
                            }
                            Ok(bytes) => Some(format!(
                                "data:{};base64,{}",
                                image_mime(&path, &bytes),
                                base64::engine::general_purpose::STANDARD.encode(&bytes)
                            )),
                            Err(e) => { warnings.push(format!("cannot read image {src}: {e}")); None }
                        },
                        HtmlImageMode::Copy => {
                            if let Some(existing) = copied.get(&path) {
                                Some(existing.clone())
                            } else if !crate::images::validate_image_file(&path) {
                                warnings.push(format!("not an image, not copied: {src}"));
                                None
                            } else if let Some(dir) = &assets_dir {
                                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "image.png".into());
                                let mut dest = dir.join(&name);
                                let mut n = 1;
                                // A symlinked destination is a
                                // collision, never a copy target.
                                while std::fs::symlink_metadata(&dest)
                                    .is_ok_and(|m| m.file_type().is_symlink())
                                    || (dest.exists()
                                        && !same_file_path(&dest, &path)
                                        && std::fs::read(&dest).ok() != std::fs::read(&path).ok()) {
                                    n += 1;
                                    let stem = Path::new(&name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                                    let ext = Path::new(&name).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
                                    dest = dir.join(format!("{stem}-{n}{ext}"));
                                }
                                let rel = format!("{}/{}", dir.file_name().unwrap_or_default().to_string_lossy(),
                                    dest.file_name().unwrap_or_default().to_string_lossy());
                                match crate::images::ensure_real_dir(dir).and_then(|_| {
                                    if same_file_path(&dest, &path) { Ok(0) } else { std::fs::copy(&path, &dest) }
                                }) {
                                    Ok(_) => { copied.insert(path.clone(), rel.clone()); Some(rel) }
                                    Err(e) => { warnings.push(format!("cannot copy image {src}: {e}")); None }
                                }
                            } else { None }
                        }
                        HtmlImageMode::Keep => out_path.parent()
                            .and_then(|d| relative_path(d, &path))
                            .map(|r| r.to_string_lossy().replace('\\', "/")),
                    };
                }
                _ => warnings.push(format!("image not found, src kept: {src}")),
            }
        }
        out.push_str(&replacement.unwrap_or_else(|| rest[val_start..val_end].to_string()));
        out.push_str(&rest[val_end..tag_end]);
        rest = &rest[tag_end..];
    }
    out.push_str(rest);
    (out, warnings)
}

fn find_ci(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes(); let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() { return None; }
    (0..=h.len() - n.len()).find(|&i| h[i..i + n.len()].eq_ignore_ascii_case(n))
}

/// Export HTML to `out_path`, applying the image mode. Returns
/// warnings (missing/oversized images) for the status bar.
pub fn export_html_file(
    title: &str,
    text: &str,
    ext: &Extensions,
    css: &str,
    parsed: &ParsedDoc,
    doc_dir: Option<&Path>,
    out_path: &Path,
    mode: HtmlImageMode,
    opts: &openmd_markdown::HtmlExportOptions,
    tokens: &ThemeTokens,
    highlight: bool,
) -> Result<Vec<String>, String> {
    let html = export_html_doc_with_options(title, text, ext, css, opts, tokens, highlight);
    let (html, warnings) = rewrite_html_images(
        &html, doc_dir, parsed.front_matter.root_url.as_deref(), out_path, mode,
    );
    crate::app::write_atomic(out_path, html.as_bytes()).map_err(|e| e.to_string())?;
    Ok(warnings)
}

// ---------------------------------------------------------------------------
// Inline layout: pieces, lines, wrapping
// ---------------------------------------------------------------------------

/// One drawable piece of a line.
#[derive(Debug, Clone)]
struct Piece {
    /// Text to draw (empty for math pieces).
    text: String,
    /// Font size in pt.
    size: f32,
    color: Rgb,
    link: bool,
    /// Link destination for the PDF link annotation (`None` = plain
    /// text; `#anchor` = internal destination).
    link_url: Option<String>,
    underline: bool,
    /// Strikethrough: a rule through the x-height.
    strike: bool,
    hl: Option<Rgb>,
    code: bool,
    /// Embedded face to draw this piece with.
    face: FaceKind,
    /// Synthetic oblique shear (italic with no true italic face).
    oblique: bool,
    /// Logical text for `/ActualText` when the drawn glyphs are
    /// shaped/reordered (Arabic/Hebrew); `None` for plain runs.
    actual_text: Option<String>,
    /// Baseline shift in mm (positive = raised, for sup/sub).
    shift_mm: f32,
    /// Inline math, rendered via `pdf_tex` instead of plain text.
    math: Option<openmd_markdown::tex::TexDoc>,
    /// Emoji piece: `Some(Some(png))` draws the colour-emoji
    /// bitmap, `Some(None)` draws a visible outlined box (no
    /// colour font and no dingbat equivalent — never blank).
    emoji: Option<Option<std::sync::Arc<Vec<u8>>>>,
    /// Width in mm.
    width_mm: f32,
    /// Height above the line baseline in mm.
    above_mm: f32,
    /// Depth below the line baseline in mm.
    below_mm: f32,
}

thread_local! {
    /// Token-width cache for the current export. `FontMetrics::width_pt`
    /// re-parses the font face on every call, and wrapping measures
    /// every token — on a long document that dominated export time.
    /// Cleared at the start of each export (the font may differ
    /// between exports), so entries never outlive their metrics.
    static WIDTH_CACHE: std::cell::RefCell<
        HashMap<(FaceKind, u32), HashMap<String, f32>>,
    > = std::cell::RefCell::new(HashMap::new());
}

fn cached_width_pt(
    metrics: &pdf_svg::FontMetrics,
    face: FaceKind,
    text: &str,
    size: f32,
) -> f32 {
    WIDTH_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        // Nested by (face, size) so a hit looks up by &str: the
        // flat tuple key allocated a fresh String for every token
        // measured, hit or miss.
        let by_text = cache.entry((face, size.to_bits())).or_default();
        if by_text.len() > 65_536 {
            by_text.clear();
        }
        if let Some(&w) = by_text.get(text) {
            return w;
        }
        let w = metrics.width_pt(text, size);
        by_text.insert(text.to_string(), w);
        w
    })
}

impl Piece {
    fn text_piece(
        text: &str,
        size: f32,
        color: Rgb,
        metrics: &pdf_svg::FontMetrics,
        face: FaceKind,
    ) -> Piece {
        let text = pdf_radical_map(text);
        let w_pt = cached_width_pt(metrics, face, &text, size);
        Piece {
            text: text.into_owned(),
            size,
            color,
            link: false,
            link_url: None,
            underline: false,
            strike: false,
            hl: None,
            code: false,
            face,
            oblique: false,
            actual_text: None,
            shift_mm: 0.0,
            math: None,
            emoji: None,
            width_mm: w_pt * MM_PER_PT,
            above_mm: size * 0.72 * MM_PER_PT,
            below_mm: size * 0.28 * MM_PER_PT,
        }
    }

    fn math_piece(doc: openmd_markdown::tex::TexDoc, size: f32, color: Rgb, metrics: &pdf_svg::FontMetrics) -> Piece {
        let b = pdf_tex::measure_tex(&doc, size, false, metrics);
        Piece {
            text: String::new(),
            size,
            color,
            link: false,
            link_url: None,
            underline: false,
            strike: false,
            hl: None,
            code: false,
            face: FaceKind::Regular,
            oblique: false,
            actual_text: None,
            shift_mm: 0.0,
            math: Some(doc),
            emoji: None,
            width_mm: b.w * MM_PER_PT,
            above_mm: b.above * MM_PER_PT,
            below_mm: b.below * MM_PER_PT,
        }
    }
}

impl Piece {
    /// An emoji piece one em wide: colour bitmap when available,
    /// otherwise a visible box.
    fn emoji_piece(c: char, size: f32, color: Rgb) -> Piece {
        Piece {
            text: String::new(),
            size,
            color,
            link: false,
            link_url: None,
            underline: false,
            strike: false,
            hl: None,
            code: false,
            face: FaceKind::Regular,
            oblique: false,
            actual_text: None,
            shift_mm: 0.0,
            math: None,
            emoji: Some(emoji_png(c)),
            width_mm: size * MM_PER_PT,
            above_mm: size * 0.8 * MM_PER_PT,
            below_mm: size * 0.2 * MM_PER_PT,
        }
    }

    /// A visible outlined box for a character no loaded face
    /// covers (never a silent blank).
    fn box_piece(size: f32, color: Rgb) -> Piece {
        Piece {
            text: String::new(),
            size,
            color,
            link: false,
            link_url: None,
            underline: false,
            strike: false,
            hl: None,
            code: false,
            face: FaceKind::Regular,
            oblique: false,
            actual_text: None,
            shift_mm: 0.0,
            math: None,
            emoji: Some(None),
            width_mm: size * 0.62 * MM_PER_PT,
            above_mm: size * 0.8 * MM_PER_PT,
            below_mm: size * 0.2 * MM_PER_PT,
        }
    }
}

/// One laid-out line.
#[derive(Debug, Clone, Default)]
struct TextLine {
    pieces: Vec<Piece>,
    /// Indent in mm.
    x_off: f32,
    /// Total line height in mm (above + below + leading).
    height_mm: f32,
    /// Max piece height above the baseline in mm.
    above_mm: f32,
    /// Task checkbox to draw at the line start, if any.
    checkbox: Option<bool>,
    /// Right-to-left paragraph line: pieces are already in visual
    /// order and the line is right-aligned within `avail_mm`.
    rtl: bool,
    /// Width available to this line in mm (for RTL alignment).
    avail_mm: f32,
}

impl TextLine {
    fn finish(&mut self, base_size: f32) {
        self.above_mm = self
            .pieces
            .iter()
            .map(|p| p.above_mm + p.shift_mm)
            .fold(0.0f32, f32::max);
        let below = self
            .pieces
            .iter()
            .map(|p| p.below_mm - p.shift_mm)
            .fold(0.0f32, f32::max);
        self.height_mm = self.above_mm + below + base_size * 0.45 * MM_PER_PT;
    }
}

/// Split text into wrap tokens: one CJK char per token (CJK breaks
/// anywhere), maximal Latin runs (with trailing spaces attached).
/// Tokens are slices of the input — no per-token allocation, which
/// matters on long documents (one token per word).
fn wrap_tokens(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (i, c) in text.char_indices() {
        if (c as u32) >= 0x2E80 || c == '\u{3000}' {
            if start < i {
                out.push(&text[start..i]);
            }
            out.push(&text[i..i + c.len_utf8()]);
            start = i + c.len_utf8();
        } else if c == ' ' {
            out.push(&text[start..i + 1]);
            start = i + 1;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// True for East Asian wide/fullwidth characters between which a
/// soft line break disappears entirely (CSS segment-break rules:
/// a break between two wide characters is removed, otherwise it
/// becomes a space). This is what Typora/browsers do for
/// hard-wrapped CJK prose.
fn is_wide_char(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x11FF   // Hangul Jamo
        | 0x2E80..=0x303E // CJK radicals, Kangxi, CJK symbols/punct
        | 0x3040..=0x33FF // Hiragana, Katakana, Bopomofo, Hangul compat
        | 0x3400..=0x4DBF // CJK ext A
        | 0x4E00..=0x9FFF // CJK unified
        | 0xA000..=0xA4CF // Yi
        | 0xAC00..=0xD7A3 // Hangul syllables
        | 0xF900..=0xFAFF // CJK compat ideographs
        | 0xFE30..=0xFE6F // CJK compat forms, small forms
        | 0xFF00..=0xFF60 // Fullwidth forms
        | 0xFFE0..=0xFFE6
        | 0x20000..=0x2FA1F)
}

/// Normalise soft line breaks inside span text for PDF layout.
///
/// The parser represents a paragraph's hard-wrapped source lines
/// as `\n` inside the span text (HTML renders that as a space).
/// The PDF wrapper used to keep the `\n` inside a wrap token,
/// where it measured/drew as nothing — so 80-column-wrapped
/// prose glued words together ("showsits", "whiskeyxray").
/// CommonMark renders a soft break as a space; CSS additionally
/// removes a segment break between two East Asian wide
/// characters (CJK prose must not gain spaces). `prev`/`next` are
/// the characters surrounding this span in the paragraph, for
/// breaks at span boundaries. Tabs become spaces. Code spans
/// follow CommonMark literally: every line ending is a space.
fn normalize_soft_breaks(
    text: &str,
    prev: Option<char>,
    next: Option<char>,
    code: bool,
) -> std::borrow::Cow<'_, str> {
    if !text.contains(['\n', '\r', '\t']) {
        return std::borrow::Cow::Borrowed(text);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\t' {
            out.push(' ');
            i += 1;
            continue;
        }
        if c != '\n' && c != '\r' {
            out.push(c);
            i += 1;
            continue;
        }
        // One break (\r\n counts once).
        let mut j = i + 1;
        if c == '\r' && chars.get(j) == Some(&'\n') {
            j += 1;
        }
        let before = out.chars().last().or(prev);
        let after = chars[j..]
            .iter()
            .find(|&&n| n != '\n' && n != '\r')
            .copied()
            .or(next);
        let drop = match (before, after) {
            (None, _) | (_, None) => true,
            (Some(b), Some(a)) => {
                b == ' ' || a == ' ' || (!code && is_wide_char(b) && is_wide_char(a))
            }
        };
        if !drop {
            out.push(' ');
        }
        i = j;
    }
    std::borrow::Cow::Owned(out)
}

/// Style of one inline span, resolved against the theme.
#[derive(Debug, Clone)]
struct SpanStyle {
    size: f32,
    color: Rgb,
    link: bool,
    link_url: Option<String>,
    underline: bool,
    strike: bool,
    bold: bool,
    italic: bool,
    hl: Option<Rgb>,
    code: bool,
    sub: bool,
    sup: bool,
}

fn style_for(span: &InlineSpan, base_size: f32, theme: &PdfTheme) -> SpanStyle {
    let mut color = theme.text.clone();
    if span.link.is_some() {
        color = theme.link.clone();
    }
    if span.code {
        color = theme.code_text.clone();
    }
    SpanStyle {
        size: base_size,
        color,
        link: span.link.is_some(),
        link_url: span.link.clone(),
        underline: span.underline,
        strike: span.strike,
        bold: span.bold,
        italic: span.italic,
        hl: if span.hl { Some(theme.highlight.clone()) } else { None },
        code: span.code,
        sub: span.sub,
        sup: span.sup,
    }
}

fn apply_shift(mut p: Piece, style: &SpanStyle, metrics: &pdf_svg::FontMetrics) -> Piece {
    if style.sub || style.sup {
        let s = style.size * 0.75;
        p.size = s;
        p.width_mm = cached_width_pt(metrics, p.face, &p.text, s) * MM_PER_PT;
        if style.sup {
            p.shift_mm = style.size * 0.35 * MM_PER_PT;
            p.above_mm = s * 0.72 * MM_PER_PT;
            p.below_mm = (s * 0.28 * MM_PER_PT - p.shift_mm).max(0.2);
        } else {
            p.shift_mm = -style.size * 0.25 * MM_PER_PT;
            p.above_mm = (s * 0.72 * MM_PER_PT + p.shift_mm).max(0.5);
            p.below_mm = s * 0.28 * MM_PER_PT - p.shift_mm;
        }
    }
    p
}

/// Direction class of a laid-out piece, for bidi visual ordering.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PieceDir {
    /// Shaped Arabic/Hebrew (or RTL punctuation): reads right-to-left.
    Rtl,
    /// Digits / spaces / neutral punctuation only: can sit inside
    /// an RTL run without breaking it.
    Bridge,
    /// LTR text, math, emoji, missing-glyph boxes.
    Other,
}

fn piece_dir(p: &Piece) -> PieceDir {
    if p.math.is_some() || p.emoji.is_some() {
        return PieceDir::Other;
    }
    if p.actual_text.is_some() {
        return PieceDir::Rtl;
    }
    let mut has_alpha = false;
    for c in p.text.chars() {
        // RTL letters and RTL punctuation (؟ ، ؛) are strong RTL;
        // Arabic-Indic digits are weak and fall through to Bridge.
        if is_rtl_char(c) && !c.is_numeric() {
            return PieceDir::Rtl;
        }
        has_alpha |= c.is_alphabetic();
    }
    if !p.text.is_empty() && !has_alpha {
        PieceDir::Bridge
    } else {
        PieceDir::Other
    }
}

/// A bridge piece that is (mostly) a number: `123`, `٥٠`, `1,000`.
fn is_digit_bridge(p: &Piece) -> bool {
    piece_dir(p) == PieceDir::Bridge
        && p.text.chars().any(|c| c.is_numeric())
        && p.text
            .chars()
            .all(|c| c.is_numeric() || c.is_whitespace() || ".,:/-+%".contains(c))
}

fn has_ltr_alpha(p: &Piece) -> bool {
    p.text
        .chars()
        .any(|c| c.is_alphabetic() && !is_rtl_char(c))
}

/// Visual order for RTL runs inside an LTR line (simplified
/// UAX#9 at piece granularity): a maximal run of RTL pieces
/// joined by bridge pieces (spaces, digits, neutral punctuation)
/// is reversed, so a multi-word Arabic/Hebrew phrase reads
/// right-to-left in place instead of word-reversed. A number
/// adjacent to the run joins it (`٥٠ ريال` and `مرحبا ٥٠` both
/// put the number on the visual right of the word, as UAX#9
/// does); trailing sentence punctuation stays after the run
/// (visual right, next to the first RTL word — the UAX#9 result
/// for an LTR paragraph without bidi marks, matching browsers
/// and the Preview shaper), while punctuation between two RTL
/// words flips to the other side of its space (`مرحبا, بالعالم`
/// -> `بالعالم ,مرحبا`). Each RTL piece keeps its shaped glyphs
/// and `/ActualText`, so extraction still yields logical words.
fn reorder_rtl_runs(pieces: &mut [Piece]) {
    let dirs: Vec<PieceDir> = pieces.iter().map(piece_dir).collect();
    let mut i = 0;
    while i < pieces.len() {
        // A run starts at an RTL piece, or at a number that
        // leads (through bridges) into one.
        let starts = dirs[i] == PieceDir::Rtl
            || (is_digit_bridge(&pieces[i]) && {
                let mut j = i + 1;
                while j < pieces.len() && dirs[j] == PieceDir::Bridge {
                    j += 1;
                }
                j < pieces.len() && dirs[j] == PieceDir::Rtl
            });
        if !starts {
            i += 1;
            continue;
        }
        // Extend over RTL pieces and internal bridges; a trailing
        // number joins the run, trailing punctuation/space does not.
        let mut end = i + 1;
        let mut j = i + 1;
        while j < pieces.len() {
            if dirs[j] == PieceDir::Rtl {
                end = j + 1;
                j += 1;
                continue;
            }
            if dirs[j] == PieceDir::Bridge {
                let mut k = j;
                while k < pieces.len() && dirs[k] == PieceDir::Bridge {
                    k += 1;
                }
                if k < pieces.len() && dirs[k] == PieceDir::Rtl {
                    j = k;
                    continue;
                }
                if let Some(last) =
                    (j..k).rev().find(|&m| is_digit_bridge(&pieces[m]))
                {
                    end = last + 1;
                }
            }
            break;
        }
        if end - i > 1 {
            pieces[i..end].reverse();
            for p in &mut pieces[i..end] {
                if piece_dir(p) == PieceDir::Bridge
                    && !p.text.chars().any(|c| c.is_numeric())
                {
                    p.text = p.text.chars().rev().collect();
                }
            }
        }
        i = end.max(i + 1);
    }
}

/// Wrap inline spans into lines of at most `width_mm` (content width
/// minus `x_off`). Math spans are atomic; a math piece wider than the
/// line is shrunk to fit. Soft breaks (`\n` from hard-wrapped source) are normalised to
/// spaces (removed between CJK characters) before wrapping — see
/// [`normalize_soft_breaks`]. Each token is split into per-face
/// runs (bold/italic/Arabic/Hebrew/regular) with per-character
/// fallback, Arabic/Hebrew runs are shaped into visual order
/// (joining + bidi, reusing the Preview shaper) with the logical
/// text kept as `/ActualText`, a paragraph whose first strong
/// character is RTL gets its lines piece-reversed and
/// right-aligned, and RTL runs inside an LTR paragraph are
/// piece-reversed in place ([`reorder_rtl_runs`]).
fn wrap_spans(
    spans: &[InlineSpan],
    base_size: f32,
    x_off: f32,
    width_mm: f32,
    theme: &PdfTheme,
    fonts: &PdfFonts,
) -> Vec<TextLine> {
    wrap_spans_inner(spans, base_size, x_off, width_mm, theme, fonts, true)
}

#[allow(clippy::too_many_arguments)]
fn wrap_spans_inner(
    spans: &[InlineSpan],
    base_size: f32,
    x_off: f32,
    width_mm: f32,
    theme: &PdfTheme,
    fonts: &PdfFonts,
    reorder_rtl: bool,
) -> Vec<TextLine> {
    // Floor is tiny: a 40-column table cell is ~4 mm wide, and any
    // larger floor wraps text wider than its column, overlapping
    // the neighbour and spilling past the right margin.
    let avail = (width_mm - x_off).max(1.0);
    let metrics = fonts.metrics(FaceKind::Regular);

    // Normalise soft breaks, with span-boundary context. Only
    // clones when a break/tab is actually present.
    let owned: Vec<InlineSpan>;
    let spans: &[InlineSpan] =
        if spans.iter().any(|s| !s.math && s.text.contains(['\n', '\r', '\t'])) {
            owned = spans
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let mut s = s.clone();
                    if s.hard_break {
                        // Hard breaks are line breaks, not soft
                        // breaks to normalise into spaces.
                        s.text = "\n".to_string();
                    } else if !s.math && s.image.is_none() {
                        let prev = spans[..i]
                            .iter()
                            .rev()
                            .flat_map(|p| p.text.chars().rev())
                            .find(|c| *c != '\n' && *c != '\r');
                        let next = spans[i + 1..]
                            .iter()
                            .flat_map(|p| p.text.chars())
                            .find(|c| *c != '\n' && *c != '\r');
                        s.text =
                            normalize_soft_breaks(&s.text, prev, next, s.code)
                                .into_owned();
                    }
                    s
                })
                .collect();
            &owned
        } else {
            spans
        };

    // Paragraph base direction: first strong character wins
    // (UAX#9 P2/P3). Arabic-Indic digits and RTL punctuation are
    // weak/neutral and do not set the base direction: a paragraph
    // starting `١٢٣ hello…` is LTR, not an RTL paragraph.
    let base_rtl = spans
        .iter()
        .filter(|s| !s.math && s.image.is_none())
        .flat_map(|s| s.text.chars())
        .find_map(|c| {
            if c.is_alphabetic() {
                Some(is_rtl_char(c))
            } else {
                None
            }
        })
        .unwrap_or(false);

    let mut lines: Vec<TextLine> = Vec::new();
    let mut cur = TextLine { x_off, avail_mm: avail, ..Default::default() };
    let mut cur_w = 0.0f32;

    fn push_piece(
        lines: &mut Vec<TextLine>,
        cur: &mut TextLine,
        cur_w: &mut f32,
        avail: f32,
        x_off: f32,
        base_size: f32,
        p: Piece,
    ) {
        if *cur_w + p.width_mm > avail && !cur.pieces.is_empty() {
            cur.finish(base_size);
            lines.push(std::mem::replace(
                cur,
                TextLine { x_off, avail_mm: avail, ..Default::default() },
            ));
            *cur_w = 0.0;
        }
        *cur_w += p.width_mm;
        cur.pieces.push(p);
    }

    fn apply_style(p: &mut Piece, style: &SpanStyle) {
        p.link = style.link;
        p.link_url = style.link_url.clone();
        p.underline = style.underline;
        p.strike = style.strike;
        p.hl = style.hl.clone();
        p.code = style.code;
    }

    // Split one wrap token into per-face pieces.
    let token_pieces = |tok: &str, style: &SpanStyle| -> Vec<Piece> {
        // (face, oblique, text) runs; face None = missing glyph box.
        let mut runs: Vec<(Option<FaceKind>, bool, String)> = Vec::new();
        for c in tok.chars() {
            if c.is_control()
                || matches!(c, '\u{200b}' | '\u{2060}' | '\u{feff}')
            {
                continue;
            }
            // Joiners and generic combining marks stay with the
            // preceding run.
            if matches!(c, '\u{200c}' | '\u{200d}')
                || ('\u{0300}'..='\u{036f}').contains(&c)
            {
                if let Some((_, _, text)) = runs.last_mut() {
                    text.push(c);
                    continue;
                }
            }
            let want = wanted_face(c, style.bold, style.italic);
            let face = fonts.resolve(want, c);
            let oblique = style.italic
                && face.is_some_and(|f| !f.is_true_italic());
            match runs.last_mut() {
                Some((f, o, text)) if *f == face && *o == oblique && face.is_some() => {
                    text.push(c);
                }
                _ => runs.push((face, oblique, c.to_string())),
            }
        }
        let mut out = Vec::with_capacity(runs.len());
        for (face, oblique, text) in runs {
            match face {
                None => {
                    // No loaded face covers this character: visible
                    // box + export warning, never a silent blank.
                    for c in text.chars() {
                        // Emoji keep their bitmap/box treatment
                        // (also inside code, where they used to
                        // vanish); other missing glyphs warn.
                        let mut p = if is_emoji_char(c) {
                            Piece::emoji_piece(c, base_size, style.color.clone())
                        } else {
                            fonts.note_missing(c);
                            Piece::box_piece(base_size, style.color.clone())
                        };
                        apply_style(&mut p, style);
                        out.push(apply_shift(p, style, metrics));
                    }
                }
                Some(face) => {
                    let has_rtl_letter = text
                        .chars()
                        .any(|c| is_rtl_char(c) && c.is_alphabetic());
                    let (draw_text, actual) = if has_rtl_letter {
                        (
                            crate::shaping::shape_for_display(&text).into_owned(),
                            Some(text.clone()),
                        )
                    } else {
                        (text.clone(), None)
                    };
                    let mut p = Piece::text_piece(
                        &draw_text,
                        base_size,
                        style.color.clone(),
                        fonts.metrics(face),
                        face,
                    );
                    p.oblique = oblique;
                    p.actual_text = actual;
                    apply_style(&mut p, style);
                    out.push(apply_shift(p, style, fonts.metrics(face)));
                }
            }
        }
        out
    };

    for span in spans {
        if span.image.is_some() {
            continue; // images are handled by the caller, not inline
        }
        if span.hard_break || (span.text == "\n\n" && !span.code && !span.math) {
            // Hard line break / footnote paragraph separator:
            // finish the current line (an empty line for
            // consecutive breaks).
            cur.finish(base_size);
            lines.push(std::mem::replace(
                &mut cur,
                TextLine { x_off, avail_mm: avail, ..Default::default() },
            ));
            cur_w = 0.0;
            continue;
        }
        let style = style_for(span, base_size, theme);
        if span.math {
            if let Some(doc) = crate::tex_draw::parse_math(&span.text) {
                let mut p =
                    Piece::math_piece(doc.clone(), base_size, style.color.clone(), metrics);
                if p.width_mm > avail {
                    // Shrink oversized inline math to the line width
                    // (reuse the parsed doc; re-parsing a long
                    // formula here doubled its export cost).
                    let scale = (avail / p.width_mm).max(0.4);
                    p = Piece::math_piece(
                        doc,
                        base_size * scale,
                        style.color.clone(),
                        metrics,
                    );
                }
                push_piece(&mut lines, &mut cur, &mut cur_w, avail, x_off, base_size, p);
            } else {
                // Unparseable math: show the source verbatim.
                for tok in wrap_tokens(&span.text) {
                    let p = Piece::text_piece(
                        tok,
                        base_size,
                        style.color.clone(),
                        metrics,
                        FaceKind::Regular,
                    );
                    push_piece(&mut lines, &mut cur, &mut cur_w, avail, x_off, base_size, p);
                }
            }
            continue;
        }
        if span.text.is_empty() {
            continue;
        }
        for tok in wrap_tokens(&span.text) {
            // Emoji the PDF font cannot draw: colour bitmap piece,
            // dingbat equivalent, or visible box — never the blank
            // the missing glyph used to leave. Code spans keep the
            // literal character.
            if !style.code {
                let mut chars = tok.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    if is_emoji_modifier(c) {
                        continue;
                    }
                    if is_emoji_char(c) && !metrics.has_glyph(c) {
                        if let Some(dingbat) =
                            emoji_dingbat(c).filter(|d| metrics.has_glyph(*d))
                        {
                            if emoji_png(c).is_none() {
                                let mut p = Piece::text_piece(
                                    &dingbat.to_string(),
                                    base_size,
                                    style.color.clone(),
                                    metrics,
                                    FaceKind::Regular,
                                );
                                apply_style(&mut p, &style);
                                push_piece(&mut lines, &mut cur, &mut cur_w, avail, x_off, base_size, p);
                                continue;
                            }
                        }
                        let mut p =
                            Piece::emoji_piece(c, base_size, style.color.clone());
                        apply_style(&mut p, &style);
                        push_piece(&mut lines, &mut cur, &mut cur_w, avail, x_off, base_size, p);
                        continue;
                    }
                }
            }
            for p in token_pieces(tok, &style) {
                // A single piece wider than the line: split by
                // characters (shaped RTL splits into isolated
                // forms — only for words wider than the column).
                if p.width_mm > avail && p.text.chars().count() > 1 {
                    if !cur.pieces.is_empty() {
                        cur.finish(base_size);
                        lines.push(std::mem::replace(
                            &mut cur,
                            TextLine { x_off, avail_mm: avail, ..Default::default() },
                        ));
                        cur_w = 0.0;
                    }
                    for ch in p.text.chars() {
                        let mut cp = Piece::text_piece(
                            &ch.to_string(),
                            p.size,
                            p.color.clone(),
                            fonts.metrics(p.face),
                            p.face,
                        );
                        cp.link = p.link;
                        cp.link_url = p.link_url.clone();
                        cp.underline = p.underline;
                        cp.strike = p.strike;
                        cp.hl = p.hl.clone();
                        cp.code = p.code;
                        cp.oblique = p.oblique;
                        cp.shift_mm = p.shift_mm;
                        cp.above_mm = p.above_mm;
                        cp.below_mm = p.below_mm;
                        push_piece(&mut lines, &mut cur, &mut cur_w, avail, x_off, base_size, cp);
                    }
                } else {
                    push_piece(&mut lines, &mut cur, &mut cur_w, avail, x_off, base_size, p);
                }
            }
        }
    }
    if !cur.pieces.is_empty() || lines.is_empty() {
        cur.finish(base_size);
        lines.push(cur);
    }
    // Merge adjacent same-style pieces: wrapping works per token, but
    // drawing one text run per word is slow and bloats the PDF.
    // Shaped RTL pieces never merge (their visual order is already
    // final; merging would restore logical word order).
    for line in lines.iter_mut() {
        // On a line that will be bidi-reordered, only merge pieces
        // that both contain LTR letters: merging a number or
        // punctuation piece into an LTR run would freeze their
        // relative order (`(hello) 456` in an RTL paragraph must
        // reverse to `456 (hello)`). Lines without RTL keep the
        // unrestricted merge (and its speed).
        let line_has_rtl =
            base_rtl || line.pieces.iter().any(|p| piece_dir(p) == PieceDir::Rtl);
        let mut merged: Vec<Piece> = Vec::with_capacity(line.pieces.len());
        for piece in line.pieces.drain(..) {
            match merged.last_mut() {
                Some(last)
                    if last.math.is_none()
                        && piece.math.is_none()
                        && last.emoji.is_none()
                        && piece.emoji.is_none()
                        && last.actual_text.is_none()
                        && piece.actual_text.is_none()
                        && (!line_has_rtl
                            || (has_ltr_alpha(last) && has_ltr_alpha(&piece)))
                        && last.size == piece.size
                        && last.color == piece.color
                        && last.link == piece.link
                        && last.link_url == piece.link_url
                        && last.underline == piece.underline
                        && last.strike == piece.strike
                        && last.hl == piece.hl
                        && last.code == piece.code
                        && last.face == piece.face
                        && last.oblique == piece.oblique
                        && last.shift_mm == piece.shift_mm =>
                {
                    last.text.push_str(&piece.text);
                    last.width_mm += piece.width_mm;
                    last.above_mm = last.above_mm.max(piece.above_mm);
                    last.below_mm = last.below_mm.max(piece.below_mm);
                }
                _ => merged.push(piece),
            }
        }
        line.pieces = merged;
        if base_rtl {
            // Visual order for an RTL paragraph: first logical
            // piece rightmost. LTR runs were merged above, so
            // their internal order survives the reversal.
            line.pieces.reverse();
            line.rtl = true;
        } else if reorder_rtl {
            // LTR paragraph: RTL phrases read right-to-left in
            // place (multi-word phrases were previously laid out
            // in logical word order, i.e. read word-reversed).
            reorder_rtl_runs(&mut line.pieces);
        }
    }
    lines
}

// ---------------------------------------------------------------------------
// The writer: pagination + drawing primitives
// ---------------------------------------------------------------------------

/// A filled band behind a block (code block, quote, callout): background
/// fill plus an optional left accent bar.
#[derive(Debug, Clone)]
struct Band {
    bg: Option<Rgb>,
    bar: Option<(Rgb, f32)>, // (colour, width mm)
}

/// One PDF link annotation to emit in post-processing: page (0-based),
/// rect in mm (x0, y0 bottom, x1, y1 top), destination URL or
/// `#anchor` for an internal jump.
struct LinkAnnot {
    page: usize,
    rect: (f32, f32, f32, f32),
    url: String,
}


/// Page-break plan with widow/orphan control: indices of lines
/// that must start a new page. Pure, for tests.
///
/// Rules: a lone first line at the bottom moves to the next page
/// (orphan); a lone last line at the top pulls the previous line
/// with it (widow), unless that would strand a two-line paragraph
/// split 1/1, in which case the whole paragraph moves when it
/// fits on one page.
fn plan_widow_orphan(heights: &[f32], remaining: f32, content_h: f32) -> Vec<usize> {
    if heights.len() < 2 || content_h <= 0.0 {
        return Vec::new();
    }
    // Segment [start, end) per page under plain greedy filling.
    let segments = |first_cap: f32| -> Vec<(usize, usize)> {
        let mut segs = Vec::new();
        let mut start = 0usize;
        let mut cap = first_cap;
        let mut used = 0.0f32;
        for (i, h) in heights.iter().enumerate() {
            if used > 0.0 && used + h > cap {
                segs.push((start, i));
                start = i;
                cap = content_h;
                used = 0.0;
            }
            used += h;
        }
        segs.push((start, heights.len()));
        segs
    };
    let total: f32 = heights.iter().sum();
    let mut force_first_break = false;
    let mut segs = segments(remaining);
    if segs.len() > 1 && segs[0].1 - segs[0].0 == 1 {
        // Orphan: start the paragraph on the next page instead,
        // unless we are already at a fresh page top (remaining is
        // a full page and one line still fills it — nothing to gain).
        // Only move when the first two lines can actually share
        // the fresh page: with a line taller than (or nearly) a
        // page, forcing the break gains nothing and can strand
        // line 0 alone on a page of its own — or, when line 0
        // itself exceeds a page, leave a wholly blank page
        // before draw_line breaks again (v19 fix2).
        if remaining < content_h - 0.01 && heights[0] + heights[1] <= content_h {
            force_first_break = true;
            segs = segments(content_h);
        }
    }
    let mut breaks: Vec<usize> = segs.iter().skip(1).map(|(start, _)| *start).collect();
    if force_first_break {
        breaks.insert(0, 0);
    }
    // Widow: last segment holds exactly one line.
    if segs.len() > 1 {
        let (last_start, last_end) = *segs.last().unwrap();
        let (prev_start, prev_end) = segs[segs.len() - 2];
        if last_end - last_start == 1 && prev_end - prev_start >= 2 {
            if prev_end - prev_start == 2 && segs.len() == 2 && total <= content_h {
                // Pulling one line would split 1/1; move the whole
                // paragraph to the next page instead.
                if !force_first_break && remaining < content_h - 0.01 {
                    return vec![0];
                }
            } else if heights[last_start - 1] + heights[last_start] <= content_h {
                // Pull the previous line onto the last page only
                // when both fit there together: with non-uniform
                // heights (a near-page-tall last line) the pulled
                // line would sit alone while draw_line breaks
                // again for the last line, manufacturing the
                // orphan it meant to prevent (v19 fix2).
                if let Some(b) = breaks.last_mut() {
                    *b -= 1;
                }
            }
        }
    }
    breaks
}


/// Expand a header/footer template in one pass, so a title that
/// itself contains `{page}` is printed literally instead of being
/// substituted by a later replace (v19-c).
fn render_furniture_template(tpl: &str, title: &str, page: usize, pages: usize) -> String {
    let mut out = String::with_capacity(tpl.len());
    let mut rest = tpl;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let tail = &rest[open..];
        if let Some(t) = tail.strip_prefix("{title}") {
            out.push_str(title);
            rest = t;
        } else if let Some(t) = tail.strip_prefix("{pages}") {
            out.push_str(&pages.to_string());
            rest = t;
        } else if let Some(t) = tail.strip_prefix("{page}") {
            out.push_str(&page.to_string());
            rest = t;
        } else {
            out.push('{');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}


/// One table cell item: a text line or an embedded image, in span
/// order, so a row taller than a page can split across pages item
/// by item (all cells advancing together).
enum CellItem {
    Line(TextLine),
    Image { w_mm: f32, h_mm: f32, dyn_img: image::DynamicImage, jpeg: bool },
}

impl CellItem {
    fn height_mm(&self) -> f32 {
        match self {
            CellItem::Line(l) => l.height_mm,
            CellItem::Image { h_mm, .. } => h_mm + 1.0,
        }
    }
}

struct TableRow {
    cells: Vec<Vec<CellItem>>,
    pads: Vec<f32>,
    height_mm: f32,
}

/// Stateful PDF writer: current page/layer, y cursor, theme, font.
struct Writer<'a> {
    doc: PdfDocumentReference,
    /// Embedded faces (regular + styled/script faces the
    /// document needs).
    fonts: PdfFonts,
    page: PdfPageIndex,
    layer: PdfLayerIndex,
    /// Every page created, in order (for header/footer furniture;
    /// printpdf page indices cannot be constructed by callers).
    pages: Vec<PdfPageIndex>,
    /// y (mm from page bottom) of the top of the next content.
    y: f32,
    theme: PdfTheme,
    opts: &'a PdfOptions,
    root_url: Option<String>,
    /// 0-based index of the current page (for annotations/outline).
    page_no: usize,
    /// Link annotations collected while drawing.
    links: Vec<LinkAnnot>,
    /// Heading anchor -> (page, y mm of heading top), for internal
    /// link destinations.
    heading_dests: HashMap<String, (usize, f32)>,
    /// Outline entries in draw order: (level, text, page, y mm).
    outline: Vec<(u8, String, usize, f32)>,
    /// Heading source_start -> deduplicated anchor.
    anchor_of: HashMap<usize, String>,
    /// `[toc]` entries: (level, text, anchor).
    toc_entries: Vec<(u8, String, String)>,
    /// Cooperative cancellation (background export): checked per
    /// block / line batch / table slice so a cancel lands promptly
    /// instead of after the whole document.
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Remote images fetched in parallel before layout, keyed by
    /// URL (`None` = fetch failed, placeholder). Layout never
    /// blocks on the network per image.
    prefetched: HashMap<String, Option<Vec<u8>>>,
}


/// Underline (links / `<u>`) and strikethrough rules for one piece.
fn draw_piece_rules(layer: &PdfLayerReference, p: &Piece, x: f32, baseline: f32) {
    if p.link || p.underline {
        layer.set_outline_color(Color::Rgb(p.color.clone()));
        layer.set_outline_thickness(0.3);
        layer.add_line(Line {
            points: vec![
                (Point::new(Mm(x), Mm(baseline + p.shift_mm - 0.6)), false),
                (
                    Point::new(Mm(x + p.width_mm), Mm(baseline + p.shift_mm - 0.6)),
                    false,
                ),
            ],
            is_closed: false,
        });
    }
    if p.strike {
        // Through the x-height (~0.28 em above the baseline).
        let y = baseline + p.shift_mm + p.size * 0.28 * MM_PER_PT;
        layer.set_outline_color(Color::Rgb(p.color.clone()));
        layer.set_outline_thickness((p.size * 0.045).max(0.3));
        layer.add_line(Line {
            points: vec![
                (Point::new(Mm(x), Mm(y)), false),
                (Point::new(Mm(x + p.width_mm), Mm(y)), false),
            ],
            is_closed: false,
        });
    }
}

impl<'a> Writer<'a> {
    fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn page_w(&self) -> f32 { self.opts.page_w() }
    fn page_h(&self) -> f32 { self.opts.page_h() }
    fn margin(&self) -> f32 { self.opts.margin() }
    fn content_w(&self) -> f32 { self.opts.content_w() }
    fn content_h(&self) -> f32 { self.opts.content_h() }

    fn remaining(&self) -> f32 {
        self.y - self.margin()
    }

    /// Header/footer/page-number furniture on every page. Drawn
    /// after the body so {pages} is known; templates support
    /// {title} {page} {pages}.
    /// Lay out plain text (page furniture, image placeholder
    /// label) through `wrap_spans`, so script faces, Arabic
    /// shaping, bidi visual order and missing-glyph boxes plus
    /// the export warning apply. Drawing these strings with the
    /// regular face directly silently dropped Arabic/Hebrew and
    /// any character the embedded subset lacks.
    fn plain_lines(&self, text: &str, size: f32, width_mm: f32) -> Vec<TextLine> {
        wrap_spans(
            &[InlineSpan::plain(text, 0, 0)],
            size,
            0.0,
            width_mm,
            &self.theme,
            &self.fonts,
        )
    }

    /// Draw laid-out plain-text pieces at (`x`, `baseline`) in
    /// one colour. Emoji pieces draw as outlined boxes here
    /// (furniture/labels only; body text keeps colour bitmaps).
    fn draw_pieces_at(
        &self,
        layer: &PdfLayerReference,
        pieces: &[Piece],
        mut x: f32,
        baseline: f32,
        color: &Rgb,
    ) {
        for p in pieces {
            if p.emoji.is_some() {
                let size_mm = p.size * MM_PER_PT;
                let y_bottom = baseline + p.shift_mm - size_mm * 0.2;
                layer.set_outline_color(Color::Rgb(color.clone()));
                layer.set_outline_thickness(0.3);
                layer.add_rect(
                    PdfRect::new(
                        Mm(x + p.width_mm * 0.08),
                        Mm(y_bottom + size_mm * 0.1),
                        Mm(x + p.width_mm * 0.92),
                        Mm(y_bottom + size_mm * 0.9),
                    )
                    .with_mode(PaintMode::Stroke),
                );
            } else if !p.text.is_empty() {
                layer.set_fill_color(Color::Rgb(color.clone()));
                pdf_svg::draw_text(
                    layer,
                    &p.text,
                    p.size,
                    x,
                    baseline + p.shift_mm,
                    self.fonts.font(p.face),
                    self.fonts.metrics(p.face),
                    p.oblique,
                    p.actual_text.as_deref(),
                );
            }
            x += p.width_mm;
        }
    }

    fn draw_page_furniture(&mut self, title: &str) {
        let header = self.opts.header.trim().to_string();
        let mut footer = self.opts.footer.trim().to_string();
        if footer.is_empty() && self.opts.page_numbers {
            footer = "{page} / {pages}".to_string();
        } else if self.opts.page_numbers && !footer.contains("{page}") {
            footer = format!("{footer}  {{page}} / {{pages}}");
        }
        if header.is_empty() && footer.is_empty() {
            return;
        }
        let total = self.page_no + 1;
        let cur_page = self.page;
        let cur_layer = self.layer;
        let cur_y = self.y;
        let cur_no = self.page_no;
        for (i, page) in self.pages.clone().into_iter().enumerate() {
            let layer = self.doc.get_page(page).add_layer("Furniture");
            let render = |tpl: &str| render_furniture_template(tpl, title, i + 1, total);
            for (tpl, top) in [(&header, true), (&footer, false)] {
                if tpl.is_empty() {
                    continue;
                }
                let text = render(tpl);
                let mut lines = self.plain_lines(&text, 9.0, self.content_w());
                // Furniture lives inside the margin: extra wrapped
                // lines used to march into the body text (v19-c).
                if let Some(first) = lines.first() {
                    let max_lines =
                        ((self.margin() / 2.0) / first.height_mm.max(0.1)).floor() as usize + 1;
                    lines.truncate(max_lines.max(1));
                }
                let n = lines.len();
                for (li, line) in lines.iter().enumerate() {
                    let w: f32 = line.pieces.iter().map(|p| p.width_mm).sum();
                    let x = ((self.page_w() - w) / 2.0).max(self.margin());
                    let baseline = if top {
                        self.page_h() - self.margin() / 2.0
                            - li as f32 * line.height_mm
                    } else {
                        self.margin() / 2.0
                            + (n - 1 - li) as f32 * line.height_mm
                    };
                    let muted = self.theme.muted.clone();
                    self.draw_pieces_at(&layer, &line.pieces, x, baseline, &muted);
                }
            }
        }
        self.page = cur_page;
        self.layer = cur_layer;
        self.y = cur_y;
        self.page_no = cur_no;
    }

    fn new_page(&mut self) {
        let (p, l) = self.doc.add_page(Mm(self.page_w()), Mm(self.page_h()), "Layer 1");
        self.pages.push(p);
        self.page = p;
        self.layer = l;
        self.page_no += 1;
        self.y = self.page_h() - self.margin();
        self.paint_page_bg();
    }

    fn layer(&self) -> PdfLayerReference {
        self.doc.get_page(self.page).get_layer(self.layer)
    }

    /// Fill the current page with the theme background (a no-op visually
    /// for the white Github theme, essential for dark themes).
    fn paint_page_bg(&self) {
        let layer = self.layer();
        layer.set_fill_color(Color::Rgb(self.theme.bg.clone()));
        layer.add_rect(
            PdfRect::new(Mm(0.0), Mm(0.0), Mm(self.page_w()), Mm(self.page_h()))
                .with_mode(PaintMode::Fill),
        );
    }

    /// Move to a fresh page unless `h` mm fits in the remaining space.
    fn ensure(&mut self, h: f32) {
        if self.remaining() < h {
            self.new_page();
        }
    }

    /// Draw one line at the cursor, starting a new page first if it does
    /// not fit. `gap_after` mm are left below the line.
    fn draw_line(&mut self, line: &TextLine, gap_after: f32) {
        if self.remaining() < line.height_mm {
            self.new_page();
        }
        let baseline = self.y - line.above_mm;
        let layer = self.layer();
        // When a checkbox is present, `x_off` already includes its 5 mm.
        // RTL lines are right-aligned within their available width.
        let line_w: f32 = line.pieces.iter().map(|p| p.width_mm).sum();
        let mut x = self.margin() + line.x_off;
        if line.rtl && line.avail_mm > line_w {
            x += line.avail_mm - line_w;
        }
        if let Some(checked) = line.checkbox {
            draw_checkbox(&layer, self.margin() + line.x_off - 5.0, baseline, checked);
        }
        // Link annotations: merge contiguous pieces with the same
        // destination into one rect per line.
        {
            let mut lx = x;
            let mut run: Option<(f32, &str)> = None;
            for p in &line.pieces {
                let url = p.link_url.as_deref().filter(|u| !u.is_empty());
                match (run, url) {
                    (Some((_, u)), Some(u2)) if u == u2 => {}
                    (Some((start, u)), _) => {
                        self.links.push(LinkAnnot {
                            page: self.page_no,
                            rect: (start, baseline - 0.9, lx, baseline + line.above_mm),
                            url: u.to_string(),
                        });
                        run = url.map(|u| (lx, u));
                    }
                    (None, Some(u)) => run = Some((lx, u)),
                    (None, None) => {}
                }
                lx += p.width_mm;
            }
            if let Some((start, u)) = run {
                self.links.push(LinkAnnot {
                    page: self.page_no,
                    rect: (start, baseline - 0.9, lx, baseline + line.above_mm),
                    url: u.to_string(),
                });
            }
        }
        for p in &line.pieces {
            if p.code {
                // Inline-code background.
                let x0 = x;
                let y0 = baseline - p.below_mm - 0.4;
                let y1 = baseline + p.above_mm + p.shift_mm + 0.4;
                layer.set_fill_color(Color::Rgb(self.theme.code_bg.clone()));
                layer.add_rect(
                    PdfRect::new(Mm(x0 - 0.8), Mm(y0), Mm(x0 + p.width_mm + 0.8), Mm(y1))
                        .with_mode(PaintMode::Fill),
                );
            } else if let Some(hl) = &p.hl {
                let y0 = baseline - p.below_mm - 0.3;
                let y1 = baseline + p.above_mm + p.shift_mm + 0.3;
                layer.set_fill_color(Color::Rgb(hl.clone()));
                layer.add_rect(
                    PdfRect::new(Mm(x - 0.6), Mm(y0), Mm(x + p.width_mm + 0.6), Mm(y1))
                        .with_mode(PaintMode::Fill),
                );
            }
            if let Some(emoji) = &p.emoji {
                let size_mm = p.size * MM_PER_PT;
                let y_bottom = baseline + p.shift_mm - size_mm * 0.2;
                match emoji {
                    Some(png) => {
                        if let Ok(dyn_img) =
                            image::load_from_memory(png)
                        {
                            let nat_w_pt = dyn_img.width() as f32 * 72.0 / 96.0;
                            let nat_h_pt = dyn_img.height() as f32 * 72.0 / 96.0;
                            let pdf_img = PdfImage::from(image_xobject(
                                &dyn_img,
                                &self.theme.bg,
                                false,
                            ));
                            pdf_img.add_to_layer(
                                layer.clone(),
                                ImageTransform {
                                    translate_x: Some(Mm(x)),
                                    translate_y: Some(Mm(y_bottom)),
                                    rotate: None,
                                    scale_x: Some(
                                        (size_mm / MM_PER_PT) / nat_w_pt,
                                    ),
                                    scale_y: Some(
                                        (size_mm / MM_PER_PT) / nat_h_pt,
                                    ),
                                    dpi: Some(96.0),
                                },
                            );
                        }
                    }
                    None => {
                        // Visible outlined box, never blank space.
                        layer.set_outline_color(Color::Rgb(p.color.clone()));
                        layer.set_outline_thickness(0.3);
                        layer.add_rect(
                            PdfRect::new(
                                Mm(x + p.width_mm * 0.08),
                                Mm(y_bottom + size_mm * 0.1),
                                Mm(x + p.width_mm * 0.92),
                                Mm(y_bottom + size_mm * 0.9),
                            )
                            .with_mode(PaintMode::Stroke),
                        );
                    }
                }
                draw_piece_rules(&layer, p, x, baseline);
            } else if let Some(doc) = &p.math {
                pdf_tex::draw_tex(
                    &layer,
                    doc,
                    x,
                    baseline,
                    p.size,
                    false,
                    self.fonts.font(FaceKind::Regular),
                    p.color.clone(),
                    self.fonts.metrics(FaceKind::Regular),
                );
            } else if !p.text.is_empty() {
                layer.set_fill_color(Color::Rgb(p.color.clone()));
                pdf_svg::draw_text(
                    &layer,
                    &p.text,
                    p.size,
                    x,
                    baseline + p.shift_mm,
                    self.fonts.font(p.face),
                    self.fonts.metrics(p.face),
                    p.oblique,
                    p.actual_text.as_deref(),
                );
                draw_piece_rules(&layer, p, x, baseline);
            }
            x += p.width_mm;
        }
        self.y -= line.height_mm + gap_after;
    }

    fn draw_lines(&mut self, lines: &[TextLine]) {
        // Widow/orphan control (v19-c): a paragraph must not leave
        // its first line alone at a page bottom or its last line
        // alone at the next page top. The plan is computed up
        // front; `draw_line`'s own break still guards lines taller
        // than a page.
        let heights: Vec<f32> = lines.iter().map(|l| l.height_mm).collect();
        let breaks = plan_widow_orphan(&heights, self.remaining(), self.content_h());
        for (i, l) in lines.iter().enumerate() {
            if self.cancelled() {
                return;
            }
            if breaks.contains(&i) {
                self.new_page();
            }
            self.draw_line(l, 0.0);
        }
    }

    /// Simulate pagination for `lines` starting at the current cursor:
    /// returns the indices of lines that start a new page (always
    /// starting with 0), plus whether a page break precedes line 0.
    /// The simulation mirrors `draw_line` exactly, so the plan stays
    /// valid while drawing.
    fn plan_segments(&self, lines: &[TextLine]) -> (Vec<usize>, bool) {
        let mut starts = vec![0usize];
        let mut first_break = false;
        let mut y = self.y;
        for (i, l) in lines.iter().enumerate() {
            if y - self.margin() < l.height_mm {
                if i == 0 {
                    first_break = true;
                } else {
                    starts.push(i);
                }
                y = self.page_h() - self.margin();
            }
            y -= l.height_mm;
        }
        (starts, first_break)
    }

    /// Draw lines with a background band (fill + optional left bar). The
    /// band is closed and reopened at page breaks, so a long quote or
    /// code block keeps its background on every page it spans.
    fn draw_lines_banded(&mut self, lines: &[TextLine], band: Band, pad_top: f32, pad_bottom: f32, x_off: f32) {
        if lines.is_empty() {
            return;
        }
        // Account for padding in the simulation by treating the first
        // line as taller.
        let mut sim: Vec<TextLine> = lines.to_vec();
        sim[0].height_mm += pad_top;
        let (starts, first_break) = self.plan_segments(&sim);
        let start_set: std::collections::HashSet<usize> = starts.iter().copied().collect();
        if first_break {
            self.new_page();
        }
        let mut seg = 0usize;
        for (i, line) in lines.iter().enumerate() {
            if i != 0 && start_set.contains(&i) {
                seg += 1;
                self.new_page();
            }
            if i == starts[seg] {
                // Paint this segment's background up front; its height
                // is known from the plan.
                let end = starts.get(seg + 1).copied().unwrap_or(lines.len());
                let seg_h: f32 = lines[i..end].iter().map(|l| l.height_mm).sum::<f32>()
                    + pad_top
                    + pad_bottom;
                let top = self.y;
                let bottom = (top - seg_h).max(self.margin());
                if let Some(bg) = band.bg.clone() {
                    let layer = self.layer();
                    layer.set_fill_color(Color::Rgb(bg));
                    layer.add_rect(
                        PdfRect::new(Mm(self.margin() + x_off), Mm(bottom), Mm(self.page_w() - self.margin()), Mm(top))
                            .with_mode(PaintMode::Fill),
                    );
                }
                if let Some((bar_color, bar_w)) = band.bar.clone() {
                    let layer = self.layer();
                    layer.set_fill_color(Color::Rgb(bar_color));
                    layer.add_rect(
                        PdfRect::new(Mm(self.margin() + x_off), Mm(bottom), Mm(self.margin() + x_off + bar_w), Mm(top))
                            .with_mode(PaintMode::Fill),
                    );
                }
                self.y -= pad_top;
            }
            self.draw_line(line, 0.0);
        }
        self.y -= pad_bottom;
    }

    /// Horizontal rule across the content width.
    fn draw_hr(&mut self, x_off: f32) {
        self.ensure(4.0);
        let layer = self.layer();
        layer.set_outline_color(Color::Rgb(self.theme.border.clone()));
        layer.set_outline_thickness(0.4);
        let y = self.y - 2.0;
        layer.add_line(Line {
            points: vec![
                (Point::new(Mm(self.margin() + x_off), Mm(y)), false),
                (Point::new(Mm(self.page_w() - self.margin()), Mm(y)), false),
            ],
            is_closed: false,
        });
        self.y -= 5.0;
    }

    fn blank(&mut self, mm: f32) {
        self.y -= mm;
    }
}

// ---------------------------------------------------------------------------
// Block rendering
// ---------------------------------------------------------------------------

/// Heading size in pt by level.
fn heading_size(level: u8) -> f32 {
    match level {
        1 => 20.0,
        2 => 17.0,
        3 => 14.0,
        _ => 12.0,
    }
}

impl<'a> Writer<'a> {
    /// Draw any block at indent `x_off` (mm from the left margin).
    /// This is the single dispatch used at top level and recursively
    /// inside quotes/callouts/list items, so nested blocks (code,
    /// tables, diagrams, images, nested callouts…) render everywhere
    /// instead of vanishing outside the top level.
    fn draw_block(&mut self, block: &Block, x_off: f32) {
        if self.cancelled() {
            return;
        }
        match &block.kind {
            BlockKind::Heading(level) => self.draw_heading(block, *level, x_off),
            BlockKind::Paragraph => self.draw_paragraph(&block.spans, x_off),
            // Definitions render once, in the footnotes section at
            // the end of the document (see `draw_footnotes`), not
            // duplicated at their source position — same as the
            // GUI and HTML export.
            BlockKind::FootnoteDef { .. } => {}
            BlockKind::BlockQuote => self.draw_quote(block, x_off),
            BlockKind::Callout { kind, title, .. } => {
                self.draw_callout(block, *kind, title.as_deref(), x_off)
            }
            BlockKind::List { .. } => self.draw_list(block, x_off),
            BlockKind::DefinitionList => self.draw_definition_list(block, x_off),
            BlockKind::CodeBlock { .. } => self.draw_code_block(block, x_off),
            BlockKind::Table => self.draw_table(block, x_off),
            BlockKind::Hr => self.draw_hr(x_off),
            // Front matter is metadata: never printed in the body.
            BlockKind::Yaml => {}
            BlockKind::Toc => self.draw_toc(x_off),
            BlockKind::Html => {
                // Same safe subset as Preview/HTML: draw the parsed
                // children; inert blocks (script/style/comments)
                // have none and print nothing — never literal markup.
                if block.children.is_empty() {
                    if !block.spans.is_empty() {
                        self.draw_paragraph(&block.spans, x_off);
                    }
                } else {
                    for child in &block.children {
                        self.draw_block(child, x_off);
                    }
                }
            }
            BlockKind::Math { tex } => self.draw_math(tex, x_off),
            BlockKind::Diagram { lang } => {
                let content = openmd_markdown::code_block_content(block);
                self.draw_diagram(lang, &content, x_off);
            }
        }
    }

    fn draw_heading(&mut self, block: &Block, level: u8, x_off: f32) {
        let size = heading_size(level);
        // Headings render bold (Typora), not just larger.
        let bold_spans: Vec<InlineSpan> = block
            .spans
            .iter()
            .map(|s| {
                let mut s = s.clone();
                s.bold = true;
                s
            })
            .collect();
        let block_spans = &bold_spans;
        let text: String = block
            .spans
            .iter()
            .filter(|s| s.image.is_none())
            .map(|s| s.text.as_str())
            .collect();
        // Keep the heading with the following block when it is plain
        // text (image headings paginate via draw_image's ensure).
        if !block.spans.iter().any(|s| s.image.is_some()) {
            let lines = wrap_spans(block_spans, size, x_off, self.content_w(), &self.theme, &self.fonts);
            let h: f32 = lines.iter().map(|l| l.height_mm).sum();
            self.ensure(h + 10.0);
        }
        // Record the outline entry + internal-link destination at the
        // position the heading actually lands.
        self.outline
            .push((level, text, self.page_no, self.y));
        if let Some(anchor) = self.anchor_of.get(&block.source_start).cloned() {
            self.heading_dests.insert(anchor, (self.page_no, self.y));
        }
        self.draw_spans_with_images(block_spans, size, x_off, true, None);
        self.blank(2.0);
    }

    /// Draw inline spans, splitting at image spans: text runs wrap,
    /// images draw as blocks at the indent. Used for paragraphs,
    /// headings and list items so images render in every context.
    /// `checkbox` is drawn on the first text line when present.
    fn draw_spans_with_images(
        &mut self,
        spans: &[InlineSpan],
        size: f32,
        x_off: f32,
        heading_color: bool,
        checkbox: Option<bool>,
    ) {
        let mut checkbox = checkbox;
        let mut start = 0usize;
        let mut i = 0usize;
        while i <= spans.len() {
            let is_image = i < spans.len() && spans[i].image.is_some();
            if is_image || i == spans.len() {
                if start < i {
                    let mut lines = wrap_spans(
                        &spans[start..i],
                        size,
                        x_off,
                        self.content_w(),
                        &self.theme,
                        &self.fonts,
                    );
                    if heading_color {
                        for l in lines.iter_mut() {
                            for p in l.pieces.iter_mut() {
                                if p.link_url.is_none() {
                                    p.color = self.theme.heading.clone();
                                }
                            }
                        }
                    }
                    if let Some(checked) = checkbox.take() {
                        if let Some(first) = lines.first_mut() {
                            first.checkbox = Some(checked);
                        }
                    }
                    self.draw_lines(&lines);
                }
                if is_image {
                    let img = spans[i].image.clone().unwrap();
                    // A checkbox with no preceding text (image-only
                    // task item) still gets its box, on its own line.
                    if let Some(checked) = checkbox.take() {
                        let mut l = TextLine { x_off, ..Default::default() };
                        l.checkbox = Some(checked);
                        l.finish(size);
                        self.draw_line(&l, 0.0);
                    }
                    self.draw_image(&img, spans[i].link.as_deref(), x_off);
                }
                start = i + 1;
            }
            i += 1;
        }
    }

    fn draw_paragraph(&mut self, spans: &[InlineSpan], x_off: f32) {
        self.draw_spans_with_images(spans, 11.0, x_off, false, None);
        self.blank(2.0);
    }

    /// Footnotes section at the end of the document: a rule, then
    /// each definition once (first definition of a label wins), in
    /// first-reference order, numbered to match the superscript
    /// references — mirroring the GUI/HTML footnotes sections.
    fn draw_footnotes(&mut self, footnotes: &[openmd_markdown::Footnote]) {
        if footnotes.is_empty() {
            return;
        }
        self.ensure(14.0);
        self.blank(2.0);
        self.draw_hr(0.0);
        let mut seen = std::collections::HashSet::new();
        let mut n = 0usize;
        for fnote in footnotes.iter().filter(|f| seen.insert(f.label.clone())) {
            n += 1;
            let mut spans = vec![InlineSpan::plain(&format!("{n}. "), 0, 0)];
            spans.extend(fnote.spans.iter().cloned());
            self.draw_spans_with_images(&spans, 9.5, 0.0, false, None);
            self.blank(1.0);
        }
    }

    /// Flatten a simple list block (recursing into nested lists) into
    /// lines, for the banded quote/callout path. Only called when the
    /// list contains no images or complex child blocks.
    fn list_lines(&self, block: &Block, x_off: f32, out: &mut Vec<TextLine>) {
        let (ordered, start) = match &block.kind {
            BlockKind::List { ordered, start } => (*ordered, *start),
            _ => return,
        };
        for (idx, item) in block.items.iter().enumerate() {
            let (marker, checkbox) = match item.checked {
                Some(checked) => (String::new(), Some(checked)),
                None if ordered => (format!("{}. ", start + idx as u64), None),
                None => ("\u{2022} ".to_string(), None),
            };
            let mut spans = vec![InlineSpan::plain(&marker, 0, 0)];
            spans.extend(item.spans.iter().cloned());
            // Checkbox lines reserve 5 mm at the indent.
            let item_x = if checkbox.is_some() { x_off + 5.0 } else { x_off };
            let mut lines = wrap_spans(&spans, 11.0, item_x, self.content_w(), &self.theme, &self.fonts);
            if let Some(first) = lines.first_mut() {
                first.checkbox = checkbox;
            }
            out.append(&mut lines);
            for child in &item.children {
                match &child.kind {
                    BlockKind::List { .. } => self.list_lines(child, x_off + 6.0, out),
                    _ => {
                        let lines = wrap_spans(&child.spans, 11.0, x_off + 6.0, self.content_w(), &self.theme, &self.fonts);
                        out.extend(lines);
                    }
                }
            }
        }
    }

    /// Definition list: term in heading colour, definitions
    /// indented below it (nested blocks keep their own rendering).
    fn draw_definition_list(&mut self, block: &Block, x_off: f32) {
        // Consecutive terms sharing one definition draw the
        // definition once (after all the terms).
        let mut idx = 0;
        while idx < block.items.len() {
            let item = &block.items[idx];
            let mut group_end = idx + 1;
            if !item.children.is_empty() {
                while group_end < block.items.len() {
                    let other = &block.items[group_end];
                    let same = other.children.len() == item.children.len()
                        && other.children.iter().zip(item.children.iter()).all(|(a, b)| {
                            a.source_start == b.source_start && a.source_end == b.source_end
                        });
                    if !same {
                        break;
                    }
                    group_end += 1;
                }
            }
            for item in &block.items[idx..group_end] {
            // Terms render bold, like headings.
            let term_spans: Vec<InlineSpan> = item
                .spans
                .iter()
                .map(|s| {
                    let mut s = s.clone();
                    s.bold = true;
                    s
                })
                .collect();
            let mut lines = wrap_spans(
                &term_spans,
                11.0,
                x_off,
                self.content_w(),
                &self.theme,
                &self.fonts,
            );
            for line in lines.iter_mut() {
                for p in line.pieces.iter_mut() {
                    if p.link_url.is_none() {
                        p.color = self.theme.heading.clone();
                    }
                }
            }
            self.draw_lines(&lines);
            if item.children.is_empty() {
                self.blank(1.0);
            }
            }
            for child in &item.children {
                self.draw_block(child, x_off + 8.0);
            }
            idx = group_end;
        }
        self.blank(2.0);
    }

    fn draw_list(&mut self, block: &Block, x_off: f32) {
        let (ordered, start) = match &block.kind {
            BlockKind::List { ordered, start } => (*ordered, *start),
            _ => return,
        };
        for (idx, item) in block.items.iter().enumerate() {
            let (marker, checkbox) = match item.checked {
                Some(checked) => (String::new(), Some(checked)),
                None if ordered => (format!("{}. ", start + idx as u64), None),
                None => ("\u{2022} ".to_string(), None),
            };
            let mut spans = vec![InlineSpan::plain(&marker, 0, 0)];
            spans.extend(item.spans.iter().cloned());
            let item_x = if checkbox.is_some() { x_off + 5.0 } else { x_off };
            self.draw_spans_with_images(&spans, 11.0, item_x, false, checkbox);
            for child in &item.children {
                self.draw_block(child, x_off + 6.0);
            }
        }
        self.blank(2.0);
    }

    /// Lay out literal code lines, wrapping lines wider than the
    /// available width (long code lines used to run off the page).
    /// Breaks prefer the last space in the back half of the segment,
    /// else hard-break by character (CJK breaks anywhere). Tabs
    /// expand to 4 spaces.
    fn code_lines(&self, content: &str, x_off: f32) -> Vec<TextLine> {
        let size = 9.0f32;
        let avail = (self.content_w() - x_off - 2.0).max(10.0);
        let mut lines: Vec<TextLine> = Vec::new();
        for raw in content.lines() {
            let expanded = raw.replace('\t', "    ");
            let mut rest: &str = &expanded;
            loop {
                let w_mm = cached_width_pt(self.fonts.metrics(FaceKind::Regular), FaceKind::Regular, rest, size) * MM_PER_PT;
                if w_mm <= avail {
                    lines.push(self.code_line_pieces(rest, x_off, avail));
                    break;
                }
                // Find the widest prefix that fits, by char widths.
                let mut acc = 0.0f32;
                let mut cut = 0usize;
                let mut last_space: Option<usize> = None;
                for (i, c) in rest.char_indices() {
                    let cw = cached_width_pt(self.fonts.metrics(FaceKind::Regular), FaceKind::Regular, &c.to_string(), size) * MM_PER_PT;
                    if acc + cw > avail && i > 0 {
                        break;
                    }
                    acc += cw;
                    cut = i + c.len_utf8();
                    if c == ' ' {
                        last_space = Some(i);
                    }
                }
                if cut == 0 {
                    cut = rest.chars().next().map(|c| c.len_utf8()).unwrap_or(0);
                }
                // Prefer a space break in the back half.
                let (head, tail) = match last_space {
                    Some(sp) if sp > cut / 2 && sp > 0 => {
                        (&rest[..sp], rest[sp + 1..].trim_start_matches(' '))
                    }
                    _ => (&rest[..cut], &rest[cut..]),
                };
                lines.push(self.code_line_pieces(head, x_off, avail));
                rest = tail;
                if rest.is_empty() {
                    break;
                }
            }
        }
        if lines.is_empty() {
            let mut l = TextLine { x_off, ..Default::default() };
            l.finish(size);
            lines.push(l);
        }
        lines
    }


    /// One literal code line as pieces, via the inline wrapper so
    /// script faces (Arabic/Hebrew comments), missing-glyph boxes
    /// and face fallback work in code blocks too. Code stays
    /// left-aligned in logical piece order even for RTL text.
    fn code_line_pieces(&self, text: &str, x_off: f32, avail: f32) -> TextLine {
        let size = 9.0f32;
        if text.is_empty() {
            let mut l = TextLine { x_off, ..Default::default() };
            l.finish(size);
            return l;
        }
        let mut span = InlineSpan::plain(text, 0, 0);
        span.code = true;
        // No RTL-run reordering in code: literal source order.
        let mut lines = wrap_spans_inner(
            &[span],
            size,
            x_off,
            x_off + avail,
            &self.theme,
            &self.fonts,
            false,
        );
        let mut line = lines.drain(..).next().unwrap_or_default();
        // Any overflow lines (should not happen: the caller sized
        // the segment) are folded back into the first line.
        for extra in lines {
            line.pieces.extend(extra.pieces);
        }
        if line.rtl {
            line.pieces.reverse();
            line.rtl = false;
        }
        for p in line.pieces.iter_mut() {
            p.code = false; // the band already paints the background
        }
        line.x_off = x_off;
        line.finish(size);
        line
    }

    fn draw_code_block(&mut self, block: &Block, x_off: f32) {
        let content = openmd_markdown::code_block_content(block);
        let lines = self.code_lines(&content, x_off + 4.0);
        let total: f32 = lines.iter().map(|l| l.height_mm).sum::<f32>() + 4.0;
        if total <= self.content_h() {
            self.ensure(total);
        }
        self.draw_lines_banded(
            &lines,
            Band { bg: Some(self.theme.code_bg.clone()), bar: None },
            2.0,
            2.0,
            x_off,
        );
        self.blank(2.0);
    }

    fn draw_table(&mut self, block: &Block, x_off: f32) {
        if block.rows.is_empty() {
            return;
        }
        let ncols = block.rows.iter().map(|r| r.len()).max().unwrap_or(0);
        if ncols == 0 {
            return;
        }
        let avail = (self.content_w() - x_off).max(20.0);
        // Column sizing: `desired` = widest cell, `min` = widest
        // unbreakable token (CJK chars break anywhere, so their min
        // is one glyph). Allocate mins first, then share the rest in
        // proportion to (desired - min): a single huge CJK cell no
        // longer starves the other columns below readability, and
        // every column's wrap width is its real width.
        let mut desired: Vec<f32> = vec![0.0; ncols];
        let mut min_w: Vec<f32> = vec![6.0; ncols];
        for (ri, row) in block.rows.iter().enumerate() {
            for (ci, cell) in row.iter().enumerate() {
                let mut w = 0.0f32;
                for span in cell {
                    if let Some(img) = &span.image {
                        w += img
                            .width
                            .map(|px| px as f32 * MM_PER_PX)
                            .or_else(|| img.width_pct.map(|p| avail * p as f32 / 100.0))
                            .unwrap_or(40.0)
                            .min(avail);
                    } else {
                        // Measure the text as it will be drawn:
                        // soft breaks normalised, styled/script
                        // face metrics (bold header, Arabic, …).
                        let text = normalize_soft_breaks(&span.text, None, None, span.code);
                        let face = text
                            .chars()
                            .find(|c| !c.is_whitespace())
                            .map(|c| {
                                wanted_face(c, span.bold || ri == 0, span.italic)
                            })
                            .unwrap_or(FaceKind::Regular);
                        let face = self
                            .fonts
                            .resolve(face, text.chars().next().unwrap_or(' '))
                            .unwrap_or(FaceKind::Regular);
                        w += cached_width_pt(self.fonts.metrics(face), face, &text, 10.0) * MM_PER_PT;
                        for tok in wrap_tokens(&text) {
                            let tw = cached_width_pt(self.fonts.metrics(face), face, tok.trim(), 10.0) * MM_PER_PT;
                            if tw > min_w[ci] {
                                min_w[ci] = tw.min(30.0);
                            }
                        }
                    }
                }
                desired[ci] = desired[ci].max(w + 3.0);
            }
        }
        for ci in 0..ncols {
            min_w[ci] = (min_w[ci] + 3.0).min(desired[ci].max(6.0));
            desired[ci] = desired[ci].max(min_w[ci]);
        }
        let sum_desired: f32 = desired.iter().sum();
        let sum_min: f32 = min_w.iter().sum();
        // Very wide table (v19): when even the minimum column
        // widths overflow the page, squeezing every column onto
        // one page is unreadable (500 columns at ~0.3mm each).
        // Split into column groups that fit, drawn sequentially
        // with the header row repeated per group, like a
        // spreadsheet printout. Each group recurses into the
        // normal path with readable column widths.
        if sum_min > avail && ncols > 1 {
            let mut groups: Vec<(usize, usize)> = Vec::new();
            let mut start = 0usize;
            let mut acc = 0.0f32;
            for ci in 0..ncols {
                if ci > start && acc + min_w[ci] > avail {
                    groups.push((start, ci));
                    start = ci;
                    acc = 0.0;
                }
                acc += min_w[ci];
            }
            groups.push((start, ncols));
            if groups.len() > 1 {
                for (lo, hi) in groups {
                    let mut sub = block.clone();
                    sub.rows = block
                        .rows
                        .iter()
                        .map(|row| {
                            (lo..hi)
                                .map(|ci| row.get(ci).cloned().unwrap_or_default())
                                .collect()
                        })
                        .collect();
                    sub.aligns = (lo..hi)
                        .map(|ci| {
                            block
                                .aligns
                                .get(ci)
                                .copied()
                                .unwrap_or(openmd_markdown::Align::Left)
                        })
                        .collect();
                    self.draw_table(&sub, x_off);
                }
                return;
            }
        }
        let mut col_w: Vec<f32> = vec![0.0; ncols];
        if sum_desired <= avail {
            for ci in 0..ncols {
                col_w[ci] = desired[ci] / sum_desired.max(1.0) * avail;
            }
        } else if sum_min >= avail {
            for ci in 0..ncols {
                col_w[ci] = (min_w[ci] / sum_min * avail).max(5.0);
            }
            let sum: f32 = col_w.iter().sum();
            if sum > avail {
                for w in col_w.iter_mut() {
                    *w *= avail / sum;
                }
            }
        } else {
            let extra = avail - sum_min;
            let slack: f32 = (0..ncols).map(|ci| desired[ci] - min_w[ci]).sum();
            for ci in 0..ncols {
                col_w[ci] = min_w[ci]
                    + if slack > 0.0 {
                        extra * (desired[ci] - min_w[ci]) / slack
                    } else {
                        extra / ncols as f32
                    };
            }
        }
        // Cell content: text lines and embedded images in span order,
        // flattened to items so a row taller than a page can split
        // across pages item by item (all cells advancing together).
        let mut rows: Vec<TableRow> = Vec::new();
        for (ri, row) in block.rows.iter().enumerate() {
            let mut cells: Vec<Vec<CellItem>> = Vec::new();
            let mut pads: Vec<f32> = Vec::new();
            let mut h = 0.0f32;
            for ci in 0..ncols {
                // Header row renders bold (Typora), like headings.
                let header_spans: Vec<InlineSpan>;
                let spans: &[InlineSpan] = if ri == 0 {
                    header_spans = row
                        .get(ci)
                        .map(|c| {
                            c.iter()
                                .map(|s| {
                                    let mut s = s.clone();
                                    s.bold = true;
                                    s
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    &header_spans
                } else {
                    row.get(ci).map(|c| c.as_slice()).unwrap_or(&[])
                };
                // Narrow columns (40-col table: ~4.25 mm each) get
                // slim padding and, when even one glyph would not
                // fit, a smaller font — wrapping at a floored width
                // wider than the column overlapped neighbours and
                // spilled past the right margin.
                let pad = if col_w[ci] < 8.0 { 0.4 } else { 1.5 };
                let cell_avail = (col_w[ci] - 2.0 * pad).max(0.8);
                let font_size = if cell_avail >= 3.2 {
                    10.0
                } else {
                    (cell_avail / (0.55 * MM_PER_PT)).clamp(3.5, 10.0)
                };
                pads.push(pad);
                let mut items: Vec<CellItem> = Vec::new();
                let mut cell_h = 0.0f32;
                let mut start = 0usize;
                let mut i = 0usize;
                while i <= spans.len() {
                    let is_image = i < spans.len() && spans[i].image.is_some();
                    if is_image || i == spans.len() {
                        if start < i {
                            let ls = wrap_spans(&spans[start..i], font_size, 0.0, cell_avail, &self.theme, &self.fonts);
                            for l in ls {
                                cell_h += l.height_mm;
                                items.push(CellItem::Line(l));
                            }
                        }
                        if is_image {
                            let img = spans[i].image.clone().unwrap();
                            match load_image_plan(self, &img) {
                                ImagePlan::Embedded { w_mm, h_mm, dyn_img, jpeg } => {
                                    // Fit the column and one page: an
                                    // image taller than a page can
                                    // never be placed whole.
                                    let scale = (cell_avail / w_mm)
                                        .min((self.content_h() - 4.0) / h_mm)
                                        .min(1.0);
                                    let (w_mm, h_mm) = (w_mm * scale, h_mm * scale);
                                    cell_h += h_mm + 1.0;
                                    items.push(CellItem::Image { w_mm, h_mm, dyn_img, jpeg });
                                }
                                ImagePlan::Placeholder { label, .. } => {
                                    let ls = wrap_spans(
                                        &[InlineSpan::plain(&label, 0, 0)],
                                        font_size,
                                        0.0,
                                        cell_avail,
                                        &self.theme,
                                        &self.fonts,
                                    );
                                    for l in ls {
                                        cell_h += l.height_mm;
                                        items.push(CellItem::Line(l));
                                    }
                                }
                            }
                        }
                        start = i + 1;
                    }
                    i += 1;
                }
                if items.is_empty() {
                    let mut l = TextLine::default();
                    l.finish(font_size);
                    cell_h = l.height_mm;
                    items.push(CellItem::Line(l));
                }
                h = h.max(cell_h);
                cells.push(items);
            }
            rows.push(TableRow { cells, pads, height_mm: h + 2.0 });
        }
        let total: f32 = rows.iter().map(|r| r.height_mm).sum();
        if total <= self.content_h() {
            self.ensure(total);
        }
        let table_w: f32 = col_w.iter().sum();
        for (ri, row) in rows.iter().enumerate() {
            if self.cancelled() {
                return;
            }
            // A row that fits on one page moves whole to the next
            // page rather than splitting; only a row taller than a
            // page splits, starting in the space left here.
            if row.height_mm <= self.content_h() && self.remaining() < row.height_mm {
                self.new_page();
                // Repeat the header row on the new page (v19-c: it
                // used to appear on page 1 only, leaving later
                // pages' columns unlabelled) — unless the row alone
                // fills the page, where the header would force a
                // split of an otherwise whole row.
                if ri > 0 && rows[0].height_mm + row.height_mm <= self.content_h() {
                    self.draw_table_row(&rows[0], &col_w, x_off, table_w, None, true);
                }
            }
            let header = if ri > 0 { Some(&rows[0]) } else { None };
            self.draw_table_row(row, &col_w, x_off, table_w, header, ri == 0);
        }
        self.blank(2.0);
    }


    /// Draw one table row, splitting across pages when taller than
    /// a page. `header` is the table's header row, repeated at the
    /// top of continuation pages; `underline` draws the header rule
    /// under this row (the header row itself, original or repeated).
    fn draw_table_row(
        &mut self,
        row: &TableRow,
        col_w: &[f32],
        x_off: f32,
        table_w: f32,
        header: Option<&TableRow>,
        underline: bool,
    ) {
        let mut cursors = vec![0usize; row.cells.len()];
        loop {
            let done = row
                .cells
                .iter()
                .zip(&cursors)
                .all(|(items, &c)| c >= items.len());
            if done {
                break;
            }
            if self.cancelled() {
                return;
            }
            // Slice budget: page space left minus row padding.
            // If not even the next item of some cell fits and a
            // fresh page would hold it, break the page first
            // (drawing it here would make draw_line page-break
            // per line and sink the cursor — the 314-page bug).
            let budget = self.remaining() - 2.0;
            let next_min = row
                .cells
                .iter()
                .zip(&cursors)
                .filter_map(|(items, &c)| items.get(c).map(|it| it.height_mm()))
                .fold(f32::INFINITY, f32::min);
            if budget < next_min && self.remaining() < self.content_h() - 1.0 {
                self.new_page();
                // Continuation page of a split row repeats the
                // header (v19-c), same as the `more` path below.
                if cursors.iter().any(|&c| c > 0) {
                    if let Some(header) = header {
                        // Repeat only when the next item still
                        // fits under the header (budget after the
                        // header is content_h - header - 2): a
                        // near-page-tall image under a repeated
                        // header otherwise re-enters this branch
                        // forever, paging + header until OOM
                        // (v19 fix2 B1).
                        if header.height_mm + next_min + 2.0 <= self.content_h() {
                            self.draw_table_row(header, col_w, x_off, table_w, None, true);
                        }
                    }
                }
                continue;
            }
            let budget = budget.max(next_min);
            let top = self.y;
            let mut slice_h = 0.0f32;
            let mut x = self.margin() + x_off;
            for (ci, items) in row.cells.iter().enumerate() {
                let mut cy = top - 1.0;
                let mut used = 0.0f32;
                while cursors[ci] < items.len() {
                    let item = &items[cursors[ci]];
                    let ih = item.height_mm();
                    if used > 0.0 && used + ih > budget {
                        break;
                    }
                    if used == 0.0 && ih > budget && ih <= self.content_h() - 2.0 {
                        break; // wait for a fresh page (handled above)
                    }
                    match item {
                        CellItem::Line(l) => {
                            let save_y = self.y;
                            self.y = cy;
                            let mut owned = l.clone();
                            owned.x_off = x - self.margin() + row.pads[ci];
                            self.draw_line(&owned, 0.0);
                            self.y = save_y;
                            cy -= l.height_mm;
                        }
                        CellItem::Image { w_mm, h_mm, dyn_img, jpeg } => {
                            let layer = self.layer();
                            let nat_w_pt = dyn_img.width() as f32 * 72.0 / 96.0;
                            let nat_h_pt = dyn_img.height() as f32 * 72.0 / 96.0;
                            let pdf_img = PdfImage::from(image_xobject(dyn_img, &self.theme.bg, *jpeg));
                            pdf_img.add_to_layer(
                                layer,
                                ImageTransform {
                                    translate_x: Some(Mm(x + row.pads[ci])),
                                    translate_y: Some(Mm(cy - h_mm)),
                                    rotate: None,
                                    scale_x: Some((w_mm / MM_PER_PT) / nat_w_pt),
                                    scale_y: Some((h_mm / MM_PER_PT) / nat_h_pt),
                                    dpi: Some(96.0),
                                },
                            );
                            cy -= h_mm + 1.0;
                        }
                    }
                    used += ih;
                    cursors[ci] += 1;
                }
                slice_h = slice_h.max(used);
                x += col_w[ci];
            }
            if slice_h == 0.0 {
                // No cell could place its next item here: fresh
                // page and retry (items are capped at one page,
                // so this always makes progress there).
                self.new_page();
                continue;
            }
            let more = row
                .cells
                .iter()
                .zip(&cursors)
                .any(|(items, &c)| c < items.len());
            if underline && !more {
                let layer = self.layer();
                layer.set_outline_color(Color::Rgb(self.theme.border.clone()));
                layer.set_outline_thickness(0.4);
                let uy = top - slice_h - 1.0;
                layer.add_line(Line {
                    points: vec![
                        (Point::new(Mm(self.margin() + x_off), Mm(uy)), false),
                        (Point::new(Mm(self.margin() + x_off + table_w), Mm(uy)), false),
                    ],
                    is_closed: false,
                });
            }
            self.y = top - slice_h - 2.0;
            if more {
                self.new_page();
                // Continuation page of a split row repeats the
                // header (v19-c), when it fits above the rest:
                // the next item must still fit under it, or the
                // loop above would page + header forever on a
                // near-page-tall image (v19 fix2 B1).
                if let Some(header) = header {
                    let next_min = row
                        .cells
                        .iter()
                        .zip(&cursors)
                        .filter_map(|(items, &c)| items.get(c).map(|it| it.height_mm()))
                        .fold(f32::INFINITY, f32::min);
                    if header.height_mm + next_min + 2.0 <= self.content_h() {
                        self.draw_table_row(header, col_w, x_off, table_w, None, true);
                    }
                }
            }
        }
    }

    /// True when a quote/callout can use the banded-lines path: only
    /// paragraphs and simple lists, no images anywhere inside.
    fn container_is_simple(block: &Block) -> bool {
        fn spans_simple(spans: &[InlineSpan]) -> bool {
            !spans.iter().any(|s| s.image.is_some())
        }
        fn block_simple(b: &Block) -> bool {
            match &b.kind {
                BlockKind::Paragraph => spans_simple(&b.spans),
                BlockKind::List { .. } => b.items.iter().all(|item| {
                    spans_simple(&item.spans) && item.children.iter().all(block_simple)
                }),
                _ => false,
            }
        }
        block.children.iter().all(block_simple)
    }

    /// Draw container children sequentially at `x_off + 8` with a left
    /// accent bar (segments reopened across page breaks). Used when
    /// the container holds code/tables/diagrams/images/nested
    /// containers, which the banded-lines path cannot represent.
    fn draw_container_children(
        &mut self,
        block: &Block,
        x_off: f32,
        bar: Rgb,
        label: Option<(String, Rgb)>,
    ) {
        // (page, layer, top, bottom) bar segments.
        let mut segments: Vec<(PdfPageIndex, PdfLayerIndex, f32, f32)> = Vec::new();
        let mut seg_page = self.page;
        let mut seg_layer = self.layer;
        let mut seg_top = self.y;
        let note_break = |w: &Writer,
                              segments: &mut Vec<(PdfPageIndex, PdfLayerIndex, f32, f32)>,
                              seg_page: &mut PdfPageIndex,
                              seg_layer: &mut PdfLayerIndex,
                              seg_top: &mut f32| {
            if w.page != *seg_page {
                segments.push((*seg_page, *seg_layer, *seg_top, w.margin()));
                *seg_page = w.page;
                *seg_layer = w.layer;
                *seg_top = w.page_h() - w.margin();
            }
        };
        self.blank(1.0);
        if let Some((text, color)) = label {
            let mut span = InlineSpan::plain(&text, 0, 0);
            span.bold = true;
            let mut ls = wrap_spans(
                &[span],
                11.0,
                x_off + 8.0,
                self.content_w(),
                &self.theme,
                &self.fonts,
            );
            for l in ls.iter_mut() {
                for p in l.pieces.iter_mut() {
                    p.color = color.clone();
                }
            }
            self.draw_lines(&ls);
            note_break(self, &mut segments, &mut seg_page, &mut seg_layer, &mut seg_top);
        }
        if block.children.is_empty() {
            self.draw_paragraph(&block.spans, x_off + 8.0);
            note_break(self, &mut segments, &mut seg_page, &mut seg_layer, &mut seg_top);
        }
        for child in &block.children {
            self.draw_block(child, x_off + 8.0);
            note_break(self, &mut segments, &mut seg_page, &mut seg_layer, &mut seg_top);
        }
        segments.push((seg_page, seg_layer, seg_top, self.y.max(self.margin())));
        for (page, layer_idx, top, bottom) in segments {
            if top - bottom < 0.5 {
                continue;
            }
            let layer = self.doc.get_page(page).get_layer(layer_idx);
            layer.set_fill_color(Color::Rgb(bar.clone()));
            layer.add_rect(
                PdfRect::new(
                    Mm(self.margin() + x_off),
                    Mm(bottom),
                    Mm(self.margin() + x_off + 1.2),
                    Mm(top),
                )
                .with_mode(PaintMode::Fill),
            );
        }
        self.blank(2.0);
    }

    fn draw_quote(&mut self, block: &Block, x_off: f32) {
        if !Self::container_is_simple(block) {
            let bar = self.theme.quote_bar.clone();
            self.draw_container_children(block, x_off, bar, None);
            return;
        }
        let mut lines: Vec<TextLine> = Vec::new();
        for child in &block.children {
            match &child.kind {
                BlockKind::List { .. } => self.list_lines(child, x_off + 8.0, &mut lines),
                _ => {
                    let text: String = child.spans.iter().map(|s| s.text.as_str()).collect();
                    if !text.trim().is_empty() {
                        let ls = wrap_spans(&child.spans, 11.0, x_off + 8.0, self.content_w(), &self.theme, &self.fonts);
                        lines.extend(ls);
                    }
                }
            }
        }
        if lines.is_empty() {
            // Fall back to the flattened spans (defensive).
            let text: String = block.spans.iter().map(|s| s.text.as_str()).collect();
            if text.trim().is_empty() {
                return;
            }
            lines = wrap_spans(&block.spans, 11.0, x_off + 8.0, self.content_w(), &self.theme, &self.fonts);
        }
        let total: f32 = lines.iter().map(|l| l.height_mm).sum::<f32>() + 4.0;
        if total <= self.content_h() {
            self.ensure(total);
        }
        self.draw_lines_banded(
            &lines,
            Band { bg: Some(self.theme.quote_bg.clone()), bar: Some((self.theme.quote_bar.clone(), 1.2)) },
            2.0,
            2.0,
            x_off,
        );
        self.blank(2.0);
    }

    fn draw_callout(&mut self, block: &Block, kind: CalloutKind, title: Option<&str>, x_off: f32) {
        let accent = callout_accent(kind, self.theme.dark);
        if !Self::container_is_simple(block) {
            // Nested callouts/code/tables/images inside: sequential
            // path keeps every child (inner callout label included).
            self.draw_container_children(
                block,
                x_off,
                accent.clone(),
                Some((title.map(|t| t.to_string()).unwrap_or_else(|| kind.label().to_uppercase()), accent)),
            );
            return;
        }
        let bg = mix(accent.clone(), self.theme.bg.clone(), 0.08);
        let mut lines: Vec<TextLine> = Vec::new();
        // Custom titles are inline Markdown; the default label
        // stays the plain uppercase kind name.
        let label_spans: Vec<InlineSpan> = match title {
            Some(t) => openmd_markdown::parse_inline_fragment(
                t,
                &Extensions {
                    inline_math: true,
                    subscript: true,
                    superscript: true,
                    highlight: true,
                    diagrams: false,
                    callouts: false,
                    autolink: true,
                    strict: true,
                    unicode_punct: false,
                    latex_delimiters: true,
                    code_block_math: true,
                    physics: false,
                    legacy_inline_math: false,
                },
            )
            .into_iter()
            .map(|mut s| {
                s.bold = true;
                s
            })
            .collect(),
            None => {
                let mut s = InlineSpan::plain(&kind.label().to_uppercase(), 0, 0);
                s.bold = true;
                vec![s]
            }
        };
        let mut label_lines = wrap_spans(
            &label_spans,
            11.0,
            x_off + 8.0,
            self.content_w(),
            &self.theme,
            &self.fonts,
        );
        for l in label_lines.iter_mut() {
            for p in l.pieces.iter_mut() {
                p.color = accent.clone();
            }
        }
        lines.append(&mut label_lines);
        for child in &block.children {
            match &child.kind {
                BlockKind::List { .. } => {
                    let mut ls = Vec::new();
                    self.list_lines(child, x_off + 8.0, &mut ls);
                    lines.append(&mut ls);
                }
                _ => {
                    let text: String = child.spans.iter().map(|s| s.text.as_str()).collect();
                    if !text.trim().is_empty() {
                        let ls = wrap_spans(&child.spans, 11.0, x_off + 8.0, self.content_w(), &self.theme, &self.fonts);
                        lines.extend(ls);
                    }
                }
            }
        }
        let total: f32 = lines.iter().map(|l| l.height_mm).sum::<f32>() + 4.0;
        if total <= self.content_h() {
            self.ensure(total);
        }
        self.draw_lines_banded(
            &lines,
            Band { bg: Some(bg), bar: Some((accent, 1.2)) },
            2.0,
            2.0,
            x_off,
        );
        self.blank(2.0);
    }

    fn draw_math(&mut self, tex: &str, x_off: f32) {
        let avail = (self.content_w() - x_off).max(20.0);
        match crate::tex_draw::parse_math(tex) {
            Some(doc) => {
                let mut size = 13.0f32;
                let mut b = pdf_tex::measure_tex(&doc, size, true, self.fonts.metrics(FaceKind::Regular));
                if b.w * MM_PER_PT > avail {
                    size *= (avail / (b.w * MM_PER_PT)).max(0.3);
                    b = pdf_tex::measure_tex(&doc, size, true, self.fonts.metrics(FaceKind::Regular));
                }
                let w_mm = b.w * MM_PER_PT;
                let h_mm = b.height() * MM_PER_PT + 4.0;
                self.ensure(h_mm);
                let x = self.margin() + x_off + ((avail - w_mm) / 2.0).max(0.0);
                let baseline = self.y - 2.0 - b.above * MM_PER_PT;
                let layer = self.layer();
                pdf_tex::draw_tex(
                    &layer,
                    &doc,
                    x,
                    baseline,
                    size,
                    true,
                    self.fonts.font(FaceKind::Regular),
                    self.theme.text.clone(),
                    self.fonts.metrics(FaceKind::Regular),
                );
                self.y -= h_mm;
            }
            None => {
                let spans = vec![InlineSpan::plain(tex, 0, 0)];
                let lines = wrap_spans(&spans, 11.0, x_off, self.content_w(), &self.theme, &self.fonts);
                self.draw_lines(&lines);
            }
        }
        self.blank(2.0);
    }

    fn draw_diagram(&mut self, lang: &str, content: &str, x_off: f32) {
        let avail = (self.content_w() - x_off).max(20.0);
        match diagram_to_svg(lang, content) {
            Some(svg) => {
                let (w_px, h_px) = match pdf_svg::svg_dimensions(&svg) {
                    Some(d) => d,
                    None => {
                        self.draw_diagram_fallback(content, x_off);
                        return;
                    }
                };
                if w_px <= 0.0 || h_px <= 0.0 {
                    self.draw_diagram_fallback(content, x_off);
                    return;
                }
                let mut scale = MM_PER_PX;
                scale = scale.min(avail / w_px);
                scale = scale.min(self.content_h() / h_px);
                let w_mm = w_px * scale;
                let h_mm = h_px * scale;
                self.ensure(h_mm + 2.0);
                let x = self.margin() + x_off + (avail - w_mm) / 2.0;
                let layer = self.layer();
                pdf_svg::draw_svg(&layer, &svg, x, self.y, scale, self.fonts.font(FaceKind::Regular), self.fonts.metrics(FaceKind::Regular));
                self.y -= h_mm;
                self.blank(2.0);
            }
            None => self.draw_diagram_fallback(content, x_off),
        }
    }

    fn draw_diagram_fallback(&mut self, content: &str, x_off: f32) {
        let lines = self.code_lines(content, x_off + 4.0);
        let total: f32 = lines.iter().map(|l| l.height_mm).sum::<f32>() + 4.0;
        if total <= self.content_h() {
            self.ensure(total);
        }
        self.draw_lines_banded(
            &lines,
            Band { bg: Some(self.theme.code_bg.clone()), bar: None },
            2.0,
            2.0,
            x_off,
        );
        self.blank(2.0);
    }

    fn draw_image(&mut self, img: &ImageRef, link: Option<&str>, x_off: f32) {
        let avail = (self.content_w() - x_off).max(20.0);
        let h_mm = match load_image_plan(self, img) {
            ImagePlan::Embedded { mut w_mm, mut h_mm, dyn_img, jpeg } => {
                if w_mm > avail {
                    let s = avail / w_mm;
                    w_mm *= s;
                    h_mm *= s;
                }
                self.ensure(h_mm + 2.0);
                let layer = self.layer();
                let x = self.margin() + x_off + ((avail - w_mm) / 2.0).max(0.0);
                let y_bottom = self.y - h_mm;
                let nat_w_pt = dyn_img.width() as f32 * 72.0 / 96.0;
                let nat_h_pt = dyn_img.height() as f32 * 72.0 / 96.0;
                // Linked image: clickable annotation over the picture.
                if let Some(url) = link.filter(|u| {
                    crate::images::is_http_url(u) || u.starts_with('#')
                }) {
                    self.links.push(LinkAnnot {
                        page: self.page_no,
                        rect: (x, y_bottom, x + w_mm, y_bottom + h_mm),
                        url: url.to_string(),
                    });
                }
                let pdf_img = PdfImage::from(image_xobject(&dyn_img, &self.theme.bg, jpeg));
                pdf_img.add_to_layer(
                    layer,
                    ImageTransform {
                        translate_x: Some(Mm(x)),
                        translate_y: Some(Mm(y_bottom)),
                        rotate: None,
                        scale_x: Some((w_mm / MM_PER_PT) / nat_w_pt),
                        scale_y: Some((h_mm / MM_PER_PT) / nat_h_pt),
                        dpi: Some(96.0),
                    },
                );
                h_mm
            }
            ImagePlan::Placeholder { h_mm, label } => {
                self.ensure(h_mm + 2.0);
                let layer = self.layer();
                layer.set_outline_color(Color::Rgb(self.theme.border.clone()));
                layer.set_outline_thickness(0.4);
                layer.set_fill_color(Color::Rgb(self.theme.code_bg.clone()));
                let y_bottom = self.y - h_mm;
                layer.add_rect(
                    PdfRect::new(
                        Mm(self.margin() + x_off),
                        Mm(y_bottom),
                        Mm(self.margin() + x_off + avail.min(120.0)),
                        Mm(self.y),
                    )
                    .with_mode(PaintMode::FillStroke),
                );
                // One unwrapped line (may overflow the box, as
                // before), but through the piece path so an
                // Arabic/Hebrew/rare-char alt text draws with the
                // right face or a warned box, never silently blank.
                let lines = self.plain_lines(&label, 10.0, 2000.0);
                if let Some(line) = lines.first() {
                    let muted = self.theme.muted.clone();
                    self.draw_pieces_at(
                        &layer,
                        &line.pieces,
                        self.margin() + x_off + 3.0,
                        y_bottom + h_mm / 2.0 - 1.8,
                        &muted,
                    );
                }
                h_mm
            }
        };
        self.y -= h_mm;
        self.blank(2.0);
    }

    /// `[toc]`: one clickable line per heading (internal link
    /// annotation to the heading's destination).
    fn draw_toc(&mut self, x_off: f32) {
        let entries = self.toc_entries.clone();
        for (level, text, anchor) in entries {
            let indent = x_off + (level.saturating_sub(1) as f32) * 6.0;
            let mut span = InlineSpan::plain(&text, 0, 0);
            span.link = Some(format!("#{anchor}"));
            let lines = wrap_spans(&[span], 11.0, indent, self.content_w(), &self.theme, &self.fonts);
            self.draw_lines(&lines);
        }
        self.blank(2.0);
    }

}

// ---------------------------------------------------------------------------
// Images
// ---------------------------------------------------------------------------

/// What to draw for an image span.
enum ImagePlan {
    Embedded {
        w_mm: f32,
        h_mm: f32,
        dyn_img: image::DynamicImage,
        /// Embed as JPEG (DCTDecode) instead of raw RGB: large opaque
        /// photos, where raw+Flate stays multi-MB. Small images and
        /// anything with transparency stay lossless.
        jpeg: bool,
    },
    Placeholder { h_mm: f32, label: String },
}

/// Embedded raster resolution relative to display size: 2x the
/// column width is ~192 dpi at full content width — sharp in print
/// without embedding camera-resolution pixels.
const PDF_IMAGE_SCALE: f32 = 2.0;
/// Per-axis cap for embedded rasters (px).
const PDF_IMAGE_MAX_PX: f32 = 1600.0;
/// Opaque rasters above this many embedded pixels go JPEG.
const PDF_JPEG_MIN_PIXELS: u64 = 500_000;

/// Resolve and decode an image. Local files resolve against the document
/// directory (`typora-root-url` front matter first); `data:` URLs are
/// decoded inline; remote URLs use the image disk cache, fetching
/// synchronously on a miss (export blocks anyway) — only a fetch or
/// decode failure becomes a placeholder, never a failed export.
fn load_image_plan(w: &Writer, img: &ImageRef) -> ImagePlan {
    let placeholder = |label: String| ImagePlan::Placeholder { h_mm: 12.0, label };
    let bytes = match load_image_bytes(
        w.opts.doc_dir.as_deref(),
        w.root_url.as_deref(),
        &img.url,
        &w.prefetched,
    ) {
        Ok(b) => b,
        Err(e) => {
            return placeholder(format!("[image: {} ({})]", img.alt, e));
        }
    };
    // SVG (local, remote or `data:`) rasterises at ~3x the display
    // width so it stays sharp in print, but lays out at its natural
    // size (or the `{width=N}` override) like a raster image.
    let is_svg = crate::images::is_svg_bytes(&bytes);
    let decoded: Result<(image::DynamicImage, f32, f32), ()> =
        if is_svg {
            // Probe the natural size only (no raster): rasterising at
            // natural size first embedded a 100000x100000 SVG as a
            // ~50 MB raw image. Rasterise exactly once, at ~3x the
            // display width capped at 2400 px (and 2400 px tall).
            match crate::images::svg_natural_size_bytes(&bytes) {
                Some((nat_w, nat_h)) => {
                    let display_px = img
                        .width
                        .map(|w| w as f32)
                        .or_else(|| img.width_pct.map(|p| w.content_w() / MM_PER_PX * p as f32 / 100.0))
                        .or_else(|| img.zoom_pct.map(|z| nat_w * z as f32 / 100.0))
                        .unwrap_or(nat_w)
                        .min(w.content_w() / MM_PER_PX);
                    let display_h_px = img
                        .height
                        .map(|h| h as f32)
                        .or_else(|| img.height_pct.map(|p| nat_h * p as f32 / 100.0))
                        .unwrap_or(display_px * nat_h / nat_w)
                        .min(w.content_h() / MM_PER_PX);
                    let scale = 3.0f32
                        .min(2400.0 / display_px.max(1.0))
                        .min(2400.0 / display_h_px.max(1.0));
                    let target = (display_px * scale).clamp(1.0, 2400.0) as u32;
                    match crate::images::rasterize_svg(&bytes, Some(target)) {
                        Some(raster) => {
                            match image::RgbaImage::from_raw(
                                raster.width,
                                raster.height,
                                raster.rgba,
                            ) {
                                Some(rgba) => Ok((
                                    image::DynamicImage::ImageRgba8(rgba),
                                    nat_w,
                                    nat_h,
                                )),
                                None => Err(()),
                            }
                        }
                        None => Err(()),
                    }
                }
                None => Err(()),
            }
        } else {
            // Header dimensions are checked before decoding, so a
            // dimension-bomb header is refused without allocating
            // the full raster (see images::decode_raster_bytes).
            crate::images::decode_raster_bytes(&bytes)
                .map(|dyn_img| {
                    let (w, h) = (dyn_img.width() as f32, dyn_img.height() as f32);
                    (dyn_img, w, h)
                })
                .ok_or(())
        };
    match decoded {
        Ok((dyn_img, pw, ph)) => {
            if pw <= 0.0 || ph <= 0.0 {
                return placeholder(format!("[image: {} (empty)]", img.alt));
            }
            let mut w_mm = img
                .width
                .map(|px| px as f32 * MM_PER_PX)
                .or_else(|| img.width_pct.map(|p| w.content_w() * p as f32 / 100.0))
                .or_else(|| img.zoom_pct.map(|z| pw * MM_PER_PX * z as f32 / 100.0))
                .unwrap_or(pw * MM_PER_PX);
            let mut h_mm = img
                .height
                .map(|px| px as f32 * MM_PER_PX)
                .or_else(|| img.height_pct.map(|p| ph * MM_PER_PX * p as f32 / 100.0))
                .unwrap_or(w_mm * ph / pw);
            if w_mm > w.content_w() {
                let s = w.content_w() / w_mm;
                w_mm *= s;
                h_mm *= s;
            }
            if h_mm > w.content_h() {
                let s = w.content_h() / h_mm;
                w_mm *= s;
                h_mm *= s;
            }
            // Downsample to the display size on the page (2x for
            // print sharpness, capped per axis): embedding a
            // 5000x3000 photo at full resolution made a 21 MB PDF
            // for a column-width picture. SVG rasters arrive at 3x
            // already and are thumbnailed down to the same target.
            let target_w =
                ((w_mm / MM_PER_PX) * PDF_IMAGE_SCALE).clamp(1.0, PDF_IMAGE_MAX_PX) as u32;
            let target_h =
                ((h_mm / MM_PER_PX) * PDF_IMAGE_SCALE).clamp(1.0, PDF_IMAGE_MAX_PX) as u32;
            let dyn_img = if dyn_img.width() > target_w || dyn_img.height() > target_h {
                dyn_img.thumbnail(target_w, target_h)
            } else {
                dyn_img
            };
            // Large opaque photos embed as JPEG: raw RGB + Flate
            // barely compresses photographic content (a downsampled
            // 1285x771 photo is still ~3 MB raw). Only sources that
            // are already lossy (JPEG/WebP) are re-encoded — a large
            // PNG diagram/screenshot keeps its crisp text lossless,
            // as do small images and anything transparent.
            let lossy_source = bytes.starts_with(&[0xFF, 0xD8, 0xFF])
                || (bytes.len() > 12
                    && &bytes[0..4] == b"RIFF"
                    && &bytes[8..12] == b"WEBP");
            let jpeg = !is_svg
                && lossy_source
                && dyn_img.width() as u64 * dyn_img.height() as u64 > PDF_JPEG_MIN_PIXELS
                && dyn_img.to_rgba8().pixels().all(|px| px[3] == 255);
            ImagePlan::Embedded { w_mm, h_mm, dyn_img, jpeg }
        }
        Err(_) => placeholder(format!("[image: {} (unreadable)]", img.alt)),
    }
}

fn load_image_bytes(
    doc_dir: Option<&Path>,
    root_url: Option<&str>,
    url: &str,
    prefetched: &HashMap<String, Option<Vec<u8>>>,
) -> Result<Vec<u8>, String> {
    if crate::images::is_data_url(url) || crate::images::is_http_url(url) {
        if let Some(hit) = prefetched.get(url) {
            return hit
                .clone()
                .ok_or_else(|| "remote image unavailable".to_string());
        }
        return crate::images::remote_image_bytes(url)
            .ok_or_else(|| "remote image unavailable".to_string());
    }
    // http(s) typora-root-url: fetch relative images from the
    // remote root, unless a document-relative file exists locally
    // (ordinary relative paths only; root-relative goes remote).
    if let Some(remote) = crate::images::ImageCache::resolve_remote_url(root_url, url) {
        let local_shadow = !url.starts_with('/')
            && doc_dir.is_some_and(|d| {
                d.join(url.split(['#', '?']).next().unwrap_or(url)).is_file()
            });
        if !local_shadow {
            if let Some(hit) = prefetched.get(&remote) {
                return hit
                    .clone()
                    .ok_or_else(|| "remote image unavailable".to_string());
            }
            return crate::images::remote_image_bytes(&remote)
                .ok_or_else(|| "remote image unavailable".to_string());
        }
    }
    let path = crate::images::ImageCache::resolve(doc_dir, root_url, url)
        .ok_or_else(|| "cannot resolve image path".to_string())?;
    // Same absurd-file guard as the GUI loader: never read a
    // multi-hundred-MB file into memory for one image span.
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 128 * 1024 * 1024 {
        return Err("image file too large".to_string());
    }
    std::fs::read(&path).map_err(|e| e.to_string())
}

/// Build a printpdf image XObject from a decoded image.
///
/// printpdf 0.7 bundles `image` 0.24 while the app uses `image` 0.25, so
/// `Image::from_dynamic_image` cannot take the app's `DynamicImage`
/// (different crate versions, different types). Instead the raw RGB
/// pixels are handed over directly. Alpha is composited over the page
/// background (`bg`) so transparent PNGs do not render on black.
fn image_xobject(img: &image::DynamicImage, bg: &Rgb, jpeg: bool) -> ImageXObject {
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    let (br, bgc, bb) = (bg.r * 255.0, bg.g * 255.0, bg.b * 255.0);
    for px in rgba.pixels() {
        let a = px[3] as f32 / 255.0;
        rgb.push((px[0] as f32 * a + br * (1.0 - a)) as u8);
        rgb.push((px[1] as f32 * a + bgc * (1.0 - a)) as u8);
        rgb.push((px[2] as f32 * a + bb * (1.0 - a)) as u8);
    }
    if jpeg {
        // Re-encode as baseline JPEG (quality 85) and embed with
        // DCTDecode. Fall through to raw RGB if encoding fails or
        // somehow grows the data.
        let mut encoded: Vec<u8> = Vec::new();
        let encoder =
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 85);
        if image::ImageEncoder::write_image(
            encoder,
            &rgb,
            w,
            h,
            image::ExtendedColorType::Rgb8,
        )
        .is_ok()
            && encoded.len() < rgb.len()
        {
            return ImageXObject {
                width: Px(w as usize),
                height: Px(h as usize),
                color_space: ColorSpace::Rgb,
                bits_per_component: ColorBits::Bit8,
                interpolate: true,
                image_data: encoded,
                image_filter: Some(ImageFilter::DCT),
                smask: None,
                clipping_bbox: None,
            };
        }
    }
    ImageXObject {
        width: Px(w as usize),
        height: Px(h as usize),
        color_space: ColorSpace::Rgb,
        bits_per_component: ColorBits::Bit8,
        interpolate: true,
        image_data: rgb,
        image_filter: None,
        smask: None,
        clipping_bbox: None,
    }
}

// ---------------------------------------------------------------------------
// Diagrams: parse -> layout -> SVG -> vector PDF
// ---------------------------------------------------------------------------

/// Render a diagram block to SVG, or `None` when the source does not
/// parse / the kind is not supported. New diagram kinds only need to add
/// an arm here (and a `*_to_svg` in the markdown crate) — the SVG
/// renderer in `pdf_svg` already handles the shared subset.
fn diagram_to_svg(lang: &str, source: &str) -> Option<String> {
    openmd_markdown::diagram::diagram_to_svg(lang, source)
}

/// Draw a ~3.5 mm task checkbox at (`x`, baseline `y`): an outline square,
/// plus a tick when checked.
fn draw_checkbox(layer: &PdfLayerReference, x: f32, y: f32, checked: bool) {
    let s = 3.5f32;
    let bottom = y - 0.5;
    layer.set_outline_color(Color::Rgb(Rgb::new(0.25, 0.25, 0.25, None)));
    layer.set_outline_thickness(0.4);
    let square = Line {
        points: vec![
            (Point::new(Mm(x), Mm(bottom)), false),
            (Point::new(Mm(x + s), Mm(bottom)), false),
            (Point::new(Mm(x + s), Mm(bottom + s)), false),
            (Point::new(Mm(x), Mm(bottom + s)), false),
        ],
        is_closed: true,
    };
    layer.add_line(square);
    if checked {
        let tick = Line {
            points: vec![
                (Point::new(Mm(x + 0.7), Mm(bottom + 1.7)), false),
                (Point::new(Mm(x + 1.5), Mm(bottom + 0.9)), false),
                (Point::new(Mm(x + 2.9), Mm(bottom + 2.6)), false),
            ],
            is_closed: false,
        };
        layer.add_line(tick);
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Render the parsed document to a PDF.
///
/// Layout: A4, 20 mm margins, themed colours, vector diagrams, real TeX
/// layout, styled callouts, embedded images, pagination control.
/// Front matter is consumed as metadata (Title/Author), never printed.
/// Returns an error message on failure.
pub fn export_pdf_doc(
    title: &str,
    parsed: &ParsedDoc,
    out_path: &Path,
    opts: &PdfOptions,
) -> Result<(), String> {
    export_pdf_doc_cancellable(title, parsed, out_path, opts, None, None).map(|_| ())
}

/// Error string returned when a cancellable export is cancelled
/// (the GUI maps it to a localised "cancelled" status).
pub const EXPORT_CANCELLED: &str = "export cancelled";

/// Normalised absolute form of `path` for identity comparisons:
/// canonical when it exists, else canonical parent + file name,
/// else lexical absolutisation. Two spellings of one file
/// (`./a.pdf`, `dir/../a.pdf`, symlinked dir) compare equal.
pub fn normalized_path(path: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(path) {
        return c;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) {
        if let Ok(c) = std::fs::canonicalize(parent) {
            return c.join(name);
        }
    }
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// True when `a` and `b` name the same file (export-over-source
/// guard).
pub fn same_file_path(a: &Path, b: &Path) -> bool {
    normalized_path(a) == normalized_path(b)
}

/// In-process registry of export targets currently being written.
/// A second export (another window, HTML/Pandoc racing a PDF) to
/// the same path is refused instead of interleaving writes.
static EXPORT_TARGETS: std::sync::Mutex<Option<std::collections::HashSet<PathBuf>>> =
    std::sync::Mutex::new(None);

/// RAII claim on an export target path; released on drop.
pub struct ExportTargetGuard {
    key: PathBuf,
}

impl Drop for ExportTargetGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = EXPORT_TARGETS.lock() {
            if let Some(set) = set.as_mut() {
                set.remove(&self.key);
            }
        }
    }
}

/// Claim `path` for an export, or `None` when another export in
/// this process is already writing it.
pub fn try_claim_export_target(path: &Path) -> Option<ExportTargetGuard> {
    let key = normalized_path(path);
    let mut set = EXPORT_TARGETS.lock().ok()?;
    let set = set.get_or_insert_with(Default::default);
    if set.insert(key.clone()) {
        Some(ExportTargetGuard { key })
    } else {
        None
    }
}

/// [`export_pdf_doc`] with a progress callback receiving fractions in
/// `0.0..=1.0` (font load, per-block layout, save/post-process). The
/// GUI runs this on a background thread and shows the percentage in
/// the status bar, so a long export no longer freezes the interface.
#[cfg(test)]
pub fn export_pdf_doc_with_progress(
    title: &str,
    parsed: &ParsedDoc,
    out_path: &Path,
    opts: &PdfOptions,
    progress: Option<&(dyn Fn(f32) + Sync)>,
) -> Result<(), String> {
    export_pdf_doc_cancellable(title, parsed, out_path, opts, progress, None).map(|_| ())
}

/// `export_pdf_doc_with_progress` (test helper) with cooperative
/// cancellation
/// and a warning channel: `Ok(Some(warning))` means the PDF was
/// written but post-processing (links/outline/metadata) failed and
/// the plain printpdf bytes were kept — the caller must surface
/// that instead of reporting unqualified success. The write is
/// atomic (temp file + rename, never truncating an existing PDF)
/// and the target path is claimed for the duration, so a
/// concurrent export to the same path fails fast.
pub fn export_pdf_doc_cancellable(
    title: &str,
    parsed: &ParsedDoc,
    out_path: &Path,
    opts: &PdfOptions,
    progress: Option<&(dyn Fn(f32) + Sync)>,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<Option<String>, String> {
    let cancelled = || {
        cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
    };
    if cancelled() {
        return Err(EXPORT_CANCELLED.to_string());
    }
    let _target_guard = try_claim_export_target(out_path).ok_or_else(|| {
        format!(
            "another export is already writing {}",
            out_path.display()
        )
    })?;
    let report = |f: f32| {
        if let Some(cb) = progress {
            cb(f.clamp(0.0, 1.0));
        }
    };
    report(0.01);
    // Phase timings for performance work: OPENMD_PDF_PROFILE=1
    // prints font-load / layout / save / finalize durations.
    let profile = std::env::var_os("OPENMD_PDF_PROFILE").is_some();
    let t0 = std::time::Instant::now();
    let mut t_phase = t0;
    let mut phase = |name: &str| {
        if profile {
            eprintln!(
                "openmd pdf profile: {name} {:.1}ms (total {:.1}ms)",
                t_phase.elapsed().as_secs_f64() * 1000.0,
                t0.elapsed().as_secs_f64() * 1000.0
            );
        }
        t_phase = std::time::Instant::now();
    };
    WIDTH_CACHE.with(|c| c.borrow_mut().clear());
    // Front matter title wins over the file-name title.
    let doc_title = parsed
        .front_matter
        .title
        .as_deref()
        .unwrap_or(title)
        .to_string();
    let author = parsed.front_matter.author.clone();
    let keywords = if parsed.front_matter.tags.is_empty() {
        None
    } else {
        Some(parsed.front_matter.tags.join(", "))
    };
    let fm_date = parsed.front_matter.date.clone();
    let (doc, page, layer) = PdfDocument::new(&doc_title, Mm(opts.page_w()), Mm(opts.page_h()), "Layer 1");

    let font_source = pick_pdf_font_source(opts.no_system_fonts);
    let needs = scan_face_needs(parsed, &opts.header, &opts.footer, &doc_title);
    // Prefer the embedded subset (1.7 MB, full GB2312) over a
    // ~19 MB system CJK TTC when it covers every character the
    // document needs from the regular face: same family, same
    // advances, but font load + subsetting are far cheaper.
    // Math documents must also cover the common TeX symbols the
    // renderer draws. Anything uncovered keeps the system font
    // (full coverage), so this never loses a glyph.
    let embedded_covers = matches!(font_source, PdfFontSource::System(_)) && {
        let m = pdf_svg::FontMetrics::from_arc(
            std::sync::Arc::from(EMBEDDED_CJK_FONT),
        );
        // Math characters may be covered through the TeX
        // renderer's glyph fallback (tex_to_plain emits ₁/∼/…,
        // which the renderer draws as 1/∽/…); prose may not.
        let math_covered = |c: char| {
            m.has_glyph(c)
                || crate::pdf_tex::pdf_glyph_fallback(c)
                    .is_some_and(|f| f.chars().all(|g| m.has_glyph(g)))
        };
        !m.is_fallback()
            && !needs.math_unknown
            && needs.charset.iter().all(|&c| m.has_glyph(c))
            && needs.math_charset.iter().all(|&c| math_covered(c))
            // Structural glyphs the TeX renderer draws beyond the
            // plain-text form (radical, big operators).
            && (!needs.has_math || "√∑∏∫∮".chars().all(math_covered))
    };
    // Read the font file once; the scrubbed bytes are shared
    // (Arc) between printpdf and the measurement metrics instead
    // of cloning a ~19 MB system TTC.
    let font_bytes: Vec<u8> = if embedded_covers {
        EMBEDDED_CJK_FONT.to_vec()
    } else {
        match &font_source {
            PdfFontSource::System(path) => std::fs::read(path)
                .map_err(|e| format!("cannot open font {}: {}", path.display(), e))?,
            PdfFontSource::Embedded => EMBEDDED_CJK_FONT.to_vec(),
        }
    };
    let t_reg = std::time::Instant::now();
    let regular = load_face(&doc, FaceKind::Regular, font_bytes)
        .ok_or_else(|| "cannot load PDF font".to_string())?;
    if profile {
        eprintln!(
            "openmd pdf profile: face Regular(embedded={embedded_covers}) {:.1}ms",
            t_reg.elapsed().as_secs_f64() * 1000.0
        );
    }
    // Extra faces only when the document needs them (bold /
    // italic / Arabic / Hebrew), so plain documents pay no extra
    // font loading or subsetting. A face that fails to load is
    // not fatal: the fallback chain covers its text.
    let mut slots: HashMap<FaceKind, FaceSlot> = HashMap::new();
    slots.insert(FaceKind::Regular, regular);
    for (kind, needed) in [
        (FaceKind::Bold, needs.bold),
        (FaceKind::Italic, needs.italic),
        (FaceKind::BoldItalic, needs.bold_italic),
        (FaceKind::Arabic, needs.arabic),
        (FaceKind::ArabicBold, needs.arabic_bold),
        (FaceKind::Hebrew, needs.hebrew),
        (FaceKind::HebrewBold, needs.hebrew_bold),
    ] {
        if needed {
            let t_face = std::time::Instant::now();
            if let Some(slot) =
                load_styled_face(&doc, kind, &font_source, opts.no_system_fonts)
            {
                slots.insert(kind, slot);
            }
            if profile {
                eprintln!(
                    "openmd pdf profile: face {kind:?} {:.1}ms",
                    t_face.elapsed().as_secs_f64() * 1000.0
                );
            }
        }
    }
    let fonts = PdfFonts {
        slots,
        missing: std::cell::RefCell::new(std::collections::BTreeSet::new()),
    };
    phase("fonts");
    report(0.05);

    let theme = PdfTheme::from_tokens(&opts.theme, opts.include_styles);
    let anchors = openmd_markdown::heading_anchors(&parsed.headings);
    let anchor_of: HashMap<usize, String> = parsed
        .headings
        .iter()
        .zip(anchors.iter())
        .map(|(h, a)| (h.source_start, a.clone()))
        .collect();
    let toc_entries: Vec<(u8, String, String)> = parsed
        .headings
        .iter()
        .zip(anchors.iter())
        .map(|(h, a)| (h.level, h.text.clone(), a.clone()))
        .collect();
    // Fetch every remote image in parallel up front: N slow
    // images cost ~one timeout total, not N serial timeouts
    // during layout. Failures become placeholders as before.
    let remote_urls = collect_remote_image_urls(
        &parsed.blocks,
        parsed.front_matter.root_url.as_deref(),
        opts.doc_dir.as_deref(),
    );
    let prefetched = if remote_urls.is_empty() {
        HashMap::new()
    } else {
        parallel_fetch_map(&remote_urls, crate::images::remote_image_bytes)
    };
    if cancelled() {
        return Err(EXPORT_CANCELLED.to_string());
    }
    report(0.08);
    let mut w = Writer {
        doc,
        fonts,
        page,
        layer,
        pages: vec![page],
        y: opts.page_h() - opts.margin(),
        theme,
        opts,
        root_url: parsed.front_matter.root_url.clone(),
        page_no: 0,
        links: Vec::new(),
        heading_dests: HashMap::new(),
        outline: Vec::new(),
        anchor_of,
        toc_entries,
        cancel: cancel.clone(),
        prefetched,
    };
    w.paint_page_bg();

    let n = parsed.blocks.len().max(1) as f32;
    for (i, block) in parsed.blocks.iter().enumerate() {
        if cancelled() {
            return Err(EXPORT_CANCELLED.to_string());
        }
        w.draw_block(block, 0.0);
        report(0.08 + 0.82 * (i as f32 + 1.0) / n);
    }
    if cancelled() {
        return Err(EXPORT_CANCELLED.to_string());
    }
    w.draw_footnotes(&parsed.footnotes);
    w.draw_page_furniture(&doc_title);
    phase("layout");
    if cancelled() {
        return Err(EXPORT_CANCELLED.to_string());
    }

    report(0.92);
    let bytes = w.doc.save_to_bytes().map_err(|e| e.to_string())?;
    phase("save+subset");
    report(0.96);
    let (bytes, warning) = finalize_pdf(
        bytes,
        &doc_title,
        author.as_deref(),
        keywords.as_deref(),
        fm_date.as_deref(),
        &w.links,
        &w.heading_dests,
        &w.outline,
        opts.page_h(),
    );
    phase("finalize");
    if cancelled() {
        return Err(EXPORT_CANCELLED.to_string());
    }
    report(0.98);
    crate::app::write_atomic(out_path, &bytes).map_err(|e| e.to_string())?;
    report(1.0);
    // Missing-glyph boxes are a warning, not silent blanks.
    let warning = match (warning, w.fonts.missing_warning()) {
        (Some(a), Some(b)) => Some(format!("{a}; {b}")),
        (Some(a), None) => Some(a),
        (None, b) => b,
    };
    Ok(warning)
}

/// Legalise a bookmark/metadata title: control characters and
/// newlines collapse to single spaces, length is capped, and an
/// all-whitespace title becomes a visible placeholder instead of
/// an empty (invalid-feeling) outline entry.
fn sanitize_pdf_text(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let capped: String = collapsed.chars().take(200).collect();
    if capped.is_empty() {
        "(untitled)".to_string()
    } else {
        capped
    }
}

/// PDF text string: ASCII as-is, otherwise UTF-16BE with BOM (the
/// encoding PDF readers expect for metadata/outline titles).
fn pdf_text_string(s: &str) -> lopdf::Object {
    let s = &sanitize_pdf_text(s);
    if s.is_ascii() {
        lopdf::Object::String(s.as_bytes().to_vec(), lopdf::StringFormat::Literal)
    } else {
        let mut bytes = vec![0xFE, 0xFF];
        for u in s.encode_utf16() {
            bytes.extend_from_slice(&u.to_be_bytes());
        }
        lopdf::Object::String(bytes, lopdf::StringFormat::Hexadecimal)
    }
}

/// Post-process the printpdf output with lopdf (the library printpdf
/// itself writes with): set Info Title/Author, add link annotations
/// (external URI actions + internal heading destinations), build the
/// heading outline (bookmarks), and Flate-compress every stream
/// (image XObjects above all: printpdf 0.7 has no Flate image filter
/// and only compresses streams in release builds). Identical image
/// XObjects (the same picture embedded repeatedly) are deduplicated
/// to one object. On any failure the original bytes are kept and a
/// warning is returned so the caller can say links/outline/metadata
/// may be missing instead of silently claiming full success.
/// `YYYY-MM-DD` (optionally with a time) -> PDF date string
/// `D:YYYYMMDDHHmmSS`, or `None` when not that shape.
fn pdf_date_string(date: &str) -> Option<String> {
    let d = date.trim();
    let bytes = d.as_bytes();
    if bytes.len() < 10
        || !bytes[0..4].iter().all(|b| b.is_ascii_digit())
        || bytes[4] != b'-'
        || !bytes[5..7].iter().all(|b| b.is_ascii_digit())
        || bytes[7] != b'-'
        || !bytes[8..10].iter().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let (y, m, day) = (&d[0..4], &d[5..7], &d[8..10]);
    let (mo, da): (u32, u32) = (m.parse().ok()?, day.parse().ok()?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&da) {
        return None;
    }
    Some(format!("D:{y}{m}{day}000000"))
}

fn finalize_pdf(
    bytes: Vec<u8>,
    title: &str,
    author: Option<&str>,
    keywords: Option<&str>,
    date: Option<&str>,
    links: &[LinkAnnot],
    heading_dests: &HashMap<String, (usize, f32)>,
    outline: &[(u8, String, usize, f32)],
    page_h_mm: f32,
) -> (Vec<u8>, Option<String>) {
    use lopdf::{Dictionary, Object};
    let profile = std::env::var_os("OPENMD_PDF_PROFILE").is_some();
    let t_fin = std::time::Instant::now();
    let mut doc = match lopdf::Document::load_mem(&bytes) {
        Ok(doc) => doc,
        Err(e) => {
            return (
                bytes,
                Some(format!(
                    "PDF post-processing failed ({e}); links, outline and metadata may be missing"
                )),
            );
        }
    };
    let pages: Vec<lopdf::ObjectId> = doc.get_pages().into_values().collect();
    let mm_to_pt = |mm: f32| Object::Real(mm * 72.0 / 25.4);
    let dest = |page: usize, y_mm: f32| -> Option<Object> {
        pages.get(page).map(|id| {
            Object::Array(vec![
                Object::Reference(*id),
                Object::Name(b"XYZ".to_vec()),
                Object::Real(0.0),
                mm_to_pt(y_mm.clamp(0.0, page_h_mm)),
                Object::Null,
            ])
        })
    };

    // -- Info dictionary: Title / Author / Creator -------------------
    let info_id = match doc.trailer.get(b"Info") {
        Ok(Object::Reference(id)) => *id,
        _ => {
            let id = doc.add_object(Dictionary::new());
            doc.trailer.set("Info", Object::Reference(id));
            id
        }
    };
    if let Ok(Object::Dictionary(info)) = doc.get_object_mut(info_id) {
        info.set("Title", pdf_text_string(title));
        if let Some(author) = author {
            info.set("Author", pdf_text_string(author));
        }
        if let Some(keywords) = keywords {
            info.set("Keywords", pdf_text_string(keywords));
        }
        // YAML `date: YYYY-MM-DD` -> PDF CreationDate/ModDate in
        // PDF date format; unparseable dates are skipped, never
        // written raw into the Info dict.
        if let Some(pdf_date) = date.and_then(pdf_date_string) {
            info.set(
                "CreationDate",
                lopdf::Object::String(pdf_date.as_bytes().to_vec(), lopdf::StringFormat::Literal),
            );
            info.set(
                "ModDate",
                lopdf::Object::String(pdf_date.into_bytes(), lopdf::StringFormat::Literal),
            );
        }
        info.set("Creator", pdf_text_string("OpenMD"));
    }

    // -- Link annotations --------------------------------------------
    let mut annots_by_page: HashMap<usize, Vec<Object>> = HashMap::new();
    for link in links {
        let Some(page_id) = pages.get(link.page) else {
            continue;
        };
        let mut annot = Dictionary::new();
        annot.set("Type", Object::Name(b"Annot".to_vec()));
        annot.set("Subtype", Object::Name(b"Link".to_vec()));
        annot.set(
            "Rect",
            Object::Array(vec![
                mm_to_pt(link.rect.0),
                mm_to_pt(link.rect.1),
                mm_to_pt(link.rect.2),
                mm_to_pt(link.rect.3),
            ]),
        );
        annot.set(
            "Border",
            Object::Array(vec![Object::Integer(0), Object::Integer(0), Object::Integer(0)]),
        );
        if let Some(anchor) = link.url.strip_prefix('#') {
            // Internal jump: resolve the (possibly percent-encoded)
            // anchor against the recorded heading destinations.
            let anchor = percent_decode(anchor);
            match heading_dests.get(&anchor).and_then(|(p, y)| dest(*p, *y)) {
                Some(d) => annot.set("Dest", d),
                None => continue, // dead anchor: no annotation
            }
        } else if crate::images::is_http_url(&link.url)
            || link.url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:"))
        {
            let mut action = Dictionary::new();
            action.set("S", Object::Name(b"URI".to_vec()));
            action.set(
                "URI",
                Object::String(
                    link.url.as_bytes().to_vec(),
                    lopdf::StringFormat::Literal,
                ),
            );
            annot.set("A", Object::Dictionary(action));
        } else {
            continue;
        }
        let _ = page_id;
        let id = doc.add_object(annot);
        annots_by_page
            .entry(link.page)
            .or_default()
            .push(Object::Reference(id));
    }
    for (page_no, annots) in annots_by_page {
        let Some(page_id) = pages.get(page_no).copied() else {
            continue;
        };
        if let Ok(Object::Dictionary(page)) = doc.get_object_mut(page_id) {
            match page.get_mut(b"Annots") {
                Ok(Object::Array(existing)) => existing.extend(annots),
                _ => page.set("Annots", Object::Array(annots)),
            }
        }
    }

    // -- Outline (bookmarks) -----------------------------------------
    if !outline.is_empty() {
        // Build the level tree.
        struct Node {
            idx: usize,
            children: Vec<Node>,
        }
        fn build(entries: &[(u8, String, usize, f32)], pos: &mut usize, level: u8) -> Vec<Node> {
            let mut nodes: Vec<Node> = Vec::new();
            while *pos < entries.len() {
                let lvl = entries[*pos].0;
                if lvl < level {
                    break;
                }
                if lvl > level {
                    // Deeper than expected (skipped level): attach to
                    // the previous node if any, else treat as this level.
                    if let Some(last) = nodes.last_mut() {
                        let children = build(entries, pos, lvl);
                        last.children.extend(children);
                        continue;
                    }
                }
                let idx = *pos;
                *pos += 1;
                let children = build(entries, pos, lvl + 1);
                nodes.push(Node { idx, children });
            }
            nodes
        }
        fn count(node: &Node) -> i64 {
            1 + node.children.iter().map(count).sum::<i64>()
        }
        let mut pos = 0usize;
        // Root at level 1 always: a document starting with ## and
        // later reaching # must keep every heading (rooting at the
        // first heading's level dropped the rest).
        let roots = build(outline, &mut pos, 1);
        let total: i64 = roots.iter().map(count).sum();
        let root_id = doc.add_object(Dictionary::new());
        // Create item objects level by level; placeholder ids first so
        // Parent/Prev/Next/First/Last can reference siblings.
        fn emit(
            doc: &mut lopdf::Document,
            nodes: &[Node],
            parent: lopdf::ObjectId,
            outline: &[(u8, String, usize, f32)],
            dest: &dyn Fn(usize, f32) -> Option<Object>,
        ) -> (Option<lopdf::ObjectId>, Option<lopdf::ObjectId>) {
            let ids: Vec<lopdf::ObjectId> =
                nodes.iter().map(|_| doc.add_object(Dictionary::new())).collect();
            for (i, node) in nodes.iter().enumerate() {
                let (_, text, page, y) = &outline[node.idx];
                let (first, last) = if node.children.is_empty() {
                    (None, None)
                } else {
                    emit(doc, &node.children, ids[i], outline, dest)
                };
                let mut item = Dictionary::new();
                item.set("Title", pdf_text_string(text));
                item.set("Parent", Object::Reference(parent));
                if let Some(d) = dest(*page, *y) {
                    item.set("Dest", d);
                }
                if i > 0 {
                    item.set("Prev", Object::Reference(ids[i - 1]));
                }
                if i + 1 < nodes.len() {
                    item.set("Next", Object::Reference(ids[i + 1]));
                }
                if let (Some(first), Some(last)) = (first, last) {
                    item.set("First", Object::Reference(first));
                    item.set("Last", Object::Reference(last));
                    let visible: i64 = node.children.iter().map(count).sum();
                    item.set("Count", Object::Integer(visible));
                }
                if let Ok(obj) = doc.get_object_mut(ids[i]) {
                    *obj = Object::Dictionary(item);
                }
            }
            (ids.first().copied(), ids.last().copied())
        }
        let (first, last) = emit(&mut doc, &roots, root_id, outline, &dest);
        let mut root = Dictionary::new();
        root.set("Type", Object::Name(b"Outlines".to_vec()));
        if let Some(first) = first {
            root.set("First", Object::Reference(first));
        }
        if let Some(last) = last {
            root.set("Last", Object::Reference(last));
        }
        root.set("Count", Object::Integer(total));
        if let Ok(obj) = doc.get_object_mut(root_id) {
            *obj = Object::Dictionary(root);
        }
        if let Ok(catalog) = doc.catalog_mut() {
            catalog.set("Outlines", Object::Reference(root_id));
            catalog.set("PageMode", Object::Name(b"UseOutlines".to_vec()));
        }
    }

    // printpdf writes DCTDecode image streams with
    // `/DecodeParams << /ColorTransform 0 >>` — wrong key name
    // (the spec key is DecodeParms) and wrong value for the JFIF
    // YCbCr data we embed (0 would tell readers to treat YCbCr as
    // RGB, shifting every colour). Rewrite it properly.
    for object in doc.objects.values_mut() {
        let lopdf::Object::Stream(stream) = object else {
            continue;
        };
        let is_dct = match stream.dict.get(b"Filter") {
            Ok(lopdf::Object::Name(name)) => name == b"DCTDecode",
            Ok(lopdf::Object::Array(filters)) => filters
                .iter()
                .any(|f| matches!(f, lopdf::Object::Name(name) if name == b"DCTDecode")),
            _ => false,
        };
        if is_dct {
            stream.dict.remove(b"DecodeParams");
            let mut parms = lopdf::Dictionary::new();
            parms.set("ColorTransform", 1);
            stream.dict.set("DecodeParms", parms);
        }
    }
    if profile {
        eprintln!(
            "openmd pdf profile: finalize load+annot {:.1}ms",
            t_fin.elapsed().as_secs_f64() * 1000.0
        );
    }
    fix_embedded_font_type(&mut doc);
    dedupe_image_xobjects(&mut doc);
    // lopdf's doc.compress() uses Compression::best() on every
    // unfiltered stream — for a 57-page document that was a
    // large slice of export time. Fast compression keeps
    // nearly all of the size win at a fraction of the cost.
    for object in doc.objects.values_mut() {
        let lopdf::Object::Stream(stream) = object else {
            continue;
        };
        if !stream.allows_compression
            || stream.dict.get(b"Filter").is_ok()
            || stream.content.len() < 128
        {
            continue;
        }
        use std::io::Write as _;
        let mut encoder = flate2::write::ZlibEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        );
        if encoder.write_all(&stream.content).is_ok() {
            if let Ok(compressed) = encoder.finish() {
                if compressed.len() + 19 < stream.content.len() {
                    stream.dict.set("Filter", "FlateDecode");
                    stream.set_content(compressed);
                }
            }
        }
    }
    if profile {
        eprintln!(
            "openmd pdf profile: finalize fix+dedupe+compress {:.1}ms",
            t_fin.elapsed().as_secs_f64() * 1000.0
        );
    }
    let mut out = Vec::new();
    match doc.save_to(&mut out) {
        Ok(()) if !out.is_empty() => (out, None),
        Ok(()) => (
            bytes,
            Some(
                "PDF post-processing produced no output; links, outline and metadata may be missing"
                    .to_string(),
            ),
        ),
        Err(e) => (
            bytes,
            Some(format!(
                "PDF post-processing failed ({e}); links, outline and metadata may be missing"
            )),
        ),
    }
}

/// printpdf always declares CIDFontType2 + FontFile2 (TrueType),
/// but our fonts are CFF-flavoured OpenType (OTTO: embedded Noto
/// subset and system Noto CJK alike) — poppler warns "Mismatch
/// between font type and embedded font file". When the embedded
/// stream is OTTO, redeclare it correctly: descendant
/// CIDFontType0, FontFile3 with /Subtype /OpenType (the
/// embedded stream is a full OTTO wrapper, not bare CFF).
fn fix_embedded_font_type(doc: &mut lopdf::Document) {
    use lopdf::Object;
    // Font descriptor -> embedded stream id, when OTTO.
    let mut otf_streams: Vec<lopdf::ObjectId> = Vec::new();
    let ids: Vec<lopdf::ObjectId> = doc.objects.keys().copied().collect();
    for id in &ids {
        let is_descriptor = matches!(doc.get_object(*id),
            Ok(Object::Dictionary(d)) if matches!(d.get(b"Type"), Ok(Object::Name(n)) if n == b"FontDescriptor"));
        if !is_descriptor { continue; }
        let stream_id = match doc.get_object(*id) {
            Ok(Object::Dictionary(d)) => match d.get(b"FontFile2") {
                Ok(Object::Reference(r)) => Some(*r),
                _ => None,
            },
            _ => None,
        };
        let Some(stream_id) = stream_id else { continue };
        let is_otto = match doc.get_object(stream_id) {
            Ok(Object::Stream(stream)) => {
                let content = stream.content.clone();
                // Stream may be Flate-compressed by printpdf in
                // release builds; decompress a copy to sniff.
                let plain = if content.starts_with(b"OTTO") {
                    content
                } else {
                    let mut probe = stream.clone();
                    let _ = probe.decompress();
                    probe.content
                };
                plain.starts_with(b"OTTO")
            }
            _ => false,
        };
        if !is_otto { continue; }
        otf_streams.push(stream_id);
        if let Ok(Object::Dictionary(d)) = doc.get_object_mut(*id) {
            d.remove(b"FontFile2");
            d.set("FontFile3", Object::Reference(stream_id));
        }
    }
    if otf_streams.is_empty() { return; }
    for id in &otf_streams {
        if let Ok(Object::Stream(stream)) = doc.get_object_mut(*id) {
            stream.dict.remove(b"Length1");
            stream.dict.set("Subtype", Object::Name(b"OpenType".to_vec()));
        }
    }
    // Descendant CIDFont dictionaries (inline in DescendantFonts).
    fn fix_dict(d: &mut lopdf::Dictionary) {
        if matches!(d.get(b"Subtype"), Ok(Object::Name(n)) if n == b"CIDFontType2") {
            d.set("Subtype", Object::Name(b"CIDFontType0".to_vec()));
        }
        for v in d.iter_mut().map(|(_, v)| v) { fix_obj(v); }
    }
    fn fix_obj(o: &mut Object) {
        match o {
            Object::Dictionary(d) => fix_dict(d),
            Object::Array(items) => items.iter_mut().for_each(fix_obj),
            Object::Stream(stream) => fix_dict(&mut stream.dict),
            _ => {}
        }
    }
    for obj in doc.objects.values_mut() { fix_obj(obj); }
}

/// Collapse byte-identical image XObjects into the first one:
/// printpdf embeds a fresh copy per placement, so the same photo
/// shown three times cost three times the bytes. References in
/// page resources are repointed at the surviving object.
fn dedupe_image_xobjects(doc: &mut lopdf::Document) {
    use lopdf::Object;
    // (width, height, filter, colorspace, bits, smask, content
    // hash+len) -> first id. Hashing avoids cloning every image's
    // content into `seen` (and the old linear scan compared full
    // contents); exact bytes are still compared on a hash hit.
    let mut seen: Vec<((i64, i64, String, String, i64, Option<lopdf::ObjectId>, u64, usize), lopdf::ObjectId)> = Vec::new();
    let mut remap: HashMap<lopdf::ObjectId, lopdf::ObjectId> = HashMap::new();
    let ids: Vec<lopdf::ObjectId> = doc.objects.keys().copied().collect();
    for id in ids {
        let Some(Object::Stream(stream)) = doc.objects.get(&id) else {
            continue;
        };
        let is_image = matches!(
            stream.dict.get(b"Subtype"),
            Ok(Object::Name(name)) if name == b"Image"
        );
        if !is_image {
            continue;
        }
        let int = |key: &[u8]| {
            stream
                .dict
                .get(key)
                .and_then(|o| o.as_i64())
                .unwrap_or(0)
        };
        let name = |key: &[u8]| {
            stream
                .dict
                .get(key)
                .and_then(|o| o.as_name_str().map(|s| s.to_string()))
                .unwrap_or_default()
        };
        let key = (
            int(b"Width"),
            int(b"Height"),
            name(b"Filter"),
            name(b"ColorSpace"),
            int(b"BitsPerComponent"),
            // Same pixels with a different alpha mask are not the
            // same image.
            stream
                .dict
                .get(b"SMask")
                .ok()
                .and_then(|o| o.as_reference().ok()),
        );
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        stream.content.hash(&mut hasher);
        let key = (
            key.0,
            key.1,
            key.2,
            key.3,
            key.4,
            key.5,
            hasher.finish(),
            stream.content.len(),
        );
        let first = seen
            .iter()
            .find(|(k, first)| {
                *k == key
                    && matches!(
                        doc.objects.get(first),
                        Some(Object::Stream(s2)) if s2.content == stream.content
                    )
            })
            .map(|(_, first)| *first);
        if let Some(first) = first {
            remap.insert(id, first);
        } else {
            seen.push((key, id));
        }
    }
    if remap.is_empty() {
        return;
    }
    fn rewrite(obj: &mut Object, remap: &HashMap<lopdf::ObjectId, lopdf::ObjectId>) {
        match obj {
            Object::Reference(id) => {
                if let Some(first) = remap.get(id) {
                    *id = *first;
                }
            }
            Object::Array(items) => items.iter_mut().for_each(|o| rewrite(o, remap)),
            Object::Dictionary(dict) => {
                dict.iter_mut().for_each(|(_, o)| rewrite(o, remap));
            }
            Object::Stream(stream) => {
                stream.dict.iter_mut().for_each(|(_, o)| rewrite(o, remap));
            }
            _ => {}
        }
    }
    for (id, obj) in doc.objects.iter_mut() {
        if remap.contains_key(id) {
            continue;
        }
        rewrite(obj, &remap);
    }
    for dup in remap.keys() {
        doc.objects.remove(dup);
    }
}

// ---------------------------------------------------------------------------
// PNG export + printing
// ---------------------------------------------------------------------------

/// Command used to print a PDF on `os` ("windows"/"macos"/other).
/// Pure so the platform choice is unit-testable. `None` = no known
/// print command; the caller falls back to opening the PDF.
pub fn print_command_for(path: &Path, os: &str) -> Option<Vec<String>> {
    let p = path.to_string_lossy().to_string();
    match os {
        "windows" => Some(vec![
            "powershell".into(),
            "-NoProfile".into(),
            "-Command".into(),
            format!("Start-Process -FilePath '{}' -Verb Print", p.replace('\'', "''")),
        ]),
        "macos" | "linux" => {
            for cand in ["lp", "lpr"] {
                if std::env::var_os("PATH").is_some_and(|paths| {
                    std::env::split_paths(&paths).any(|d| d.join(cand).is_file())
                }) {
                    return Some(vec![cand.to_string(), p]);
                }
            }
            None
        }
        _ => None,
    }
}

/// Print a PDF file: system print command when available, else open
/// it in the default viewer (where the user prints). Returns a
/// human-readable note on success.
pub fn print_pdf_file(path: &Path) -> Result<String, String> {
    let os = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    if let Some(cmd) = print_command_for(path, os) {
        let status = std::process::Command::new(&cmd[0])
            .args(&cmd[1..])
            .status()
            .map_err(|e| format!("cannot run {}: {e}", cmd[0]))?;
        if status.success() {
            return Ok(format!("Sent to printer: {}", path.display()));
        }
        return Err(format!("print command failed ({status})"));
    }
    // No lp/lpr: open in the default PDF viewer for printing there.
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    std::process::Command::new(opener)
        .arg(path)
        .spawn()
        .map_err(|e| format!("cannot open PDF for printing: {e}"))?;
    Ok(format!("Opened for printing: {}", path.display()))
}

// ---------------------------------------------------------------------------
// PNG export: styled raster rendering
// ---------------------------------------------------------------------------
//
// The PNG exporter used to flatten every block to plain text: inline
// bold/italic/strike/highlight/code/link/sub/sup all rendered as
// body text, formulas as literal TeX source, tables as pipe-joined
// text with no grid, quotes/callouts as bare indentation, and
// H4-H6 at one size — far from the "full raster" the README claims
// and from what HTML/PDF produce. It now collects *styled runs*
// (the same InlineSpan flags PDF/HTML honour), lays them out with
// wrapping, draws faux-bold (double-strike) and faux-italic
// (shear) since only one embedded font weight exists, typesets
// TeX with a small box layout (fractions, roots, scripts, big
// operators with limits, matrices), and draws real table grids
// with column alignment, quote/callout backgrounds and bars, and
// six heading sizes. Remaining degradations are listed in the
// v14 F4 report (no syntax colours in code blocks, single font).

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};

type Rgb8 = [u8; 3];
const PNG_TEXT: Rgb8 = [0x1f, 0x23, 0x28];
const PNG_MUTED: Rgb8 = [0x65, 0x6d, 0x76];
const PNG_LINK: Rgb8 = [0x09, 0x65, 0xd6];
const PNG_BORDER: Rgb8 = [0xd0, 0xd7, 0xde];
const PNG_CODE_BG: Rgb8 = [0xf6, 0xf8, 0xfa];
const PNG_QUOTE_BG: Rgb8 = [0xf6, 0xf8, 0xfa];
const PNG_HIGHLIGHT: Rgb8 = [0xff, 0xff, 0x00];
const PNG_TABLE_HEAD_BG: Rgb8 = [0xf6, 0xf8, 0xfa];
const PNG_TABLE_ZEBRA: Rgb8 = [0xf6, 0xf8, 0xfa];

/// Inline style of one PNG run, from the span flags.
#[derive(Debug, Clone, Default, PartialEq)]
struct PngStyle {
    bold: bool,
    italic: bool,
    strike: bool,
    underline: bool,
    code: bool,
    hl: bool,
    link: bool,
    sub: bool,
    sup: bool,
    color: Option<Rgb8>,
    bg: Option<Rgb8>,
    size_pct: Option<u16>,
}

impl PngStyle {
    fn from_span(span: &InlineSpan) -> Self {
        PngStyle {
            bold: span.bold,
            italic: span.italic,
            strike: span.strike,
            underline: span.underline,
            code: span.code,
            hl: span.hl,
            link: span.link.is_some(),
            sub: span.sub,
            sup: span.sup,
            color: span.color.as_deref().and_then(png_css_color),
            bg: span.bg.as_deref().and_then(png_css_color),
            size_pct: span.size_pct,
        }
    }
    fn fg(&self) -> Rgb8 {
        if let Some(c) = self.color {
            c
        } else if self.link {
            PNG_LINK
        } else {
            PNG_TEXT
        }
    }
}

/// Small CSS colour parser for span colours (`#rgb`, `#rrggbb`,
/// `rgb(r,g,b)`, common names). Unknown colours fall back to the
/// ambient text colour rather than failing the export.
fn png_css_color(spec: &str) -> Option<Rgb8> {
    let s = spec.trim().to_ascii_lowercase();
    if let Some(hex) = s.strip_prefix('#') {
        // The spec is untrusted (a TeX `\color{...}` argument is
        // passed through unvalidated): `#€€` has byte length 6 but
        // slicing it by byte index panics on a char boundary.
        // Only plain ASCII hex digits are a colour; anything else
        // degrades to the ambient colour like an unknown name.
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let v = |a: usize, b: usize| {
            hex.get(a..b).and_then(|p| u8::from_str_radix(p, 16).ok())
        };
        return match hex.len() {
            3 => {
                let d = |i: usize| v(i, i + 1).map(|n| n * 17);
                Some([d(0)?, d(1)?, d(2)?])
            }
            6 | 8 => Some([v(0, 2)?, v(2, 4)?, v(4, 6)?]),
            _ => None,
        };
    }
    if let Some(inner) = s
        .strip_prefix("rgb(")
        .or_else(|| s.strip_prefix("rgba("))
        .and_then(|r| r.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner
            .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 3 {
            let chan = |p: &str| -> Option<u8> {
                // `inf`/`NaN` parse as f32; they are not channels.
                if let Some(pct) = p.strip_suffix('%') {
                    pct.parse::<f32>()
                        .ok()
                        .filter(|n| n.is_finite())
                        .map(|n| (n.clamp(0.0, 100.0) * 2.55) as u8)
                } else {
                    p.parse::<f32>()
                        .ok()
                        .filter(|n| n.is_finite())
                        .map(|n| n.clamp(0.0, 255.0) as u8)
                }
            };
            return Some([chan(parts[0])?, chan(parts[1])?, chan(parts[2])?]);
        }
        return None;
    }
    Some(match s.as_str() {
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        "red" => [0xcc, 0, 0],
        "green" => [0, 0x80, 0],
        "blue" => [0, 0, 0xcc],
        "yellow" => [0xff, 0xeb, 0x00],
        "orange" => [0xe8, 0x6b, 0x00],
        "purple" => [0x82, 0x50, 0xdf],
        "pink" => [0xd6, 0x33, 0x84],
        "brown" => [0x8b, 0x45, 0x13],
        "gray" | "grey" => [0x6e, 0x77, 0x81],
        "cyan" => [0, 0xa3, 0xb8],
        "magenta" => [0xc0, 0, 0xc0],
        _ => return None,
    })
}

fn png_tint(c: Rgb8, t: f32) -> Rgb8 {
    // Mix toward white: t=0 is the colour, t=1 is white.
    let mix = |v: u8| (v as f32 + (255.0 - v as f32) * t) as u8;
    [mix(c[0]), mix(c[1]), mix(c[2])]
}

fn png_accent(kind: CalloutKind) -> Rgb8 {
    png_css_color(kind.accent()).unwrap_or(PNG_LINK)
}

#[derive(Clone)]
enum PngRunKind {
    Text(String),
    /// Inline TeX source (no `$` delimiters).
    Math(String),
    /// Inline raster image (table cells, v19): scaled to the
    /// line/cell width at wrap time, capped height.
    Image(Box<image::DynamicImage>),
}

#[derive(Clone)]
struct PngRun {
    kind: PngRunKind,
    style: PngStyle,
}

impl PngRun {
    fn text(text: &str, style: PngStyle) -> Self {
        PngRun { kind: PngRunKind::Text(text.to_string()), style }
    }
    fn plain(text: &str) -> Self {
        Self::text(text, PngStyle::default())
    }
}

/// Background/bar decoration inherited from an enclosing quote,
/// callout or code block. `fill_x`/`bar_x` are offsets from the
/// page margin; the fill runs to the right margin so consecutive
/// items (including spacers) form one continuous block.
#[derive(Debug, Clone, Default)]
struct PngDeco {
    bg: Option<Rgb8>,
    bar: Option<Rgb8>,
    bar_x: f32,
    bar_w: f32,
    fill_x: f32,
}

enum PngItem {
    Text {
        runs: Vec<PngRun>,
        size: f32,
        indent: f32,
        deco: PngDeco,
        align: Align,
    },
    Table {
        rows: Vec<Vec<Vec<PngRun>>>,
        aligns: Vec<Align>,
        indent: f32,
        deco: PngDeco,
    },
    Math {
        tex: String,
        indent: f32,
        deco: PngDeco,
    },
    Image {
        img: image::DynamicImage,
        indent: f32,
        deco: PngDeco,
        /// Natural display width cap (diagrams): a small diagram
        /// must not be blown up to the full column width.
        max_w: Option<f32>,
    },
    Rule {
        indent: f32,
        deco: PngDeco,
    },
    Spacer {
        h: f32,
        deco: PngDeco,
    },
}

impl PngItem {
    fn deco(&self) -> &PngDeco {
        match self {
            PngItem::Text { deco, .. }
            | PngItem::Table { deco, .. }
            | PngItem::Math { deco, .. }
            | PngItem::Image { deco, .. }
            | PngItem::Rule { deco, .. }
            | PngItem::Spacer { deco, .. } => deco,
        }
    }
    fn spacer(h: f32, deco: &PngDeco) -> Self {
        PngItem::Spacer { h, deco: deco.clone() }
    }
}

/// Load an image span's raster for PNG export (prefetched
/// remote bytes first), or `None` for the placeholder path.
fn png_load_image(
    img: &openmd_markdown::ImageRef,
    doc_dir: Option<&Path>,
    root_url: Option<&str>,
) -> Option<image::DynamicImage> {
    let prefetched_hit = PNG_PREFETCHED.with(|m| {
        let m = m.borrow();
        if m.is_empty() {
            None
        } else {
            Some(load_image_bytes(doc_dir, root_url, &img.url, &m))
        }
    });
    prefetched_hit
        .unwrap_or_else(|| load_image_bytes(doc_dir, root_url, &img.url, &HashMap::new()))
        .ok()
        .and_then(|b| {
            if crate::images::is_svg_bytes(&b) {
                crate::images::rasterize_svg(&b, Some(1000)).and_then(|r| {
                    image::RgbaImage::from_raw(r.width, r.height, r.rgba)
                        .map(image::DynamicImage::ImageRgba8)
                })
            } else {
                crate::images::decode_raster_bytes(&b)
            }
        })
}

/// Spans to runs for table cells: images become inline image
/// runs (v19; previously `[image: alt]` placeholders), falling
/// back to the placeholder when the image cannot load.
fn png_spans_to_runs(
    spans: &[InlineSpan],
    force_bold: bool,
    doc_dir: Option<&Path>,
    root_url: Option<&str>,
) -> Vec<PngRun> {
    let mut runs = Vec::new();
    for span in spans {
        if span.raw_html.is_some() {
            continue;
        }
        let mut style = PngStyle::from_span(span);
        if force_bold {
            style.bold = true;
        }
        if let Some(img) = &span.image {
            match png_load_image(img, doc_dir, root_url) {
                Some(dyn_img) => runs.push(PngRun {
                    kind: PngRunKind::Image(Box::new(dyn_img)),
                    style,
                }),
                None => runs.push(PngRun::text(
                    &format!("[image: {}]", img.alt),
                    PngStyle { italic: true, color: Some(PNG_MUTED), ..style },
                )),
            }
        } else if span.math {
            runs.push(PngRun { kind: PngRunKind::Math(span.text.clone()), style });
        } else if !span.text.is_empty() {
            runs.push(PngRun::text(&span.text, style));
        }
    }
    runs
}

/// Push a block's spans as one styled text item, splitting out
/// raster images (which become their own items, as before).
#[allow(clippy::too_many_arguments)]
fn png_push_spans(
    spans: &[InlineSpan],
    size: f32,
    indent: f32,
    deco: &PngDeco,
    align: Align,
    force_bold: bool,
    prefix: Option<PngRun>,
    doc_dir: Option<&Path>,
    root_url: Option<&str>,
    out: &mut Vec<PngItem>,
) {
    let mut runs: Vec<PngRun> = prefix.into_iter().collect();
    let flush = |runs: &mut Vec<PngRun>, out: &mut Vec<PngItem>| {
        let has_text = runs.iter().any(|r| match &r.kind {
            PngRunKind::Text(t) => !t.trim().is_empty(),
            PngRunKind::Math(_) | PngRunKind::Image(_) => true,
        });
        if has_text {
            out.push(PngItem::Text {
                runs: std::mem::take(runs),
                size,
                indent,
                deco: deco.clone(),
                align,
            });
        } else {
            runs.clear();
        }
    };
    for span in spans {
        if let Some(img) = &span.image {
            flush(&mut runs, out);
            let prefetched_hit = PNG_PREFETCHED.with(|m| {
                let m = m.borrow();
                if m.is_empty() {
                    None
                } else {
                    Some(load_image_bytes(doc_dir, root_url, &img.url, &m))
                }
            });
            match prefetched_hit
                .unwrap_or_else(|| load_image_bytes(doc_dir, root_url, &img.url, &HashMap::new()))
                .ok()
                .and_then(|b| {
                    if crate::images::is_svg_bytes(&b) {
                        crate::images::rasterize_svg(&b, Some(1000)).and_then(|r| {
                            image::RgbaImage::from_raw(r.width, r.height, r.rgba)
                                .map(image::DynamicImage::ImageRgba8)
                        })
                    } else {
                        crate::images::decode_raster_bytes(&b)
                    }
                }) {
                Some(dyn_img) => out.push(PngItem::Image {
                    img: dyn_img,
                    indent,
                    deco: deco.clone(),
                    max_w: img.width.map(|w| w as f32),
                }),
                None => out.push(PngItem::Text {
                    runs: vec![PngRun::text(
                        &format!("[image: {}]", img.alt),
                        PngStyle { italic: true, color: Some(PNG_MUTED), ..Default::default() },
                    )],
                    size,
                    indent,
                    deco: deco.clone(),
                    align,
                }),
            }
        } else if span.raw_html.is_none() {
            let mut style = PngStyle::from_span(span);
            if force_bold {
                style.bold = true;
            }
            if span.math {
                runs.push(PngRun { kind: PngRunKind::Math(span.text.clone()), style });
            } else if !span.text.is_empty() {
                runs.push(PngRun::text(&span.text, style));
            }
        }
    }
    flush(&mut runs, out);
}

/// Syntax-highlight code for PNG export: per-line colored runs
/// (syntect, theme token palette). `None`
/// for unknown/no language, so callers fall back to plain code.
fn png_highlight_code(
    content: &str,
    lang: Option<&str>,
    tokens: &ThemeTokens,
) -> Option<Vec<Vec<PngRun>>> {
    use syntect::easy::HighlightLines;
    let lang = lang?.trim();
    if lang.is_empty() {
        return None;
    }
    let set = crate::render::syntax_set();
    let syntax = set
        .find_syntax_by_token(lang)
        .or_else(|| set.find_syntax_by_extension(lang))?;
    // Same token palette as the preview / HTML export. The
    // PNG page itself is always white, so a dark theme's
    // light-on-dark code palette would be unreadable there;
    // fall back to the Github (light) token palette then.
    let theme = if tokens.dark {
        crate::render::code_theme_for(&github_theme())
    } else {
        crate::render::code_theme_for(tokens)
    };
    let mut hl = HighlightLines::new(syntax, &theme);
    let mut out = Vec::new();
    for line in content.lines() {
        let with_nl = format!("{line}\n");
        let ranges = hl.highlight_line(&with_nl, set).ok()?;
        let mut runs = Vec::new();
        for (style, text) in ranges {
            let text = text.trim_end_matches('\n');
            if text.is_empty() {
                continue;
            }
            let fg = style.foreground;
            runs.push(PngRun::text(
                text,
                PngStyle {
                    code: true,
                    bold: style
                        .font_style
                        .contains(syntect::highlighting::FontStyle::BOLD),
                    italic: style
                        .font_style
                        .contains(syntect::highlighting::FontStyle::ITALIC),
                    color: Some([fg.r, fg.g, fg.b]),
                    ..Default::default()
                },
            ));
        }
        if runs.is_empty() {
            runs.push(PngRun::text(
                " ",
                PngStyle { code: true, ..Default::default() },
            ));
        }
        out.push(runs);
    }
    Some(out)
}

thread_local! {
    /// Remote images prefetched in parallel for the PNG export in
    /// progress (same map PDF export passes explicitly; PNG collect
    /// is deeply recursive, so it rides a thread-local set by
    /// `export_png_doc` and cleared when it returns).
    static PNG_PREFETCHED: std::cell::RefCell<HashMap<String, Option<Vec<u8>>>> =
        std::cell::RefCell::new(HashMap::new());
}

fn png_collect(
    blocks: &[Block],
    parsed: &ParsedDoc,
    doc_dir: Option<&Path>,
    root_url: Option<&str>,
    indent: f32,
    deco: &PngDeco,
    tokens: &ThemeTokens,
    out: &mut Vec<PngItem>,
) {
    for block in blocks {
        match &block.kind {
            BlockKind::Heading(level) => {
                // Six distinct sizes (H4-H6 used to share one).
                let size = match level {
                    1 => 44.0,
                    2 => 36.0,
                    3 => 30.0,
                    4 => 27.0,
                    5 => 24.0,
                    _ => 21.0,
                };
                png_push_spans(
                    &block.spans, size, indent, deco,
                    block.align.unwrap_or(Align::Left), true, None,
                    doc_dir, root_url, out,
                );
                if *level <= 2 {
                    out.push(PngItem::Rule { indent, deco: deco.clone() });
                }
                out.push(PngItem::spacer(10.0, deco));
            }
            BlockKind::Paragraph => {
                png_push_spans(
                    &block.spans, 24.0, indent, deco,
                    block.align.unwrap_or(Align::Left), false, None,
                    doc_dir, root_url, out,
                );
                out.push(PngItem::spacer(12.0, deco));
            }
            BlockKind::BlockQuote => {
                let inner_deco = PngDeco {
                    bg: Some(PNG_QUOTE_BG),
                    bar: Some(PNG_BORDER),
                    bar_x: indent,
                    bar_w: 5.0,
                    fill_x: indent,
                };
                out.push(PngItem::spacer(6.0, &inner_deco));
                if block.children.is_empty() {
                    png_push_spans(
                        &block.spans, 24.0, indent + 24.0, &inner_deco,
                        Align::Left, false, None, doc_dir, root_url, out,
                    );
                } else {
                    png_collect(&block.children, parsed, doc_dir, root_url, indent + 24.0, &inner_deco, tokens, out);
                }
                out.push(PngItem::spacer(6.0, &inner_deco));
                out.push(PngItem::spacer(8.0, deco));
            }
            BlockKind::Callout { kind, title, .. } => {
                let accent = png_accent(*kind);
                let inner_deco = PngDeco {
                    bg: Some(png_tint(accent, 0.92)),
                    bar: Some(accent),
                    bar_x: indent,
                    bar_w: 6.0,
                    fill_x: indent,
                };
                out.push(PngItem::spacer(8.0, &inner_deco));
                let label = title.clone().unwrap_or_else(|| kind.label().to_string());
                out.push(PngItem::Text {
                    runs: vec![PngRun::text(
                        &label,
                        PngStyle { bold: true, color: Some(accent), ..Default::default() },
                    )],
                    size: 24.0,
                    indent: indent + 24.0,
                    deco: inner_deco.clone(),
                    align: Align::Left,
                });
                out.push(PngItem::spacer(4.0, &inner_deco));
                if block.children.is_empty() {
                    png_push_spans(
                        &block.spans, 24.0, indent + 24.0, &inner_deco,
                        Align::Left, false, None, doc_dir, root_url, out,
                    );
                } else {
                    png_collect(&block.children, parsed, doc_dir, root_url, indent + 24.0, &inner_deco, tokens, out);
                }
                out.push(PngItem::spacer(8.0, &inner_deco));
                out.push(PngItem::spacer(8.0, deco));
            }
            BlockKind::List { ordered, start } => {
                for (i, item) in block.items.iter().enumerate() {
                    let (marker, marker_style) = match item.checked {
                        Some(true) => (
                            "☑ ".to_string(),
                            PngStyle { color: Some([0x1a, 0x7f, 0x37]), ..Default::default() },
                        ),
                        Some(false) => (
                            "☐ ".to_string(),
                            PngStyle { color: Some(PNG_MUTED), ..Default::default() },
                        ),
                        None if *ordered => (format!("{}. ", start + i as u64), PngStyle::default()),
                        None => ("• ".to_string(), PngStyle::default()),
                    };
                    png_push_spans(
                        &item.spans, 24.0, indent + 16.0, deco,
                        Align::Left, false,
                        Some(PngRun::text(&marker, marker_style)),
                        doc_dir, root_url, out,
                    );
                    png_collect(&item.children, parsed, doc_dir, root_url, indent + 32.0, deco, tokens, out);
                }
                out.push(PngItem::spacer(12.0, deco));
            }
            BlockKind::CodeBlock { .. } | BlockKind::Diagram { .. } => {
                if let BlockKind::Diagram { lang } = &block.kind {
                    let content = openmd_markdown::code_block_content(block);
                    if let Some(svg) = openmd_markdown::diagram_svg(lang, &content) {
                        // Rasterise at 2x the SVG's natural width for
                        // sharpness, but cap the *display* width at
                        // the natural size: a 168px diagram used to
                        // be blown up to the full column (E10).
                        let natural_w = svg
                            .split("width=\"")
                            .nth(1)
                            .and_then(|r| r.split('"').next())
                            .and_then(|v| v.parse::<f32>().ok());
                        let target = natural_w
                            .map(|w| ((w * 2.0) as u32).clamp(64, 1600))
                            .unwrap_or(1000);
                        if let Some(r) = crate::images::rasterize_svg(svg.as_bytes(), Some(target)) {
                            if let Some(rgba) = image::RgbaImage::from_raw(r.width, r.height, r.rgba) {
                                out.push(PngItem::Image {
                                    img: image::DynamicImage::ImageRgba8(rgba),
                                    indent,
                                    deco: deco.clone(),
                                    max_w: natural_w,
                                });
                                out.push(PngItem::spacer(12.0, deco));
                                continue;
                            }
                        }
                    }
                }
                let code_deco = PngDeco {
                    bg: Some(PNG_CODE_BG),
                    fill_x: indent,
                    ..deco.clone()
                };
                out.push(PngItem::spacer(6.0, &code_deco));
                let content = openmd_markdown::code_block_content(block);
                if content.is_empty() {
                    out.push(PngItem::Text {
                        runs: vec![PngRun::plain("")],
                        size: 20.0,
                        indent: indent + 12.0,
                        deco: code_deco.clone(),
                        align: Align::Left,
                    });
                }
                let lang = match &block.kind {
                    BlockKind::CodeBlock { lang } => lang.as_deref(),
                    _ => None,
                };
                let highlighted = png_highlight_code(&content, lang, tokens);
                for (idx, line) in content.lines().enumerate() {
                    let runs = match highlighted.as_ref().and_then(|h| h.get(idx)) {
                        Some(runs) if !runs.is_empty() => runs.clone(),
                        _ => vec![PngRun::text(
                            if line.is_empty() { " " } else { line },
                            PngStyle { code: true, ..Default::default() },
                        )],
                    };
                    out.push(PngItem::Text {
                        runs,
                        size: 20.0,
                        indent: indent + 12.0,
                        deco: code_deco.clone(),
                        align: Align::Left,
                    });
                }
                out.push(PngItem::spacer(6.0, &code_deco));
                out.push(PngItem::spacer(12.0, deco));
            }
            BlockKind::Table => {
                let rows: Vec<Vec<Vec<PngRun>>> = block
                    .rows
                    .iter()
                    .map(|row| {
                        row.iter()
                            .map(|cell| png_spans_to_runs(cell, false, doc_dir, root_url))
                            .collect()
                    })
                    .collect();
                if !rows.is_empty() {
                    out.push(PngItem::Table {
                        rows,
                        aligns: block.aligns.clone(),
                        indent,
                        deco: deco.clone(),
                    });
                }
                out.push(PngItem::spacer(12.0, deco));
            }
            BlockKind::Hr => {
                out.push(PngItem::Rule { indent, deco: deco.clone() });
                out.push(PngItem::spacer(12.0, deco));
            }
            BlockKind::Toc => {
                for h in &parsed.headings {
                    out.push(PngItem::Text {
                        runs: vec![PngRun::text(
                            &h.text,
                            PngStyle { link: true, ..Default::default() },
                        )],
                        size: 24.0,
                        indent: indent + (h.level.saturating_sub(1)) as f32 * 24.0,
                        deco: deco.clone(),
                        align: Align::Left,
                    });
                }
                out.push(PngItem::spacer(12.0, deco));
            }
            BlockKind::Math { tex } => {
                out.push(PngItem::Math {
                    tex: tex.clone(),
                    indent,
                    deco: deco.clone(),
                });
                out.push(PngItem::spacer(12.0, deco));
            }
            BlockKind::Html => {
                if !block.children.is_empty() {
                    png_collect(&block.children, parsed, doc_dir, root_url, indent, deco, tokens, out);
                } else if !block.spans.is_empty() {
                    png_push_spans(
                        &block.spans, 24.0, indent, deco,
                        block.align.unwrap_or(Align::Left), false, None,
                        doc_dir, root_url, out,
                    );
                }
            }
            BlockKind::DefinitionList => {
                for item in &block.items {
                    png_push_spans(
                        &item.spans, 24.0, indent, deco,
                        Align::Left, true, None, doc_dir, root_url, out,
                    );
                    png_collect(&item.children, parsed, doc_dir, root_url, indent + 32.0, deco, tokens, out);
                }
                out.push(PngItem::spacer(12.0, deco));
            }
            BlockKind::Yaml | BlockKind::FootnoteDef { .. } => {}
        }
    }
}

/// Text as PNG export should draw it: CJK radicals mapped to
/// their ideographs and emoji modifiers dropped — the same
/// treatment PDF text gets (see `pdf_radical_map`), so a radical
/// or emoji does not silently vanish from the PNG.
fn png_display_text(text: &str) -> std::borrow::Cow<'_, str> {
    // Borrowed in the common case (no radical remapping, no emoji
    // modifiers): this runs per token in wrapping and again per
    // run in drawing, and used to allocate both times.
    let mapped = pdf_radical_map(text);
    if !mapped.chars().any(is_emoji_modifier) {
        return mapped;
    }
    std::borrow::Cow::Owned(
        mapped
            .chars()
            .filter(|c| !is_emoji_modifier(*c))
            .collect(),
    )
}

// -- raster primitives -------------------------------------------------------

fn png_fill_rect(canvas: &mut image::RgbaImage, x: f32, y: f32, w: f32, h: f32, color: Rgb8) {
    let (cw, ch) = (canvas.width() as i32, canvas.height() as i32);
    let x0 = (x.floor() as i32).clamp(0, cw);
    let y0 = (y.floor() as i32).clamp(0, ch);
    let x1 = ((x + w).ceil() as i32).clamp(0, cw);
    let y1 = ((y + h).ceil() as i32).clamp(0, ch);
    for py in y0..y1 {
        for px in x0..x1 {
            canvas.put_pixel(px as u32, py as u32, image::Rgba([color[0], color[1], color[2], 255]));
        }
    }
}

fn png_hline(canvas: &mut image::RgbaImage, x: f32, y: f32, w: f32, color: Rgb8) {
    png_fill_rect(canvas, x, y, w, 1.6, color);
}

fn png_vline(canvas: &mut image::RgbaImage, x: f32, y: f32, h: f32, color: Rgb8) {
    png_fill_rect(canvas, x, y, 1.6, h, color);
}

/// Diagonal line (fraction bars are horizontal; this is for
/// `\cancel`, roots and matrix brackets).
///
/// The segment is clipped to the canvas (Liang–Barsky) *before*
/// stepping: geometry comes from untrusted TeX, so an endpoint can
/// be ~1e9 px away (`\cancel{\hspace{100000000em}}`) or even
/// infinite, and stepping over the unclipped length hung the
/// export. After clipping, steps are bounded by the canvas size.
fn png_line(canvas: &mut image::RgbaImage, x0: f32, y0: f32, x1: f32, y1: f32, color: Rgb8) {
    // NaN has no meaningful segment; infinities become far-away
    // endpoints the clipper can still handle in f64.
    let far = |v: f32| -> Option<f64> {
        if v.is_nan() {
            None
        } else if v.is_infinite() {
            Some(if v > 0.0 { 1e12 } else { -1e12 })
        } else {
            Some(v as f64)
        }
    };
    let (Some(x0), Some(y0), Some(x1), Some(y1)) = (far(x0), far(y0), far(x1), far(y1))
    else {
        return;
    };
    // Clip against the canvas plus the stamp size, so a line that
    // only grazes the edge still paints its edge pixels.
    let (xmin, ymin) = (-2.0f64, -2.0f64);
    let (xmax, ymax) = (canvas.width() as f64, canvas.height() as f64);
    let (dx, dy) = (x1 - x0, y1 - y0);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [
        (-dx, x0 - xmin),
        (dx, xmax - x0),
        (-dy, y0 - ymin),
        (dy, ymax - y0),
    ] {
        if p == 0.0 {
            if q < 0.0 {
                return; // parallel to this edge and outside it
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return;
                }
                t0 = t0.max(r);
            } else {
                if r < t0 {
                    return;
                }
                t1 = t1.min(r);
            }
        }
    }
    let (ax, ay) = (x0 + dx * t0, y0 + dy * t0);
    let (bx, by) = (x0 + dx * t1, y0 + dy * t1);
    let steps = ((bx - ax).abs().max((by - ay).abs()).ceil() as i64).max(1);
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        png_fill_rect(
            canvas,
            (ax + (bx - ax) * t) as f32,
            (ay + (by - ay) * t) as f32,
            1.8,
            1.8,
            color,
        );
    }
}

/// Map a character to glyphs the embedded font covers: covered
/// characters pass through, known math symbols use the PDF
/// fallback table, anything else becomes a visible `□`.
fn png_glyph_text<'a>(font: &FontRef, text: &'a str) -> std::borrow::Cow<'a, str> {
    // Borrowed when every char renders as itself (the common
    // case); only missing-glyph substitution allocates.
    let unchanged = text.chars().all(|c| {
        c == ' '
            || font.glyph_id(c).0 != 0
            || (pdf_tex::pdf_glyph_fallback(c).is_none() && is_emoji_char(c))
    });
    if unchanged {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == ' ' || font.glyph_id(c).0 != 0 {
            out.push(c);
        } else if let Some(fallback) = pdf_tex::pdf_glyph_fallback(c) {
            out.push_str(fallback);
        } else if is_emoji_char(c) {
            out.push(c);
        } else {
            out.push('□');
        }
    }
    std::borrow::Cow::Owned(out)
}

fn png_text_width(font: &FontRef, text: &str, size: f32) -> f32 {
    let scaled = font.as_scaled(PxScale::from(size));
    let display = png_display_text(text);
    let text = png_glyph_text(font, &display);
    let mut w = 0.0;
    let mut prev: Option<ab_glyph::GlyphId> = None;
    for c in text.chars() {
        if is_emoji_char(c) {
            w += size;
            prev = None;
            continue;
        }
        let gid = font.glyph_id(c);
        if let Some(p) = prev {
            w += scaled.kern(p, gid);
        }
        w += scaled.h_advance(gid);
        prev = Some(gid);
    }
    w
}

/// Draw one text run at (x, baseline); returns its advance width.
/// Bold is faux (the glyph is struck twice with a sub-pixel
/// offset) and italic is faux (per-scanline shear), since the
/// embedded subset has a single weight/style.
#[allow(clippy::too_many_arguments)]
fn png_draw_text(
    canvas: &mut image::RgbaImage,
    font: &FontRef,
    text: &str,
    x: f32,
    baseline: f32,
    size: f32,
    color: Rgb8,
    bold: bool,
    italic: bool,
) -> f32 {
    let (cw, ch) = (canvas.width(), canvas.height());
    let scaled = font.as_scaled(PxScale::from(size));
    let display = png_display_text(text);
    let text = png_glyph_text(font, &display);
    let mut cx = x;
    let mut prev: Option<ab_glyph::GlyphId> = None;
    for c in text.chars() {
        if is_emoji_char(c) {
            let drawn = emoji_png(c).and_then(|png| {
                image::load_from_memory(&png).ok().map(|img| {
                    let side = (size as u32).max(1);
                    let resized = img
                        .resize_exact(side, side, image::imageops::FilterType::Triangle)
                        .to_rgba8();
                    image::imageops::overlay(
                        canvas,
                        &resized,
                        cx as i64,
                        (baseline - size) as i64,
                    );
                })
            });
            if drawn.is_none() {
                match emoji_dingbat(c) {
                    Some(d) => {
                        png_draw_text(canvas, font, &d.to_string(), cx, baseline, size, color, bold, italic);
                    }
                    None => {
                        // Visible box, never blank.
                        let side = size;
                        png_hline(canvas, cx, baseline - size, side, color);
                        png_hline(canvas, cx, baseline, side, color);
                        png_vline(canvas, cx, baseline - size, side, color);
                        png_vline(canvas, cx + side, baseline - size, side, color);
                    }
                }
            }
            cx += size;
            prev = None;
            continue;
        }
        let gid = font.glyph_id(c);
        if let Some(p) = prev {
            cx += scaled.kern(p, gid);
        }
        let strikes: &[f32] = if bold { &[0.0, (size * 0.045).max(0.7)] } else { &[0.0] };
        for &dx in strikes {
            let glyph = gid.with_scale_and_position(
                PxScale::from(size),
                ab_glyph::point(cx + dx, baseline),
            );
            if let Some(outlined) = font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                outlined.draw(|gx, gy, cov| {
                    let mut px = bounds.min.x as i32 + gx as i32;
                    let py = bounds.min.y as i32 + gy as i32;
                    if italic {
                        px += ((baseline - py as f32) * 0.18) as i32;
                    }
                    if px >= 0 && py >= 0 && (px as u32) < cw && (py as u32) < ch {
                        let bg = *canvas.get_pixel(px as u32, py as u32);
                        let blend = |fg: u8, bgc: u8| {
                            (fg as f32 * cov + bgc as f32 * (1.0 - cov)) as u8
                        };
                        canvas.put_pixel(
                            px as u32,
                            py as u32,
                            image::Rgba([
                                blend(color[0], bg[0]),
                                blend(color[1], bg[1]),
                                blend(color[2], bg[2]),
                                255,
                            ]),
                        );
                    }
                });
            }
        }
        cx += scaled.h_advance(gid);
        prev = Some(gid);
    }
    cx - x
}

// -- TeX box layout for PNG --------------------------------------------------
//
// A raster counterpart of pdf_tex: measure a TexNode tree into
// (width, above-baseline, below-baseline) boxes, then draw it.
// Covers fractions, roots, scripts, big operators with limits,
// matrices/arrays/cases/align/gathered/multline, binomials,
// delimiters, accents, stacks, colour and boxed/colorbox. Unknown
// future nodes fall back to their plain-text rendering.

use openmd_markdown::tex::{CancelKind, MatrixKind, TexDoc, TexNode, TextStyle};

#[derive(Debug, Clone, Copy, Default)]
struct PngTexBox {
    w: f32,
    above: f32,
    below: f32,
}

impl PngTexBox {
    fn height(&self) -> f32 {
        self.above + self.below
    }
}

fn png_tex_measure_nodes(
    font: &FontRef,
    nodes: &[TexNode],
    size: f32,
    display: bool,
) -> PngTexBox {
    let mut out = PngTexBox::default();
    for n in nodes {
        let b = png_tex_measure(font, n, size, display);
        out.w += b.w;
        out.above = out.above.max(b.above);
        out.below = out.below.max(b.below);
    }
    out
}

fn png_tex_text_box(font: &FontRef, text: &str, size: f32) -> PngTexBox {
    PngTexBox {
        w: png_text_width(font, text, size),
        above: size * 0.78,
        below: size * 0.24,
    }
}

/// Grid metrics shared by matrix/array/align/cases/gathered/
/// multline: column widths, row heights and row baselines
/// (offset from the grid top).
struct PngTexGrid {
    col_w: Vec<f32>,
    row_baseline: Vec<f32>,
    cell_boxes: Vec<Vec<PngTexBox>>,
    gap_x: f32,
    w: f32,
    h: f32,
}

fn png_tex_grid(font: &FontRef, rows: &[Vec<TexNode>], size: f32, display: bool) -> PngTexGrid {
    let gap_x = size * 0.9;
    let gap_y = size * 0.45;
    let ncols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let mut col_w = vec![0.0f32; ncols];
    let mut cell_boxes: Vec<Vec<PngTexBox>> = Vec::new();
    for row in rows {
        let mut boxes = Vec::new();
        for (i, cell) in row.iter().enumerate() {
            let b = png_tex_measure(font, cell, size, display);
            col_w[i] = col_w[i].max(b.w);
            boxes.push(b);
        }
        cell_boxes.push(boxes);
    }
    let mut row_baseline = Vec::new();
    let mut y = 0.0;
    for boxes in &cell_boxes {
        let above = boxes.iter().map(|b| b.above).fold(size * 0.78, f32::max);
        let below = boxes.iter().map(|b| b.below).fold(size * 0.24, f32::max);
        row_baseline.push(y + above);
        y += above + below + gap_y;
    }
    let h = if rows.is_empty() { 0.0 } else { y - gap_y };
    let w = col_w.iter().sum::<f32>() + gap_x * ncols.saturating_sub(1) as f32;
    PngTexGrid { col_w, row_baseline, cell_boxes, gap_x, w, h }
}

fn png_tex_grid_box(grid: &PngTexGrid, size: f32) -> PngTexBox {
    // Centre the grid on the math axis (slightly above baseline).
    let axis = size * 0.28;
    PngTexBox {
        w: grid.w,
        above: grid.h / 2.0 + axis,
        below: (grid.h / 2.0 - axis).max(0.0),
    }
}

#[allow(unreachable_patterns)]
fn png_tex_measure(font: &FontRef, node: &TexNode, size: f32, display: bool) -> PngTexBox {
    match node {
        TexNode::Text(s) | TexNode::Symbol(s) | TexNode::OperatorName(s) => {
            png_tex_text_box(font, s, size)
        }
        TexNode::Group(nodes) => png_tex_measure_nodes(font, nodes, size, display),
        TexNode::Sup { base, sup } => {
            let b = png_tex_measure(font, base, size, display);
            let s = png_tex_measure(font, sup, size * 0.7, display);
            PngTexBox {
                w: b.w + s.w,
                above: b.above.max(size * 0.45 + s.above),
                below: b.below,
            }
        }
        TexNode::Sub { base, sub } => {
            let b = png_tex_measure(font, base, size, display);
            let s = png_tex_measure(font, sub, size * 0.7, display);
            PngTexBox {
                w: b.w + s.w,
                above: b.above,
                below: b.below.max(size * 0.25 + s.below),
            }
        }
        TexNode::SupSub { base, sup, sub } => {
            let b = png_tex_measure(font, base, size, display);
            let s = png_tex_measure(font, sup, size * 0.7, display);
            let u = png_tex_measure(font, sub, size * 0.7, display);
            PngTexBox {
                w: b.w + s.w.max(u.w),
                above: b.above.max(size * 0.45 + s.above),
                below: b.below.max(size * 0.25 + u.below),
            }
        }
        TexNode::Frac { num, den, display: dfrac } => {
            let fs = if *dfrac || display { size * 0.9 } else { size * 0.72 };
            let n = png_tex_measure(font, num, fs, display);
            let d = png_tex_measure(font, den, fs, display);
            let gap = size * 0.14;
            PngTexBox {
                w: n.w.max(d.w) + size * 0.3,
                above: gap + n.height(),
                below: gap + d.height(),
            }
        }
        TexNode::Binom { left, right } => {
            let fs = size * 0.85;
            let n = png_tex_measure(font, left, fs, display);
            let d = png_tex_measure(font, right, fs, display);
            let gap = size * 0.12;
            PngTexBox {
                w: n.w.max(d.w) + size * 0.75,
                above: gap + n.height(),
                below: gap + d.height(),
            }
        }
        TexNode::Sqrt { radicand, index } => {
            let r = png_tex_measure(font, radicand, size, display);
            let idx_w = index
                .as_ref()
                .map(|i| png_tex_measure(font, i, size * 0.55, display).w)
                .unwrap_or(0.0);
            PngTexBox {
                w: idx_w + size * 0.62 + r.w + size * 0.12,
                above: r.above + size * 0.22,
                below: r.below,
            }
        }
        TexNode::SumLike { op, lower, upper } => {
            let glyph = op.glyph();
            let op_size = if op.is_word() {
                size
            } else if display {
                size * 1.45
            } else {
                size * 1.15
            };
            let op_box = png_tex_text_box(font, glyph, op_size);
            let lo = lower.as_ref().map(|n| png_tex_measure(font, n, size * 0.68, display));
            let hi = upper.as_ref().map(|n| png_tex_measure(font, n, size * 0.68, display));
            if display && !op.is_integral() {
                let w = op_box
                    .w
                    .max(lo.map(|b| b.w).unwrap_or(0.0))
                    .max(hi.map(|b| b.w).unwrap_or(0.0));
                PngTexBox {
                    w,
                    above: op_box.above
                        + hi.map(|b| b.height() + size * 0.08).unwrap_or(0.0),
                    below: op_box.below
                        + lo.map(|b| b.height() + size * 0.08).unwrap_or(0.0),
                }
            } else {
                let script_w = lo
                    .map(|b| b.w)
                    .unwrap_or(0.0)
                    .max(hi.map(|b| b.w).unwrap_or(0.0));
                PngTexBox {
                    w: op_box.w + script_w,
                    above: op_box
                        .above
                        .max(size * 0.45 + hi.map(|b| b.above).unwrap_or(0.0)),
                    below: op_box
                        .below
                        .max(size * 0.25 + lo.map(|b| b.below).unwrap_or(0.0)),
                }
            }
        }
        TexNode::Matrix { rows, kind } => {
            let grid = png_tex_grid(font, rows, size, display);
            let mut b = png_tex_grid_box(&grid, size);
            if *kind != MatrixKind::Plain {
                b.w += size * 0.85;
            }
            b
        }
        TexNode::Array { rows, .. } => {
            let grid = png_tex_grid(font, rows, size, display);
            png_tex_grid_box(&grid, size)
        }
        TexNode::Cases { rows } => {
            let grid = png_tex_grid(font, rows, size, display);
            let mut b = png_tex_grid_box(&grid, size);
            b.w += size * 0.55;
            b
        }
        TexNode::Align { rows, .. }
        | TexNode::Gathered { rows }
        | TexNode::Multline { rows } => {
            let grid = png_tex_grid(font, rows, size, display);
            png_tex_grid_box(&grid, size)
        }
        TexNode::DisplayStyle { inner, display: d } => {
            png_tex_measure(font, inner, size, *d)
        }
        TexNode::Color { inner, .. }
        | TexNode::Boxed { inner }
        | TexNode::ColorBox { inner, .. }
        | TexNode::Cancel { inner, .. } => {
            let mut b = png_tex_measure(font, inner, size, display);
            if matches!(node, TexNode::Boxed { .. } | TexNode::ColorBox { .. }) {
                b.w += size * 0.35;
                b.above += size * 0.16;
                b.below += size * 0.16;
            }
            b
        }
        TexNode::Label(_) | TexNode::NoTag => PngTexBox::default(),
        TexNode::Delimited { left, inner, right } => {
            let b = png_tex_measure(font, inner, size, display);
            let delim_w = size * 0.42;
            PngTexBox {
                w: b.w
                    + if left.is_some() { delim_w } else { 0.0 }
                    + if right.is_some() { delim_w } else { 0.0 },
                above: b.above.max(size * 0.85),
                below: b.below.max(size * 0.35),
            }
        }
        TexNode::Space(em) => PngTexBox { w: em * size, above: 0.0, below: 0.0 },
        TexNode::Accent { accent, base } => {
            let b = png_tex_measure(font, base, size, display);
            if accent.is_under() {
                PngTexBox { below: b.below + size * 0.34, ..b }
            } else {
                PngTexBox { above: b.above + size * 0.34, ..b }
            }
        }
        TexNode::Style { inner, .. } => png_tex_measure(font, inner, size, display),
        TexNode::Stack { top, base, bottom } => {
            let b = png_tex_measure(font, base, size, display);
            let t = top.as_ref().map(|n| png_tex_measure(font, n, size * 0.68, display));
            let u = bottom.as_ref().map(|n| png_tex_measure(font, n, size * 0.68, display));
            PngTexBox {
                w: b.w
                    .max(t.map(|x| x.w).unwrap_or(0.0))
                    .max(u.map(|x| x.w).unwrap_or(0.0)),
                above: b.above + t.map(|x| x.height() + size * 0.06).unwrap_or(0.0),
                below: b.below + u.map(|x| x.height() + size * 0.06).unwrap_or(0.0),
            }
        }
        TexNode::Sized { inner, scale } => {
            png_tex_measure(font, inner, size * scale, display)
        }
        TexNode::Tag(s) => png_tex_text_box(font, s, size * 0.9),
        _ => {
            let doc = TexDoc { nodes: vec![node.clone()] };
            png_tex_text_box(font, &openmd_markdown::tex::tex_to_plain(&doc), size)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn png_tex_draw_nodes(
    canvas: &mut image::RgbaImage,
    font: &FontRef,
    nodes: &[TexNode],
    x: f32,
    baseline: f32,
    size: f32,
    display: bool,
    color: Rgb8,
) -> f32 {
    let mut cx = x;
    for n in nodes {
        cx += png_tex_draw(canvas, font, n, cx, baseline, size, display, color);
    }
    cx - x
}

/// Draw a grid (matrix/array/align/…) with its top at `top`.
/// `aligns` gives per-column alignment when known.
#[allow(clippy::too_many_arguments)]
fn png_tex_draw_grid(
    canvas: &mut image::RgbaImage,
    font: &FontRef,
    rows: &[Vec<TexNode>],
    x: f32,
    top: f32,
    size: f32,
    display: bool,
    color: Rgb8,
    aligns: Option<&[char]>,
    row_align: Option<&dyn Fn(usize, usize) -> char>,
) {
    let grid = png_tex_grid(font, rows, size, display);
    let mut col_x = Vec::new();
    let mut cx = x;
    for w in &grid.col_w {
        col_x.push(cx);
        cx += w + grid.gap_x;
    }
    for (ri, row) in rows.iter().enumerate() {
        let baseline = top + grid.row_baseline[ri];
        for (ci, cell) in row.iter().enumerate() {
            let cell_w = grid.cell_boxes[ri][ci].w;
            let align = aligns
                .and_then(|a| a.get(ci).copied())
                .or_else(|| row_align.map(|f| f(ri, rows.len())))
                .unwrap_or('c');
            let offset = match align {
                'l' => 0.0,
                'r' => grid.col_w[ci] - cell_w,
                _ => (grid.col_w[ci] - cell_w) / 2.0,
            };
            png_tex_draw(canvas, font, cell, col_x[ci] + offset, baseline, size, display, color);
        }
    }
}

#[allow(clippy::too_many_arguments, unreachable_patterns)]
fn png_tex_draw(
    canvas: &mut image::RgbaImage,
    font: &FontRef,
    node: &TexNode,
    x: f32,
    baseline: f32,
    size: f32,
    display: bool,
    color: Rgb8,
) -> f32 {
    let m = png_tex_measure(font, node, size, display);
    match node {
        TexNode::Text(s) => {
            // Math variables are italic; multi-letter runs and
            // digits stay upright enough with the shear applied
            // only to single letters.
            let italic = s.chars().count() == 1
                && s.chars().next().is_some_and(|c| c.is_alphabetic());
            png_draw_text(canvas, font, s, x, baseline, size, color, false, italic);
        }
        TexNode::Symbol(s) | TexNode::OperatorName(s) => {
            png_draw_text(canvas, font, s, x, baseline, size, color, false, false);
        }
        TexNode::Group(nodes) => {
            png_tex_draw_nodes(canvas, font, nodes, x, baseline, size, display, color);
        }
        TexNode::Sup { base, sup } => {
            let bw = png_tex_draw(canvas, font, base, x, baseline, size, display, color);
            png_tex_draw(canvas, font, sup, x + bw, baseline - size * 0.45, size * 0.7, display, color);
        }
        TexNode::Sub { base, sub } => {
            let bw = png_tex_draw(canvas, font, base, x, baseline, size, display, color);
            png_tex_draw(canvas, font, sub, x + bw, baseline + size * 0.25, size * 0.7, display, color);
        }
        TexNode::SupSub { base, sup, sub } => {
            let bw = png_tex_draw(canvas, font, base, x, baseline, size, display, color);
            png_tex_draw(canvas, font, sup, x + bw, baseline - size * 0.45, size * 0.7, display, color);
            png_tex_draw(canvas, font, sub, x + bw, baseline + size * 0.25, size * 0.7, display, color);
        }
        TexNode::Frac { num, den, display: dfrac } => {
            let fs = if *dfrac || display { size * 0.9 } else { size * 0.72 };
            let n = png_tex_measure(font, num, fs, display);
            let d = png_tex_measure(font, den, fs, display);
            let gap = size * 0.14;
            let bar_y = baseline - size * 0.28;
            png_tex_draw(
                canvas, font, num,
                x + (m.w - n.w) / 2.0,
                bar_y - gap - n.below,
                fs, display, color,
            );
            png_tex_draw(
                canvas, font, den,
                x + (m.w - d.w) / 2.0,
                bar_y + gap + d.above,
                fs, display, color,
            );
            png_hline(canvas, x + size * 0.05, bar_y, m.w - size * 0.1, color);
        }
        TexNode::Binom { left, right } => {
            let fs = size * 0.85;
            let n = png_tex_measure(font, left, fs, display);
            let d = png_tex_measure(font, right, fs, display);
            let gap = size * 0.12;
            let mid_y = baseline - size * 0.28;
            png_tex_draw(canvas, font, left, x + (m.w - n.w) / 2.0, mid_y - gap - n.below, fs, display, color);
            png_tex_draw(canvas, font, right, x + (m.w - d.w) / 2.0, mid_y + gap + d.above, fs, display, color);
            let top = baseline - m.above;
            png_draw_text(canvas, font, "(", x, baseline + size * 0.1, m.height() * 0.92, color, false, false);
            png_draw_text(canvas, font, ")", x + m.w - size * 0.42, baseline + size * 0.1, m.height() * 0.92, color, false, false);
            let _ = top;
        }
        TexNode::Sqrt { radicand, index } => {
            let r = png_tex_measure(font, radicand, size, display);
            let idx_w = index
                .as_ref()
                .map(|i| png_tex_measure(font, i, size * 0.55, display).w)
                .unwrap_or(0.0);
            if let Some(idx) = index {
                png_tex_draw(
                    canvas, font, idx, x,
                    baseline - r.above - size * 0.05,
                    size * 0.55, display, color,
                );
            }
            let sign_x = x + idx_w;
            png_draw_text(canvas, font, "√", sign_x, baseline, size * 1.12, color, false, false);
            let inner_x = sign_x + size * 0.62;
            png_tex_draw(canvas, font, radicand, inner_x, baseline, size, display, color);
            // Vinculum over the radicand.
            png_hline(
                canvas,
                sign_x + size * 0.5,
                baseline - r.above - size * 0.16,
                size * 0.12 + r.w + size * 0.1,
                color,
            );
        }
        TexNode::SumLike { op, lower, upper } => {
            let glyph = op.glyph();
            let op_size = if op.is_word() {
                size
            } else if display {
                size * 1.45
            } else {
                size * 1.15
            };
            let op_box = png_tex_text_box(font, glyph, op_size);
            if display && !op.is_integral() {
                let op_x = x + (m.w - op_box.w) / 2.0;
                png_draw_text(canvas, font, glyph, op_x, baseline, op_size, color, false, false);
                if let Some(hi) = upper {
                    let hb = png_tex_measure(font, hi, size * 0.68, display);
                    png_tex_draw(
                        canvas, font, hi,
                        x + (m.w - hb.w) / 2.0,
                        baseline - op_box.above - size * 0.08 - hb.below,
                        size * 0.68, display, color,
                    );
                }
                if let Some(lo) = lower {
                    let lb = png_tex_measure(font, lo, size * 0.68, display);
                    png_tex_draw(
                        canvas, font, lo,
                        x + (m.w - lb.w) / 2.0,
                        baseline + op_box.below + size * 0.08 + lb.above,
                        size * 0.68, display, color,
                    );
                }
            } else {
                png_draw_text(canvas, font, glyph, x, baseline, op_size, color, false, false);
                if let Some(hi) = upper {
                    png_tex_draw(canvas, font, hi, x + op_box.w, baseline - size * 0.45, size * 0.68, display, color);
                }
                if let Some(lo) = lower {
                    png_tex_draw(canvas, font, lo, x + op_box.w, baseline + size * 0.25, size * 0.68, display, color);
                }
            }
        }
        TexNode::Matrix { rows, kind } => {
            let grid = png_tex_grid(font, rows, size, display);
            let top = baseline - m.above;
            let pad = if *kind == MatrixKind::Plain { 0.0 } else { size * 0.42 };
            png_tex_draw_grid(canvas, font, rows, x + pad, top, size, display, color, None, None);
            match kind {
                MatrixKind::Paren => {
                    png_draw_text(canvas, font, "(", x, baseline + size * 0.15, grid.h * 0.95, color, false, false);
                    png_draw_text(canvas, font, ")", x + m.w - size * 0.42, baseline + size * 0.15, grid.h * 0.95, color, false, false);
                }
                MatrixKind::Bracket => {
                    for bx in [x, x + m.w - size * 0.3] {
                        png_vline(canvas, bx, top, grid.h, color);
                        png_hline(canvas, bx, top, size * 0.3, color);
                        png_hline(canvas, bx, top + grid.h, size * 0.3, color);
                    }
                }
                MatrixKind::VBar => {
                    png_vline(canvas, x + size * 0.1, top, grid.h, color);
                    png_vline(canvas, x + m.w - size * 0.12, top, grid.h, color);
                }
                MatrixKind::Plain => {}
            }
        }
        TexNode::Array { rows, aligns, rules, .. } => {
            let grid = png_tex_grid(font, rows, size, display);
            let top = baseline - m.above;
            png_tex_draw_grid(canvas, font, rows, x, top, size, display, color, Some(aligns), None);
            // Vertical rules from the column spec.
            let mut cx = x;
            for (i, &count) in rules.iter().enumerate() {
                for k in 0..count {
                    png_vline(canvas, cx - size * 0.22 + k as f32 * 4.0, top, grid.h, color);
                }
                if i < grid.col_w.len() {
                    cx += grid.col_w[i] + grid.gap_x;
                }
            }
        }
        TexNode::Cases { rows } => {
            let grid = png_tex_grid(font, rows, size, display);
            let top = baseline - m.above;
            png_draw_text(canvas, font, "{", x, baseline + size * 0.15, grid.h * 0.95, color, false, false);
            png_tex_draw_grid(
                canvas, font, rows, x + size * 0.55, top, size, display, color,
                Some(&['l', 'l', 'l', 'l', 'l', 'l', 'l', 'l']), None,
            );
        }
        TexNode::Align { rows, .. } => {
            let top = baseline - m.above;
            // align: odd columns right, even columns left.
            let aligns: Vec<char> = (0..rows.iter().map(|r| r.len()).max().unwrap_or(0))
                .map(|i| if i % 2 == 0 { 'r' } else { 'l' })
                .collect();
            png_tex_draw_grid(canvas, font, rows, x, top, size, display, color, Some(&aligns), None);
        }
        TexNode::Gathered { rows } => {
            let top = baseline - m.above;
            png_tex_draw_grid(canvas, font, rows, x, top, size, display, color, None, None);
        }
        TexNode::Multline { rows } => {
            let top = baseline - m.above;
            let row_align = |ri: usize, n: usize| -> char {
                if ri == 0 {
                    'l'
                } else if ri + 1 == n {
                    'r'
                } else {
                    'c'
                }
            };
            png_tex_draw_grid(canvas, font, rows, x, top, size, display, color, None, Some(&row_align));
        }
        TexNode::DisplayStyle { inner, display: d } => {
            png_tex_draw(canvas, font, inner, x, baseline, size, *d, color);
        }
        TexNode::Color { color: spec, inner } => {
            let c = png_css_color(spec).unwrap_or(color);
            png_tex_draw(canvas, font, inner, x, baseline, size, display, c);
        }
        TexNode::Boxed { inner } => {
            let top = baseline - m.above;
            png_hline(canvas, x, top, m.w, color);
            png_hline(canvas, x, baseline + m.below, m.w, color);
            png_vline(canvas, x, top, m.height(), color);
            png_vline(canvas, x + m.w, top, m.height(), color);
            png_tex_draw(canvas, font, inner, x + size * 0.18, baseline, size, display, color);
        }
        TexNode::ColorBox { bg, frame, inner } => {
            let top = baseline - m.above;
            if let Some(bg) = png_css_color(bg) {
                png_fill_rect(canvas, x, top, m.w, m.height(), bg);
            }
            if let Some(frame) = frame.as_deref().and_then(png_css_color) {
                png_hline(canvas, x, top, m.w, frame);
                png_hline(canvas, x, baseline + m.below, m.w, frame);
                png_vline(canvas, x, top, m.height(), frame);
                png_vline(canvas, x + m.w, top, m.height(), frame);
            }
            png_tex_draw(canvas, font, inner, x + size * 0.18, baseline, size, display, color);
        }
        TexNode::Cancel { inner, kind } => {
            png_tex_draw(canvas, font, inner, x, baseline, size, display, color);
            let top = baseline - m.above;
            let bottom = baseline + m.below;
            match kind {
                CancelKind::Up => png_line(canvas, x, bottom, x + m.w, top, color),
                CancelKind::Down => png_line(canvas, x, top, x + m.w, bottom, color),
                CancelKind::Cross => {
                    png_line(canvas, x, bottom, x + m.w, top, color);
                    png_line(canvas, x, top, x + m.w, bottom, color);
                }
                CancelKind::Strike => {
                    png_hline(canvas, x, baseline - size * 0.28, m.w, color);
                }
            }
        }
        TexNode::Label(_) | TexNode::NoTag => {}
        TexNode::Delimited { left, inner, right } => {
            let delim_w = size * 0.42;
            let inner_x = x + if left.is_some() { delim_w } else { 0.0 };
            if let Some(c) = left {
                png_draw_text(
                    canvas, font, &c.to_string(), x,
                    baseline + size * 0.12, m.height() * 0.95, color, false, false,
                );
            }
            png_tex_draw(canvas, font, inner, inner_x, baseline, size, display, color);
            if let Some(c) = right {
                png_draw_text(
                    canvas, font, &c.to_string(), x + m.w - delim_w,
                    baseline + size * 0.12, m.height() * 0.95, color, false, false,
                );
            }
        }
        TexNode::Space(_) => {}
        TexNode::Accent { accent, base } => {
            let b = png_tex_measure(font, base, size, display);
            png_tex_draw(canvas, font, base, x, baseline, size, display, color);
            if accent.is_line() {
                let y = if accent.is_under() {
                    baseline + b.below + size * 0.14
                } else {
                    baseline - b.above - size * 0.16
                };
                png_hline(canvas, x, y, b.w, color);
            } else {
                let mark = accent.mark();
                let mw = png_text_width(font, mark, size * 0.8);
                let my = if accent.is_under() {
                    baseline + b.below + size * 0.62
                } else {
                    baseline - b.above - size * 0.08
                };
                png_draw_text(
                    canvas, font, mark,
                    x + (b.w - mw) / 2.0, my, size * 0.8, color, false, false,
                );
            }
        }
        TexNode::Style { style, inner } => {
            // Only weight/slant survive the single embedded font;
            // \mathbb/\mathcal/\mathfrak glyphs already arrive as
            // their Unicode equivalents from the parser.
            match style {
                TextStyle::Bf | TextStyle::BfIt | TextStyle::BfSf => {
                    // Draw twice: once normally (layout), the bold
                    // pass is approximated by re-drawing offset.
                    png_tex_draw(canvas, font, inner, x, baseline, size, display, color);
                    png_tex_draw(canvas, font, inner, x + (size * 0.045).max(0.7), baseline, size, display, color);
                }
                _ => {
                    png_tex_draw(canvas, font, inner, x, baseline, size, display, color);
                }
            }
        }
        TexNode::Stack { top, base, bottom } => {
            let b = png_tex_measure(font, base, size, display);
            png_tex_draw(canvas, font, base, x + (m.w - b.w) / 2.0, baseline, size, display, color);
            if let Some(t) = top {
                let tb = png_tex_measure(font, t, size * 0.68, display);
                png_tex_draw(
                    canvas, font, t,
                    x + (m.w - tb.w) / 2.0,
                    baseline - b.above - size * 0.06 - tb.below,
                    size * 0.68, display, color,
                );
            }
            if let Some(u) = bottom {
                let ub = png_tex_measure(font, u, size * 0.68, display);
                png_tex_draw(
                    canvas, font, u,
                    x + (m.w - ub.w) / 2.0,
                    baseline + b.below + size * 0.06 + ub.above,
                    size * 0.68, display, color,
                );
            }
        }
        TexNode::Sized { inner, scale } => {
            png_tex_draw(canvas, font, inner, x, baseline, size * scale, display, color);
        }
        TexNode::Tag(s) => {
            png_draw_text(canvas, font, s, x, baseline, size * 0.9, color, false, false);
        }
        _ => {
            let doc = TexDoc { nodes: vec![node.clone()] };
            let plain = openmd_markdown::tex::tex_to_plain(&doc);
            png_draw_text(canvas, font, &plain, x, baseline, size, color, false, false);
        }
    }
    m.w
}

// -- styled line layout --------------------------------------------------------

struct PngPiece {
    text: String,
    style: PngStyle,
    /// Effective font size (sub/superscript and size_pct applied).
    size: f32,
    /// Baseline shift: positive moves down (subscript).
    shift: f32,
    width: f32,
    above: f32,
    below: f32,
    math: Option<TexDoc>,
    image: Option<image::DynamicImage>,
    img_h: f32,
}

struct PngLine {
    pieces: Vec<PngPiece>,
    width: f32,
    above: f32,
    below: f32,
}

impl PngLine {
    fn height(&self) -> f32 {
        self.above + self.below
    }
}

fn png_piece_for_text(font: &FontRef, text: &str, style: &PngStyle, base_size: f32) -> PngPiece {
    let mut size = base_size * style.size_pct.unwrap_or(100) as f32 / 100.0;
    let mut shift = 0.0;
    if style.sup {
        size *= 0.72;
        shift = -base_size * 0.38;
    } else if style.sub {
        size *= 0.72;
        shift = base_size * 0.16;
    }
    PngPiece {
        width: png_text_width(font, text, size),
        above: (size - shift).max(0.0),
        below: (base_size * 0.45 + shift).max(base_size * 0.2),
        text: text.to_string(),
        style: style.clone(),
        size,
        shift,
        math: None,
        image: None,
        img_h: 0.0,
    }
}

/// Wrap styled runs into lines of at most `avail` px. Inline math
/// is an atomic piece (shrunk if wider than the line); long words
/// hard-break by character, CJK breaks anywhere.
fn png_wrap_runs(font: &FontRef, runs: &[PngRun], base_size: f32, avail: f32) -> Vec<PngLine> {
    let avail = avail.max(40.0);
    // Tokenise into pieces first.
    let mut pieces: Vec<PngPiece> = Vec::new();
    for run in runs {
        match &run.kind {
            PngRunKind::Math(tex) => {
                match openmd_markdown::tex::parse_tex(tex) {
                    Ok(doc) => {
                        let mut size = base_size;
                        let mut m = png_tex_measure_nodes(font, &doc.nodes, size, false);
                        if m.w > avail {
                            size = (base_size * avail / m.w).max(9.0);
                            m = png_tex_measure_nodes(font, &doc.nodes, size, false);
                        }
                        pieces.push(PngPiece {
                            text: String::new(),
                            style: run.style.clone(),
                            size,
                            shift: 0.0,
                            width: m.w,
                            above: m.above.max(base_size * 0.8),
                            below: m.below.max(base_size * 0.3),
                            math: Some(doc),
                            image: None,
                            img_h: 0.0,
                        });
                    }
                    Err(_) => {
                        // Unparseable TeX: show the source verbatim
                        // in code style instead of dropping it.
                        let mut style = run.style.clone();
                        style.code = true;
                        for tok in wrap_tokens(tex) {
                            pieces.push(png_piece_for_text(font, &tok, &style, base_size));
                        }
                    }
                }
            }
            PngRunKind::Image(img) => {
                let (iw, ih) = (img.width() as f32, img.height() as f32);
                let w = iw.min(avail).min(360.0).max(1.0);
                let h = (ih * w / iw.max(1.0)).min(420.0).max(1.0);
                let w = (iw * h / ih.max(1.0)).min(avail).max(1.0);
                pieces.push(PngPiece {
                    text: String::new(),
                    style: run.style.clone(),
                    size: base_size,
                    shift: 0.0,
                    width: w,
                    above: h,
                    below: base_size * 0.3,
                    math: None,
                    image: Some((**img).clone()),
                    img_h: h,
                });
            }
            PngRunKind::Text(text) => {
                for (i, part) in text.split('\n').enumerate() {
                    if i > 0 {
                        // Hard line break marker (zero width).
                        let mut p = png_piece_for_text(font, "", &run.style, base_size);
                        p.text = "\n".to_string();
                        p.width = 0.0;
                        pieces.push(p);
                    }
                    for tok in wrap_tokens(part) {
                        pieces.push(png_piece_for_text(font, &tok, &run.style, base_size));
                    }
                }
            }
        }
    }
    // Greedy wrap.
    let mut lines: Vec<PngLine> = Vec::new();
    let mut cur: Vec<PngPiece> = Vec::new();
    let mut cur_w = 0.0f32;
    let finish = |cur: &mut Vec<PngPiece>, cur_w: &mut f32, lines: &mut Vec<PngLine>| {
        // Trim trailing spaces for width/alignment purposes.
        while cur.last().is_some_and(|p| p.math.is_none() && p.image.is_none() && p.text.trim().is_empty()) {
            let p = cur.pop().unwrap();
            *cur_w -= p.width;
        }
        let above = cur
            .iter()
            .map(|p| p.above)
            .fold(base_size, f32::max);
        let below = cur
            .iter()
            .map(|p| p.below)
            .fold(base_size * 0.45, f32::max);
        lines.push(PngLine {
            pieces: std::mem::take(cur),
            width: (*cur_w).max(0.0),
            above,
            below,
        });
        *cur_w = 0.0;
    };
    let mut queue: std::collections::VecDeque<PngPiece> = pieces.into();
    while let Some(piece) = queue.pop_front() {
        if piece.text == "\n" && piece.math.is_none() {
            finish(&mut cur, &mut cur_w, &mut lines);
            continue;
        }
        // Skip leading spaces on a fresh line.
        if cur.is_empty() && piece.math.is_none() && piece.text.trim().is_empty() {
            continue;
        }
        if cur_w + piece.width > avail && !cur.is_empty() {
            finish(&mut cur, &mut cur_w, &mut lines);
            if piece.math.is_none() && piece.text.trim().is_empty() {
                continue;
            }
        }
        if piece.width > avail && piece.math.is_none() && piece.image.is_none() && piece.text.chars().count() > 1 {
            // Hard-break an overlong token by characters.
            let chars: Vec<char> = piece.text.chars().collect();
            for (i, c) in chars.iter().enumerate().rev() {
                let _ = i;
                queue.push_front(png_piece_for_text(
                    font,
                    &c.to_string(),
                    &piece.style,
                    base_size,
                ));
            }
            continue;
        }
        cur_w += piece.width;
        cur.push(piece);
    }
    if !cur.is_empty() || lines.is_empty() {
        finish(&mut cur, &mut cur_w, &mut lines);
    }
    lines
}

/// Draw one laid-out line with its top at `y`, starting at `x`.
fn png_draw_line(
    canvas: &mut image::RgbaImage,
    font: &FontRef,
    line: &PngLine,
    x: f32,
    y: f32,
    base_size: f32,
) {
    let baseline = y + line.above;
    let mut cx = x;
    for piece in &line.pieces {
        let style = &piece.style;
        // Backgrounds: highlight, inline code, explicit bg colour.
        let bg = if style.hl {
            Some(PNG_HIGHLIGHT)
        } else if style.code {
            Some(PNG_CODE_BG)
        } else {
            style.bg
        };
        if let Some(bg) = bg {
            if piece.width > 0.0 {
                png_fill_rect(
                    canvas,
                    cx - 2.0,
                    baseline - base_size * 0.92,
                    piece.width + 4.0,
                    base_size * 1.22,
                    bg,
                );
            }
        }
        let color = style.fg();
        if let Some(img) = &piece.image {
            let w = piece.width.round().max(1.0) as u32;
            let h = piece.img_h.round().max(1.0) as u32;
            let scaled = img
                .resize_exact(w, h, image::imageops::FilterType::Triangle)
                .to_rgba8();
            image::imageops::overlay(
                canvas,
                &scaled,
                cx.round() as i64,
                (baseline - piece.img_h).round() as i64,
            );
        } else if let Some(doc) = &piece.math {
            png_tex_draw_nodes(
                canvas, font, &doc.nodes, cx, baseline + piece.shift,
                piece.size, false, color,
            );
        } else if !piece.text.is_empty() {
            png_draw_text(
                canvas, font, &piece.text, cx, baseline + piece.shift,
                piece.size, color, style.bold, style.italic,
            );
        }
        if style.strike && piece.width > 0.0 {
            png_hline(
                canvas, cx,
                baseline + piece.shift - piece.size * 0.32,
                piece.width, color,
            );
        }
        if (style.underline || style.link) && piece.width > 0.0 {
            png_hline(
                canvas, cx,
                baseline + piece.shift + base_size * 0.14,
                piece.width, color,
            );
        }
        cx += piece.width;
    }
}

/// Natural (unwrapped) width of a run sequence, for table columns.
fn png_runs_natural_width(font: &FontRef, runs: &[PngRun], base_size: f32) -> f32 {
    let mut w = 0.0;
    for run in runs {
        match &run.kind {
            PngRunKind::Text(t) => {
                let size = base_size * run.style.size_pct.unwrap_or(100) as f32 / 100.0;
                let size = if run.style.sub || run.style.sup { size * 0.72 } else { size };
                w += png_text_width(font, t, size);
            }
            PngRunKind::Math(tex) => {
                if let Ok(doc) = openmd_markdown::tex::parse_tex(tex) {
                    w += png_tex_measure_nodes(font, &doc.nodes, base_size, false).w;
                } else {
                    w += png_text_width(font, tex, base_size);
                }
            }
            PngRunKind::Image(img) => {
                w += (img.width() as f32).min(360.0);
            }
        }
    }
    w
}

// -- table layout --------------------------------------------------------------

struct PngTableLayout {
    col_w: Vec<f32>,
    /// rows -> cells -> wrapped lines
    cells: Vec<Vec<Vec<PngLine>>>,
    row_h: Vec<f32>,
    total_w: f32,
    total_h: f32,
}

fn png_layout_table(
    font: &FontRef,
    rows: &[Vec<Vec<PngRun>>],
    avail: f32,
) -> PngTableLayout {
    const SIZE: f32 = 22.0;
    const PAD_X: f32 = 14.0;
    const PAD_Y: f32 = 8.0;
    let ncols = rows.iter().map(|r| r.len()).max().unwrap_or(0).max(1);
    let mut col_w = vec![48.0f32; ncols];
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            let natural = png_runs_natural_width(font, cell, SIZE) + PAD_X * 2.0;
            col_w[i] = col_w[i].max(natural.min(avail * 0.55));
        }
    }
    let total: f32 = col_w.iter().sum();
    if total > avail {
        let scale = avail / total;
        for w in &mut col_w {
            *w = (*w * scale).max(36.0);
        }
        // Re-normalise if the minimums overshot.
        let total2: f32 = col_w.iter().sum();
        if total2 > avail {
            let scale = avail / total2;
            for w in &mut col_w {
                *w *= scale;
            }
        }
    }
    let mut cells: Vec<Vec<Vec<PngLine>>> = Vec::new();
    let mut row_h = Vec::new();
    for (ri, row) in rows.iter().enumerate() {
        let mut row_cells = Vec::new();
        let mut h = SIZE * 1.45;
        for i in 0..ncols {
            let empty: Vec<PngRun> = Vec::new();
            let cell = row.get(i).unwrap_or(&empty);
            // Header row is bold.
            let cell_runs: Vec<PngRun> = if ri == 0 {
                cell.iter()
                    .map(|r| {
                        let mut r = r.clone();
                        r.style.bold = true;
                        r
                    })
                    .collect()
            } else {
                cell.clone()
            };
            let lines = png_wrap_runs(font, &cell_runs, SIZE, col_w[i] - PAD_X * 2.0);
            h = h.max(lines.iter().map(|l| l.height()).sum::<f32>());
            row_cells.push(lines);
        }
        row_h.push(h + PAD_Y * 2.0);
        cells.push(row_cells);
    }
    let total_w: f32 = col_w.iter().sum();
    let total_h: f32 = row_h.iter().sum();
    PngTableLayout { col_w, cells, row_h, total_w, total_h }
}

#[allow(clippy::too_many_arguments)]
fn png_draw_table(
    canvas: &mut image::RgbaImage,
    font: &FontRef,
    layout: &PngTableLayout,
    aligns: &[Align],
    x: f32,
    y: f32,
) {
    const SIZE: f32 = 22.0;
    const PAD_X: f32 = 14.0;
    const PAD_Y: f32 = 8.0;
    let mut cy = y;
    for (ri, row) in layout.cells.iter().enumerate() {
        let rh = layout.row_h[ri];
        // Header background + zebra striping.
        if ri == 0 {
            png_fill_rect(canvas, x, cy, layout.total_w, rh, PNG_TABLE_HEAD_BG);
        } else if ri % 2 == 0 {
            png_fill_rect(canvas, x, cy, layout.total_w, rh, PNG_TABLE_ZEBRA);
        }
        let mut cx = x;
        for (ci, lines) in row.iter().enumerate() {
            let cw = layout.col_w[ci];
            let align = aligns.get(ci).copied().unwrap_or(Align::Left);
            let mut ly = cy + PAD_Y;
            for line in lines {
                let offset = match align {
                    Align::Left => PAD_X,
                    Align::Center => (cw - line.width) / 2.0,
                    Align::Right => cw - PAD_X - line.width,
                };
                png_draw_line(canvas, font, line, cx + offset.max(2.0), ly, SIZE);
                ly += line.height();
            }
            cx += cw;
        }
        cy += rh;
    }
    // Grid: outer border, row lines, column lines, and a heavier
    // line under the header.
    png_hline(canvas, x, y, layout.total_w, PNG_BORDER);
    let mut cy = y;
    for (ri, rh) in layout.row_h.iter().enumerate() {
        cy += rh;
        png_hline(canvas, x, cy, layout.total_w, PNG_BORDER);
        if ri == 0 {
            png_hline(canvas, x, cy + 1.6, layout.total_w, PNG_BORDER);
        }
    }
    let mut cx = x;
    png_vline(canvas, cx, y, layout.total_h, PNG_BORDER);
    for cw in &layout.col_w {
        cx += cw;
        png_vline(canvas, cx, y, layout.total_h, PNG_BORDER);
    }
}

// -- the exporter --------------------------------------------------------------

/// Export the document as one long PNG (Typora "Export as PNG"):
/// A4-width at ~150 dpi, white page, embedded CJK font, styled
/// runs, typeset formulas, table grids, quote/callout colours,
/// images and diagrams rasterised inline. Height is capped;
/// overlong documents error instead of producing an unbounded
/// image.
pub fn export_png_doc(
    parsed: &ParsedDoc,
    out_path: &Path,
    doc_dir: Option<&Path>,
    tokens: &ThemeTokens,
) -> Result<(), String> {
    const W: u32 = 1240;
    const MARGIN_PX: f32 = 100.0;
    const MAX_H: u32 = 50_000;
    let font = FontRef::try_from_slice(EMBEDDED_CJK_FONT)
        .map_err(|e| format!("cannot load embedded font: {e}"))?;
    // Parallel remote-image prefetch (was serial: N slow images
    // cost N timeouts). Same collector/fetcher as PDF export.
    let remote_urls = collect_remote_image_urls(
        &parsed.blocks,
        parsed.front_matter.root_url.as_deref(),
        doc_dir,
    );
    if !remote_urls.is_empty() {
        let map = parallel_fetch_map(&remote_urls, crate::images::remote_image_bytes);
        PNG_PREFETCHED.with(|m| *m.borrow_mut() = map);
    }
    let mut items = Vec::new();
    // YAML front matter is metadata, not body content: Typora
    // exports do not print its title/author atop the page
    // (R3 F-21; HTML keeps it in <title>/meta only).
    png_collect(
        &parsed.blocks,
        parsed,
        doc_dir,
        parsed.front_matter.root_url.as_deref(),
        0.0,
        &PngDeco::default(),
        tokens,
        &mut items,
    );
    if !parsed.footnotes.is_empty() {
        items.push(PngItem::Rule { indent: 0.0, deco: PngDeco::default() });
        let mut seen = std::collections::HashSet::new();
        let mut n = 0;
        for f in parsed.footnotes.iter().filter(|f| seen.insert(f.label.clone())) {
            n += 1;
            // png_push_spans splits raster images into their own
            // items (v19: footnote images were placeholders).
            png_push_spans(
                &f.spans,
                20.0,
                0.0,
                &PngDeco::default(),
                Align::Left,
                false,
                Some(PngRun::text(
                    &format!("{n}. "),
                    PngStyle { color: Some(PNG_MUTED), ..Default::default() },
                )),
                doc_dir,
                parsed.front_matter.root_url.as_deref(),
                &mut items,
            );
        }
    }
    PNG_PREFETCHED.with(|m| m.borrow_mut().clear());
    // Layout pass.
    enum LaidKind {
        Lines(Vec<PngLine>),
        Table(PngTableLayout),
        Math { doc: Option<TexDoc>, size: f32, w: f32, above: f32 },
        Image { w: f32, h: f32 },
        Rule,
        Spacer,
    }
    struct Laid {
        item: usize,
        h: f32,
        kind: LaidKind,
    }
    let avail = W as f32 - 2.0 * MARGIN_PX;
    let mut laid: Vec<Laid> = Vec::new();
    let mut total_h = MARGIN_PX;
    for (idx, item) in items.iter().enumerate() {
        let (kind, h) = match item {
            PngItem::Text { runs, size, indent, .. } => {
                let lines = png_wrap_runs(&font, runs, *size, avail - indent);
                let h = lines.iter().map(|l| l.height()).sum::<f32>();
                (LaidKind::Lines(lines), h)
            }
            PngItem::Table { rows, indent, .. } => {
                let layout = png_layout_table(&font, rows, avail - indent);
                let h = layout.total_h;
                (LaidKind::Table(layout), h)
            }
            PngItem::Math { tex, indent, .. } => {
                let mut size = 28.0f32;
                match openmd_markdown::tex::parse_tex(tex) {
                    Ok(doc) => {
                        let mut m = png_tex_measure_nodes(&font, &doc.nodes, size, true);
                        let max_w = avail - indent;
                        if m.w > max_w {
                            size = (size * max_w / m.w).max(11.0);
                            m = png_tex_measure_nodes(&font, &doc.nodes, size, true);
                        }
                        let h = m.height() + 10.0;
                        (
                            LaidKind::Math {
                                doc: Some(doc),
                                size,
                                w: m.w,
                                above: m.above + 5.0,
                            },
                            h,
                        )
                    }
                    Err(_) => {
                        // Unparseable: literal source, code style.
                        let lines = png_wrap_runs(
                            &font,
                            &[PngRun::text(
                                tex,
                                PngStyle { code: true, ..Default::default() },
                            )],
                            22.0,
                            avail - indent,
                        );
                        let h = lines.iter().map(|l| l.height()).sum::<f32>();
                        (LaidKind::Lines(lines), h)
                    }
                }
            }
            PngItem::Image { img, indent, max_w, .. } => {
                let max_display = (avail - indent).min(max_w.unwrap_or(f32::MAX));
                let scale = (max_display / img.width() as f32).min(1.0);
                let w = img.width() as f32 * scale;
                let h = img.height() as f32 * scale + 8.0;
                (LaidKind::Image { w, h: h - 8.0 }, h)
            }
            PngItem::Rule { .. } => (LaidKind::Rule, 16.0),
            PngItem::Spacer { h, .. } => (LaidKind::Spacer, *h),
        };
        total_h += h;
        // Bail as soon as the accumulated height crosses the cap
        // (v15): the check used to run only after laying out the
        // whole document, so a 5 MB export burned ~1.35 s of
        // layout on a failure path that was decided by the first
        // fraction of the items.
        if total_h + MARGIN_PX > MAX_H as f32 {
            return Err(format!(
                "document too long for a single PNG (at least {:.0}px > {MAX_H}px); export PDF instead",
                total_h + MARGIN_PX
            ));
        }
        laid.push(Laid { item: idx, h, kind });
    }
    total_h += MARGIN_PX;
    if total_h > MAX_H as f32 {
        return Err(format!(
            "document too long for a single PNG ({total_h:.0}px > {MAX_H}px); export PDF instead"
        ));
    }
    let height = (total_h.ceil() as u32).max(200);
    let mut canvas = image::RgbaImage::from_pixel(W, height, image::Rgba([255, 255, 255, 255]));
    let mut y = MARGIN_PX;
    for l in &laid {
        let item = &items[l.item];
        // Decoration: quote/callout/code background + left bar.
        let deco = item.deco();
        if let Some(bg) = deco.bg {
            png_fill_rect(
                &mut canvas,
                MARGIN_PX + deco.fill_x,
                y,
                avail - deco.fill_x,
                l.h,
                bg,
            );
        }
        if let Some(bar) = deco.bar {
            png_fill_rect(&mut canvas, MARGIN_PX + deco.bar_x, y, deco.bar_w.max(3.0), l.h, bar);
        }
        match (&l.kind, item) {
            (LaidKind::Lines(lines), PngItem::Text { size, indent, align, .. }) => {
                let mut ly = y;
                for line in lines {
                    let offset = match align {
                        Align::Left => 0.0,
                        Align::Center => ((avail - indent - line.width) / 2.0).max(0.0),
                        Align::Right => (avail - indent - line.width).max(0.0),
                    };
                    png_draw_line(&mut canvas, &font, line, MARGIN_PX + indent + offset, ly, *size);
                    ly += line.height();
                }
            }
            (LaidKind::Lines(lines), PngItem::Math { indent, .. }) => {
                let mut ly = y;
                for line in lines {
                    png_draw_line(&mut canvas, &font, line, MARGIN_PX + indent + 24.0, ly, 22.0);
                    ly += line.height();
                }
            }
            (LaidKind::Table(layout), PngItem::Table { aligns, indent, .. }) => {
                png_draw_table(&mut canvas, &font, layout, aligns, MARGIN_PX + indent, y);
            }
            (
                LaidKind::Math { doc: Some(doc), size, w, above, .. },
                PngItem::Math { indent, .. },
            ) => {
                // Display math is centred in the column.
                let x = MARGIN_PX + indent + ((avail - indent - w) / 2.0).max(0.0);
                png_tex_draw_nodes(
                    &mut canvas, &font, &doc.nodes, x, y + above, *size, true, PNG_TEXT,
                );
            }
            (LaidKind::Image { w, h }, PngItem::Image { img, indent, .. }) => {
                let tw = (*w as u32).max(1);
                let th = (*h as u32).max(1);
                let resized = img
                    .resize_exact(tw, th, image::imageops::FilterType::Triangle)
                    .to_rgba8();
                image::imageops::overlay(
                    &mut canvas,
                    &resized,
                    (MARGIN_PX + indent) as i64,
                    y as i64,
                );
            }
            (LaidKind::Rule, PngItem::Rule { indent, .. }) => {
                png_hline(&mut canvas, MARGIN_PX + indent, y + 8.0, avail - indent, PNG_BORDER);
            }
            _ => {}
        }
        y += l.h;
    }
    let mut bytes: Vec<u8> = Vec::new();
    image::DynamicImage::ImageRgba8(canvas)
        .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
        .map_err(|e| format!("cannot encode PNG: {e}"))?;
    crate::app::write_atomic(out_path, &bytes).map_err(|e| e.to_string())
}


/// Minimal percent-decoding for `#anchor` link destinations.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && (bytes[i + 1] as char).is_ascii_hexdigit()
            && (bytes[i + 2] as char).is_ascii_hexdigit()
        {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("0");
            out.push(u8::from_str_radix(hex, 16).unwrap_or(b'%'));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use printpdf::BuiltinFont;
    use openmd_markdown::Extensions;

    pub(super) fn test_dir() -> PathBuf {
        let dir = std::env::temp_dir().join("openmd-pdf-test");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(super) fn default_opts() -> PdfOptions {
        PdfOptions::default()
    }

    pub(super) fn export(text: &str, name: &str, opts: &PdfOptions) -> PathBuf {
        // Enable every extension: diagrams, callouts and math are only
        // parsed as such with their switches on (Extensions::default()
        // has them all off, which would reduce them to literal code
        // blocks / plain quotes / literal TeX).
        let ext = Extensions {
            inline_math: true,
            subscript: true,
            superscript: true,
            highlight: true,
            diagrams: true,
            callouts: true,
            autolink: true,
            strict: true,
            unicode_punct: false,
            latex_delimiters: true,
            code_block_math: true,
            physics: false,
            legacy_inline_math: false,
        };
        let parsed = openmd_markdown::parse(text, &ext);
        let out = test_dir().join(name);
        let _ = std::fs::remove_file(&out);
        let res = export_pdf_doc("Title", &parsed, &out, opts);
        assert!(res.is_ok(), "{:?}", res.err());
        assert!(out.exists());
        out
    }

    /// Kangxi radicals (U+2F00..U+2FDF) and CJK Radicals Supplement
    /// (U+2E80..U+2EF3) mapped to their CJK Unified Ideograph
    /// equivalents (NFKC). printpdf/allsorts subsetting of the system
    /// Noto CJK font writes a ToUnicode CMap that maps glyphs shared
    /// between a radical and its unified ideograph to the *radical*
    /// codepoint, so `pdftotext` extracts e.g. U+2F00 instead of U+4E00
    /// for 一. The glyphs drawn are correct; only text extraction is
    /// affected, so tests normalize the extracted text with this table
    /// before asserting. (The embedded subset font does not have this
    /// problem: fontTools subsetting dropped the duplicate mappings.)
    const NFKC_RADICALS: &[(u32, u32)] = &[
        (0x2E9F, 0x6BCD), (0x2EF3, 0x9F9F), (0x2F00, 0x4E00), (0x2F01, 0x4E28), (0x2F02, 0x4E36), (0x2F03, 0x4E3F), (0x2F04, 0x4E59), (0x2F05, 0x4E85), (0x2F06, 0x4E8C), (0x2F07, 0x4EA0), (0x2F08, 0x4EBA), (0x2F09, 0x513F), (0x2F0A, 0x5165), (0x2F0B, 0x516B), (0x2F0C, 0x5182), (0x2F0D, 0x5196), (0x2F0E, 0x51AB), (0x2F0F, 0x51E0), (0x2F10, 0x51F5), (0x2F11, 0x5200), (0x2F12, 0x529B), (0x2F13, 0x52F9), (0x2F14, 0x5315), (0x2F15, 0x531A), (0x2F16, 0x5338), (0x2F17, 0x5341), (0x2F18, 0x535C), (0x2F19, 0x5369), (0x2F1A, 0x5382), (0x2F1B, 0x53B6), (0x2F1C, 0x53C8), (0x2F1D, 0x53E3), (0x2F1E, 0x56D7), (0x2F1F, 0x571F), (0x2F20, 0x58EB), (0x2F21, 0x5902), (0x2F22, 0x590A), (0x2F23, 0x5915), (0x2F24, 0x5927), (0x2F25, 0x5973), (0x2F26, 0x5B50), (0x2F27, 0x5B80), (0x2F28, 0x5BF8), (0x2F29, 0x5C0F), (0x2F2A, 0x5C22), (0x2F2B, 0x5C38), (0x2F2C, 0x5C6E), (0x2F2D, 0x5C71), (0x2F2E, 0x5DDB), (0x2F2F, 0x5DE5), (0x2F30, 0x5DF1), (0x2F31, 0x5DFE), (0x2F32, 0x5E72), (0x2F33, 0x5E7A), (0x2F34, 0x5E7F), (0x2F35, 0x5EF4), (0x2F36, 0x5EFE), (0x2F37, 0x5F0B), (0x2F38, 0x5F13), (0x2F39, 0x5F50), (0x2F3A, 0x5F61), (0x2F3B, 0x5F73), (0x2F3C, 0x5FC3), (0x2F3D, 0x6208), (0x2F3E, 0x6236), (0x2F3F, 0x624B), (0x2F40, 0x652F), (0x2F41, 0x6534), (0x2F42, 0x6587), (0x2F43, 0x6597), (0x2F44, 0x65A4), (0x2F45, 0x65B9), (0x2F46, 0x65E0), (0x2F47, 0x65E5), (0x2F48, 0x66F0), (0x2F49, 0x6708), (0x2F4A, 0x6728), (0x2F4B, 0x6B20), (0x2F4C, 0x6B62), (0x2F4D, 0x6B79), (0x2F4E, 0x6BB3), (0x2F4F, 0x6BCB), (0x2F50, 0x6BD4), (0x2F51, 0x6BDB), (0x2F52, 0x6C0F), (0x2F53, 0x6C14), (0x2F54, 0x6C34), (0x2F55, 0x706B), (0x2F56, 0x722A), (0x2F57, 0x7236), (0x2F58, 0x723B), (0x2F59, 0x723F), (0x2F5A, 0x7247), (0x2F5B, 0x7259), (0x2F5C, 0x725B), (0x2F5D, 0x72AC), (0x2F5E, 0x7384), (0x2F5F, 0x7389), (0x2F60, 0x74DC), (0x2F61, 0x74E6), (0x2F62, 0x7518), (0x2F63, 0x751F), (0x2F64, 0x7528), (0x2F65, 0x7530), (0x2F66, 0x758B), (0x2F67, 0x7592), (0x2F68, 0x7676), (0x2F69, 0x767D), (0x2F6A, 0x76AE), (0x2F6B, 0x76BF), (0x2F6C, 0x76EE), (0x2F6D, 0x77DB), (0x2F6E, 0x77E2), (0x2F6F, 0x77F3), (0x2F70, 0x793A), (0x2F71, 0x79B8), (0x2F72, 0x79BE), (0x2F73, 0x7A74), (0x2F74, 0x7ACB), (0x2F75, 0x7AF9), (0x2F76, 0x7C73), (0x2F77, 0x7CF8), (0x2F78, 0x7F36), (0x2F79, 0x7F51), (0x2F7A, 0x7F8A), (0x2F7B, 0x7FBD), (0x2F7C, 0x8001), (0x2F7D, 0x800C), (0x2F7E, 0x8012), (0x2F7F, 0x8033), (0x2F80, 0x807F), (0x2F81, 0x8089), (0x2F82, 0x81E3), (0x2F83, 0x81EA), (0x2F84, 0x81F3), (0x2F85, 0x81FC), (0x2F86, 0x820C), (0x2F87, 0x821B), (0x2F88, 0x821F), (0x2F89, 0x826E), (0x2F8A, 0x8272), (0x2F8B, 0x8278), (0x2F8C, 0x864D), (0x2F8D, 0x866B), (0x2F8E, 0x8840), (0x2F8F, 0x884C), (0x2F90, 0x8863), (0x2F91, 0x897E), (0x2F92, 0x898B), (0x2F93, 0x89D2), (0x2F94, 0x8A00), (0x2F95, 0x8C37), (0x2F96, 0x8C46), (0x2F97, 0x8C55), (0x2F98, 0x8C78), (0x2F99, 0x8C9D), (0x2F9A, 0x8D64), (0x2F9B, 0x8D70), (0x2F9C, 0x8DB3), (0x2F9D, 0x8EAB), (0x2F9E, 0x8ECA), (0x2F9F, 0x8F9B), (0x2FA0, 0x8FB0), (0x2FA1, 0x8FB5), (0x2FA2, 0x9091), (0x2FA3, 0x9149), (0x2FA4, 0x91C6), (0x2FA5, 0x91CC), (0x2FA6, 0x91D1), (0x2FA7, 0x9577), (0x2FA8, 0x9580), (0x2FA9, 0x961C), (0x2FAA, 0x96B6), (0x2FAB, 0x96B9), (0x2FAC, 0x96E8), (0x2FAD, 0x9751), (0x2FAE, 0x975E), (0x2FAF, 0x9762), (0x2FB0, 0x9769), (0x2FB1, 0x97CB), (0x2FB2, 0x97ED), (0x2FB3, 0x97F3), (0x2FB4, 0x9801), (0x2FB5, 0x98A8), (0x2FB6, 0x98DB), (0x2FB7, 0x98DF), (0x2FB8, 0x9996), (0x2FB9, 0x9999), (0x2FBA, 0x99AC), (0x2FBB, 0x9AA8), (0x2FBC, 0x9AD8), (0x2FBD, 0x9ADF), (0x2FBE, 0x9B25), (0x2FBF, 0x9B2F), (0x2FC0, 0x9B32), (0x2FC1, 0x9B3C), (0x2FC2, 0x9B5A), (0x2FC3, 0x9CE5), (0x2FC4, 0x9E75), (0x2FC5, 0x9E7F), (0x2FC6, 0x9EA5), (0x2FC7, 0x9EBB), (0x2FC8, 0x9EC3), (0x2FC9, 0x9ECD), (0x2FCA, 0x9ED1), (0x2FCB, 0x9EF9), (0x2FCC, 0x9EFD), (0x2FCD, 0x9F0E), (0x2FCE, 0x9F13), (0x2FCF, 0x9F20), (0x2FD0, 0x9F3B), (0x2FD1, 0x9F4A), (0x2FD2, 0x9F52), (0x2FD3, 0x9F8D), (0x2FD4, 0x9F9C), (0x2FD5, 0x9FA0),
    ];

    fn normalize_extracted(s: &str) -> String {
        s.chars()
            .map(|c| {
                let cp = c as u32;
                match NFKC_RADICALS.binary_search_by_key(&cp, |&(k, _)| k) {
                    Ok(i) => char::from_u32(NFKC_RADICALS[i].1).unwrap_or(c),
                    Err(_) => c,
                }
            })
            .collect()
    }

    /// Extract text with `pdftotext` when available; `None` when the
    /// tool is missing (tests that need it are skipped then).
    pub(super) fn pdftotext(path: &Path, page: Option<u32>) -> Option<String> {
        let mut cmd = std::process::Command::new("pdftotext");
        cmd.arg("-layout");
        if let Some(p) = page {
            cmd.arg("-f").arg(p.to_string()).arg("-l").arg(p.to_string());
        }
        cmd.arg(path).arg("-");
        let out = cmd.output().ok()?;
        if !out.status.success() {
            return None;
        }
        Some(normalize_extracted(
            &String::from_utf8_lossy(&out.stdout),
        ))
    }

    fn pdfinfo_pages(path: &Path) -> Option<u32> {
        let out = std::process::Command::new("pdfinfo").arg(path).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if let Some(n) = line.strip_prefix("Pages:") {
                return n.trim().parse().ok();
            }
        }
        None
    }

    pub(super) fn pdffonts(path: &Path) -> Option<String> {
        let out = std::process::Command::new("pdffonts").arg(path).output().ok()?;
        if !out.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    }

    #[test]
    fn pdf_font_is_cjk_with_embedded_subset() {
        // Even with system fonts disabled, CJK is available via the
        // embedded subset font.
        assert!(pdf_font_is_cjk());
        assert!(matches!(
            pick_pdf_font_source(true),
            PdfFontSource::Embedded
        ));
    }

    #[test]
    fn pdf_font_pick_prefers_existing_file() {
        // On this dev VM a DejaVu or Noto CJK font exists; in other
        // environments the function may return None, both are fine.
        if let Some(p) = pick_pdf_font() {
            assert!(p.exists());
        }
    }

    #[test]
    fn html_export_uses_library() {
        let parsed = openmd_markdown::parse("# Hi\n\ntext\n", &Extensions::default());
        let html = export_html_doc("T", "# Hi\n\ntext\n", &Extensions::default(), "body{}", &parsed, &github_theme());
        assert!(html.contains("<h1 id=\"hi\">Hi</h1>"));
        assert!(html.contains("body{}"));
    }


    #[test]
    fn html_export_css_follows_typography_settings() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let hash = |css: &str| {
            let mut h = DefaultHasher::new();
            css.hash(&mut h);
            h.finish()
        };
        let tokens = github_theme();
        let base = crate::config::Config::default();
        let css = html_export_css(&tokens, &base);
        assert!(css.contains("font-size: 14px"), "{css}");
        assert!(css.contains("line-height: 1.6"), "{css}");
        assert!(!css.contains("counter(openmd-code-line)"), "line numbers off by default (v18)");
        // Each typography setting changes the exported CSS (hash).
        let mut changed = base.clone();
        changed.font_size = 20.0;
        assert_ne!(hash(&css), hash(&html_export_css(&tokens, &changed)));
        assert!(html_export_css(&tokens, &changed).contains("font-size: 20px"));
        let mut changed = base.clone();
        changed.line_height = 2.0;
        assert!(html_export_css(&tokens, &changed).contains("line-height: 2;"));
        let mut changed = base.clone();
        changed.default_font_family = "serif".to_string();
        assert!(html_export_css(&tokens, &changed).contains("Georgia"));
        let mut changed = base.clone();
        changed.first_line_indent = true;
        assert!(html_export_css(&tokens, &changed).contains("text-indent: 2em"));
        assert!(!css.contains("text-indent"));
        let mut changed = base.clone();
        changed.code_line_numbers = true;
        let with_lines = html_export_css(&tokens, &changed);
        assert!(with_lines.contains("counter(openmd-code-line)"));
        assert_ne!(hash(&css), hash(&with_lines));
        let no_lines = css.clone();

        // Line numbers materialise as per-line spans in the HTML;
        // without the setting the code block is untouched.
        let text = "```rust\nfn a() {}\nfn b() {}\n```\n";
        let opts = openmd_markdown::HtmlExportOptions::default();
        let html = export_html_doc_with_options(
            "T", text, &Extensions::default(), &with_lines, &opts, &github_theme(), true,
        );
        assert_eq!(html.matches("class=\"code-line\"").count(), 2, "{html}");
        let html = export_html_doc_with_options(
            "T", text, &Extensions::default(), &no_lines, &opts, &github_theme(), true,
        );
        assert!(!html.contains("code-line"), "{html}");
    }

    #[test]
    fn code_line_numbers_nest_inside_code_tag() {
        // Structure, not just span count: `<pre><code …>` opens
        // first, then one closed `<span class="code-line">` per
        // line, then `</code></pre>`. (Regression: the first line
        // span used to wrap the `<code …>` tag itself.)
        let html = add_code_line_numbers(
            "<pre><code class=\"language-rust\">fn a() {}\nfn b() {}\n</code></pre>\n",
        );
        assert_eq!(
            html,
            "<pre><code class=\"language-rust\">\
             <span class=\"code-line\">fn a() {}</span>\n\
             <span class=\"code-line\">fn b() {}</span>\n\
             </code></pre>\n"
        );
        // No language attribute, and a highlight span crossing the
        // newline is closed/reopened inside each line span — every
        // opened span is closed exactly once, in order.
        let html = add_code_line_numbers(
            "<pre><code><span style=\"color:#f00\">one\ntwo</span>\n</code></pre>",
        );
        assert_eq!(
            html,
            "<pre><code>\
             <span class=\"code-line\"><span style=\"color:#f00\">one</span></span>\n\
             <span class=\"code-line\"><span style=\"color:#f00\">two</span></span>\n\
             </code></pre>"
        );
        // Highlight span still open at the trailing newline: closed
        // once, not again before `</code>`.
        let html = add_code_line_numbers(
            "<pre><code><span style=\"color:#f00\">one\ntwo\n</code></pre>",
        );
        assert_eq!(
            html,
            "<pre><code>\
             <span class=\"code-line\"><span style=\"color:#f00\">one</span></span>\n\
             <span class=\"code-line\"><span style=\"color:#f00\">two</span></span>\n\
             </code></pre>"
        );
        // Two blocks in one document both get numbered.
        let html = add_code_line_numbers(
            "<pre><code>a\n</code></pre><p>x</p><pre><code class=\"language-go\">b\nc\n</code></pre>",
        );
        assert_eq!(html.matches("class=\"code-line\"").count(), 3, "{html}");
        assert!(
            html.contains("<pre><code><span class=\"code-line\">a</span>\n</code></pre>"),
            "{html}"
        );
        assert!(
            html.contains(
                "<pre><code class=\"language-go\"><span class=\"code-line\">b</span>\n\
                 <span class=\"code-line\">c</span>\n</code></pre>"
            ),
            "{html}"
        );
    }

    #[test]
    fn pdf_tounicode_uses_ideographs_not_radicals() {
        // Raw pdftotext (no NFKC normalization): 一二小日月水火木金土
        // must extract as ideographs, not Kangxi radical codepoints
        // (U+2F00..), with the system CJK font. Skipped when pdftotext
        // or a system CJK font is unavailable.
        let out = export(
            "# 标题\n\n一二小日月水火木金土，人心山川。\n",
            "radicals",
            &default_opts(),
        );
        let raw = std::process::Command::new("pdftotext")
            .arg("-layout")
            .arg(&out)
            .arg("-")
            .output();
        let Ok(raw) = raw else { return };
        if !raw.status.success() {
            return;
        }
        let text = String::from_utf8_lossy(&raw.stdout);
        assert!(
            !text.chars().any(|c| ('\u{2e80}'..='\u{2fd5}').contains(&c)),
            "radical codepoints in extracted text: {:?}",
            text.chars().map(|c| c as u32).collect::<Vec<_>>()
        );
        for ch in "一二小日月水火木金土".chars() {
            assert!(text.contains(ch), "missing {ch} in extracted text: {text:?}");
        }
    }

    #[test]
    fn pdf_export_writes_a_file() {
        let out = export("# Title\n\nHello world.\n\n- one\n- two\n", "out.pdf", &default_opts());
        assert!(std::fs::metadata(&out).unwrap().len() > 100);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn pdf_export_subsets_font_and_renders_tasks() {
        // A CJK-heavy document with nested lists and task items. With font
        // subsetting the output must stay well under 2 MB (v1 produced
        // ~20 MB by embedding the whole Noto CJK TTC).
        let text = "# 中文标题\n\n这是一段中文正文，包含常用汉字和 English words。\n\n- [ ] 待办事项\n- [x] 已完成事项\n  - 嵌套子项一\n  - 嵌套子项二\n- 普通列表项\n\n1. 有序第一项\n2. 有序第二项\n";
        let out = export(text, "subset.pdf", &default_opts());
        let len = std::fs::metadata(&out).unwrap().len();
        assert!(
            len < 2_000_000,
            "PDF is {len} bytes, expected < 2 MB with font subsetting"
        );
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn pdf_export_vector_diagram() {
        // Flowchart + sequence: node labels must be extractable text in
        // the PDF, while the diagram source must NOT appear (it used to
        // be dumped as code lines).
        let text = "# 图表\n\n```mermaid\ngraph TD\n    A[Start] --> B{Decide}\n    B -->|yes| C[Done]\n    B -->|no| D[Retry]\n```\n\n```mermaid\nsequenceDiagram\n    Alice->>Bob: Hello\n    Bob-->>Alice: Hi\n```\n";
        let out = export(text, "diagram.pdf", &default_opts());
        let len = std::fs::metadata(&out).unwrap().len();
        assert!(len > 1000, "diagram PDF suspiciously small: {len}");
        if let Some(t) = pdftotext(&out, None) {
            for label in ["Start", "Decide", "Done", "Retry", "Alice", "Bob", "Hello"] {
                assert!(t.contains(label), "diagram label {label} missing from PDF text:\n{t}");
            }
            assert!(!t.contains("graph TD"), "diagram source leaked into PDF:\n{t}");
            assert!(!t.contains("sequenceDiagram"), "diagram source leaked into PDF:\n{t}");
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn pdf_export_math_renders() {
        // Display math must be laid out (fraction parts as text), not
        // dumped as raw TeX source.
        let text = "# 数学\n\n$$\\frac{a+b}{c} = \\sqrt{x^2 + 1}$$\n\n$$\\sum_{i=1}^{n} i^2$$\n";
        let out = export(text, "math.pdf", &default_opts());
        if let Some(t) = pdftotext(&out, None) {
            assert!(!t.contains("\\frac"), "raw TeX leaked into PDF:\n{t}");
            assert!(!t.contains("\\sqrt"), "raw TeX leaked into PDF:\n{t}");
            assert!(!t.contains("\\sum"), "raw TeX leaked into PDF:\n{t}");
            for part in ["a", "b", "c", "x"] {
                assert!(t.contains(part), "math part {part} missing:\n{t}");
            }
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn pdf_export_callout_styled() {
        let text = "> [!NOTE]\n> 这是一条提示。\n> 第二行。\n\n> [!WARNING]\n> 小心。\n";
        let out = export(text, "callout.pdf", &default_opts());
        if let Some(t) = pdftotext(&out, None) {
            assert!(t.contains("NOTE"), "callout label missing:\n{t}");
            assert!(t.contains("WARNING"), "callout label missing:\n{t}");
            assert!(t.contains("这是一条提示"), "callout body missing:\n{t}");
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn pdf_export_embedded_cjk_fallback() {
        // With system fonts disabled, the embedded subset must still
        // render Chinese: the PDF embeds the subset font (check with
        // `pdffonts`) and stays small.
        let text = "# 中文标题\n\n这是一段中文正文，包含常用汉字。\n\n数学公式：$x^2$。\n";
        let mut opts = default_opts();
        opts.no_system_fonts = true;
        let out = export(text, "embedded-cjk.pdf", &opts);
        let len = std::fs::metadata(&out).unwrap().len();
        assert!(len < 2_000_000, "embedded-CJK PDF is {len} bytes");
        assert!(len > 1000);
        if let Some(fonts) = pdffonts(&out) {
            // printpdf names subset fonts generically ("F0"), not after
            // the source font, so assert on the embedded CID font being
            // present rather than on the name.
            assert!(
                fonts.contains("CID Type 0C") && fonts.contains("yes"),
                "no embedded CID font in PDF:\n{fonts}"
            );
        }
        if let Some(t) = pdftotext(&out, None) {
            assert!(t.contains("中文标题"), "Chinese title missing:\n{t}");
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn pdf_export_image_embedded() {
        // Build a small PNG, reference it from a doc in the same dir,
        // and check the PDF contains an image XObject.
        let dir = test_dir().join("imgdoc");
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("red.png");
        let img = image::RgbImage::from_fn(40, 30, |_x, _y| image::Rgb([200, 30, 30]));
        img.save(&png).unwrap();
        let text = "# 图片\n\n![红色方块](red.png){width=80}\n\n![远程](http://127.0.0.1:9/x.png)\n\n![缺失](nope.png)\n";
        let mut opts = default_opts();
        opts.doc_dir = Some(dir.clone());
        let out = export(text, "image.pdf", &opts);
        let raw = std::fs::read(&out).unwrap();
        let hay = String::from_utf8_lossy(&raw);
        assert!(
            hay.contains("/Subtype/Image"),
            "no image XObject in PDF ({} bytes)",
            raw.len()
        );
        if let Some(t) = pdftotext(&out, None) {
            assert!(t.contains("image:"), "placeholder label missing:\n{t}");
        }
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_file(&png);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn pdf_large_photo_downsampled_and_jpeg_embedded() {
        // 4000x2400 noisy photo: previously embedded near-raw
        // (multi-MB PDF). Now downsampled to the column width and
        // JPEG-encoded (DCTDecode).
        let dir = test_dir().join("bigphoto");
        std::fs::create_dir_all(&dir).unwrap();
        let jpg = dir.join("photo.jpg");
        let img = image::RgbImage::from_fn(4000, 2400, |x, y| {
            // Deterministic pseudo-noise so Flate cannot cheat.
            let n = (x.wrapping_mul(2654435761) ^ y.wrapping_mul(40503)) >> 24;
            image::Rgb([
                ((x / 16) as u8).wrapping_add(n as u8 / 4),
                ((y / 16) as u8).wrapping_add(n as u8 / 4),
                128u8.wrapping_add(n as u8 / 4),
            ])
        });
        image::DynamicImage::ImageRgb8(img)
            .save_with_format(&jpg, image::ImageFormat::Jpeg)
            .unwrap();
        let mut opts = default_opts();
        opts.doc_dir = Some(dir.clone());
        let out = export("# Photo\n\n![photo](photo.jpg)\n", "bigphoto.pdf", &opts);
        let raw = std::fs::read(&out).unwrap();
        let hay = String::from_utf8_lossy(&raw);
        assert!(hay.contains("DCTDecode"), "photo embedded as JPEG");
        assert!(
            hay.contains("/ColorTransform 1"),
            "YCbCr colour transform declared"
        );
        assert!(
            raw.len() < 2_500_000,
            "PDF stays small ({} bytes)",
            raw.len()
        );
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_pagination_heading_not_orphaned() {
        // Fill page 1 to within a few mm of the bottom, then a heading:
        // the heading must move to page 2 instead of sitting alone at
        // the bottom of page 1. The filler is CJK characters, which are
        // exactly 1 em wide in every font (11 pt = 3.88 mm, so 43 fit
        // per 170 mm line) — unlike Latin words, this does not depend on
        // the system font's advances. 41 lines x 5.63 mm, after the
        // first heading (~12.2 mm) and the paragraph's 2 mm gap, leave
        // ~12 mm: the heading fits (10.2 mm) but heading + following
        // line does not (20.2 mm).
        let filler = "字".repeat(43 * 41);
        let text = format!("# 第一页\n\n{}\n\n# 孤悬标题\n\n跟随段落。\n", filler);
        let out = export(&text, "pagination.pdf", &default_opts());
        assert_eq!(pdfinfo_pages(&out).unwrap_or(0), 2, "expected 2 pages");
        if let Some(p1) = pdftotext(&out, Some(1)) {
            assert!(!p1.contains("孤悬标题"), "heading orphaned on page 1:\n{p1}");
        }
        if let Some(p2) = pdftotext(&out, Some(2)) {
            assert!(p2.contains("孤悬标题"), "heading missing from page 2:\n{p2}");
            assert!(p2.contains("跟随段落"), "following paragraph missing from page 2:\n{p2}");
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn pdf_export_dark_theme() {
        let mut opts = default_opts();
        opts.theme = crate::theme::night_theme();
        let out = export("# 夜\n\n正文。\n", "dark.pdf", &opts);
        assert!(std::fs::metadata(&out).unwrap().len() > 100);
        if let Some(t) = pdftotext(&out, None) {
            assert!(t.contains("夜"), "dark-theme PDF text missing:\n{t}");
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn font_metrics_measures_wide_capitals() {
        // Regression test for heading overlap: the flat 0.55 em heuristic
        // measures "OpenMD" at 20 pt as 66 pt, but the real glyphs are
        // ~80 pt wide, so the next piece started 14 pt too early and
        // "OpenMD v6" rendered as overlapping "OpenMDv6".
        let m = pdf_svg::FontMetrics::from_bytes(EMBEDDED_CJK_FONT.to_vec());
        assert!(!m.is_fallback(), "embedded subset font should parse");
        let real = m.width_pt("OpenMD", 20.0);
        let heur = pdf_svg::text_width_pt("OpenMD", 20.0);
        assert!(real > heur, "real {real} should exceed heuristic {heur}");
        assert!(
            (75.0..86.0).contains(&real),
            "OpenMD at 20pt measured {real} pt, expected ~80 pt"
        );
        // CJK stays 1 em, space stays narrow.
        assert!((m.width_pt("中", 20.0) - 20.0).abs() < 0.5);
        assert!(m.width_pt(" ", 20.0) > 3.0 && m.width_pt(" ", 20.0) < 8.0);
    }

    #[test]
    fn plan_segments_breaks_at_page_end() {
        // Pure pagination simulation: lines that do not fit start a new
        // segment.
        let (doc, page, layer) = PdfDocument::new("t", Mm(210.0), Mm(297.0), "L");
        let font = doc.add_builtin_font(BuiltinFont::Helvetica).unwrap();
        let opts = PdfOptions::default();
        let w = Writer {
            doc,
            fonts: PdfFonts {
                slots: HashMap::from([(
                    FaceKind::Regular,
                    FaceSlot {
                        font,
                        metrics: pdf_svg::FontMetrics::fallback(),
                    },
                )]),
                missing: std::cell::RefCell::new(std::collections::BTreeSet::new()),
            },
            page,
            layer,
            pages: vec![page],
            y: 277.0,
            theme: PdfTheme::from_tokens(&github_theme(), true),
            opts: &opts,
            root_url: None,
            page_no: 0,
            links: Vec::new(),
            heading_dests: HashMap::new(),
            outline: Vec::new(),
            anchor_of: HashMap::new(),
            toc_entries: Vec::new(),
            cancel: None,
            prefetched: HashMap::new(),
        };
        let mut lines = Vec::new();
        for _ in 0..60 {
            let mut l = TextLine::default();
            l.height_mm = 5.0;
            lines.push(l);
        }
        let (starts, first_break) = w.plan_segments(&lines);
        assert!(!first_break);
        assert!(starts.len() >= 2, "60 x 5mm lines must span 2 pages: {starts:?}");
        assert_eq!(starts[0], 0);
    }

    #[test]
    fn pdf_export_remote_image_from_cache() {
        // Seed the image disk cache, then export a doc referencing the
        // remote URL: the real image must be embedded, not a placeholder.
        let url = "https://example.invalid/openmd-v7-test.png";
        let cache_path = crate::images::disk_cache_path(url);
        if let Some(parent) = cache_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let img = image::RgbImage::from_fn(24, 18, |_x, _y| image::Rgb([30, 30, 200]));
        img.save_with_format(&cache_path, image::ImageFormat::Png).unwrap();
        let text = format!("# 远程图\n\n![蓝色]({url}){{width=60}}\n");
        let out = export(&text, "remote-image.pdf", &default_opts());
        let raw = std::fs::read(&out).unwrap();
        let hay = String::from_utf8_lossy(&raw);
        assert!(
            hay.contains("/Subtype/Image"),
            "remote image not embedded in PDF ({} bytes)",
            raw.len()
        );
        if let Some(t) = pdftotext(&out, None) {
            assert!(
                !t.contains("remote image unavailable"),
                "placeholder used despite cache:\n{t}"
            );
        }
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_file(&cache_path);
    }
    #[test]
    fn pdf_export_svg_empty_alt_and_spaced_paths() {
        // v11 track C: local SVG, data: SVG, empty-alt PNG and paths
        // with spaces / percent-encoding all embed as images instead
        // of placeholders.
        let dir = test_dir().join("svgdoc");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("badge.svg"),
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"120\" height=\"40\">\
             <rect width=\"120\" height=\"40\" fill=\"#3366cc\"/>\
             <text x=\"60\" y=\"26\" font-size=\"16\" text-anchor=\"middle\" fill=\"white\">SVG</text></svg>",
        )
        .unwrap();
        let img = image::RgbImage::from_fn(40, 30, |_x, _y| image::Rgb([200, 30, 30]));
        img.save(dir.join("my pic (1).png")).unwrap();
        let text = "# 图\n\n![徽章](badge.svg)\n\n![](<my pic (1).png>)\n\n\
                    ![编码](my%20pic%20%281%29.png)\n\n\
                    ![数据](data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20width%3D%2260%22%20height%3D%2230%22%3E%3Crect%20width%3D%2260%22%20height%3D%2230%22%20fill%3D%22green%22%2F%3E%3C%2Fsvg%3E)\n";
        let mut opts = default_opts();
        opts.doc_dir = Some(dir.clone());
        let out = export(text, "svg-images.pdf", &opts);
        let raw = std::fs::read(&out).unwrap();
        let hay = String::from_utf8_lossy(&raw);
        let images = hay.matches("/Subtype/Image").count();
        // 4 placements, 3 unique images (the PNG appears twice and
        // deduplicates to one XObject).
        assert!(images >= 3, "expected >=3 embedded images, got {images}");
        if let Some(t) = pdftotext(&out, None) {
            assert!(
                !t.contains("unreadable") && !t.contains("unavailable"),
                "placeholder leaked into PDF:\n{t}"
            );
        }
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_export_huge_svg_stays_small() {
        // 127-byte 100000x100000 SVG used to embed as a ~50 MB PDF
        // (rasterised at natural size, raw RGB); an 800x600 SVG was
        // 8.3 MB. Probe-only sizing + target raster + Flate must
        // keep both well under 1 MB with the image still embedded.
        let dir = test_dir().join("hugesvg");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("huge.svg"),
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100000\" height=\"100000\">\
             <rect width=\"100000\" height=\"100000\" fill=\"teal\"/></svg>",
        )
        .unwrap();
        std::fs::write(
            dir.join("mid.svg"),
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"800\" height=\"600\">\
             <rect width=\"800\" height=\"600\" fill=\"teal\"/>\
             <circle cx=\"400\" cy=\"300\" r=\"150\" fill=\"red\"/></svg>",
        )
        .unwrap();
        let mut opts = default_opts();
        opts.doc_dir = Some(dir.clone());
        opts.no_system_fonts = true;
        let out = export("# x\n\n![x](huge.svg)\n\n![y](mid.svg)\n", "huge-svg.pdf", &opts);
        let raw = std::fs::read(&out).unwrap();
        assert!(
            raw.len() < 1_000_000,
            "huge/mid SVG PDF is {} bytes",
            raw.len()
        );
        let hay = String::from_utf8_lossy(&raw);
        assert!(hay.contains("/Subtype/Image"), "image XObject missing");
        assert!(hay.contains("FlateDecode"), "image stream not Flate-compressed");
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn pdfinfo(path: &Path) -> Option<String> {
        let out = std::process::Command::new("pdfinfo").arg(path).output().ok()?;
        if !out.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    }

    #[test]
    fn pdf_front_matter_metadata_not_printed() {
        let text = "---\ntitle: 我的标题\nauthor: 张三\n---\n\n# 正文标题\n\n正文内容。\n";
        let out = export(text, "front-matter.pdf", &default_opts());
        if let Some(t) = pdftotext(&out, None) {
            assert!(!t.contains("title:"), "YAML printed in PDF:\n{t}");
            assert!(!t.contains("author:"), "YAML printed in PDF:\n{t}");
            assert!(t.contains("正文内容"), "body missing:\n{t}");
        }
        if let Some(info) = pdfinfo(&out) {
            assert!(info.contains("我的标题"), "PDF Title not from front matter:\n{info}");
            assert!(info.contains("张三"), "PDF Author not from front matter:\n{info}");
        }
        // Front-matter-only document: no YAML page content at all.
        let out = export("---\ntitle: 只有元数据\n---\n", "fm-only.pdf", &default_opts());
        if let Some(t) = pdftotext(&out, None) {
            assert!(!t.contains("title"), "YAML-only doc printed YAML:\n{t}");
        }
    }

    #[test]
    fn pdf_links_outline_and_toc_destinations() {
        let text = "[toc]\n\n# 第一章\n\n[外链](https://example.com/page) 和 [跳到第二章](#第二章)。\n\n## 小节\n\n内容。\n\n# 第二章\n\n[回第一章](#第一章)\n";
        let out = export(text, "links.pdf", &default_opts());
        let doc = lopdf::Document::load(&out).expect("lopdf loads export");
        // Outline exists with all three headings.
        let catalog = doc.catalog().expect("catalog");
        let outlines = catalog
            .get(b"Outlines")
            .expect("catalog has Outlines")
            .as_reference()
            .expect("Outlines is a reference");
        let root = doc
            .get_object(outlines)
            .and_then(|o| o.as_dict())
            .expect("outlines dict");
        let count = root.get(b"Count").and_then(|o| o.as_i64()).unwrap_or(0);
        assert_eq!(count, 3, "outline count");
        // Link annotations: one URI action, internal Dest annotations
        // for the toc entries + the two in-text anchor links.
        let mut uri_links = 0;
        let mut dest_links = 0;
        for page_id in doc.get_pages().into_values() {
            let page = doc.get_object(page_id).and_then(|o| o.as_dict()).unwrap();
            let Ok(annots) = page.get(b"Annots").and_then(|o| o.as_array()) else {
                continue;
            };
            for annot in annots {
                let dict = annot
                    .as_reference()
                    .and_then(|id| doc.get_object(id))
                    .and_then(|o| o.as_dict())
                    .expect("annot dict");
                assert_eq!(
                    dict.get(b"Subtype").and_then(|o| o.as_name_str()).unwrap_or(""),
                    "Link"
                );
                if let Ok(action) = dict.get(b"A").and_then(|o| o.as_dict()) {
                    let uri = action
                        .get(b"URI")
                        .and_then(|o| o.as_str())
                        .map(|b| String::from_utf8_lossy(b).into_owned())
                        .unwrap_or_default();
                    assert_eq!(uri, "https://example.com/page");
                    uri_links += 1;
                }
                if dict.get(b"Dest").is_ok() {
                    dest_links += 1;
                }
            }
        }
        assert_eq!(uri_links, 1, "external link annotation");
        assert!(dest_links >= 5, "toc(3)+anchor(2) dest links, got {dest_links}");
    }

    #[test]
    fn pdf_nested_blocks_not_lost() {
        let text = "> 引用文字\n>\n> ```rust\n> let quoted = 1;\n> ```\n\n> [!NOTE]\n> | 甲 | 乙 |\n> |---|---|\n> | 丙 | 丁 |\n\n- 列表项\n\n  ```\n  list code line\n  ```\n\n- 另一项\n\n  | x | y |\n  |---|---|\n  | 戊 | 己 |\n\n> ```mermaid\n> graph TD\n>     A[起点] --> B[终点]\n> ```\n\n> [!WARNING]\n> 外层警告\n>\n> > [!NOTE]\n> > 内层提示文字\n";
        let out = export(text, "nested.pdf", &default_opts());
        if let Some(t) = pdftotext(&out, None) {
            for needle in [
                "引用文字",
                "let quoted = 1;",
                "甲",
                "丙",
                "list code line",
                "戊",
                "起点",
                "终点",
                "外层警告",
                "内层提示文字",
            ] {
                assert!(t.contains(needle), "nested content {needle} missing:\n{t}");
            }
            assert!(!t.contains("> let"), "quote markers leaked:\n{t}");
            assert!(!t.contains("graph TD"), "mermaid source leaked:\n{t}");
        }
    }

    #[test]
    fn pdf_images_in_non_paragraph_contexts() {
        let dir = test_dir().join("ctximg");
        std::fs::create_dir_all(&dir).unwrap();
        let img = image::RgbImage::from_fn(40, 30, |_x, _y| image::Rgb([30, 160, 30]));
        img.save(dir.join("pic.png")).unwrap();
        let text = "# 标题图 ![h](pic.png){width=40}\n\n- 列表图 ![l](pic.png){width=40}\n- [x] 任务图 ![t](pic.png){width=40}\n\n| 列 |\n|---|\n| ![c](pic.png){width=40} |\n\n> 引用图 ![q](pic.png){width=40}\n\n> [!NOTE]\n> 提示图 ![n](pic.png){width=40}\n";
        let mut opts = default_opts();
        opts.doc_dir = Some(dir.clone());
        let out = export(text, "ctx-images.pdf", &opts);
        let raw = std::fs::read(&out).unwrap();
        let hay = String::from_utf8_lossy(&raw);
        let images = hay.matches("/Subtype/Image").count();
        // The same pic.png in 6 contexts embeds once (deduplicated
        // XObject, referenced from every placement).
        assert!(images >= 1, "expected embedded image, got {images}");
        if let Some(t) = pdftotext(&out, None) {
            assert!(!t.contains("[image:"), "placeholder leaked:\n{t}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_wide_cjk_table_and_long_code_stay_on_page() {
        let long_code = format!("let value = {};", "x".repeat(280));
        let text = format!(
            "# 宽表\n\n| 第一列标题 | 第二列标题 | 第三列标题 | 第四列标题 | 第五列标题 | 第六列标题 |\n|---|---|---|---|---|---|\n| 这是一个很长的中文单元格内容用来测试列宽 | 另一个同样很长的中文单元格 | 第三列的长内容继续填充 | 第四列内容 | 第五列 | 第六列 |\n| 短 | 这是第二行第二列的长中文内容啊啊啊 | 中等长度内容 | x | y | z |\n\n```rust\n{long_code}\n```\n"
        );
        let out = export(&text, "wide.pdf", &default_opts());
        // Every word's bbox must stay inside the content area
        // (A4 = 595.3pt wide, 20mm margin = 56.7pt, right edge 538.6pt).
        let bbox = std::process::Command::new("pdftotext")
            .arg("-bbox")
            .arg(&out)
            .arg("-")
            .output();
        if let Ok(bbox) = bbox {
            if bbox.status.success() {
                let xml = String::from_utf8_lossy(&bbox.stdout);
                let mut max_x = 0.0f32;
                for cap in xml.split("xMax=\"").skip(1) {
                    if let Some(v) = cap.split('"').next().and_then(|v| v.parse::<f32>().ok()) {
                        max_x = max_x.max(v);
                    }
                }
                assert!(max_x <= 545.0, "content overflows page: xMax={max_x}");
                assert!(max_x > 400.0, "suspiciously narrow layout: xMax={max_x}");
            }
        }
        if let Some(t) = pdftotext(&out, None) {
            assert!(t.contains("第一列标题"), "table header missing:\n{t}");
            assert!(t.contains("let value"), "code missing:\n{t}");
        }
    }

    #[test]
    fn pdf_export_reports_progress() {
        let ext = Extensions::default();
        let text = (0..30)
            .map(|i| format!("第{i}段文字内容。\n"))
            .collect::<Vec<_>>()
            .join("\n");
        let parsed = openmd_markdown::parse(&text, &ext);
        let out = test_dir().join("progress.pdf");
        let seen = std::sync::Mutex::new(Vec::new());
        let result = export_pdf_doc_with_progress(
            "T",
            &parsed,
            &out,
            &default_opts(),
            Some(&|f| seen.lock().unwrap().push(f)),
        );
        assert!(result.is_ok(), "{result:?}");
        let seen = seen.into_inner().unwrap();
        assert!(seen.len() > 5, "progress callbacks: {seen:?}");
        assert!(seen.windows(2).all(|w| w[1] >= w[0]), "not monotonic: {seen:?}");
        assert_eq!(seen.last().copied(), Some(1.0));
    }

    #[test]
    fn pdf_footnotes_collected_at_end_once_numbered() {
        // Definition sits between paragraphs in the source; the PDF
        // must show it once, after the body, numbered to match the
        // superscript reference (not inline at the definition site).
        let out = export(
            "First para with a note[^b] and another[^a].\n\n[^a]: Alpha note text.\n\nMiddle para stays before the notes.\n\n[^b]: Beta note text.\n\nLast para of the body.\n",
            "footnotes-end.pdf",
            &default_opts(),
        );
        if let Some(text) = pdftotext(&out, None) {
            assert_eq!(text.matches("Beta note text").count(), 1, "{text}");
            assert_eq!(text.matches("Alpha note text").count(), 1, "{text}");
            // Reference order: b is 1, a is 2; both after the body.
            let last = text.find("Last para of the body").unwrap();
            let beta = text.find("Beta note text").unwrap();
            let alpha = text.find("Alpha note text").unwrap();
            assert!(last < beta && beta < alpha, "{text}");
            assert!(text.contains("1. Beta note text"), "{text}");
            assert!(text.contains("2. Alpha note text"), "{text}");
        }
    }

    // ---- v12 review-3 regressions (F export) ----
    #[test]
    fn pdf_tall_table_row_splits_across_pages() {
        // One cell with 3000 words: the row is far taller than a
        // page and must split line-by-line across a handful of
        // pages (previously one line per page: 314 pages, with the
        // B column squeezed onto the last one).
        let cell = format!("{} ENDMARKER", "word ".repeat(3000));
        let text = format!("| A | B |\n|---|---|\n| {cell} | BCELL |\n\nAfter table.\n");
        let out = export(&text, "tallrow.pdf", &default_opts());
        let doc = lopdf::Document::load(&out).expect("lopdf loads export");
        let pages = doc.get_pages().len();
        assert!(pages >= 2 && pages < 20, "tall row exploded to {pages} pages");
        if let Some(t) = pdftotext(&out, None) {
            assert!(t.contains("ENDMARKER"), "cell end lost");
            assert!(t.contains("BCELL"), "B column lost");
            assert!(t.contains("After table"), "following block lost");
            // B sits on an early page, alongside the start of A.
            let first = pdftotext(&out, Some(1)).unwrap_or_default();
            assert!(first.contains("BCELL"), "B not on first page:\n{first}");
        }
    }

    #[test]
    fn pdf_very_wide_table_splits_into_column_groups() {
        // v19: 60 columns cannot fit one page at readable
        // widths; they split into sequential column groups with
        // the header repeated, instead of squeezing to ~3mm
        // columns. The last column must still be present.
        let header = (0..60).map(|i| format!("H{i}")).collect::<Vec<_>>().join(" | ");
        let sep = vec!["---"; 60].join(" | ");
        let row = (0..60).map(|i| format!("v{i}")).collect::<Vec<_>>().join(" | ");
        let text = format!("| {header} |\n| {sep} |\n| {row} |\n");
        let out = export(&text, "widetable60.pdf", &default_opts());
        if let Some(t) = pdftotext(&out, None) {
            assert!(t.contains("H59"), "last header lost:\n{t}");
            assert!(t.contains("v59"), "last cell lost:\n{t}");
            assert!(t.contains("H0"), "first header lost:\n{t}");
        }
    }

    #[test]
    fn pdf_forty_column_table_stays_inside_margins() {
        let header = (0..40).map(|i| format!("H{i}")).collect::<Vec<_>>().join(" | ");
        let sep = vec!["---"; 40].join(" | ");
        let row = (0..40).map(|i| format!("v{i}")).collect::<Vec<_>>().join(" | ");
        let text = format!("| {header} |\n| {sep} |\n| {row} |\n");
        let out = export(&text, "widetable40.pdf", &default_opts());
        let bbox = std::process::Command::new("pdftotext")
            .arg("-bbox")
            .arg(&out)
            .arg("-")
            .output();
        if let Ok(bbox) = bbox {
            if bbox.status.success() {
                let xml = String::from_utf8_lossy(&bbox.stdout);
                let mut max_x = 0.0f32;
                for cap in xml.split("xMax=\"").skip(1) {
                    if let Some(v) = cap.split('"').next().and_then(|v| v.parse::<f32>().ok()) {
                        max_x = max_x.max(v);
                    }
                }
                // Right margin edge is 538.6pt.
                assert!(max_x <= 540.0, "40-col table overflows: xMax={max_x}");
                assert!(max_x > 400.0, "suspiciously narrow: xMax={max_x}");
            }
        }
    }

    #[test]
    fn pdf_outline_keeps_headings_after_first_level_rise() {
        let text = "## SubFirst\n\nintro\n\n# Top\n\nbody\n\n## Sub\n\nmore\n\n# TopTwo\n\nend\n";
        let out = export(text, "outline-rise.pdf", &default_opts());
        let doc = lopdf::Document::load(&out).expect("lopdf loads export");
        let catalog = doc.catalog().expect("catalog");
        let outlines = catalog
            .get(b"Outlines")
            .and_then(|o| o.as_reference())
            .expect("Outlines reference");
        let root = doc
            .get_object(outlines)
            .and_then(|o| o.as_dict())
            .expect("outlines dict");
        let count = root.get(b"Count").and_then(|o| o.as_i64()).unwrap_or(0);
        assert_eq!(count, 4, "outline dropped headings after ## -> #");
    }

    #[test]
    fn pdf_repeated_image_deduplicated() {
        let dir = test_dir().join("dedupimg");
        std::fs::create_dir_all(&dir).unwrap();
        let img = image::RgbImage::from_fn(60, 40, |x, y| {
            image::Rgb([(x * 4) as u8, (y * 6) as u8, 128])
        });
        img.save(dir.join("photo.png")).unwrap();
        let text = "![a](photo.png)\n\n![b](photo.png)\n\n![c](photo.png)\n";
        let mut opts = default_opts();
        opts.doc_dir = Some(dir.clone());
        let out = export(text, "dedup.pdf", &opts);
        let doc = lopdf::Document::load(&out).expect("lopdf loads export");
        let images = doc
            .objects
            .values()
            .filter(|o| {
                matches!(o, lopdf::Object::Stream(st)
                    if matches!(st.dict.get(b"Subtype"), Ok(lopdf::Object::Name(n)) if n == b"Image"))
            })
            .count();
        assert_eq!(images, 1, "same image embedded {images} times");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_export_cancel_claim_and_atomic_preserve() {
        let parsed = openmd_markdown::parse("# Hi\n\nbody\n", &Extensions::default());
        let out = test_dir().join("cancel-claim.pdf");
        std::fs::write(&out, b"previous-pdf").unwrap();
        // Pre-cancelled: error, existing file untouched.
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let err = export_pdf_doc_cancellable(
            "T",
            &parsed,
            &out,
            &default_opts(),
            None,
            Some(cancel),
        )
        .unwrap_err();
        assert_eq!(err, EXPORT_CANCELLED);
        assert_eq!(std::fs::read(&out).unwrap(), b"previous-pdf");
        // Same-path claim held: concurrent export refused, file intact.
        let guard = try_claim_export_target(&out).expect("claim");
        let err = export_pdf_doc("T", &parsed, &out, &default_opts()).unwrap_err();
        assert!(err.contains("already writing"), "{err}");
        assert_eq!(std::fs::read(&out).unwrap(), b"previous-pdf");
        drop(guard);
        // After release the export succeeds and replaces atomically.
        export_pdf_doc("T", &parsed, &out, &default_opts()).unwrap();
        assert!(std::fs::read(&out).unwrap().starts_with(b"%PDF"));
        // finalize failure is a warning, not silent.
        let (bytes, warning) = finalize_pdf(
            b"not a pdf".to_vec(),
            "T",
            None,
            None,
            None,
            &[],
            &HashMap::new(),
            &[],
            297.0,
        );
        assert_eq!(bytes, b"not a pdf");
        assert!(warning.is_some(), "finalize failure must warn");
    }

    #[test]
    fn probe_long_formula_pdf_export_is_linear() {
        // 2000-term formula: glyph cache + coalesced text runs keep
        // this fast and small (was superlinear: face re-parsed and
        // one PDF text op per character).
        let formula = vec!["x"; 2000].join("+");
        let text = format!("$$ {formula} $$\n");
        let out = export(&text, "probe-long-formula.pdf", &default_opts());
        let size = std::fs::metadata(&out).unwrap().len();
        assert!(size < 1_000_000, "pdf size {size}");
    }

    fn unique_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openmd-v13g-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn html_export_images_embed_copy_keep_with_root_url() {
        let dir = unique_dir("html-images");
        let assets = dir.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        let img = image::RgbImage::from_fn(8, 6, |_, _| image::Rgb([200, 30, 30]));
        img.save_with_format(assets.join("pic.png"), image::ImageFormat::Png).unwrap();
        let text = "---\ntypora-root-url: assets\n---\n\n# T\n\n![x](pic.png)\n";
        let parsed = openmd_markdown::parse(text, &Extensions::default());
        let out_dir = dir.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();
        for (mode, needle) in [
            (HtmlImageMode::Embed, "data:image/png;base64,"),
            (HtmlImageMode::Copy, "doc_assets/pic.png"),
            (HtmlImageMode::Keep, "../assets/pic.png"),
        ] {
            let out = out_dir.join("doc.html");
            let warnings = export_html_file(
                "doc", text, &Extensions::default(), "", &parsed,
                Some(&dir), &out, mode, &openmd_markdown::HtmlExportOptions::default(), &github_theme(), true,
            ).unwrap();
            assert!(warnings.is_empty(), "{mode:?}: {warnings:?}");
            let html = std::fs::read_to_string(&out).unwrap();
            assert!(html.contains(needle), "{mode:?} missing {needle}: {html}");
            assert!(!html.contains("src=\"pic.png\""), "{mode:?} root-url not rewritten: {html}");
            if mode == HtmlImageMode::Copy {
                assert!(out_dir.join("doc_assets/pic.png").is_file());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_options_geometry_furniture_and_font_type() {
        let mut opts = default_opts();
        opts.page_size = "Letter".into();
        opts.margin_mm = 12.0;
        opts.page_numbers = true;
        opts.header = "Header {title}".into();
        opts.footer = "Footer".into();
        assert_eq!(page_size_mm("Letter"), (215.9, 279.4));
        let out = export("# Hello\n\nBody text.\n", "furniture.pdf", &opts);
        if let Some(text) = pdftotext(&out, None) {
            assert!(text.contains("Header Hello") || text.contains("Header"), "{text}");
            assert!(text.contains("Footer"), "{text}");
            assert!(text.contains("1 / 1"), "page number: {text}");
        }
        // Font type declaration must match the embedded CFF font:
        // pdftotext must not warn about a mismatch.
        if let Ok(output) = std::process::Command::new("pdftotext")
            .arg(&out).arg("-").output()
        {
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!stderr.contains("Mismatch between font type"), "{stderr}");
        }
        if let Some(fonts) = pdffonts(&out) {
            assert!(
                fonts.contains("CID Type 0C") || fonts.contains("CID TrueType"),
                "{fonts}"
            );
        }
    }

    #[test]
    fn pdf_raw_html_prints_text_not_markup() {
        let out = export(
            "Before\n\n<div class=\"note\"><p>Inside <b>bold</b> text</p></div>\n\n<!-- hidden comment -->\n\n<script>alert(1)</script>\n",
            "raw-html.pdf",
            &default_opts(),
        );
        if let Some(text) = pdftotext(&out, None) {
            assert!(text.contains("Inside"), "{text}");
            assert!(!text.contains("<div"), "{text}");
            assert!(!text.contains("hidden comment"), "{text}");
            assert!(!text.contains("alert"), "{text}");
        }
    }

    #[test]
    fn png_export_writes_decodable_long_image_and_print_command() {
        let dir = unique_dir("png");
        let parsed = openmd_markdown::parse(
            "# Title 标题\n\nHello world, this is a paragraph with enough text to wrap across the page width several times over.\n\n- one\n- two\n\n```rust\nfn main() {}\n```\n",
            &Extensions::default(),
        );
        let out = dir.join("doc.png");
        export_png_doc(&parsed, &out, Some(&dir), &github_theme()).unwrap();
        let img = image::open(&out).unwrap().to_rgba8();
        assert_eq!(img.width(), 1240);
        assert!(img.height() > 300, "height {}", img.height());
        assert!(img.pixels().any(|p| p[0] < 100 && p[1] < 100));
        let cmd = print_command_for(Path::new("/tmp/a b.pdf"), "windows").unwrap();
        assert_eq!(cmd[0], "powershell");
        assert!(cmd[3].contains("a b.pdf"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn png_code_highlight_and_yaml_title() {
        // Syntax colors: keyword/string runs get non-default colors.
        let hl = png_highlight_code("fn main() { let s = \"hi\"; }", Some("rust"), &github_theme())
            .expect("rust highlights");
        let colors: std::collections::HashSet<_> =
            hl[0].iter().filter_map(|r| r.style.color).collect();
        assert!(colors.len() >= 2, "{colors:?}");
        assert!(png_highlight_code("x", None, &github_theme()).is_none());
        assert!(png_highlight_code("x", Some("no-such-lang-xyz"), &github_theme()).is_none());
        // YAML title/author must not print atop the PNG (F-21):
        // same height as the same body without front matter.
        let plain = png_test_img("Hello body.\n", "png-plain");
        let titled = png_test_img(
            "---\ntitle: My Doc\nauthor: Ann\ndate: 2026-01-01\n---\n\nHello body.\n",
            "png-titled",
        );
        assert_eq!(
            titled.height(),
            plain.height(),
            "titled {} vs plain {}",
            titled.height(),
            plain.height()
        );
    }

    fn png_test_img(text: &str, name: &str) -> image::RgbaImage {
        let dir = unique_dir(name);
        let ext = Extensions {
            inline_math: true,
            subscript: true,
            superscript: true,
            highlight: true,
            diagrams: true,
            callouts: true,
            autolink: true,
            strict: true,
            unicode_punct: false,
            latex_delimiters: true,
            code_block_math: true,
            physics: false,
            legacy_inline_math: false,
        };
        let parsed = openmd_markdown::parse(text, &ext);
        let out = dir.join("doc.png");
        export_png_doc(&parsed, &out, Some(&dir), &github_theme()).unwrap();
        let img = image::open(&out).unwrap().to_rgba8();
        let _ = std::fs::remove_dir_all(&dir);
        img
    }

    fn count_pixels(img: &image::RgbaImage, pred: impl Fn([u8; 4]) -> bool) -> usize {
        img.pixels().filter(|p| pred(p.0)).count()
    }

    #[test]
    fn png_inline_styles_callout_quote_and_table_grid() {
        // Regression (v14 F4): PNG used to flatten spans to plain
        // text, tables to pipe text, callouts/quotes to bare indent.
        let img = png_test_img(
            "# Title\n\n**Bold** *italic* ~~strike~~ ==highlighted== `code` \
             [link](https://example.com) H~2~O X^2^\n\n\
             > quoted text here\n\n\
             > [!NOTE]\n> callout body\n\n\
             | Left | Center | Right |\n| :--- | :---: | ---: |\n\
             | a | b | c |\n| longer cell | **bold cell** | 42 |\n",
            "png-styles",
        );
        // Highlight background is actually painted.
        assert!(
            count_pixels(&img, |p| p[0] == 255 && p[1] == 255 && p[2] == 0) > 200,
            "highlight pixels missing"
        );
        // Link blue text.
        assert!(
            count_pixels(&img, |p| p[2] > 150 && p[0] < 80 && p[1] > 60 && p[1] < 150) > 20,
            "link colour missing"
        );
        // Callout accent bar (GitHub note blue #0969da).
        assert!(
            count_pixels(&img, |p| p[0] == 9 && p[1] == 105 && p[2] == 218) > 50,
            "callout bar missing"
        );
        // Quote/callout/code/table-header grey backgrounds.
        assert!(
            count_pixels(&img, |p| p[0] == 246 && p[1] == 248 && p[2] == 250) > 2000,
            "quote/table background missing"
        );
        // Table grid lines (border #d0d7de) form a real grid, not
        // pipe characters: many border-coloured pixels.
        assert!(
            count_pixels(&img, |p| p[0] == 208 && p[1] == 215 && p[2] == 222) > 1500,
            "table grid missing"
        );
        // Bold paints more ink than the same text plain.
        let bold = png_test_img("**BoldMarker BoldMarker BoldMarker**\n", "png-bold");
        let plain = png_test_img("BoldMarker BoldMarker BoldMarker\n", "png-plain");
        let ink = |img: &image::RgbaImage| {
            count_pixels(img, |p| p[0] < 110 && p[1] < 110 && p[2] < 110)
        };
        assert!(ink(&bold) > ink(&plain), "bold {} vs plain {}", ink(&bold), ink(&plain));
    }

    #[test]
    fn png_math_typeset_not_literal_and_heading_sizes() {
        // Fraction / integral boxes are taller than a text line:
        // they are typeset, not drawn as literal TeX source.
        let font = FontRef::try_from_slice(EMBEDDED_CJK_FONT).unwrap();
        let frac = openmd_markdown::tex::parse_tex(r"\frac{a+b}{c+d}").unwrap();
        let m = png_tex_measure_nodes(&font, &frac.nodes, 28.0, true);
        assert!(m.height() > 50.0, "frac height {}", m.height());
        let sum = openmd_markdown::tex::parse_tex(r"\sum_{i=1}^{n} i^2").unwrap();
        let display = png_tex_measure_nodes(&font, &sum.nodes, 28.0, true);
        let inline = png_tex_measure_nodes(&font, &sum.nodes, 28.0, false);
        assert!(display.height() > inline.height(), "display limits stack");
        // A formula document exports with ink and no crash, and is
        // taller than the same source as a code block would imply
        // a single line (display math + inline math in prose).
        let img = png_test_img(
            "Inline $E = mc^2$ and $\\frac{1}{2}$ here.\n\n$$\\int_0^1 x^2 \\, dx = \\frac{1}{3}$$\n",
            "png-math",
        );
        assert!(count_pixels(&img, |p| p[0] < 110 && p[1] < 110) > 200);
        // H4/H5/H6 have distinct sizes.
        let ext = Extensions::default();
        let parsed = openmd_markdown::parse("#### h4\n\n##### h5\n\n###### h6\n", &ext);
        let mut items = Vec::new();
        png_collect(&parsed.blocks, &parsed, None, None, 0.0, &PngDeco::default(), &github_theme(), &mut items);
        let sizes: Vec<f32> = items
            .iter()
            .filter_map(|i| match i {
                PngItem::Text { size, .. } => Some(*size),
                _ => None,
            })
            .collect();
        assert_eq!(sizes.len(), 3);
        assert!(sizes[0] > sizes[1] && sizes[1] > sizes[2], "{sizes:?}");
    }

    #[test]
    fn png_malformed_tex_colour_and_huge_dimension_do_not_crash_or_hang() {
        // Regression (v14 F4 review B1): `\color{#€€}` reached
        // png_css_color unvalidated and byte-slicing the 6-byte
        // "hex" panicked on a char boundary (rc=101, GUI crash).
        for spec in ["#€€", "#€", "#ééé", "#12€", "#gggggg", "#12345", "rgb(NaN,0,0)", "rgb(inf,0,0)"] {
            assert_eq!(png_css_color(spec), None, "{spec}");
        }
        assert_eq!(png_css_color("#f00"), Some([255, 0, 0]));
        assert_eq!(png_css_color("#12ab34"), Some([0x12, 0xab, 0x34]));
        assert_eq!(png_css_color("rgb(1,2,3)"), Some([1, 2, 3]));
        // The exact repro documents export (degraded colour, x
        // still drawn) instead of panicking.
        let img = png_test_img("$$\\color{#€€}{x}$$\n", "png-bad-colour");
        assert!(count_pixels(&img, |p| p[0] < 110 && p[1] < 110) > 10);
        let img = png_test_img("$$\\colorbox{#€€€}{x}$$\n", "png-bad-colourbox");
        assert!(img.width() > 0);
        // Regression (v14 F4 review B2): `\cancel{\hspace{1e8em}}`
        // stepped ~1e9 times in png_line (>10 s). Dimension clamp
        // + segment clipping make it return immediately; the
        // over-long digit string (parses to infinity) too.
        for (src, name) in [
            ("$$\\cancel{\\hspace{100000000em}}$$\n", "png-huge-hspace"),
            (
                "$$\\cancel{\\hspace{999999999999999999999999999999em}}$$\n",
                "png-inf-hspace",
            ),
            ("inline $\\cancel{\\hspace{100000000em}}$ math\n", "png-huge-inline"),
        ] {
            let img = png_test_img(src, name);
            assert!(img.width() > 0 && img.height() > 0, "{name}");
        }
        // png_line itself clips: a segment crossing a tiny canvas
        // from far outside paints the clipped part, and NaN /
        // infinite endpoints neither hang nor panic.
        let mut canvas = image::RgbaImage::from_pixel(20, 20, image::Rgba([255, 255, 255, 255]));
        png_line(&mut canvas, -1e9, 10.0, 1e9, 10.0, [0, 0, 0]);
        assert_eq!(canvas.get_pixel(10, 10).0, [0, 0, 0, 255]);
        png_line(&mut canvas, f32::NAN, 0.0, 10.0, 10.0, [0, 0, 0]);
        png_line(&mut canvas, f32::NEG_INFINITY, 5.0, f32::INFINITY, 5.0, [0, 0, 0]);
        assert_eq!(canvas.get_pixel(10, 5).0, [0, 0, 0, 255]);
    }

}

#[cfg(test)]
mod v13f_tests {
    use super::tests::{default_opts, export, pdffonts, pdftotext, test_dir};
    use super::*;

    #[test]
    fn parallel_fetch_is_not_serial() {
        let urls: Vec<String> = (0..6).map(|i| format!("https://x/{i}.png")).collect();
        let start = std::time::Instant::now();
        let out = parallel_fetch_map(&urls, |url| {
            std::thread::sleep(std::time::Duration::from_millis(300));
            Some(url.as_bytes().to_vec())
        });
        let elapsed = start.elapsed();
        assert_eq!(out.len(), 6);
        assert!(
            elapsed < std::time::Duration::from_millis(1200),
            "6x300ms fetches took {elapsed:?} (serial would be 1.8s)"
        );
    }

    #[test]
    fn radical_codepoints_map_to_ideographs() {
        // Kangxi ⼀⼈⼩ (U+2F00/U+2F08/U+2F29) and supplement ⺁.
        assert_eq!(pdf_radical_map("⼀⼈⼩"), "一 人 小".replace(' ', ""));
        assert_eq!(pdf_radical_map("⺁"), "厂");
        assert_eq!(pdf_radical_map("普通文本"), "普通文本");
    }

    #[test]
    fn emoji_piece_bitmap_or_box_never_blank() {
        // With Noto Color Emoji installed the PNG extracts; without
        // it the piece is the visible-box variant. Either way the
        // piece occupies an em and is not plain text.
        let piece = Piece::emoji_piece('😀', 11.0, Rgb::new(0.0, 0.0, 0.0, None));
        assert!(piece.emoji.is_some());
        assert!(piece.width_mm > 3.0);
        if emoji_font_bytes().is_some() {
            let png = emoji_png('😀').expect("CBDT png for 😀");
            assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
            assert!(matches!(piece.emoji, Some(Some(_))));
        }
        // Dingbat fallback table sanity.
        assert_eq!(emoji_dingbat('⭐'), Some('★'));
        assert!(is_emoji_char('🚀'));
        assert!(is_emoji_modifier('\u{fe0f}'));
    }

    #[test]
    fn html_code_block_syntax_highlighted() {
        let parsed = openmd_markdown::parse(
            "```rust\nfn main() { let x = 1; }\n```\n\n```unknownlang\nplain <code>\n```\n",
            &Extensions::default(),
        );
        let text = "```rust\nfn main() { let x = 1; }\n```\n\n```unknownlang\nplain <code>\n```\n";
        let html = export_html_doc("T", text, &Extensions::default(), "", &parsed, &github_theme());
        assert!(html.contains("<span style=\"color:#"), "highlighted: {html}");
        assert!(html.contains("language-rust"), "{html}");
        // Code text survives (possibly split across spans) and the
        // unknown-language block stays escaped plain text.
        assert!(html.contains("main"), "{html}");
        assert!(html.contains("plain &lt;code&gt;"), "{html}");
        assert!(!html.contains("<code>"), "no injected markup: {html}");
    }

    #[test]
    fn pdf_percent_encoded_image_path_embeds() {
        // v11 percent-decoding, verified at PDF level: a file in a
        // space + CJK directory referenced percent-encoded embeds
        // instead of placeholdering.
        let dir = std::env::temp_dir().join(format!(
            "openmd-v13f-pct-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let sub = dir.join("sub dir 中文");
        std::fs::create_dir_all(&sub).unwrap();
        image::RgbImage::from_pixel(60, 40, image::Rgb([200, 30, 30]))
            .save(sub.join("图 片.png"))
            .unwrap();
        let encoded = "sub%20dir%20%E4%B8%AD%E6%96%87/%E5%9B%BE%20%E7%89%87.png";
        let text = format!("# T\n\n![pic]({encoded})\n");
        let parsed = openmd_markdown::parse(&text, &Extensions::default());
        let out = dir.join("out.pdf");
        let opts = PdfOptions {
            doc_dir: Some(dir.clone()),
            ..PdfOptions::default()
        };
        export_pdf_doc("T", &parsed, &out, &opts).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        assert!(
            bytes.windows(8).any(|w| w == b"/Subtype"),
            "image XObject embedded"
        );
        if let Some(t) = pdftotext_for_test(&out) {
            assert!(!t.contains("[image:"), "no placeholder: {t}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn widow_orphan_plan() {
        // 4 lines of 10mm, 15mm left on page, 100mm pages: greedy
        // would strand line 0 alone at the bottom (orphan).
        assert_eq!(plan_widow_orphan(&[10.0; 4], 15.0, 100.0), vec![0]);
        // 11 lines, full page first: greedy 10 + 1 widow -> pull
        // one line over (9 + 2).
        assert_eq!(plan_widow_orphan(&[10.0; 11], 100.0, 100.0), vec![9]);
        // Two-line paragraph split 1/1 moves whole.
        assert_eq!(plan_widow_orphan(&[10.0; 2], 15.0, 100.0), vec![0]);
        // Fits entirely: no breaks. Single line: no breaks.
        assert!(plan_widow_orphan(&[10.0; 4], 100.0, 100.0).is_empty());
        assert!(plan_widow_orphan(&[10.0], 5.0, 100.0).is_empty());
        // Clean split 5 + 5 stays.
        assert_eq!(plan_widow_orphan(&[10.0; 10], 50.0, 100.0), vec![5]);
        // Non-uniform (v19 fix2): a near-page-tall last line
        // cannot take the pulled line with it (10 + 95 > 100),
        // so no pull — pulling would strand the pulled line
        // alone while the tall line breaks again.
        assert_eq!(
            plan_widow_orphan(&[10.0, 10.0, 10.0, 95.0], 35.0, 100.0),
            vec![3]
        );
        // ...but a pull that fits still happens non-uniformly:
        // greedy 3 + 1 (30+80 > 100), pulled 10 + 80 fits.
        assert_eq!(
            plan_widow_orphan(&[10.0, 10.0, 10.0, 80.0], 35.0, 100.0),
            vec![2]
        );
        // Orphan move only when lines 0+1 can share the fresh
        // page: 60 + 60 > 100 gains nothing by moving.
        assert_eq!(
            plan_widow_orphan(&[60.0, 60.0, 10.0], 70.0, 100.0),
            vec![1]
        );
        // A first line taller than a page must not force a
        // break (draw_line would break again: blank page).
        assert_eq!(
            plan_widow_orphan(&[150.0, 10.0, 10.0], 50.0, 100.0),
            vec![1]
        );
        // Oversized middle line: no forced first break either
        // (10 + 150 cannot share a page).
        assert_eq!(
            plan_widow_orphan(&[10.0, 150.0, 10.0], 50.0, 100.0),
            vec![1, 2]
        );
    }

    #[test]
    fn furniture_template_single_pass() {
        assert_eq!(
            render_furniture_template("{title} {page}/{pages}", "{page} notes", 2, 5),
            "{page} notes 2/5"
        );
        assert_eq!(render_furniture_template("a {unknown} b", "T", 1, 1), "a {unknown} b");
    }

    #[test]
    fn pdf_table_header_repeats_on_each_page() {
        // v19-c: the header row used to print on page 1 only.
        let mut text = String::from("# T\n\n| HEADERCOL | VALCOL |\n|---|---|\n");
        for i in 0..120 {
            text.push_str(&format!("| row{i:03} | value{i} |\n"));
        }
        let parsed = openmd_markdown::parse(&text, &Extensions::default());
        let dir = std::env::temp_dir().join(format!("openmd-v19c-pdf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("table.pdf");
        export_pdf_doc("T", &parsed, &out, &PdfOptions::default()).unwrap();
        if let Some(t) = pdftotext_for_test(&out) {
            let pages = t.matches('\u{c}').count();
            let headers = t.matches("HEADERCOL").count();
            assert!(pages >= 3, "pages={pages}");
            assert!(headers >= 3, "header repeated per page, got {headers}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_split_table_row_tall_image_no_header_loop() {
        // v19 fix2 B1: a near-page-tall image mid-row in a
        // single-column table. The continuation page repeated
        // the header unconditionally, leaving budget < image
        // height, so the row loop paged + repeated the header
        // forever (OOM). The header must be skipped on the
        // image's page and the export must terminate.
        let dir = std::env::temp_dir().join(format!(
            "openmd-v19fix2-tallimg-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        image::RgbImage::from_pixel(100, 4000, image::Rgb([30, 90, 160]))
            .save(dir.join("tall.png"))
            .unwrap();
        let text = "| HEADERCOL |\n|---|\n| before ![tall](tall.png) ENDMARKER |\n\nAfter table.\n";
        let parsed = openmd_markdown::parse(text, &Extensions::default());
        let out = dir.join("tall.pdf");
        let mut opts = PdfOptions::default();
        opts.doc_dir = Some(dir.clone());
        export_pdf_doc("T", &parsed, &out, &opts).unwrap();
        let doc = lopdf::Document::load(&out).expect("lopdf loads export");
        let pages = doc.get_pages().len();
        assert!(pages >= 2 && pages <= 6, "tall image row exploded to {pages} pages");
        if let Some(t) = pdftotext_for_test(&out) {
            assert!(t.contains("ENDMARKER"), "cell end lost:\n{t}");
            assert!(t.contains("After table"), "following block lost:\n{t}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn pdftotext_for_test(path: &Path) -> Option<String> {
        let out = std::process::Command::new("pdftotext")
            .arg("-layout")
            .arg(path)
            .arg("-")
            .output()
            .ok()?;
        if out.status.success() {
            Some(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            None
        }
    }

    #[test]
    fn pdf_definition_list_emoji_radical_render() {
        let text = "# 标题\n\nApple\n:   A fruit 😀 here.\n\n部首 ⼀⼈ 和 emoji 🚀⭐ 结束。\n";
        let parsed = openmd_markdown::parse(text, &Extensions::default());
        let dir = std::env::temp_dir().join(format!(
            "openmd-v13f-pdf-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("dl.pdf");
        export_pdf_doc("T", &parsed, &out, &PdfOptions::default()).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 1000);
        if let Some(t) = pdftotext_for_test(&out) {
            assert!(t.contains("Apple"), "{t}");
            assert!(t.contains("A fruit"), "{t}");
            // Literal radicals extract as ideographs, not blanks.
            assert!(t.contains('一') && t.contains('人'), "{t}");
            assert!(
                !t.chars().any(|c| ('\u{2e80}'..='\u{2fd5}').contains(&c)),
                "no radical codepoints: {t:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn html_rewrite_per_tag_and_image_validation() {
        let dir = std::env::temp_dir().join(format!(
            "openmd-v13-fix3-html-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        image::RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3]))
            .save(dir.join("real.png"))
            .unwrap();
        std::fs::write(dir.join("secret.txt"), "top secret").unwrap();
        std::fs::write(dir.join("fake.png"), "not a png").unwrap();
        // Malformed/no-src/unquoted tags first: later images must
        // still rewrite, and non-images must never embed/copy.
        let html = "<img alt=\"src=\\\"x\\\"\"><img><img src=real.png><img src=\"secret.txt\"><img src=\"fake.png\"><img src='real.png'>";
        let out = dir.join("doc.html");
        let (rewritten, warnings) =
            rewrite_html_images(html, Some(&dir), None, &out, HtmlImageMode::Embed);
        assert_eq!(rewritten.matches("data:image/png;base64,").count(), 2, "{rewritten}");
        assert!(!rewritten.contains("top secret"), "{rewritten}");
        assert!(!rewritten.contains("bm90IGEgcG5n"), "fake.png embedded: {rewritten}");
        assert!(warnings.iter().any(|w| w.contains("secret.txt")), "{warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("fake.png")), "{warnings:?}");
        // Copy mode: only the real image lands in assets.
        let (rewritten, _w) =
            rewrite_html_images(html, Some(&dir), None, &out, HtmlImageMode::Copy);
        assert!(rewritten.contains("doc_assets/real.png"), "{rewritten}");
        assert!(dir.join("doc_assets/real.png").is_file());
        assert!(!dir.join("doc_assets/secret.txt").exists());
        assert!(!dir.join("doc_assets/fake.png").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn html_copy_refuses_symlinked_assets_dir() {
        let dir = std::env::temp_dir().join(format!(
            "openmd-v13-fix3-symlink-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let victim = dir.join("victim");
        std::fs::create_dir_all(&victim).unwrap();
        image::RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3]))
            .save(dir.join("real.png"))
            .unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("doc_assets")).unwrap();
        let (_html, warnings) = rewrite_html_images(
            "<img src=\"real.png\">",
            Some(&dir),
            None,
            &dir.join("doc.html"),
            HtmlImageMode::Copy,
        );
        assert!(!victim.join("real.png").exists(), "copy escaped through symlink");
        assert!(warnings.iter().any(|w| w.contains("symlink")), "{warnings:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plain_html_no_highlight_and_control_chars_stripped() {
        let text = "```rust\nfn main() {}\n```\n";
        let parsed = openmd_markdown::parse(text, &Extensions::default());
        let plain = export_html_doc_with_options(
            "T", text, &Extensions::default(), "",
            &openmd_markdown::HtmlExportOptions::default(), &github_theme(), false,
        );
        assert!(!plain.contains("<span style=\"color:#"), "{plain}");
        let _ = parsed;
        let highlighted = highlight_html_code_blocks(
            "<pre><code class=\"language-rust\">let a = \"\u{0}\u{1b}[31m\";</code></pre>",
            &github_theme(),
        );
        assert!(!highlighted.contains('\u{0}'), "{highlighted:?}");
        assert!(!highlighted.contains('\u{1b}'), "{highlighted:?}");
    }

    #[test]
    fn highlight_many_blocks_parallel_preserves_order() {
        // Enough code to take the parallel path (>64 KiB across
        // many blocks): every block must come back highlighted,
        // in document order, with raw text between blocks and
        // unknown-language blocks untouched.
        let mut html = String::from("<p>intro</p>");
        for i in 0..40 {
            html.push_str(&format!(
                "<pre><code class=\"language-rust\">fn f{i}() {{ let x = {}; }}\n{}</code></pre><p>mid{i}</p>",
                i,
                "// padding line to grow the block\n".repeat(60)
            ));
        }
        html.push_str(
            "<pre><code class=\"language-nosuchlang\">keep &lt;me&gt;</code></pre>",
        );
        let out = highlight_html_code_blocks(&html, &github_theme());
        assert!(out.starts_with("<p>intro</p>"));
        let mut pos = 0usize;
        for i in 0..40 {
            let marker = format!("f{i}");
            let at = out[pos..]
                .find(&marker)
                .unwrap_or_else(|| panic!("block {i} missing/out of order"))
                + pos;
            assert!(at >= pos);
            pos = at;
            let mid = format!("<p>mid{i}</p>");
            let at = out[pos..].find(&mid).expect("raw segment kept") + pos;
            pos = at;
        }
        assert!(out.contains("language-nosuchlang"));
        assert!(out.contains("keep &lt;me&gt;"), "unknown lang verbatim");
        assert_eq!(out.matches("</code></pre>").count(), 41);
        assert!(out.contains("<span style=\"color:#"));
    }

    #[test]
    fn margin_nan_and_bookmark_sanitise_and_png_text() {
        let mut opts = PdfOptions::default();
        opts.margin_mm = f32::NAN;
        assert!(opts.margin().is_finite() && opts.margin() > 0.0);
        opts.margin_mm = f32::INFINITY;
        assert!(opts.margin().is_finite());
        assert_eq!(sanitize_pdf_text("  A\n\u{0} B\t C  "), "A B C");
        assert_eq!(sanitize_pdf_text("\n\u{1}"), "(untitled)");
        assert!(sanitize_pdf_text(&"x".repeat(500)).chars().count() <= 200);
        assert_eq!(png_display_text("⼀⼈ 😀\u{fe0f}"), "一人 😀");
    }

    /// Test fonts: embedded regular + bold subsets (no system
    /// dependency), for wrap-level assertions.
    fn test_fonts() -> (PdfDocumentReference, PdfFonts) {
        let (doc, _page, _layer) = PdfDocument::new("t", Mm(210.0), Mm(297.0), "L");
        let mut slots = HashMap::new();
        slots.insert(
            FaceKind::Regular,
            load_face(&doc, FaceKind::Regular, EMBEDDED_CJK_FONT.to_vec())
                .expect("embedded regular loads"),
        );
        slots.insert(
            FaceKind::Bold,
            load_face(
                &doc,
                FaceKind::Bold,
                crate::cjk_fonts::EMBEDDED_CJK_BOLD.to_vec(),
            )
            .expect("embedded bold loads"),
        );
        (
            doc,
            PdfFonts {
                slots,
                missing: std::cell::RefCell::new(std::collections::BTreeSet::new()),
            },
        )
    }

    #[test]
    fn soft_break_normalisation_rules() {
        // Latin soft break -> space (the "showsits" glue bug).
        assert_eq!(
            normalize_soft_breaks("shows\nits", None, None, false),
            "shows its"
        );
        // CJK-CJK break disappears (no spurious space).
        assert_eq!(
            normalize_soft_breaks("第一行\n第二行", None, None, false),
            "第一行第二行"
        );
        // Mixed boundaries keep a space.
        assert_eq!(
            normalize_soft_breaks("中文\nEnglish", None, None, false),
            "中文 English"
        );
        assert_eq!(
            normalize_soft_breaks("English\n中文", None, None, false),
            "English 中文"
        );
        // Existing spaces are not doubled; edge breaks drop.
        assert_eq!(normalize_soft_breaks("a \n b", None, None, false), "a  b");
        assert_eq!(normalize_soft_breaks("\nabc\n", None, None, false), "abc");
        // Span-boundary context.
        assert_eq!(normalize_soft_breaks("\n", Some('中'), Some('文'), false), "");
        assert_eq!(normalize_soft_breaks("\n", Some('a'), Some('b'), false), " ");
        // Code spans: every line ending is a space (CommonMark).
        assert_eq!(normalize_soft_breaks("中\n文", None, None, true), "中 文");
    }

    #[test]
    fn pdf_soft_break_keeps_word_spaces() {
        let text = "# Wrap\n\nAlpha bravo kilo lima\nmike november whiskey\nxray yankee.\n\n中文段落第一行\n第二行继续。\n";
        let out = export(text, "softbreak.pdf", &default_opts());
        if let Some(t) = pdftotext(&out, None) {
            assert!(t.contains("lima mike"), "soft break space lost:\n{t}");
            assert!(t.contains("whiskey xray"), "soft break space lost:\n{t}");
            assert!(!t.contains("limamike"), "words glued:\n{t}");
            assert!(!t.contains("whiskeyxray"), "words glued:\n{t}");
            assert!(t.contains("第一行第二行"), "CJK break gained space:\n{t}");
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn pdf_math_subscript_does_not_block_embedded_subset() {
        // tex_to_plain renders $x_1$ with U+2081, which the embedded
        // subset lacks, but the TeX renderer draws a lowered "1".
        // Math characters must therefore be tracked separately so
        // the coverage check can apply the glyph fallback; prose
        // U+2081 stays in the strict charset.
        let ext = Extensions {
            inline_math: true,
            subscript: true,
            superscript: true,
            highlight: true,
            diagrams: true,
            callouts: true,
            autolink: true,
            strict: true,
            unicode_punct: false,
            latex_delimiters: true,
            code_block_math: true,
            physics: false,
            legacy_inline_math: false,
        };
        let parsed = openmd_markdown::parse("公式 $x_1 + y^2$ 正文\n", &ext);
        let needs = scan_face_needs(&parsed, "", "", "");
        assert!(
            needs.math_charset.contains(&'₁'),
            "math plain form tracked: {:?}",
            needs.math_charset
        );
        assert!(
            !needs.charset.contains(&'₁'),
            "math subscript must not enter the strict charset"
        );
        let parsed = openmd_markdown::parse("散文下标 ₁ 不是公式\n", &ext);
        let needs = scan_face_needs(&parsed, "", "", "");
        assert!(
            needs.charset.contains(&'₁'),
            "prose subscript stays strict (system font renders it)"
        );
    }

    #[test]
    fn wrap_assigns_bold_italic_strike() {
        let (_doc, fonts) = test_fonts();
        let ext = Extensions {
            inline_math: true,
            subscript: true,
            superscript: true,
            highlight: true,
            diagrams: true,
            callouts: true,
            autolink: true,
            strict: true,
            unicode_punct: false,
            latex_delimiters: true,
            code_block_math: true,
            physics: false,
            legacy_inline_math: false,
        };
        let parsed = openmd_markdown::parse(
            "plain **BoldWord** *ItalicWord* ~~StrikeWord~~ 中文**粗体**\n",
            &ext,
        );
        let theme = PdfTheme::from_tokens(&github_theme(), true);
        let lines = wrap_spans(&parsed.blocks[0].spans, 11.0, 0.0, 170.0, &theme, &fonts);
        let pieces: Vec<&Piece> = lines.iter().flat_map(|l| l.pieces.iter()).collect();
        let bold = pieces
            .iter()
            .find(|p| p.text.contains("BoldWord"))
            .expect("bold piece");
        assert_eq!(bold.face, FaceKind::Bold, "bold uses the bold face");
        let cjk_bold = pieces
            .iter()
            .find(|p| p.text.contains("粗体"))
            .expect("CJK bold piece");
        assert_eq!(cjk_bold.face, FaceKind::Bold, "CJK bold uses the bold face");
        let italic = pieces
            .iter()
            .find(|p| p.text.contains("ItalicWord"))
            .expect("italic piece");
        assert!(
            italic.face == FaceKind::Italic || italic.oblique,
            "italic is a true italic face or synthetic oblique: {italic:?}"
        );
        let strike = pieces
            .iter()
            .find(|p| p.text.contains("StrikeWord"))
            .expect("strike piece");
        assert!(strike.strike, "strikethrough flag reaches the piece");
        // Strikethrough survives wrapping inside the struck text
        // (CJK tokens wrap per character).
        let parsed = openmd_markdown::parse(
            "aaaaaaaaaa bbbbbbbbbb ~~StrikeMarker 删除线~~ end\n",
            &ext,
        );
        let lines = wrap_spans(&parsed.blocks[0].spans, 11.0, 0.0, 60.0, &theme, &fonts);
        assert!(lines.len() > 1, "narrow width wraps: {lines:?}");
        for piece in lines.iter().flat_map(|l| l.pieces.iter()) {
            if piece.text.contains('除') || piece.text.contains('线') {
                assert!(piece.strike, "wrapped strike piece keeps flag: {piece:?}");
            }
        }
    }

    #[test]
    fn pdf_hard_break_and_footnote_paragraphs_break_lines() {
        let (_doc, fonts) = test_fonts();
        let theme = PdfTheme::from_tokens(&github_theme(), true);
        // Hard break (two trailing spaces) must end the PDF line,
        // not collapse to a space.
        let parsed = openmd_markdown::parse(
            "first line  \nsecond line\n",
            &Extensions::default(),
        );
        let lines = wrap_spans(&parsed.blocks[0].spans, 11.0, 0.0, 170.0, &theme, &fonts);
        let texts: Vec<String> = lines
            .iter()
            .map(|l| l.pieces.iter().map(|p| p.text.as_str()).collect())
            .collect();
        assert_eq!(texts.len(), 2, "hard break splits lines: {texts:?}");
        assert!(texts[0].contains("first"), "{texts:?}");
        assert!(texts[1].contains("second"), "{texts:?}");
        // Footnote multi-paragraph separator span breaks too,
        // with a blank line between paragraphs.
        let parsed = openmd_markdown::parse(
            "text[^a]\n\n[^a]: para one\n\n    para two\n",
            &Extensions::default(),
        );
        let def = parsed
            .footnotes
            .iter()
            .find(|f| f.label == "a")
            .expect("footnote def");
        let lines = wrap_spans(&def.spans, 11.0, 0.0, 170.0, &theme, &fonts);
        let texts: Vec<String> = lines
            .iter()
            .map(|l| l.pieces.iter().map(|p| p.text.as_str()).collect::<String>())
            .collect();
        assert!(
            texts.iter().any(|t| t.contains("para one"))
                && texts.iter().any(|t| t.contains("para two"))
                && !texts.iter().any(|t| t.contains("onepara")),
            "footnote paragraphs separated: {texts:?}"
        );
    }

    #[test]
    fn pdf_metadata_keywords_and_yaml_date() {
        assert_eq!(
            pdf_date_string("2026-12-13").as_deref(),
            Some("D:20261213000000")
        );
        assert_eq!(pdf_date_string("2026-13-01"), None);
        assert_eq!(pdf_date_string("not a date"), None);
        // YAML tags/date reach the PDF Info dictionary.
        let text = "---\ntitle: Meta Doc\ndate: 2026-12-13\ntags: [alpha, beta]\n---\n\n# Hi\n\nbody\n";
        let out = export(text, "meta.pdf", &default_opts());
        let bytes = std::fs::read(&out).unwrap();
        let doc = lopdf::Document::load_mem(&bytes).expect("lopdf loads");
        let info = doc
            .trailer
            .get(b"Info")
            .and_then(|o| doc.dereference(o))
            .map(|(_, o)| o)
            .expect("info dict");
        let dict = info.as_dict().expect("info is dict");
        let get = |k: &[u8]| {
            dict.get(k)
                .ok()
                .and_then(|o| o.as_str().ok())
                .map(|b| String::from_utf8_lossy(b).into_owned())
        };
        assert_eq!(get(b"Keywords").as_deref(), Some("alpha, beta"));
        assert_eq!(get(b"CreationDate").as_deref(), Some("D:20261213000000"));
    }

    #[test]
    fn pdf_bold_italic_embed_multiple_faces() {
        let text = "# HeadingBold\n\nNormal **BoldMarker** and *ItalicMarker* and ~~StrikeMarker~~.\n\n| HeadA | HeadB |\n| --- | --- |\n| **CellBold** | plain |\n";
        let out = export(text, "styles.pdf", &default_opts());
        if let Some(fonts) = pdffonts(&out) {
            // Regular + bold at minimum (italic face when the
            // system has one); previously exactly one font.
            let n = fonts
                .lines()
                .filter(|l| l.contains("CID") || l.contains("TrueType"))
                .count();
            assert!(n >= 2, "expected multiple embedded faces:\n{fonts}");
        }
        if let Some(t) = pdftotext(&out, None) {
            for m in ["BoldMarker", "ItalicMarker", "StrikeMarker", "CellBold"] {
                assert!(t.contains(m), "{m} missing:\n{t}");
            }
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn pdf_arabic_hebrew_not_dropped() {
        // Needs system Arabic/Hebrew faces; skipped without them
        // (the missing-glyph warning path is covered below).
        if !Path::new("/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf").exists()
            || !Path::new("/usr/share/fonts/truetype/noto/NotoSansHebrew-Regular.ttf").exists()
        {
            return;
        }
        let text = "# RTL\n\n中文 MARK_MIXRTL العربية English עברית 123 MARK_END\n\nمرحبا بالعالم\n\nשלום עולם\n";
        let out = export(text, "rtl.pdf", &default_opts());
        if let Some(fonts) = pdffonts(&out) {
            let n = fonts
                .lines()
                .filter(|l| l.contains("CID") || l.contains("TrueType"))
                .count();
            assert!(n >= 3, "regular+Arabic+Hebrew faces expected:\n{fonts}");
        }
        if let Some(t) = pdftotext(&out, None) {
            assert!(t.contains("MARK_MIXRTL"), "{t}");
            // Logical text via /ActualText, or shaped presentation
            // forms / visual-order Hebrew if the extractor ignores
            // ActualText — either way the text is present, not blank.
            // poppler maps the shaped glyphs back to base Arabic
            // letters in visual order (ابحرم), so accept logical
            // text, visual order, or presentation forms.
            assert!(
                t.contains("مرحبا")
                    || t.contains("ابحرم")
                    || t.chars().any(|c| {
                        ('\u{0600}'..='\u{06ff}').contains(&c)
                            || ('\u{fb50}'..='\u{feff}').contains(&c)
                    }),
                "Arabic missing from PDF text:\n{t}"
            );
            assert!(
                t.contains("שלום") || t.contains("םולש"),
                "Hebrew missing from PDF text:\n{t}"
            );
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn pdf_missing_glyph_warns_instead_of_blank() {
        // No system fonts: Arabic has no face, so it must draw
        // visible boxes and return a warning, not silently vanish.
        let ext = Extensions {
            inline_math: true,
            subscript: true,
            superscript: true,
            highlight: true,
            diagrams: true,
            callouts: true,
            autolink: true,
            strict: true,
            unicode_punct: false,
            latex_delimiters: true,
            code_block_math: true,
            physics: false,
            legacy_inline_math: false,
        };
        let parsed = openmd_markdown::parse("MARK مرحبا END\n", &ext);
        let mut opts = default_opts();
        opts.no_system_fonts = true;
        let out = test_dir().join("missing-glyph.pdf");
        let warning =
            export_pdf_doc_cancellable("T", &parsed, &out, &opts, None, None)
                .expect("export succeeds");
        let warning = warning.expect("missing glyphs must warn");
        assert!(warning.contains("boxes"), "{warning}");
        if let Some(t) = pdftotext(&out, None) {
            assert!(t.contains("MARK"), "{t}");
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn face_needs_scan_code_and_diagram_source() {
        // Arabic/Hebrew/rare characters that appear ONLY inside a
        // code block or diagram source must still load the script
        // faces and enter the charset: otherwise the code block
        // draws boxes and the embedded-subset shortcut boxes a
        // rare glyph the system font can draw.
        let ext = Extensions {
            inline_math: true,
            subscript: true,
            superscript: true,
            highlight: true,
            diagrams: true,
            callouts: true,
            autolink: true,
            strict: true,
            unicode_punct: false,
            latex_delimiters: true,
            code_block_math: true,
            physics: false,
            legacy_inline_math: false,
        };
        let parsed = openmd_markdown::parse(
            "Plain ASCII prose.\n\n```python\n# مرحبا שלום 靐\nx = 1\n```\n",
            &ext,
        );
        let needs = scan_face_needs(&parsed, "", "", "");
        assert!(needs.arabic, "code-only Arabic loads the Arabic face");
        assert!(needs.hebrew, "code-only Hebrew loads the Hebrew face");
        assert!(
            needs.charset.contains(&'靐'),
            "code-only rare char enters the charset (no subset shortcut)"
        );
        let parsed = openmd_markdown::parse(
            "Plain ASCII prose.\n\n```mermaid\ngraph TD\n    A[مرحبا 靐] --> B[שלום]\n```\n",
            &ext,
        );
        let needs = scan_face_needs(&parsed, "", "", "");
        assert!(needs.arabic && needs.hebrew, "diagram source scanned");
        assert!(needs.charset.contains(&'靐'), "diagram rare char scanned");
        // {title} expansion characters are scanned only when a
        // furniture template actually draws the title.
        let parsed = openmd_markdown::parse("Plain ASCII prose.\n", &ext);
        let needs = scan_face_needs(&parsed, "مرحبا {title}", "", "靐Title");
        assert!(needs.arabic, "header Arabic loads the Arabic face");
        assert!(needs.charset.contains(&'靐'), "expanded title scanned");
        let needs = scan_face_needs(&parsed, "plain header", "", "靐Title");
        assert!(
            !needs.charset.contains(&'靐'),
            "unused title must not block the embedded subset"
        );
    }

    #[test]
    fn reorder_rtl_runs_visual_order() {
        fn piece(text: &str, actual: Option<&str>) -> Piece {
            Piece {
                text: text.to_string(),
                size: 11.0,
                color: Rgb::new(0.0, 0.0, 0.0, None),
                link: false,
                link_url: None,
                underline: false,
                strike: false,
                hl: None,
                code: false,
                face: FaceKind::Regular,
                oblique: false,
                actual_text: actual.map(|a| a.to_string()),
                shift_mm: 0.0,
                math: None,
                emoji: None,
                width_mm: 1.0,
                above_mm: 1.0,
                below_mm: 1.0,
            }
        }
        fn labels(pieces: &[Piece]) -> Vec<String> {
            pieces
                .iter()
                .map(|p| p.actual_text.clone().unwrap_or_else(|| p.text.clone()))
                .collect()
        }
        // Multi-word phrase in an LTR line: second logical word
        // leftmost, comma after the run (next to the first word).
        let mut pieces = vec![
            piece("He said ", None),
            piece("shaped1", Some("مرحبا")),
            piece(" ", None),
            piece("shaped2", Some("بالعالم")),
            piece(", then", None),
        ];
        reorder_rtl_runs(&mut pieces);
        assert_eq!(
            labels(&pieces),
            ["He said ", "بالعالم", " ", "مرحبا", ", then"]
        );
        // Number before an RTL word ends up on its visual right.
        let mut pieces = vec![
            piece("Price is ", None),
            piece("٥٠", None),
            piece(" ", None),
            piece("shaped", Some("ريال")),
            piece(" today", None),
        ];
        reorder_rtl_runs(&mut pieces);
        assert_eq!(
            labels(&pieces),
            ["Price is ", "ريال", " ", "٥٠", " today"]
        );
        // Number after an RTL word ends up on its visual left.
        let mut pieces = vec![
            piece("abc ", None),
            piece("shaped", Some("مرحبا")),
            piece(" ", None),
            piece("٥٠", None),
            piece(" def", None),
        ];
        reorder_rtl_runs(&mut pieces);
        assert_eq!(labels(&pieces), ["abc ", "٥٠", " ", "مرحبا", " def"]);
        // Punctuation between RTL words flips side of its space.
        let mut pieces = vec![
            piece("shaped1", Some("مرحبا")),
            piece(", ", None),
            piece("shaped2", Some("بالعالم")),
        ];
        reorder_rtl_runs(&mut pieces);
        assert_eq!(labels(&pieces), ["بالعالم", " ,", "مرحبا"]);
        // An LTR word breaks the run: each RTL word stays in place.
        let mut pieces = vec![
            piece("shaped1", Some("مرحبا")),
            piece(" hello ", None),
            piece("shaped2", Some("بالعالم")),
        ];
        reorder_rtl_runs(&mut pieces);
        assert_eq!(labels(&pieces), ["مرحبا", " hello ", "بالعالم"]);
    }

    #[test]
    fn wrap_base_direction_ignores_arabic_digits() {
        // Arabic-Indic digits are weak: `١٢٣ hello…` is an LTR
        // paragraph, not right-aligned RTL.
        let (_doc, fonts) = test_fonts();
        let ext = Extensions {
            inline_math: true,
            subscript: true,
            superscript: true,
            highlight: true,
            diagrams: true,
            callouts: true,
            autolink: true,
            strict: true,
            unicode_punct: false,
            latex_delimiters: true,
            code_block_math: true,
            physics: false,
            legacy_inline_math: false,
        };
        let theme = PdfTheme::from_tokens(&github_theme(), true);
        let parsed = openmd_markdown::parse("١٢٣ hello world\n", &ext);
        let lines = wrap_spans(&parsed.blocks[0].spans, 11.0, 0.0, 170.0, &theme, &fonts);
        assert!(!lines[0].rtl, "Arabic digits must not trigger RTL base");
        let parsed = openmd_markdown::parse("مرحبا hello\n", &ext);
        let lines = wrap_spans(&parsed.blocks[0].spans, 11.0, 0.0, 170.0, &theme, &fonts);
        assert!(lines[0].rtl, "first strong RTL still sets RTL base");
    }

    #[test]
    fn pdf_code_block_only_rtl_and_rare_char() {
        if !Path::new("/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf").exists()
            || !Path::new("/usr/share/fonts/truetype/noto/NotoSansHebrew-Regular.ttf").exists()
        {
            return;
        }
        let ext = Extensions {
            inline_math: true,
            subscript: true,
            superscript: true,
            highlight: true,
            diagrams: true,
            callouts: true,
            autolink: true,
            strict: true,
            unicode_punct: false,
            latex_delimiters: true,
            code_block_math: true,
            physics: false,
            legacy_inline_math: false,
        };
        let text = "# CodeOnly\n\nPlain ASCII prose.\n\n```python\n# مرحبا بالعالم שלום עולם 靐\nx = 1\n```\n";
        let parsed = openmd_markdown::parse(text, &ext);
        let out = test_dir().join("code-only-rtl.pdf");
        let warning =
            export_pdf_doc_cancellable("T", &parsed, &out, &default_opts(), None, None)
                .expect("export succeeds");
        assert!(warning.is_none(), "no boxes expected: {warning:?}");
        if let Some(fonts) = pdffonts(&out) {
            let n = fonts
                .lines()
                .filter(|l| l.contains("CID") || l.contains("TrueType"))
                .count();
            assert!(n >= 4, "regular+bold+Arabic+Hebrew expected:\n{fonts}");
        }
        if let Some(t) = pdftotext(&out, None) {
            assert!(t.contains('靐'), "rare char drawn, not boxed:\n{t}");
            assert!(
                t.contains("مرحبا")
                    || t.contains("ابحرم")
                    || t.chars().any(|c| ('\u{0600}'..='\u{06ff}').contains(&c)),
                "code Arabic present:\n{t}"
            );
            assert!(
                t.contains("שלום") || t.contains("םולש"),
                "code Hebrew present:\n{t}"
            );
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn pdf_ltr_rtl_phrase_visual_order() {
        if !Path::new("/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf").exists()
            || !Path::new("/usr/share/fonts/truetype/noto/NotoSansHebrew-Regular.ttf").exists()
        {
            return;
        }
        let text = "He said مرحبا بالعالم, then left. Price is ٥٠ ريال today.\n\nShe wrote שלום עולם and smiled.\n";
        let out = export(text, "bidi-phrase.pdf", &default_opts());
        // Word x positions from pdftotext -bbox: extraction order
        // alone is bidi-processed by poppler, positions are not.
        let bbox = std::process::Command::new("pdftotext")
            .arg("-bbox")
            .arg(&out)
            .arg("-")
            .output();
        if let Ok(bbox) = bbox {
            let xml = String::from_utf8_lossy(&bbox.stdout);
            let x_of = |word: &str| -> Option<f32> {
                xml.lines()
                    .find(|l| l.contains(word))
                    .and_then(|l| l.split("xMin=\"").nth(1))
                    .and_then(|rest| rest.split('"').next())
                    .and_then(|v| v.parse().ok())
            };
            if let (Some(first), Some(second)) = (x_of("مرحبا"), x_of("بالعالم")) {
                assert!(
                    second < first,
                    "بالعالم must be left of مرحبا (visual RTL): {second} !< {first}\n{xml}"
                );
            }
            if let (Some(num), Some(word)) = (x_of("٥٠"), x_of("ريال")) {
                assert!(
                    word < num,
                    "ريال must be left of ٥٠: {word} !< {num}\n{xml}"
                );
            }
            if let (Some(first), Some(second)) = (x_of("שלום"), x_of("עולם")) {
                assert!(
                    second < first,
                    "עולם must be left of שלום: {second} !< {first}\n{xml}"
                );
            }
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn pdf_header_footer_rtl_not_dropped() {
        if !Path::new("/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf").exists()
            || !Path::new("/usr/share/fonts/truetype/noto/NotoSansHebrew-Regular.ttf").exists()
        {
            return;
        }
        let mut opts = default_opts();
        opts.header = "مرحبا {title}".to_string();
        opts.footer = "שלום {page}".to_string();
        let out = export("Body text only.\n", "furniture-rtl.pdf", &opts);
        if let Some(t) = pdftotext(&out, None) {
            assert!(
                t.chars().any(|c| ('\u{0600}'..='\u{06ff}').contains(&c)
                    || ('\u{fb50}'..='\u{feff}').contains(&c)),
                "header Arabic present:\n{t}"
            );
            assert!(
                t.chars().any(|c| ('\u{0590}'..='\u{05ff}').contains(&c)),
                "footer Hebrew present:\n{t}"
            );
            assert!(t.contains("Title"), "expanded title present:\n{t}");
        }
        let _ = std::fs::remove_file(&out);
    }
}
