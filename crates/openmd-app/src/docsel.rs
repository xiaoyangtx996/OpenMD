//! Cross-block document selection for Preview (live) mode.
//!
//! The selection model is a pair of *source byte offsets* (anchor /
//! focus) into the document text, exactly like Typora's: dragging
//! across blocks selects the source range between the two points,
//! Copy as Markdown is that source slice (with the start snapped
//! out over inline formatting markers, see [`markdown_slice`]),
//! rich Copy renders the slice, and typing / Backspace / Cut
//! replace the range in the source.
//!
//! Geometry: while Preview renders, every painted text run records
//! a [`TextSegment`] (screen rect + display/logical text + font +
//! source range). Hit-testing maps a pointer position back to a
//! source offset through the segment's galley; highlighting paints
//! the selected sub-rects of each segment. Blocks with no text
//! segments (diagram, math, image, rule) record a [`BlockRect`]
//! and snap endpoints to their start/end edge.

use std::ops::Range;
use std::sync::Arc;

/// A document selection: source byte offsets, anchor = where the
/// drag/keyboard extension started, focus = the moving end.
/// `anchor == focus` is a caret (collapsed selection).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocSelection {
    pub anchor: usize,
    pub focus: usize,
}

impl DocSelection {
    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.focus)..self.anchor.max(self.focus)
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.focus
    }
}

/// Drag granularity: plain drag selects by character, double-click
/// drag by word, triple-click drag by paragraph (Typora). The
/// paragraph is the innermost paragraph-like unit at the point:
/// a list item, a quote's inner paragraph, a table cell, a code
/// line — not always the whole top-level block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelGranularity {
    Char,
    Word,
    Paragraph,
}

/// Multi-click sequence tracker (double/triple click).
///
/// Timing model (v18-c, Typora-aligned without delaying the
/// single click): a single click keeps its immediate meaning —
/// entering the block editor — with zero added latency. If a
/// second press lands within the multi-click window at (nearly)
/// the same position, the sequence is a double-click: on
/// release without drag movement, the just-entered editor is
/// committed (a no-op when nothing was typed) and the word
/// becomes the document selection instead. A third press
/// likewise selects the paragraph. Typora never delays the
/// first click either (its caret lands immediately and the
/// selection replaces it on the second click); this mirrors
/// that on OpenMD's preview/editor two-surface model.
///
/// `from_preview` records where the sequence started: only a
/// sequence whose first press was outside the block editor
/// converts to a document selection. A double-click inside an
/// editor the user was already editing keeps the editor's
/// native word selection.
#[derive(Debug, Clone, Copy)]
pub struct ClickTracker {
    last_time: f64,
    last_pos: egui::Pos2,
    pub count: u8,
    pub from_preview: bool,
    /// Source offset of the sequence's first press, relative to
    /// the start of the block it hit (recorded by the app from
    /// the rendered-geometry hit test). The first click expands
    /// the block's inline markers in the editor, shifting every
    /// glyph right, so the second press's coordinates reverse-
    /// mapped through the editor galley land on the markers
    /// (`#`, `-`, `**`) instead of the clicked word — the word/
    /// paragraph range must be computed from this first-press
    /// landing point, not the second press's position (v18
    /// review). Relative to the block start so a commit of
    /// another block above it (which shifts document offsets)
    /// does not stale it.
    pub first_rel_offset: Option<usize>,
    /// The latest press completed an image double-click:
    /// it landed on an image body as click detail 2 of a
    /// fast press sequence (presses within
    /// [`IMAGE_DOUBLE_CLICK_WINDOW_S`] and
    /// [`IMAGE_DOUBLE_CLICK_MAX_DIST`] of each other).
    /// Read by the image click route on release; a plain
    /// click only selects the alt. Typora's pairing is
    /// Chromium's click detail — time and position only
    /// (dyn22-b re-measured): the first press need not
    /// have hit the same image (a 2 px cross-boundary
    /// press onto a second image selects that image's
    /// syntax), and Escape between the clicks does not
    /// break the pair (click, Esc, re-click at 280 ms
    /// selects the syntax; only a gap past the window
    /// re-selects the alt). The detail cycles 1-2-3-1
    /// (dyn23-b, R34 fast triple click): the third fast
    /// press on an image re-selects the alt, the fourth
    /// still the alt, and the fifth is detail 2 again
    /// and re-selects the syntax (likewise the eighth).
    /// egui's `double_clicked()` was still wrong for
    /// this: its 300 ms window missed slow double-clicks
    /// Typora accepts. The misfire sequences the review
    /// pinned (paragraph / status bar / panel / menu,
    /// then a fast image click) stay plain clicks
    /// because those presses land far from the image,
    /// so the distance test excludes them on its own.
    pub image_double_click: bool,
    /// Previous primary press (time / position / image
    /// source start it landed on), for the image
    /// double-click judgement above. Every primary press
    /// updates it — document presses through
    /// [`ClickTracker::press`], presses that never reach
    /// the document (menu, status bar, panel, popup,
    /// modal, scrollbar, overlay) through
    /// [`ClickTracker::note_other_press`] — so the pair
    /// is always judged against the immediately
    /// preceding press, wherever it landed.
    prev_press_time: f64,
    prev_press_pos: egui::Pos2,
    prev_press_image: Option<usize>,
    /// Click detail (1/2/3, cycling) of the previous
    /// primary press, for the image judgement above.
    prev_press_detail: u8,
}

impl Default for ClickTracker {
    fn default() -> Self {
        Self {
            last_time: f64::NEG_INFINITY,
            last_pos: egui::Pos2::ZERO,
            count: 0,
            from_preview: false,
            first_rel_offset: None,
            image_double_click: false,
            prev_press_time: f64::NEG_INFINITY,
            prev_press_pos: egui::Pos2::ZERO,
            prev_press_image: None,
            prev_press_detail: 0,
        }
    }
}

/// Multi-click window: presses closer than this in time and
/// position continue the sequence. 450 ms matches the v17
/// drag-granularity window (and typical OS double-click time).
pub const MULTI_CLICK_WINDOW_S: f64 = 0.45;
pub const MULTI_CLICK_MAX_DIST: f32 = 8.0;

/// Image double-click window / distance, measured on
/// Typora 1.14.9 (dyn22-b review P1-2, rich.md image):
/// press gaps of 490 ms still select the syntax and
/// 505 ms only the alt; a second press 2 px (or 2,2 px
/// diagonal) from the first still counts, 3 px does
/// not. Chromium's click-detail window, stricter and
/// longer than the text multi-click window above, so
/// the image judgement keeps its own constants.
pub const IMAGE_DOUBLE_CLICK_WINDOW_S: f64 = 0.5;
pub const IMAGE_DOUBLE_CLICK_MAX_DIST: f32 = 3.0;

impl ClickTracker {
    /// Register a primary press; returns the click count
    /// (1, 2, or 3 — capped, so a fourth click re-selects the
    /// paragraph). `inside_editor` says whether this press
    /// landed inside the block editor (or placeholder editor);
    /// it only matters for the first press of a sequence.
    /// `image` is the source start of the rendered image
    /// the press landed on, if any (dyn22-b review P1-2).
    pub fn press(
        &mut self,
        time: f64,
        pos: egui::Pos2,
        inside_editor: bool,
        image: Option<usize>,
    ) -> u8 {
        if time - self.last_time < MULTI_CLICK_WINDOW_S
            && pos.distance(self.last_pos) < MULTI_CLICK_MAX_DIST
            && self.count >= 1
        {
            self.count = (self.count + 1).min(3);
        } else {
            self.count = 1;
            self.from_preview = !inside_editor;
            self.first_rel_offset = None;
        }
        self.last_time = time;
        self.last_pos = pos;
        self.note_image_press(time, pos, image);
        self.count
    }

    /// Record a primary press that does not go through
    /// [`ClickTracker::press`] (menu / status bar / panel /
    /// popup / modal / scrollbar / overlay / other view).
    /// It becomes the previous press for the next one:
    /// judged by position alone, a press far from the
    /// image (status bar, panel, menu bar) keeps a fast
    /// image click after it a plain alt click, while a
    /// press swallowed by a closing menu that landed on
    /// the image still counts as the first click of the
    /// pair (Typora: menu covering the image, click,
    /// click fast selects the syntax).
    pub fn note_other_press(&mut self, time: f64, pos: egui::Pos2) {
        self.image_double_click = false;
        self.prev_press_detail = self.next_press_detail(time, pos);
        self.prev_press_time = time;
        self.prev_press_pos = pos;
        self.prev_press_image = None;
    }

    /// Click detail of a press at `time`/`pos`: one more
    /// than the previous press's detail (cycling 3 -> 1)
    /// when it lands within the image double-click
    /// window and distance of that press, else 1.
    fn next_press_detail(&self, time: f64, pos: egui::Pos2) -> u8 {
        if self.prev_press_detail >= 1
            && time - self.prev_press_time <= IMAGE_DOUBLE_CLICK_WINDOW_S
            && pos.distance(self.prev_press_pos) < IMAGE_DOUBLE_CLICK_MAX_DIST
        {
            self.prev_press_detail % 3 + 1
        } else {
            1
        }
    }

    fn note_image_press(
        &mut self,
        time: f64,
        pos: egui::Pos2,
        image: Option<usize>,
    ) {
        // Time and position only, as Typora / Chromium
        // judge click detail: what the previous press
        // hit (another image across a 2 px boundary, a
        // paragraph, a menu covering the image) and any
        // Escape in between do not matter. Only detail 2
        // selects the syntax: the third fast press
        // (detail 3) and the fourth (detail 1 again)
        // re-select the alt, the fifth (detail 2)
        // selects the syntax once more (dyn23-b).
        let detail = self.next_press_detail(time, pos);
        self.image_double_click = image.is_some() && detail == 2;
        self.prev_press_detail = detail;
        self.prev_press_time = time;
        self.prev_press_pos = pos;
        self.prev_press_image = image;
    }

    /// True when the latest press completed a double-click
    /// on the image whose syntax starts at `source_start`
    /// (the latest press itself must have landed on that
    /// image; the press before it may have hit anything
    /// within the time / distance window).
    pub fn image_double_click_for(&self, source_start: usize) -> bool {
        self.image_double_click
            && self.prev_press_image == Some(source_start)
    }

    pub fn granularity(&self) -> SelGranularity {
        match self.count {
            2 => SelGranularity::Word,
            3 => SelGranularity::Paragraph,
            _ => SelGranularity::Char,
        }
    }
}

/// In-progress pointer drag that may become a document selection.
/// Created on primary press inside the document; becomes a real
/// selection once the pointer moves past the click threshold, so
/// plain clicks keep their existing meaning (enter block editor,
/// follow link, toggle checkbox, …).
#[derive(Debug, Clone)]
pub struct SelDrag {
    pub press_pos: egui::Pos2,
    /// Anchor range: a caret for char granularity, the word for
    /// double-click drag, the paragraph for triple-click drag.
    pub anchor: Range<usize>,
    pub granularity: SelGranularity,
    pub moved: bool,
    /// Click count of the press that started this drag (1/2/3).
    pub click_count: u8,
    /// The click sequence started outside the block editor and
    /// without modifiers or a special click target (link,
    /// checkbox, image, …), so a release without movement at
    /// count 2/3 converts to a word/paragraph document
    /// selection instead of the old click handling.
    pub multi_click_select: bool,
    /// Press started inside the block editor; conversion to a
    /// document selection happens when the drag leaves the editor.
    pub from_editor: bool,
    /// Anchor must be resolved next frame (the press committed a
    /// block edit first, so last frame's geometry is stale).
    pub pending_anchor: bool,
    /// Document source offset of the press point, resolved
    /// against the rendered geometry / first-click cursor
    /// before inline-marker expansion could shift it (see
    /// [`ClickTracker::first_rel_offset`]). Set for presses in
    /// Preview and for the second/third press of a sequence
    /// that started there; `None` for a press inside an editor
    /// the user was already using, where the editor galley is
    /// the exact surface the user pressed on.
    pub press_offset: Option<usize>,
    /// Editor cursor at press time, for freezing inline
    /// marker visibility during an in-editor drag
    /// (dyn13-b): expanding the `**` markers when the
    /// growing selection first touches the construct
    /// shifted the text right mid-drag, so a forward drag
    /// ended several chars short of the same drag in
    /// reverse (rich.md paragraph 9/58 vs 10/63, Typora
    /// 10/64 both ways with markers unexpanded).
    pub layout_cursor: Option<Range<usize>>,
}

/// Block-editor geometry recorded each frame, so a drag starting
/// inside the editor can convert to a document selection anchored
/// at the press point when it leaves the editor.
#[derive(Debug, Clone)]
pub struct EditorGeom {
    pub galley: Arc<egui::text::Galley>,
    pub galley_pos: egui::Pos2,
    pub rect: egui::Rect,
    /// Source offset where the edited block starts.
    pub src_start: usize,
    pub block_idx: usize,
}

/// One rendered text run recorded during a Preview render pass.
#[derive(Debug, Clone)]
pub struct TextSegment {
    /// Screen rect the run was painted into.
    pub rect: egui::Rect,
    /// Text as painted (shaped for display; may differ from
    /// `logical` for RTL/Indic/emoji-modifier stripping).
    /// `Rc` so the common display == logical case shares one
    /// allocation: segments are re-recorded every frame.
    pub display: std::sync::Arc<str>,
    /// The unshaped piece of span text this run shows.
    pub logical: std::sync::Arc<str>,
    pub font: egui::FontId,
    pub italics: bool,
    pub line_height: f32,
    /// Source byte range of `logical` in the document. The source
    /// slice may differ from `logical` (code span backticks, quote
    /// markers inside a soft-break span, entities); offsets map
    /// through [`map_logical_to_source`].
    pub src: Range<usize>,
    /// Clip rect the run was painted under (D-123): a
    /// no-wrap code line extends past its horizontal-scroll
    /// viewport in content coordinates, so the selection
    /// highlight must be intersected with this or it paints
    /// past the code block's right edge to the window edge.
    pub clip: egui::Rect,
}

/// A rendered top-level block's rect, for endpoint snapping on
/// non-text blocks and whole-block highlight painting.
#[derive(Debug, Clone)]
pub struct BlockRect {
    pub idx: usize,
    pub rect: egui::Rect,
    pub src: Range<usize>,
    /// Paint a translucent whole-block rect when the block is
    /// fully inside the selection (diagram/math/image/rule/yaml/
    /// toc/html blocks have no text segments to highlight).
    pub paint_whole: bool,
}

// ---------------------------------------------------------------------------
// Pure text logic
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Word,
    Space,
    Punct,
    /// CJK script runs, split so mixed text (`混合text文本`)
    /// never selects as one word even without ICU. With ICU
    /// present these classes only serve the fallback path and
    /// word motion.
    Han,
    Hiragana,
    Katakana,
    Hangul,
}

fn char_class(c: char) -> CharClass {
    match c {
        // CJK Unified Ideographs (+ Extension A / compatibility).
        '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}' | '\u{f900}'..='\u{faff}' => {
            CharClass::Han
        }
        '\u{3040}'..='\u{309f}' => CharClass::Hiragana,
        // Katakana (+ halfwidth).
        '\u{30a0}'..='\u{30ff}' | '\u{ff66}'..='\u{ff9f}' => CharClass::Katakana,
        // Hangul syllables + Jamo.
        '\u{ac00}'..='\u{d7af}' | '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' => {
            CharClass::Hangul
        }
        _ if c.is_alphanumeric() || c == '_' => CharClass::Word,
        _ if c.is_whitespace() => CharClass::Space,
        _ => CharClass::Punct,
    }
}

fn is_word_class(class: CharClass) -> bool {
    matches!(
        class,
        CharClass::Word
            | CharClass::Han
            | CharClass::Hiragana
            | CharClass::Katakana
            | CharClass::Hangul
    )
}

/// Word range at `offset` in `text` (double-click selection).
///
/// Typora is Chromium: its word selection is ICU UAX #29 word
/// breaking with the CJK dictionary （段落 selects as one word
/// inside a Chinese sentence, `don't` / `3.14` / `snake_case`
/// stay whole — sampled v18-c). When a system ICU is present
/// (`crate::wordbreak`, dlopened like libhunspell) it decides;
/// otherwise the script-class fallback below approximates it
/// (Latin/digit/underscore runs with internal apostrophes and
/// decimal points, CJK split by script so `混合text文本` is
/// three words, Markdown markers are punctuation so a word
/// inside `**bold words**` selects just the word).
///
/// At a boundary the following word wins, except at end of
/// text / before whitespace or a newline where the preceding
/// word wins.
pub fn word_range_at(text: &str, offset: usize) -> Range<usize> {
    if let Some(range) = marker_word_snap(text, offset) {
        return range;
    }
    if let Some(range) = crate::wordbreak::word_segment_at(text, offset) {
        return range;
    }
    word_range_fallback(text, offset)
}

/// Double-click landing on an inline marker run selects the
/// word it wraps (R12 D-149). The first click of the pair
/// expands `**` around the word and shifts it right, so the
/// second press at the same x lands on the marker itself;
/// Typora selects the whole word there. Only paired markers
/// snap (`**bold**`, `*it*`, `` `code` ``, `~~gone~~`,
/// `==hi==`, `$x$`) plus a heading `#` prefix — a lone
/// literal `*` in prose keeps its punctuation selection.
fn marker_word_snap(text: &str, offset: usize) -> Option<Range<usize>> {
    let offset = floor_boundary(text, offset.min(text.len()));
    let is_marker = |c: char| matches!(c, '*' | '_' | '~' | '=' | '`' | '$' | '#');
    // The marker run touching the offset (same char both ways).
    let mut start = offset;
    let mut marker = None;
    while start > 0 {
        let c = text[..start].chars().next_back().unwrap();
        if !is_marker(c) || marker.is_some_and(|m| m != c) {
            break;
        }
        marker = Some(c);
        start -= c.len_utf8();
    }
    let mut end = offset;
    while end < text.len() {
        let c = text[end..].chars().next().unwrap();
        if !is_marker(c) || marker.is_some_and(|m| m != c) {
            break;
        }
        marker = Some(c);
        end += c.len_utf8();
    }
    let marker = marker?;
    if start == end {
        return None;
    }
    let run = &text[start..end];
    if marker == '#' {
        // Heading prefix at line start: snap to the first word.
        let line_start = text[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
        if text[line_start..start].chars().all(|c| c == ' ') {
            let rest = &text[end..];
            let word_at = end + rest.len() - rest.trim_start_matches(' ').len();
            if word_at > end && word_at < text.len() {
                let word = word_range_fallback(text, word_at);
                if word.start == word_at && word.end > word.start {
                    return Some(word);
                }
            }
        }
        return None;
    }
    // Opening marker: word right after, paired closing run
    // later on the same line.
    if end < text.len() {
        let next = text[end..].chars().next().unwrap();
        if is_word_class(char_class(next)) {
            let word = word_range_fallback(text, end);
            if word.start == end && word.end > word.start {
                let line_end = text[word.end..]
                    .find('\n')
                    .map(|i| word.end + i)
                    .unwrap_or(text.len());
                if text[word.end..line_end].contains(run) {
                    return Some(word);
                }
            }
        }
    }
    // Closing marker: word right before, paired opening run
    // earlier on the same line.
    if start > 0 {
        let prev = text[..start].chars().next_back().unwrap();
        if is_word_class(char_class(prev)) {
            let word = word_range_fallback(text, start - prev.len_utf8());
            if word.end == start && word.end > word.start {
                let line_start = text[..word.start]
                    .rfind('\n')
                    .map(|i| i + 1)
                    .unwrap_or(0);
                if text[line_start..word.start].contains(run) {
                    return Some(word);
                }
            }
        }
    }
    None
}

/// Script-class word range, used when no system ICU is
/// available (and directly by tests).
pub(crate) fn word_range_fallback(text: &str, offset: usize) -> Range<usize> {
    let offset = floor_boundary(text, offset.min(text.len()));
    // Expansion is bounded to a window around the offset, like
    // the ICU path's capped token window: without ICU a
    // double-click inside a giant token (36 MB base64 blob)
    // must not walk the whole run either (v18 review). A run
    // longer than the window is truncated at its edges.
    const MAX_EXPAND: usize = 4096;
    let lo = floor_boundary(text, offset.saturating_sub(MAX_EXPAND));
    let hi = floor_boundary(
        text,
        offset.saturating_add(MAX_EXPAND).min(text.len()),
    );
    let before = text[..offset].chars().next_back();
    let after = text[offset..].chars().next();
    let class = match (before, after) {
        (Some(b), Some(a)) => {
            if char_class(a) != CharClass::Space && a != '\n' {
                char_class(a)
            } else if char_class(b) != CharClass::Space {
                char_class(b)
            } else {
                char_class(a)
            }
        }
        (Some(b), None) => char_class(b),
        (None, Some(a)) => char_class(a),
        (None, None) => return 0..0,
    };
    if class == CharClass::Space {
        // Double-clicking whitespace selects the whitespace run
        // (browsers/Typora), but never across a newline.
        let mut start = offset;
        while start > lo {
            let c = text[..start].chars().next_back().unwrap();
            if c == '\n' || char_class(c) != CharClass::Space {
                break;
            }
            start -= c.len_utf8();
        }
        let mut end = offset;
        while end < hi {
            let c = text[end..].chars().next().unwrap();
            if c == '\n' || char_class(c) != CharClass::Space {
                break;
            }
            end += c.len_utf8();
        }
        return start..end;
    }
    // Expand over the same-class run. Inside a Latin word, an
    // apostrophe between letters (`don't`) and a decimal
    // point/comma between digits (`3.14`, `1,000`) join the
    // run, matching ICU; the joiner only counts when the
    // character beyond it is also in the run.
    let joins = |joiner: char, inner: char, outer: char| -> bool {
        class == CharClass::Word
            && ((joiner == '\'' || joiner == '\u{2019}')
                && inner.is_alphabetic()
                && outer.is_alphabetic()
                || (joiner == '.' || joiner == ',')
                    && inner.is_ascii_digit()
                    && outer.is_ascii_digit())
    };
    let mut start = offset;
    while start > lo {
        let c = text[..start].chars().next_back().unwrap();
        if char_class(c) == class {
            start -= c.len_utf8();
            continue;
        }
        // c is a possible joiner; the run character inside is
        // at `start`, the one beyond the joiner before it.
        let inner = text[start..].chars().next();
        let outer = text[..start - c.len_utf8()].chars().next_back();
        if let (Some(inner), Some(outer)) = (inner, outer) {
            if char_class(outer) == class && joins(c, inner, outer) {
                start -= c.len_utf8();
                continue;
            }
        }
        break;
    }
    let mut end = offset;
    while end < hi {
        let c = text[end..].chars().next().unwrap();
        if char_class(c) == class {
            end += c.len_utf8();
            continue;
        }
        let inner = text[..end].chars().next_back();
        let outer = text[end + c.len_utf8()..].chars().next();
        if let (Some(inner), Some(outer)) = (inner, outer) {
            if char_class(outer) == class && joins(c, inner, outer) {
                end += c.len_utf8();
                continue;
            }
        }
        break;
    }
    start..end
}

/// Offset of the end of the next word after `offset`
/// (Ctrl+Shift+Right): skip non-word characters, then the
/// word. ICU segmentation when available (Chinese words move
/// by dictionary word, like Typora), class runs otherwise.
pub fn next_word_end(text: &str, offset: usize) -> usize {
    // Sentence punctuation is its own word-motion stop
    // (dyn20 A, R31): Ctrl+Shift+Left from after
    // `words.` lands before the `.` (69/425, typing
    // leaves `Q.`), not at the start of `words`
    // (68/419); the next press reaches the word start.
    // Markdown markers (`**`) are not sentence
    // punctuation and stay skipped, as before.
    let offset0 = floor_boundary(text, offset.min(text.len()));
    if let Some(c) = text[offset0..].chars().next() {
        if matches!(c, '.' | ',' | ';' | ':' | '!' | '?')
            && text[..offset0]
                .chars()
                .next_back()
                .is_some_and(|p| p.is_alphanumeric())
        {
            return offset0 + c.len_utf8();
        }
    }
    if let Some(end) = crate::wordbreak::word_motion(text, offset, true) {
        return end;
    }
    let mut i = floor_boundary(text, offset.min(text.len()));
    while i < text.len() {
        let c = text[i..].chars().next().unwrap();
        if is_word_class(char_class(c)) {
            break;
        }
        i += c.len_utf8();
    }
    // Same-class run (mixed-script tokens stop at the script
    // boundary, like word selection).
    let class = text[i..].chars().next().map(char_class);
    while i < text.len() {
        let c = text[i..].chars().next().unwrap();
        if Some(char_class(c)) != class {
            break;
        }
        i += c.len_utf8();
    }
    i
}

/// Offset of the start of the previous word before `offset`
/// (Ctrl+Shift+Left).
pub fn prev_word_start(text: &str, offset: usize) -> usize {
    // Sentence-punctuation stop, mirror of
    // `next_word_end` (dyn20 A, R31, see there).
    let offset0 = floor_boundary(text, offset.min(text.len()));
    if let Some(c) = text[..offset0].chars().next_back() {
        if matches!(c, '.' | ',' | ';' | ':' | '!' | '?')
            && text[..offset0 - c.len_utf8()]
                .chars()
                .next_back()
                .is_some_and(|p| p.is_alphanumeric())
        {
            return offset0 - c.len_utf8();
        }
    }
    if let Some(mut start) = crate::wordbreak::word_motion(text, offset, false) {
        // ICU segments include the leading space
        // (` words`); Typora's Ctrl+Shift+Left lands on
        // the word itself (dyn20 A probe: second press
        // 68/420, not 68/419).
        while start < offset0
            && text[start..].starts_with(' ')
            && text[start + 1..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric())
        {
            start += 1;
        }
        return start;
    }
    let mut i = floor_boundary(text, offset.min(text.len()));
    while i > 0 {
        let c = text[..i].chars().next_back().unwrap();
        if is_word_class(char_class(c)) {
            break;
        }
        i -= c.len_utf8();
    }
    let class = text[..i].chars().next_back().map(char_class);
    while i > 0 {
        let c = text[..i].chars().next_back().unwrap();
        if Some(char_class(c)) != class {
            break;
        }
        i -= c.len_utf8();
    }
    i
}

/// Move one character (grapheme-ish: one `char`, skipping over
/// combining marks / variation selectors / ZWJ sequences so a
/// caret never lands inside a cluster).
pub fn move_char(text: &str, offset: usize, forward: bool) -> usize {
    let offset = floor_boundary(text, offset.min(text.len()));
    if forward {
        let mut i = offset;
        let mut first = true;
        while i < text.len() {
            let c = text[i..].chars().next().unwrap();
            if !first && c != '\u{200d}' && !is_cluster_continuation(c) {
                break;
            }
            first = false;
            i += c.len_utf8();
            if c == '\u{200d}' {
                // ZWJ: the next char joins this cluster.
                if i < text.len() {
                    i += text[i..].chars().next().unwrap().len_utf8();
                }
            }
        }
        i
    } else {
        let mut i = offset;
        while i > 0 {
            let c = text[..i].chars().next_back().unwrap();
            i -= c.len_utf8();
            if !is_cluster_continuation(c) {
                // Also absorb preceding ZWJ-joined base chars
                // (👨‍👩‍👧 chains), then the cluster is complete.
                while i > 0 && text[..i].ends_with('\u{200d}') {
                    i -= '\u{200d}'.len_utf8();
                    if i > 0 {
                        i -= text[..i].chars().next_back().unwrap().len_utf8();
                    }
                }
                break;
            }
        }
        i
    }
}

fn is_cluster_continuation(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036f}'   // combining diacriticals
        | '\u{fe00}'..='\u{fe0f}' // variation selectors
        | '\u{1f3fb}'..='\u{1f3ff}' // skin tones
        | '\u{20d0}'..='\u{20ff}' // combining marks for symbols
    )
}

pub fn floor_boundary(text: &str, mut offset: usize) -> usize {
    offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Map a byte offset in a segment's logical text to the matching
/// offset within its source slice. Identity when the slice equals
/// the logical text (the common case); substring offset for code /
/// math spans (`` `code` ``, `$x$`); common prefix/suffix alignment
/// otherwise (quote marker inside a soft-break span, entities,
/// emoji shortcodes), proportional in the differing middle.
pub fn map_logical_to_source(logical: &str, source: &str, pos: usize) -> usize {
    map_aligned(logical, source, pos)
}

/// Inverse of [`map_logical_to_source`].
pub fn map_source_to_logical(logical: &str, source: &str, pos: usize) -> usize {
    map_aligned(source, logical, pos)
}

fn map_aligned(from: &str, to: &str, pos: usize) -> usize {
    align(from, to).apply(from, to, pos)
}

/// Map both ends of a logical range in one alignment pass
/// (segment recording maps start and end of every visible span
/// every frame; aligning twice re-scanned the span text).
pub fn map_logical_range_to_source(
    logical: &str,
    source: &str,
    range: Range<usize>,
) -> Range<usize> {
    let a = align(logical, source);
    a.apply(logical, source, range.start)..a.apply(logical, source, range.end)
}

enum Align {
    Identity,
    Substring(usize),
    PrefixSuffix { prefix: usize, suffix: usize },
}

impl Align {
    fn apply(&self, from: &str, to: &str, pos: usize) -> usize {
        let pos = floor_boundary(from, pos.min(from.len()));
        match *self {
            Align::Identity => pos,
            Align::Substring(base) => base + pos,
            Align::PrefixSuffix { prefix, suffix } => {
                if pos < prefix {
                    return pos.min(to.len());
                }
                if pos > from.len() - suffix {
                    return to.len() - (from.len() - pos);
                }
                let from_mid = from.len() - prefix - suffix;
                let to_mid = to.len() - prefix - suffix;
                if from_mid == 0 {
                    // Caret at the insertion point (e.g. after the soft
                    // break in "\nline2" vs "\n> line2"): land after the
                    // inserted source text.
                    return prefix + to_mid;
                }
                let mapped = prefix + (pos - prefix) * to_mid / from_mid;
                floor_boundary(to, mapped.min(to.len()))
            }
        }
    }
}

fn align(from: &str, to: &str) -> Align {
    if from == to {
        return Align::Identity;
    }
    // Substring alignment (code/math delimiters around the
    // logical text). Only when the match is offset from the
    // start: a logical prefix of the source (`&` vs `&amp;`)
    // must go through prefix/suffix alignment so the end maps
    // to the source end.
    if !from.is_empty() {
        if let Some(base) = to.find(from) {
            if base > 0 {
                return Align::Substring(base);
            }
        }
    }
    // Common prefix / suffix (on char boundaries).
    let mut prefix = 0;
    for (a, b) in from.chars().zip(to.chars()) {
        if a != b {
            break;
        }
        prefix += a.len_utf8();
    }
    let mut suffix = 0;
    for (a, b) in from.chars().rev().zip(to.chars().rev()) {
        if a != b || prefix + suffix + a.len_utf8() > from.len().min(to.len()) {
            break;
        }
        suffix += a.len_utf8();
    }
    Align::PrefixSuffix { prefix, suffix }
}

/// Markdown source slice for a selection range, Typora-style:
/// the exact source between the endpoints, except the start is
/// snapped outward over inline formatting markers when it falls
/// inside (or at the start of) a formatted span — selecting from
/// inside `**bold words**` copies `**bold words** …`, not
/// `ld words** …`. The end is exact (Typora sample: ending inside
/// bold copies `… **bold ` with no closing marker added).
///
/// `formatted` holds source ranges of formatted inline spans
/// (bold/italic/link/code/…), as collected from the parsed doc.
pub fn markdown_slice(text: &str, range: Range<usize>, formatted: &[(usize, usize)]) -> String {
    let start = floor_boundary(text, range.start.min(text.len()));
    let end = floor_boundary(text, range.end.min(text.len()));
    if start >= end {
        return String::new();
    }
    let snapped = snap_start_out(text, start, formatted);
    text[snapped..end].to_string()
}

fn snap_start_out(text: &str, start: usize, formatted: &[(usize, usize)]) -> usize {
    // The innermost formatted span containing the start (or
    // starting exactly at it) owns the markers to snap over.
    let mut best: Option<(usize, usize)> = None;
    for &(s, e) in formatted {
        if s <= start && start < e {
            if best.is_none_or(|(bs, be)| (e - s) < (be - bs)) {
                best = Some((s, e));
            }
        }
    }
    let Some((span_start, _)) = best else {
        return start;
    };
    if start == span_start && !starts_with_marker(text, span_start) {
        // At the very start of the span content: still snap over
        // the opening markers (selecting the whole bold text
        // copies its markers in Typora).
    }
    // Scan back over the marker run immediately before the span
    // content: `**`, `*`, `~~`, `==`, `~`, `^`, backticks, and a
    // link/image bracket `[` / `![` possibly nested inside emphasis
    // (`**[text](url)**`).
    let bytes = text.as_bytes();
    let mut i = span_start.min(bytes.len());
    // Inline HTML open tag (`<u>`, `<mark>`, `<b>`, …) directly
    // before the content.
    if i > 0 && bytes[i - 1] == b'>' {
        if let Some(lt) = text[..i].rfind('<') {
            let tag = &text[lt..i];
            if tag.len() <= 40
                && !tag.contains('\n')
                && tag[1..].starts_with(|c: char| c.is_ascii_alphabetic())
            {
                i = lt;
            }
        }
    }
    let mut scanned = i;
    while scanned > 0 {
        let c = bytes[scanned - 1] as char;
        if matches!(c, '*' | '_' | '~' | '=' | '^' | '`' | '[') {
            scanned -= 1;
        } else if c == '!' && scanned >= 2 && bytes[scanned - 2] == b'[' {
            // `![` image bracket: the `[` was consumed above only
            // when it directly precedes; here `!` is before `[`…
            break;
        } else {
            break;
        }
    }
    // Image: `![alt](url)` — after consuming `[`, an `!` may
    // precede it.
    if scanned > 0 && bytes[scanned - 1] == b'!' && scanned < i && bytes[scanned] == b'[' {
        scanned -= 1;
    }
    if scanned < i {
        return scanned;
    }
    if i < span_start {
        // An inline HTML open tag was consumed above.
        return i;
    }
    // No markers before the span: the span range itself may start
    // with the marker (code span `` `code` ``, math `$x$` — their
    // source ranges include the delimiters). Snap to the span
    // start so the opening delimiter is kept.
    if starts_with_marker(text, span_start) {
        return span_start;
    }
    start
}

fn starts_with_marker(text: &str, at: usize) -> bool {
    matches!(
        text.as_bytes().get(at),
        Some(b'`' | b'$' | b'\\')
    )
}

// ---------------------------------------------------------------------------
// Geometry (hit-testing / highlight / visual lines)
// ---------------------------------------------------------------------------

/// Lay out a segment's display text the way its label did
/// (wrap at the recorded rect width). egui's font cache makes
/// repeat layouts of the same run cheap.
pub fn segment_galley(fonts: &egui::text::Fonts, seg: &TextSegment) -> Arc<egui::text::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.text = seg.display.to_string();
    job.sections.push(egui::text::LayoutSection {
        leading_space: 0.0,
        byte_range: 0..seg.display.len(),
        format: egui::text::TextFormat {
            font_id: seg.font.clone(),
            line_height: Some(seg.line_height),
            italics: seg.italics,
            ..Default::default()
        },
    });
    // +1px slack: the recorded rect can be a fraction narrower
    // than the text (label allocation rounding), which would
    // wrap the last word onto a phantom second row.
    job.wrap.max_width = seg.rect.width().max(1.0) + 1.0;
    job.wrap.break_anywhere = false;
    fonts.layout_job(job)
}

/// Source offset for a pointer position inside a segment.
fn segment_offset_at(
    fonts: &egui::text::Fonts,
    doc_text: &str,
    seg: &TextSegment,
    pos: egui::Pos2,
) -> usize {
    let galley = segment_galley(fonts, seg);
    // 1px left bias (dyn5/R17 D-155): egui's `char_at` puts
    // the caret after a glyph once the pointer reaches
    // its logical centre, Chromium/Typora before it at
    // the centre. Measured on the 36px heading
    // "Word Count Heading One": a drag starting at x255
    // (the centre of the 'o' in "Word")
    // anchors before the 'o' in Typora after the
    // word-count panel has been opened (selection
    // "ord Count Head", 14 chars) but after it in ours
    // ("rd Count Head", 13) — the whole R16 word-count
    // 13-vs-14 residual; the counting basis itself is
    // identical (keyboard selection of 14 chars and of
    // the whole 22-char heading both count 14/22 in
    // Typora, and our selection chars are the UTF-16
    // length of the selected source). Bias sweeps on
    // the R17 drag (255,95 -> 520,95) read 13 chars at
    // 1px left, 12 at 2px left and 13 (paragraph 18,
    // against Typora's 20) at 1px right. R19 still
    // measured 13 vs 14; dyn8-c traced it to the press
    // anchor using the pointer's latest position, so
    // motion steps coalesced into a delayed press
    // frame anchored a character late (highlight
    // x267..520, "rd Count Head") — fixed at the press
    // site in `doc_sel_pointer` (press origin), after
    // which the same drag highlights x245..520
    // ("ord Count Head", 14). The 1px bias stays.
    let cursor = galley.cursor_from_pos(pos - seg.rect.min - egui::vec2(1.0, 0.0));
    let display_chars = seg.display.chars().count();
    let logical_chars = seg.logical.chars().count();
    let logical_char = if display_chars == logical_chars || display_chars == 0 {
        cursor.index.min(logical_chars)
    } else {
        // Shaped display (RTL reorder / stripped modifiers):
        // proportional mapping is the best available.
        cursor.index * logical_chars / display_chars.max(1)
    };
    let logical_byte = seg
        .logical
        .char_indices()
        .nth(logical_char)
        .map(|(b, _)| b)
        .unwrap_or(seg.logical.len());
    let source_slice = doc_text.get(seg.src.clone()).unwrap_or("");
    seg.src.start + map_logical_to_source(&seg.logical, source_slice, logical_byte)
}

/// Screen position (caret rect) of a source offset inside a
/// segment, for Up/Down column memory.
pub fn segment_caret_pos(
    fonts: &egui::text::Fonts,
    doc_text: &str,
    seg: &TextSegment,
    offset: usize,
) -> egui::Pos2 {
    let source_slice = doc_text.get(seg.src.clone()).unwrap_or("");
    let logical_byte = map_source_to_logical(
        &seg.logical,
        source_slice,
        offset.saturating_sub(seg.src.start).min(source_slice.len()),
    );
    let logical_char = seg.logical[..logical_byte.min(seg.logical.len())]
        .chars()
        .count();
    let display_chars = seg.display.chars().count();
    let logical_chars = seg.logical.chars().count();
    let display_char = if display_chars == logical_chars || logical_chars == 0 {
        logical_char.min(display_chars)
    } else {
        logical_char * display_chars / logical_chars.max(1)
    };
    let galley = segment_galley(fonts, seg);
    let rect = galley.pos_from_cursor(egui::text::CCursor::new(display_char));
    seg.rect.min + rect.min.to_vec2()
}

/// Map a pointer position to a source offset. `blocks` are the
/// recorded block rects (document order), `segments` the text
/// runs. Positions above the first block / below the last snap to
/// the document edges; positions inside a non-text block snap to
/// its nearer edge; everywhere else the nearest text run wins
/// (vertical distance dominates, so dragging in the right margin
/// lands at the end of the line beside the pointer).
pub fn hit_test(
    fonts: &egui::text::Fonts,
    doc_text: &str,
    segments: &[TextSegment],
    blocks: &[BlockRect],
    pos: egui::Pos2,
) -> Option<usize> {
    if let (Some(first), Some(last)) = (blocks.first(), blocks.last()) {
        if pos.y < first.rect.top() - 4.0 {
            return Some(first.src.start);
        }
        if pos.y > last.rect.bottom() + 4.0 {
            return Some(last.src.end);
        }
    }
    // Inside a non-text block: snap to its nearer edge so dragging
    // through a diagram/math/image includes or excludes it whole.
    for b in blocks {
        if b.paint_whole && b.rect.contains(pos) {
            return Some(if pos.y < b.rect.center().y {
                b.src.start
            } else {
                b.src.end
            });
        }
    }
    let mut best: Option<(&TextSegment, f32)> = None;
    for seg in segments {
        if seg.rect.is_negative() || !seg.rect.is_finite() {
            continue;
        }
        let dx = (seg.rect.left() - pos.x).max(pos.x - seg.rect.right()).max(0.0);
        let dy = (seg.rect.top() - pos.y).max(pos.y - seg.rect.bottom()).max(0.0);
        // Vertical distance dominates: the line beside the pointer
        // is the target even far into the margin. The small dx
        // term breaks ties between table columns / list items.
        let score = dy * 16.0 + dx;
        if best.is_none_or(|(_, s)| score < s) {
            best = Some((seg, score));
        }
    }
    let (seg, _) = best?;
    Some(segment_offset_at(fonts, doc_text, seg, pos))
}

/// Highlight rects for the part of `seg` inside `range`
/// (screen coordinates, one rect per visual row piece).
pub fn segment_highlight_rects(
    fonts: &egui::text::Fonts,
    doc_text: &str,
    seg: &TextSegment,
    range: &Range<usize>,
) -> Vec<egui::Rect> {
    if seg.src.end <= range.start || seg.src.start >= range.end {
        return Vec::new();
    }
    let source_slice = doc_text.get(seg.src.clone()).unwrap_or("");
    let lo = map_source_to_logical(
        &seg.logical,
        source_slice,
        range.start.saturating_sub(seg.src.start).min(source_slice.len()),
    );
    let hi = map_source_to_logical(
        &seg.logical,
        source_slice,
        range.end.saturating_sub(seg.src.start).min(source_slice.len()),
    );
    if hi <= lo {
        return Vec::new();
    }
    let logical_chars = seg.logical.chars().count().max(1);
    let display_chars = seg.display.chars().count();
    let to_display = |logical_byte: usize| -> usize {
        let lc = seg.logical[..logical_byte.min(seg.logical.len())]
            .chars()
            .count();
        if display_chars == seg.logical.chars().count() {
            lc
        } else {
            lc * display_chars / logical_chars
        }
    };
    let (mut a, mut b) = (to_display(lo), to_display(hi));
    if a > b {
        std::mem::swap(&mut a, &mut b);
    }
    let galley = segment_galley(fonts, seg);
    let mut rects = Vec::new();
    let mut char_cursor = 0usize;
    for row in &galley.rows {
        let row_chars = row.row.glyphs.len();
        // A trailing '\n' glyph is omitted from the row; account
        // for it via the job text when present.
        let row_start = char_cursor;
        let row_end = char_cursor + row_chars;
        char_cursor = row_end;
        if seg.display.chars().nth(row_end) == Some('\n') {
            char_cursor += 1;
        }
        let s = a.max(row_start);
        let e = b.min(row_end);
        if s >= e {
            continue;
        }
        let x0 = row.pos.x + glyph_x(row, s - row_start);
        let x1 = row.pos.x + glyph_x(row, e - row_start);
        let rect = egui::Rect::from_min_max(
            seg.rect.min + egui::vec2(x0, row.pos.y),
            seg.rect.min + egui::vec2(x1.max(x0 + 1.0), row.pos.y + row.row.size.y),
        )
        .intersect(seg.clip);
        if rect.is_positive() {
            rects.push(rect);
        }
    }
    rects
}

/// X offset of the caret before glyph `idx` in a galley row.
fn glyph_x(row: &egui::epaint::text::PlacedRow, idx: usize) -> f32 {
    let glyphs = &row.row.glyphs;
    if idx >= glyphs.len() {
        return row.row.size.x;
    }
    glyphs[idx].pos.x
}

/// One visual line: source range + screen band, assembled from
/// segment rows sharing a y band (table cells on one row form
/// one visual line per cell column run — ordered by x).
#[derive(Debug, Clone)]
pub struct VisualLine {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
    pub src: Range<usize>,
}

/// Visual lines of the rendered document, top to bottom, for
/// Shift+Up/Down/Home/End. Built from segment galleys on demand
/// (keyboard extension only, not per frame).
pub fn visual_lines(
    fonts: &egui::text::Fonts,
    doc_text: &str,
    segments: &[TextSegment],
) -> Vec<VisualLine> {
    // (top, bottom, left, right, src range) per segment row.
    let mut rows: Vec<(f32, f32, f32, f32, Range<usize>)> = Vec::new();
    for seg in segments {
        if seg.rect.is_negative() || !seg.rect.is_finite() {
            continue;
        }
        let galley = segment_galley(fonts, seg);
        let source_slice = doc_text.get(seg.src.clone()).unwrap_or("");
        let mut char_cursor = 0usize;
        for row in &galley.rows {
            let row_chars = row.row.glyphs.len();
            let row_start = char_cursor;
            let row_end = char_cursor + row_chars;
            char_cursor = row_end;
            if seg.display.chars().nth(row_end) == Some('\n') {
                char_cursor += 1;
            }
            let to_src = |display_char: usize| -> usize {
                let logical_chars = seg.logical.chars().count();
                let display_chars = seg.display.chars().count();
                let logical_char = if display_chars == logical_chars || display_chars == 0 {
                    display_char.min(logical_chars)
                } else {
                    display_char * logical_chars / display_chars.max(1)
                };
                let logical_byte = seg
                    .logical
                    .char_indices()
                    .nth(logical_char)
                    .map(|(b, _)| b)
                    .unwrap_or(seg.logical.len());
                seg.src.start + map_logical_to_source(&seg.logical, source_slice, logical_byte)
            };
            rows.push((
                seg.rect.top() + row.pos.y,
                seg.rect.top() + row.pos.y + row.row.size.y,
                seg.rect.left() + row.pos.x,
                seg.rect.left() + row.pos.x + row.row.size.x,
                to_src(row_start)..to_src(row_end),
            ));
        }
    }
    rows.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal))
    });
    // Merge rows on the same visual line: bands overlap and the
    // runs are horizontally adjacent (inline spans side by side
    // with zero spacing). Table cells in a row stay separate
    // lines (cell padding puts a >14px gap between cell texts),
    // so Home/End and Up/Down stay within the column.
    let mut lines: Vec<VisualLine> = Vec::new();
    for (top, bottom, left, right, src) in rows {
        if let Some(last) = lines.last_mut() {
            let overlap = last.bottom.min(bottom) - last.top.max(top);
            let min_h = (last.bottom - last.top).min(bottom - top);
            if overlap > min_h * 0.5 && left - last.right < 14.0 {
                last.top = last.top.min(top);
                last.bottom = last.bottom.max(bottom);
                last.right = last.right.max(right);
                last.src.start = last.src.start.min(src.start);
                last.src.end = last.src.end.max(src.end);
                continue;
            }
        }
        lines.push(VisualLine { top, bottom, left, right, src });
    }
    lines
}

/// Move `offset` one visual line up/down, keeping the caret
/// column. Falls back to the document edge when there is no line
/// in that direction.
pub fn move_visual_line(
    fonts: &egui::text::Fonts,
    doc_text: &str,
    segments: &[TextSegment],
    blocks: &[BlockRect],
    offset: usize,
    down: bool,
) -> usize {
    let lines = visual_lines(fonts, doc_text, segments);
    if lines.is_empty() {
        return if down { doc_text.len() } else { 0 };
    }
    // Current line: the one containing the offset, else nearest.
    let cur = lines
        .iter()
        .position(|l| offset >= l.src.start && offset <= l.src.end)
        .unwrap_or_else(|| {
            lines
                .iter()
                .enumerate()
                .min_by_key(|(_, l)| {
                    if offset < l.src.start {
                        l.src.start - offset
                    } else {
                        offset - l.src.end
                    }
                })
                .map(|(i, _)| i)
                .unwrap_or(0)
        });
    // Caret column from the segment holding the offset.
    let caret_x = segments
        .iter()
        .find(|s| offset >= s.src.start && offset <= s.src.end)
        .map(|s| segment_caret_pos(fonts, doc_text, s, offset).x)
        .unwrap_or(lines[cur].left);
    // Geometric target: the nearest line band in the direction,
    // preferring the column the caret is in (table cells are
    // separate lines side by side, so index±1 is not "down").
    let cur_line = &lines[cur];
    let candidates: Vec<&VisualLine> = lines
        .iter()
        .filter(|l| {
            if down {
                l.top > cur_line.top + 2.0
            } else {
                l.top < cur_line.top - 2.0
            }
        })
        .collect();
    if candidates.is_empty() {
        return if down {
            cur_line.src.end.max(offset).min(doc_text.len())
        } else {
            cur_line.src.start.min(offset)
        };
    }
    let nearest_top = if down {
        candidates.iter().map(|l| l.top).fold(f32::INFINITY, f32::min)
    } else {
        candidates
            .iter()
            .map(|l| l.top)
            .fold(f32::NEG_INFINITY, f32::max)
    };
    let line = candidates
        .iter()
        .filter(|l| (l.top - nearest_top).abs() < 4.0)
        .min_by(|a, b| {
            let da = (a.left - caret_x).max(caret_x - a.right).max(0.0);
            let db = (b.left - caret_x).max(caret_x - b.right).max(0.0);
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap();
    let pos = egui::pos2(caret_x, (line.top + line.bottom) / 2.0);
    hit_test(fonts, doc_text, segments, blocks, pos).unwrap_or(if down {
        line.src.end
    } else {
        line.src.start
    })
}

/// Visual line start/end offsets containing `offset`
/// (Shift+Home/End). Falls back to source line bounds.
pub fn visual_line_bounds(
    fonts: &egui::text::Fonts,
    doc_text: &str,
    segments: &[TextSegment],
    offset: usize,
) -> (usize, usize) {
    let lines = visual_lines(fonts, doc_text, segments);
    for l in &lines {
        if offset >= l.src.start && offset <= l.src.end {
            return (l.src.start, l.src.end);
        }
    }
    // Nearest line by source distance.
    if let Some(l) = lines.iter().min_by_key(|l| {
        if offset < l.src.start {
            l.src.start - offset
        } else {
            offset.saturating_sub(l.src.end)
        }
    }) {
        return (l.src.start, l.src.end);
    }
    let start = doc_text[..offset.min(doc_text.len())]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let end = doc_text[offset.min(doc_text.len())..]
        .find('\n')
        .map(|i| offset + i)
        .unwrap_or(doc_text.len());
    (start, end)
}

/// Byte offset within a code block's `source` where its displayed
/// content (`inner`, LF-normalized by `code_block_content`)
/// starts. The plain `source.find(inner)` fails on CRLF documents
/// (inner has `\n`, source has `\r\n`), which used to anchor
/// selection geometry at the fence itself (v17 review I7); fall
/// back to locating the first content line, searching after the
/// opening fence line so a first line equal to the language tag
/// cannot match inside the fence.
pub fn code_content_offset(source: &str, inner: &str) -> usize {
    let inner = inner.trim_end_matches('\n');
    if inner.is_empty() {
        return 0;
    }
    let trimmed = source.trim_start();
    let fenced = trimmed.starts_with("```") || trimmed.starts_with("~~~");
    let search_from = if fenced {
        source.find('\n').map(|i| i + 1).unwrap_or(source.len())
    } else {
        0
    };
    if let Some(pos) = source[search_from..].find(inner) {
        return search_from + pos;
    }
    let first_line = inner.lines().next().unwrap_or(inner);
    if first_line.is_empty() {
        return 0;
    }
    source[search_from..]
        .find(first_line)
        .map(|i| search_from + i)
        .unwrap_or(0)
}

/// Length of the line terminator at byte `pos` in `text`:
/// 2 for CRLF, 1 for LF/CR, 0 at end / mid-line. Code-block
/// selection geometry advances line by line through the source;
/// assuming `\n` drifted one byte per line on CRLF documents (I7).
pub fn line_terminator_len(text: &str, pos: usize) -> usize {
    let rest = text.get(pos..).unwrap_or("");
    if rest.starts_with("\r\n") {
        2
    } else if rest.starts_with('\n') || rest.starts_with('\r') {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_rects_clipped_to_segment_clip() {
        // D-123: a no-wrap code line wider than its
        // horizontal-scroll viewport must not paint the
        // selection past the viewport's right edge.
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        let text = "x".repeat(200);
        let seg = TextSegment {
            rect: egui::Rect::from_min_size(egui::pos2(100.0, 0.0), egui::vec2(2000.0, 20.0)),
            display: text.as_str().into(),
            logical: text.as_str().into(),
            font: egui::FontId::monospace(14.0),
            italics: false,
            line_height: 20.0,
            src: 0..200,
            clip: egui::Rect::from_min_size(egui::pos2(100.0, 0.0), egui::vec2(500.0, 20.0)),
        };
        let rects = ctx.fonts(|fonts| {
            segment_highlight_rects(fonts, &text, &seg, &(0..200))
        });
        assert!(!rects.is_empty());
        assert!(
            rects.iter().all(|r| r.right() <= 600.0),
            "highlight clipped at viewport edge: {rects:?}"
        );
    }

    #[test]
    fn hit_test_table_header_endpoint_matches_typora() {
        // dyn11-b: the R20-R22 cross-block drag endpoint
        // (630,366) sits above the header row in column B's
        // x-range. Typora lands the focus at the Column B
        // cell start there (selection highlight ends at the
        // whole Column A cell, copy carries an empty B cell);
        // inside the row both map by character. Lock both so
        // a y-clamp "char-level" change cannot move the
        // above-row endpoint to the cell end.
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        let text = "| Column A | Column B | Column C |";
        let seg = |x: f32, src: Range<usize>| TextSegment {
            rect: egui::Rect::from_min_size(
                egui::pos2(x, 382.0),
                egui::vec2(74.0, 25.0),
            ),
            display: text[src.clone()].into(),
            logical: text[src.clone()].into(),
            font: egui::FontId::proportional(16.0),
            italics: false,
            line_height: 25.0,
            src,
            clip: egui::Rect::EVERYTHING,
        };
        let segments = vec![seg(228.0, 2..10), seg(549.0, 13..21), seg(870.0, 24..32)];
        let hit = |pos: egui::Pos2| {
            ctx.fonts(|fonts| hit_test(fonts, text, &segments, &[], pos))
        };
        // Above the row, column B x-range: B cell start.
        assert_eq!(hit(egui::pos2(630.0, 366.0)), Some(13));
        assert_eq!(hit(egui::pos2(580.0, 366.0)), Some(13));
        // Inside the row: character-level, not whole-cell.
        let inside = hit(egui::pos2(580.0, 390.0)).unwrap();
        assert!(
            (15..=19).contains(&inside),
            "inside-row endpoint is char-level: {inside}"
        );
        // Inside the row right of the B text: cell end.
        assert_eq!(hit(egui::pos2(630.0, 390.0)), Some(21));
    }

    #[test]
    fn hit_test_empty_code_segment_anchors_inside_block() {
        // B1: an empty code block records an empty segment
        // over its content row; a press anywhere in the box
        // (even far right) anchors at the empty content
        // offset, not on the nearest paragraph — otherwise
        // drag-out of an empty block selected across blocks.
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        let text = "Para before.\n\n```\n```\n\nPara after.\n";
        let para = |y: f32, src: Range<usize>| TextSegment {
            rect: egui::Rect::from_min_size(
                egui::pos2(216.0, y),
                egui::vec2(90.0, 25.0),
            ),
            display: text[src.clone()].into(),
            logical: text[src.clone()].into(),
            font: egui::FontId::proportional(16.0),
            italics: false,
            line_height: 25.0,
            src,
            clip: egui::Rect::EVERYTHING,
        };
        let content_at = text.find("```\n```").unwrap() + 4;
        let empty = TextSegment {
            rect: egui::Rect::from_min_size(
                egui::pos2(232.0, 110.0),
                egui::vec2(936.0, 23.0),
            ),
            display: "".into(),
            logical: "".into(),
            font: egui::FontId::monospace(14.0),
            italics: false,
            line_height: 23.0,
            src: content_at..content_at,
            clip: egui::Rect::EVERYTHING,
        };
        let segments = vec![para(72.0, 0..12), empty, para(150.0, 23..34)];
        let hit = |pos: egui::Pos2| {
            ctx.fonts(|fonts| hit_test(fonts, text, &segments, &[], pos))
        };
        assert_eq!(hit(egui::pos2(400.0, 122.0)), Some(content_at));
        assert_eq!(hit(egui::pos2(1100.0, 122.0)), Some(content_at));
    }

    #[test]
    fn word_range_inside_bold_and_link() {
        let text = "Para **bold words** and [link text](https://x.com) end";
        let bold = text.find("bold").unwrap();
        assert_eq!(word_range_at(text, bold + 2), bold..bold + 4);
        let words = text.find("words").unwrap();
        assert_eq!(word_range_at(text, words), words..words + 5);
        let link = text.find("link").unwrap();
        assert_eq!(word_range_at(text, link + 1), link..link + 4);
        // At the space between words: following word wins when the
        // offset is at its start.
        assert_eq!(word_range_at(text, words), words..words + 5);
    }

    #[test]
    fn word_range_on_bold_marker_selects_word() {
        // R12 D-149: the second click lands on the expanded
        // `**` after the first click shifted the word right.
        let text = "A paragraph with **boldword** and plain text";
        let bold = text.find("boldword").unwrap();
        for at in [bold - 2, bold - 1, bold, bold + 8, bold + 9, bold + 10] {
            assert_eq!(
                word_range_at(text, at),
                bold..bold + 8,
                "offset {at}"
            );
        }
        // Italic / code / strike markers snap too; a lone
        // literal asterisk does not.
        assert_eq!(word_range_at("a *it* b", 2), 3..5);
        assert_eq!(word_range_at("a `code` b", 2), 3..7);
        assert_eq!(word_range_at("a ~~gone~~ b", 3), 4..8);
        assert_eq!(word_range_at("2 * 3", 2), 2..3);
        // Heading prefix snaps to the first word.
        assert_eq!(word_range_at("# Alpha line", 0), 2..7);
        assert_eq!(word_range_at("# Alpha line", 1), 2..7);
    }

    #[test]
    fn word_range_cjk_and_punct() {
        let text = "你好世界，测试文本";
        if crate::wordbreak::icu_available() {
            // ICU dictionary segmentation, like Typora:
            // 你好 | 世界 | ， | 测试 | 文本.
            assert_eq!(word_range_at(text, 3), 0..6);
            let at = text.find("测试").unwrap();
            assert_eq!(word_range_at(text, at + 3), at..at + 6);
        } else {
            // Fallback: the Han run is one word.
            assert_eq!(word_range_at(text, 3), 0..12);
        }
        let text2 = "hello, world";
        assert_eq!(word_range_at(text2, 5), 5..6); // the comma
        assert_eq!(word_range_at(text2, 0), 0..5);
        assert_eq!(word_range_at(text2, text2.len()), 7..12);
    }

    #[test]
    fn word_range_fallback_mixed_scripts_and_joins() {
        // Mixed CJK/Latin token: three words even without ICU.
        let text = "混合text文本";
        assert_eq!(word_range_fallback(text, 3), 0..6);
        assert_eq!(word_range_fallback(text, 7), 6..10);
        assert_eq!(word_range_fallback(text, 13), 10..16);
        // Katakana / Hangul runs stay whole; Han splits from
        // Hiragana.
        let text = "カタカナとひらがな";
        assert_eq!(word_range_fallback(text, 3), 0..12);
        let text = "한국어 텍스트";
        assert_eq!(word_range_fallback(text, 3), 0..9);
        // Apostrophe / decimal joins (ICU-like).
        let text = "don't split 3.14 or 1,000 things";
        let at = text.find("don't").unwrap();
        assert_eq!(word_range_fallback(text, at + 1), at..at + 5);
        assert_eq!(word_range_fallback(text, at + 4), at..at + 5);
        let at = text.find("3.14").unwrap();
        assert_eq!(word_range_fallback(text, at), at..at + 4);
        assert_eq!(word_range_fallback(text, at + 3), at..at + 4);
        let at = text.find("1,000").unwrap();
        assert_eq!(word_range_fallback(text, at + 2), at..at + 5);
        // A trailing period does not join.
        let text = "end. Next";
        assert_eq!(word_range_fallback(text, 1), 0..3);
        // Underscore is a word character (snake_case whole,
        // sampled in Typora).
        let text = "snake_case_name and";
        assert_eq!(word_range_fallback(text, 8), 0..15);
    }

    #[test]
    fn word_range_fallback_giant_token_is_bounded() {
        // No-ICU path: expansion stops at the window edge
        // instead of walking a giant token end to end.
        let text = "a".repeat(1_000_000);
        let mid = text.len() / 2;
        let r = word_range_fallback(&text, mid);
        assert!(r.start <= mid && mid < r.end, "range {r:?}");
        assert!(r.end - r.start <= 8192, "range {r:?}");
        // Giant whitespace run likewise.
        let text = format!("x{}y", " ".repeat(1_000_000));
        let r = word_range_fallback(&text, 500_000);
        assert!(r.end - r.start <= 8192, "range {r:?}");
        // Ordinary words still expand whole.
        assert_eq!(word_range_fallback("hello world", 2), 0..5);
    }

    #[test]
    fn click_tracker_state_machine() {
        let pos = egui::pos2(100.0, 100.0);
        let mut t = ClickTracker::default();
        // Single click: count 1, char granularity, sequence
        // from preview (first press outside the editor).
        assert_eq!(t.press(10.0, pos, false, None), 1);
        assert_eq!(t.granularity(), SelGranularity::Char);
        assert!(t.from_preview);
        // Second press inside the window at the same spot:
        // double-click, word granularity. The press now lands
        // inside the editor the first click opened, but the
        // sequence origin stays "from preview".
        assert_eq!(t.press(10.25, pos, true, None), 2);
        assert_eq!(t.granularity(), SelGranularity::Word);
        assert!(t.from_preview);
        // Third: paragraph. Fourth: capped at 3.
        assert_eq!(t.press(10.5, pos, false, None), 3);
        assert_eq!(t.granularity(), SelGranularity::Paragraph);
        assert_eq!(t.press(10.7, pos, false, None), 3);
        // A press after the window starts a new sequence; its
        // origin is re-recorded (inside editor this time, so
        // a following double-click keeps native editor
        // selection).
        assert_eq!(t.press(11.5, pos, true, None), 1);
        assert!(!t.from_preview);
        assert_eq!(t.press(11.7, pos, true, None), 2);
        assert!(!t.from_preview);
        // A press far away starts a new sequence even inside
        // the window.
        assert_eq!(t.press(11.8, egui::pos2(300.0, 100.0), false, None), 1);
        assert!(t.from_preview);
        // Past the window: not a continuation.
        assert_eq!(
            t.press(11.8 + MULTI_CLICK_WINDOW_S + 0.01, egui::pos2(300.0, 100.0), false, None),
            1
        );
        // The first-press landing offset survives the sequence
        // and is cleared when a new sequence starts.
        t.first_rel_offset = Some(2);
        assert_eq!(t.press(12.5, egui::pos2(300.0, 100.0), true, None), 2);
        assert_eq!(t.first_rel_offset, Some(2));
        assert_eq!(t.press(13.5, egui::pos2(300.0, 100.0), false, None), 1);
        assert_eq!(t.first_rel_offset, None);
    }

    #[test]
    fn image_double_click_judgement() {
        // Typora measured: 490 ms press gap selects the
        // syntax, 505 ms the alt; 2 px (and 2,2
        // diagonal) counts, 3 px does not. The pairing is
        // Chromium click detail — time and position only:
        // the first press need not hit the same image,
        // and Escape between the clicks does not break
        // it (dyn22-b re-measured: click, Esc, re-click
        // at 280 ms selects the syntax; a 2 px press
        // across the boundary onto a second image
        // selects that image's syntax). Far-away first
        // presses (paragraph, status bar, panel, menu)
        // stay plain clicks through the distance test.
        let pos = egui::pos2(420.0, 665.0);
        let img = Some(400usize);
        let mut t = ClickTracker::default();
        // First press on the image: plain click.
        t.press(10.0, pos, false, img);
        assert!(!t.image_double_click_for(400));
        // Fast second press on the same image: double.
        t.press(10.18, pos, false, img);
        assert!(t.image_double_click_for(400));
        assert!(!t.image_double_click_for(401));
        // Slow double-click inside Typora's window.
        t.press(11.0, pos, false, img);
        assert!(!t.image_double_click_for(400));
        t.press(11.49, pos, false, img);
        assert!(t.image_double_click_for(400), "490 ms gap");
        // Past the window: plain click again.
        t.press(12.0, pos, false, img);
        t.press(12.51, pos, false, img);
        assert!(!t.image_double_click_for(400), "510 ms gap");
        // Distance: 2 px counts, 3 px does not. Each
        // scenario below starts from a fresh tracker:
        // with click detail cycling, a press within
        // 500 ms of the previous scenario's last press
        // would continue its detail count instead of
        // starting a new sequence (the GUI measurements
        // were fresh sessions / >500 ms apart).
        t = ClickTracker::default();
        t.press(13.0, pos, false, img);
        t.press(13.18, pos + egui::vec2(2.0, 0.0), false, img);
        assert!(t.image_double_click_for(400), "2 px");
        t.press(14.0, pos, false, img);
        t.press(14.18, pos + egui::vec2(3.0, 0.0), false, img);
        assert!(!t.image_double_click_for(400), "3 px");
        t.press(15.0, pos, false, img);
        t.press(15.18, pos + egui::vec2(20.0, 0.0), false, img);
        assert!(!t.image_double_click_for(400), "20 px");
        // The first press's target does not matter, only
        // its position: a paragraph press at the same
        // spot, then the image fast, still pairs.
        t.press(16.0, pos, false, None);
        t.press(16.18, pos, false, img);
        assert!(t.image_double_click_for(400), "same spot, any target");
        // …but a paragraph press far away (the review's
        // misfire sequence) does not: plain click.
        t.press(16.5, egui::pos2(500.0, 146.0), false, None);
        t.press(16.68, pos, false, img);
        assert!(!t.image_double_click_for(400), "paragraph far first");
        // Another image first, 2 px across the boundary:
        // pairs, and selects this (second) image.
        t = ClickTracker::default();
        t.press(17.0, pos + egui::vec2(0.0, -2.0), false, Some(500));
        t.press(17.18, pos, false, img);
        assert!(t.image_double_click_for(400), "cross-boundary 2 px");
        assert!(!t.image_double_click_for(500), "not the first image");
        // Two images centre to centre, fast: far apart,
        // plain click on the second.
        t.press(17.5, egui::pos2(420.0, 400.0), false, Some(500));
        t.press(17.68, egui::pos2(420.0, 800.0), false, img);
        assert!(!t.image_double_click_for(400), "centre to centre");
        // A non-document press between, far away (status
        // bar / panel open+close / menu bar), becomes the
        // previous press and the distance test excludes
        // the pair.
        t.press(18.0, pos, false, img);
        t.note_other_press(18.1, egui::pos2(1348.0, 883.0));
        t.press(18.2, pos, false, img);
        assert!(!t.image_double_click_for(400), "status bar between");
        t.press(18.5, pos, false, img);
        t.note_other_press(18.6, egui::pos2(1348.0, 883.0));
        t.note_other_press(18.75, egui::pos2(1348.0, 883.0));
        t.press(18.8, pos, false, img);
        assert!(!t.image_double_click_for(400), "panel open+close between");
        t.press(19.0, pos, false, img);
        t.note_other_press(19.1, egui::pos2(120.0, 14.0));
        t.press(19.3, pos, false, img);
        assert!(!t.image_double_click_for(400), "menu bar between");
        // A menu-swallowed press on the image body still
        // counts as the first click of the pair (Typora:
        // menu covering the image, click, click fast
        // selects the syntax).
        t.note_other_press(20.0, pos);
        t.press(20.2, pos, false, img);
        assert!(t.image_double_click_for(400), "menu-swallowed first");
        // Escape between does not break the pair: click,
        // Esc, re-click at 280 ms selects the syntax
        // (the app test drives Esc through
        // handle_shortcuts; here nothing intervenes).
        t.press(21.0, pos, false, img);
        assert!(!t.image_double_click_for(400));
        t.press(21.28, pos, false, img);
        assert!(t.image_double_click_for(400), "Esc between, 280 ms");
        // Past the window after Esc: plain click again.
        t.press(22.0, pos, false, img);
        t.press(22.56, pos, false, img);
        assert!(!t.image_double_click_for(400), "Esc between, 560 ms");
        // Fast multi-click detail cycles 1-2-3-1 (dyn23-b,
        // R34): syntax on the 2nd, 5th and 8th press,
        // alt on the 1st, 3rd, 4th, 6th and 7th — at
        // 180 ms gaps and at 400 ms gaps alike.
        for (start, gap) in [(23.0, 0.18), (30.0, 0.4)] {
            t = ClickTracker::default();
            for n in 1..=8u32 {
                t.press(start + gap * (n - 1) as f64, pos, false, img);
                assert_eq!(
                    t.image_double_click_for(400),
                    n % 3 == 2,
                    "press {n} at {gap}s gaps"
                );
            }
        }
        // Double click, Esc, fast third press: detail 3,
        // back to the alt (dyn23-b).
        t = ClickTracker::default();
        t.press(40.0, pos, false, img);
        t.press(40.18, pos, false, img);
        assert!(t.image_double_click_for(400), "double");
        t.press(40.63, pos, false, img);
        assert!(!t.image_double_click_for(400), "Esc then fast third");
        // A menu-swallowed press starts the detail cycle
        // too: swallowed, image, image, image, image is
        // detail 1-2-3-1-2, so the last selects syntax.
        t = ClickTracker::default();
        t.note_other_press(41.0, pos);
        t.press(41.18, pos, false, img);
        assert!(t.image_double_click_for(400), "menu first, detail 2");
        t.press(41.36, pos, false, img);
        assert!(!t.image_double_click_for(400), "detail 3");
        t.press(41.54, pos, false, img);
        assert!(!t.image_double_click_for(400), "detail 1 again");
        t.press(41.72, pos, false, img);
        assert!(t.image_double_click_for(400), "detail 2 again");
    }

    #[test]
    fn word_motion_skips_markers() {
        let text = "Second paragraph **bold** end";
        assert_eq!(next_word_end(text, 0), 6);
        assert_eq!(next_word_end(text, 6), 16);
        let bold_end = text.find("bold").unwrap() + 4;
        assert_eq!(next_word_end(text, 16), bold_end);
        assert_eq!(prev_word_start(text, text.len()), text.len() - 3);
        assert_eq!(prev_word_start(text, bold_end), text.find("bold").unwrap());
        // Sentence punctuation stops (dyn20 A, R31):
        // after `words.` the first Ctrl+Shift+Left lands
        // before the `.`, the second at the word start;
        // forward from before the `.` lands after it.
        let text = "final words.";
        let dot = text.len() - 1;
        assert_eq!(prev_word_start(text, text.len()), dot);
        assert_eq!(
            prev_word_start(text, dot),
            text.find("words").unwrap()
        );
        assert_eq!(
            prev_word_start(text, text.find("words").unwrap()),
            text.find("final").unwrap()
        );
        assert_eq!(next_word_end(text, dot), text.len());
    }

    #[test]
    fn move_char_clusters() {
        let text = "aé\u{301}b"; // e + combining acute
        assert_eq!(move_char(text, 1, true), 1 + "é".len() + 2);
        let fam = "x👨\u{200d}👩y";
        let after_x = 1;
        let after_fam = move_char(fam, after_x, true);
        assert_eq!(&fam[after_fam..], "y");
        assert_eq!(move_char(fam, after_fam, false), after_x);
    }

    #[test]
    fn map_offsets_code_and_quote() {
        // Code span: logical inside backticks.
        assert_eq!(map_logical_to_source("code bit", "`code bit`", 0), 1);
        assert_eq!(map_logical_to_source("code bit", "`code bit`", 4), 5);
        assert_eq!(map_source_to_logical("code bit", "`code bit`", 5), 4);
        // Soft-break span in a quote: "\nline2" vs "\n> line2".
        assert_eq!(map_logical_to_source("\nline2", "\n> line2", 0), 0);
        assert_eq!(map_logical_to_source("\nline2", "\n> line2", 1), 3);
        assert_eq!(map_logical_to_source("\nline2", "\n> line2", 6), 8);
        assert_eq!(map_source_to_logical("\nline2", "\n> line2", 3), 1);
        // Identity.
        assert_eq!(map_logical_to_source("plain", "plain", 3), 3);
        // Range mapping (one alignment) agrees with per-end mapping.
        for (logical, source) in [
            ("code bit", "`code bit`"),
            ("\nline2", "\n> line2"),
            ("plain", "plain"),
            ("a & b", "a &amp; b"),
            ("", "**"),
        ] {
            for start in 0..=logical.len() {
                for end in start..=logical.len() {
                    if !logical.is_char_boundary(start) || !logical.is_char_boundary(end) {
                        continue;
                    }
                    assert_eq!(
                        map_logical_range_to_source(logical, source, start..end),
                        map_logical_to_source(logical, source, start)
                            ..map_logical_to_source(logical, source, end),
                        "{logical:?} vs {source:?} {start}..{end}"
                    );
                }
            }
        }
    }

    #[test]
    fn markdown_slice_snaps_start_over_markers() {
        // Typora sample: drag from inside bold across blocks.
        let text = "First has **bold words** and more.\n\nSecond para here.";
        let bold_start = text.find("bold").unwrap();
        let formatted = vec![(bold_start, bold_start + 10)];
        // Start inside "bold" (offset +2): markers included.
        let slice = markdown_slice(text, bold_start + 2..text.len(), &formatted);
        assert_eq!(slice, "**bold words** and more.\n\nSecond para here.");
        // Start exactly at content start: markers included.
        let slice = markdown_slice(text, bold_start..bold_start + 4, &formatted);
        assert_eq!(slice, "**bold");
        // End inside bold: exact, no closing marker added.
        let slice = markdown_slice(text, 0..bold_start + 5, &formatted);
        assert_eq!(slice, "First has **bold ");
        // Plain start: untouched.
        let slice = markdown_slice(text, 6..11, &formatted);
        assert_eq!(slice, "has *");
    }

    #[test]
    fn markdown_slice_link_and_code() {
        let text = "a [link text](https://x.com) plus `code bit` end";
        let link_start = text.find("link").unwrap();
        let code_start = text.find('`').unwrap();
        let formatted = vec![
            (link_start, link_start + 9),
            (code_start, code_start + 10),
        ];
        let slice = markdown_slice(text, link_start + 2..text.len(), &formatted);
        assert_eq!(slice, "[link text](https://x.com) plus `code bit` end");
        // Start inside code content: opening backtick kept.
        let slice = markdown_slice(text, code_start + 3..text.len(), &formatted);
        assert_eq!(slice, "`code bit` end");
    }

    #[test]
    fn markdown_slice_nested_and_html() {
        let text = "x **[link](u)** y <u>under</u> z";
        let link_start = text.find("link").unwrap();
        let under_start = text.find("under").unwrap();
        let formatted = vec![(link_start, link_start + 4), (under_start, under_start + 5)];
        assert_eq!(
            markdown_slice(text, link_start + 1..text.len(), &formatted),
            "**[link](u)** y <u>under</u> z"
        );
        assert_eq!(
            markdown_slice(text, under_start + 2..text.len(), &formatted),
            "<u>under</u> z"
        );
    }

    #[test]
    fn code_offsets_follow_crlf_terminators() {
        // I7: CRLF code block — content offset must land on the
        // first code line (not the fence), and per-line advance
        // must consume \r\n, not just \n.
        let source = "```rust\r\nlet a = 1;\r\nlet b = 2;\r\n```\r\n";
        let inner = "let a = 1;\nlet b = 2;\n";
        let offset = code_content_offset(source, inner);
        assert_eq!(&source[offset..offset + 10], "let a = 1;");
        // Walk the lines like render_code does.
        let mut line_src = offset;
        let mut starts = Vec::new();
        for line in inner.lines() {
            starts.push(line_src);
            line_src += line.len() + line_terminator_len(source, line_src + line.len());
        }
        assert_eq!(&source[starts[1]..starts[1] + 10], "let b = 2;");
        // LF documents keep the exact old behaviour.
        let source = "```rust\nlet a = 1;\nlet b = 2;\n```\n";
        let offset = code_content_offset(source, inner);
        assert_eq!(&source[offset..offset + 10], "let a = 1;");
        assert_eq!(line_terminator_len(source, offset + 10), 1);
        // First line equal to the language tag must not match the
        // fence line itself.
        let source = "```rust\r\nrust\r\n```\r\n";
        let offset = code_content_offset(source, "rust\n");
        assert_eq!(offset, source.rfind("rust").unwrap());
        // Mixed endings and end-of-text.
        assert_eq!(line_terminator_len("a\r\nb", 1), 2);
        assert_eq!(line_terminator_len("a\nb", 1), 1);
        assert_eq!(line_terminator_len("ab", 2), 0);
        assert_eq!(line_terminator_len("ab", 99), 0);
    }

    /// Manual perf bench for double-click hit resolution on a
    /// large document (v18-c): block lookup at the document end
    /// (old linear scan vs binary search), word-range expansion,
    /// and segment hit-testing with a viewport's worth of runs.
    /// Run: cargo test -p openmd-app bench_double_click_hit --
    /// --ignored --nocapture
    #[test]
    #[ignore = "manual perf bench"]
    fn bench_double_click_hit() {
        use std::time::Instant;
        let para = "Hello brave new world of Markdown editing today.\n\n";
        let text = para.repeat(20_000);
        let ext = openmd_markdown::Extensions::default();
        let parsed = openmd_markdown::parse(&text, &ext);
        let blocks = &parsed.blocks;
        let offset = text.len() - 10;
        eprintln!(
            "doc {} bytes, {} blocks",
            text.len(),
            blocks.len()
        );
        let n = 2_000;
        let t0 = Instant::now();
        let mut acc = 0usize;
        for _ in 0..n {
            let b = blocks
                .iter()
                .find(|b| offset < b.source_end)
                .or_else(|| blocks.last());
            acc += b.map(|b| b.source_start).unwrap_or(0);
        }
        eprintln!(
            "block lookup linear (old): {:?}/op acc={acc}",
            t0.elapsed() / n
        );
        let t0 = Instant::now();
        let mut acc = 0usize;
        for _ in 0..n {
            let i = blocks.partition_point(|b| b.source_end <= offset);
            let b = blocks.get(i).or_else(|| blocks.last());
            acc += b.map(|b| b.source_start).unwrap_or(0);
        }
        eprintln!(
            "block lookup binary (new): {:?}/op acc={acc}",
            t0.elapsed() / n
        );
        let t0 = Instant::now();
        let mut acc = 0usize;
        for _ in 0..n {
            acc += word_range_at(&text, offset).start;
        }
        eprintln!(
            "word_range_at (icu={}): {:?}/op acc={acc}",
            crate::wordbreak::icu_available(),
            t0.elapsed() / n
        );
        let t0 = Instant::now();
        let mut acc = 0usize;
        for _ in 0..n {
            acc += word_range_fallback(&text, offset).start;
        }
        eprintln!(
            "word_range_fallback: {:?}/op acc={acc}",
            t0.elapsed() / n
        );
        // Chinese paragraph: ICU dictionary segmentation of the
        // token around the click (bounded, not whole-document).
        let zh = "你好世界这是一个中文段落测试文本用于观察双击选词的粒度范围。\n\n"
            .repeat(20_000);
        let zh_offset = zh.len() - 30;
        let t0 = Instant::now();
        let mut acc = 0usize;
        for _ in 0..n {
            acc += word_range_at(&zh, zh_offset).start;
        }
        eprintln!(
            "word_range_at zh {} bytes: {:?}/op acc={acc}",
            zh.len(),
            t0.elapsed() / n
        );
        // Hit-test with 600 recorded segments (a dense viewport).
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        let segments: Vec<TextSegment> = (0..600)
            .map(|i| TextSegment {
                rect: egui::Rect::from_min_size(
                    egui::pos2(100.0, i as f32 * 24.0),
                    egui::vec2(700.0, 22.0),
                ),
                display: "Hello brave new world".into(),
                logical: "Hello brave new world".into(),
                font: egui::FontId::proportional(15.0),
                italics: false,
                line_height: 22.0,
                src: i * 50..i * 50 + 21,
                clip: egui::Rect::EVERYTHING,
            })
            .collect();
        let rects: Vec<BlockRect> = Vec::new();
        let pos = egui::pos2(300.0, 599.0 * 24.0 + 10.0);
        let t0 = Instant::now();
        let mut acc = 0usize;
        for _ in 0..n {
            let hit = ctx.fonts(|fonts| {
                hit_test(fonts, &text, &segments, &rects, pos)
            });
            acc += hit.unwrap_or(0);
        }
        eprintln!(
            "hit_test 600 segments: {:?}/op acc={acc}",
            t0.elapsed() / n
        );
    }

    #[test]
    fn selection_range_orientation() {
        let sel = DocSelection { anchor: 50, focus: 10 };
        assert_eq!(sel.range(), 10..50);
        assert!(!sel.is_empty());
        assert!(DocSelection { anchor: 3, focus: 3 }.is_empty());
    }
}
