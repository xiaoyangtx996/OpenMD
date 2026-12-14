//! Inline marker expansion for the focused block (v18-b).
//!
//! Typora model: the block under the cursor shows its Markdown
//! markers (`#`, `**`, `[]()`, `-`, `>`, backticks, `~~`, `==`…)
//! while the content keeps its rendered style — same font, size
//! and line height as the unfocused rendering — and losing focus
//! hides the markers again. The previous editor swapped the block
//! for a plain source `TextEdit`: markers were visible but every
//! style vanished (bold went regular, links lost their colour,
//! code lost its background, quotes lost their muted colour), so
//! the block visibly jumped on focus/blur.
//!
//! Design: the edit buffer stays the block *source*, so cursor /
//! selection offsets are source offsets by construction — the
//! mapping is the identity and cannot drift, and commit, undo,
//! typing transforms, completion and cross-block drag-out all
//! keep working on exactly the buffer they worked on before.
//! What changes is only the `TextEdit` layouter: [`segments`]
//! tokenizes the source into a partition of styled runs (markers
//! dimmed, content styled as rendered) and [`layout_job`] turns
//! that into an egui `LayoutJob` whose text is the source
//! verbatim. Clicking a rendered block additionally places the
//! cursor at the clicked source offset (see `render_block_row`)
//! instead of the end of the block.
//!
//! Coverage: paragraph, heading (ATX + setext), block quote
//! (incl. nested `>>`), list (bullet / ordered / task, nested
//! items), footnote definition; inline: bold, italic,
//! bold-italic, strikethrough, highlight, subscript,
//! superscript, inline code, inline math, links (inline,
//! reference, image, autolink, bare URL, footnote ref) and the
//! inline HTML forms Typora writes (`<u>`, `<b>`, …). The
//! extension-gated forms (`==`, `~`, `^`, `$`) only expand when
//! the matching switch is on, matching the rendered view.
//!
//! Boundaries (keep the previous plain/mono source editor):
//! code block, diagram, table, display math, HTML block, YAML,
//! TOC, callout, definition list, thematic break — their
//! rendered form is not a styled text run, so marker expansion
//! would not be "the same text with markers shown". A block
//! whose source exceeds [`MAX_STYLED_BYTES`] also falls back to
//! the plain editor so per-frame layout stays bounded. Styling
//! is best-effort and purely visual: an unmatched or ambiguous
//! marker is shown as plain text (as it renders), never hidden,
//! and the segments always partition the source exactly.

use egui::{Color32, FontFamily, FontId};
use openmd_markdown::{BlockKind, Extensions};
use std::collections::HashSet;
use std::ops::Range;

/// Above this size the focused block uses the plain editor:
/// the layouter re-tokenizes on every frame (egui calls it per
/// frame and again after a mutation), and a giant paragraph
/// must not turn cursor blinking into O(n) work per frame.
pub const MAX_STYLED_BYTES: usize = 64 * 1024;

/// Visual style of one source run. Flags compose (a bold link
/// inside a quote is `bold + link + quote`); `marker` runs are
/// the expanded Markdown syntax itself, dimmed but at the same
/// font/size as their content so nothing jumps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub marker: bool,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub underline: bool,
    pub highlight: bool,
    pub link: bool,
    pub math: bool,
    pub sub: bool,
    pub sup: bool,
    /// Inside a block quote: rendered text is muted.
    pub quote: bool,
    /// Heading level of this line (1..=6), if any.
    pub heading: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seg {
    pub range: Range<usize>,
    pub style: Style,
}

/// Block kinds that get inline marker expansion. Everything
/// else keeps the previous editor (see module docs).
pub fn supports(kind: &BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::Paragraph
            | BlockKind::Heading(_)
            | BlockKind::BlockQuote
            | BlockKind::List { .. }
            | BlockKind::FootnoteDef { .. }
    )
}

/// Map a click on the rendered block to a cursor byte offset
/// in the edit buffer: `hit` is the document source offset the
/// rendered-text hit test resolved, `block_range` the block's
/// source range, `edit_buf` the block source the editor will
/// hold. The result is clamped into the block and floored to a
/// char boundary, so clicking the margin beside a line lands at
/// that line's end (the hit test's nearest-run rule) and never
/// outside the block being opened.
pub fn click_cursor_byte(
    block_range: Range<usize>,
    hit: usize,
    edit_buf: &str,
) -> usize {
    let mut byte = hit
        .clamp(block_range.start, block_range.end)
        .saturating_sub(block_range.start)
        .min(edit_buf.len());
    while byte > 0 && !edit_buf.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

/// Tokenize `src` (one block's source) into styled runs that
/// partition it exactly: concatenated ranges are `0..src.len()`
/// with no gaps or overlaps, in order. This invariant is what
/// keeps the layouter's text identical to the edit buffer.
pub fn segments(src: &str, kind: &BlockKind, ext: &Extensions) -> Vec<Seg> {
    let prefixes = line_prefixes(src, kind);
    // Line starts, for O(log lines) line-flag lookups: rescanning
    // back to the line start per construct made one long line
    // with many markers quadratic.
    let mut line_starts = vec![0usize];
    line_starts.extend(src.match_indices('\n').map(|(i, _)| i + 1));
    // Total bytes the link/angle lookahead scans may examine
    // across the whole block. Each `[`/`<` otherwise rescans to
    // its closer (or the block end), so `[[[…]]]` or a line of
    // unclosed tags was quadratic — and this runs per frame.
    // The budget is generous for real text (lookahead normally
    // totals ~the block length); exhausting it only leaves the
    // remaining markers unstyled, never incorrect text.
    let scan_budget = src.len().saturating_mul(4) + 8192;
    let mut parser = Parser {
        src,
        ext: *ext,
        prefixes: &prefixes,
        line_starts: &line_starts,
        link_budget: scan_budget,
        angle_budget: scan_budget,
        dead_angle: std::collections::HashMap::new(),
        no_gt: None,
    };
    let mut out = Vec::new();
    let base = match kind {
        BlockKind::Heading(level) => Style {
            heading: Some(*level),
            bold: true,
            ..Style::default()
        },
        BlockKind::BlockQuote => Style {
            quote: true,
            ..Style::default()
        },
        _ => Style::default(),
    };
    parser.parse_range(0..src.len(), base, 0, &mut out);
    merge_adjacent(&mut out);
    out
}

fn merge_adjacent(out: &mut Vec<Seg>) {
    let mut merged: Vec<Seg> = Vec::with_capacity(out.len());
    for seg in out.drain(..) {
        if seg.range.start >= seg.range.end {
            continue;
        }
        match merged.last_mut() {
            Some(last) if last.style == seg.style && last.range.end == seg.range.start => {
                last.range.end = seg.range.end;
            }
            _ => merged.push(seg),
        }
    }
    *out = merged;
}

// ---------------------------------------------------------------------------
// Line prefixes: block markers at line starts.
// ---------------------------------------------------------------------------

/// One line-start marker run plus the base-style tweak it
/// implies for the rest of the line.
struct Prefix {
    range: Range<usize>,
    quote: bool,
    heading: Option<u8>,
}

/// Scan line starts for block markers: quote `>` (repeated for
/// nesting), ATX heading `#`, setext underline, list bullet /
/// number / task checkbox, footnote definition label. Only the
/// marker bytes are recorded; the inline parser emits them as
/// dimmed runs wherever they fall (even inside an emphasis span
/// that crosses the line break, e.g. `> **a\n> b**`).
fn line_prefixes(src: &str, kind: &BlockKind) -> Vec<Prefix> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut first_line = true;
    for line in src.split_inclusive('\n') {
        let prefixes_at_line_start = out.len();
        let content = line.trim_end_matches(['\n', '\r']);
        let mut i = pos;
        let end = pos + content.len();
        let mut quote = matches!(kind, BlockKind::BlockQuote);
        let mut heading = match kind {
            BlockKind::Heading(level) => Some(*level),
            _ => None,
        };
        // Quote markers: up to 3 spaces, `>`, optional space,
        // repeated (`> > nested`, `>> nested`).
        loop {
            let mut j = i;
            let mut spaces = 0;
            while j < end && src.as_bytes()[j] == b' ' && spaces < 3 {
                j += 1;
                spaces += 1;
            }
            if j < end && src.as_bytes()[j] == b'>' {
                j += 1;
                if j < end && src.as_bytes()[j] == b' ' {
                    j += 1;
                }
                out.push(Prefix {
                    range: i..j,
                    quote: true,
                    heading: None,
                });
                quote = true;
                i = j;
            } else {
                break;
            }
        }
        let rest = &src[i..end];
        let trimmed = rest.trim_start_matches(' ');
        let indent = rest.len() - trimmed.len();
        if first_line {
            if let BlockKind::FootnoteDef { .. } = kind {
                if trimmed.starts_with("[^") {
                    if let Some(close) = trimmed.find("]:") {
                        let m_end = i + indent + close + 2;
                        out.push(Prefix {
                            range: i..m_end,
                            quote,
                            heading: None,
                        });
                        i = m_end;
                    }
                }
            }
        }
        let rest = &src[i..end];
        let trimmed = rest.trim_start_matches(' ');
        let indent = rest.len() - trimmed.len();
        if indent <= 3 {
            // ATX heading marker (any line: a heading inside a
            // quote/list renders as a heading too).
            let hashes = trimmed.chars().take_while(|c| *c == '#').count();
            if (1..=6).contains(&hashes)
                && (trimmed.len() == hashes
                    || trimmed.as_bytes()[hashes] == b' '
                    || trimmed.as_bytes()[hashes] == b'\t')
                && (matches!(kind, BlockKind::Heading(_)) && first_line
                    || quote
                    || matches!(kind, BlockKind::List { .. }))
            {
                let mut m_end = i + indent + hashes;
                if m_end < end && src.as_bytes()[m_end] == b' ' {
                    m_end += 1;
                }
                heading = Some(hashes as u8);
                out.push(Prefix {
                    range: i..m_end,
                    quote,
                    heading,
                });
                i = m_end;
                let tail = src[i..end].trim_end();
                let closing = tail.chars().rev().take_while(|c| *c == '#').count();
                if closing > 0
                    && tail.len() > closing
                    && tail.as_bytes()[tail.len() - closing - 1] == b' '
                {
                    out.push(Prefix {
                        range: i + tail.len() - closing..i + tail.len(),
                        quote,
                        heading,
                    });
                }
            } else if matches!(kind, BlockKind::List { .. }) || quote {
                // List marker: bullet or ordered, then an
                // optional task checkbox.
                if let Some(marker_len) = list_marker_len(trimmed) {
                    let mut m_end = i + indent + marker_len;
                    let after = &src[m_end..end];
                    if after.starts_with("[ ] ")
                        || after.starts_with("[x] ")
                        || after.starts_with("[X] ")
                    {
                        m_end += 4;
                    } else if after == "[ ]" || after == "[x]" || after == "[X]" {
                        m_end += 3;
                    }
                    out.push(Prefix {
                        range: i..m_end,
                        quote,
                        heading: None,
                    });
                    i = m_end;
                }
            }
        }
        // Setext underline (`===` / `---` under a heading line):
        // the whole line is the marker.
        if matches!(kind, BlockKind::Heading(_)) && !first_line {
            let t = content.trim();
            if !t.is_empty()
                && (t.chars().all(|c| c == '=') || t.chars().all(|c| c == '-'))
            {
                out.push(Prefix {
                    range: pos..end,
                    quote: false,
                    heading,
                });
            }
        }
        // Record the line's base style on a zero-width anchor is
        // not possible; instead the parser derives quote/heading
        // for a position from the last prefix at or before it on
        // the same line. Stash that by extending: prefixes carry
        // the flags, and `line_style_at` reads them. A line with
        // no marker but a quote/heading base (continuation line)
        // needs an anchor too.
        // Only this line's prefixes can start at `pos`;
        // scanning all of them per continuation line made a
        // long quote/list block quadratic (v19-a).
        if i == pos && (quote || heading.is_some()) && pos < end
            && !out[prefixes_at_line_start..]
                .iter()
                .any(|p| p.range.start == pos)
        {
            out.push(Prefix {
                range: pos..pos,
                quote,
                heading,
            });
        }
        pos += line.len();
        first_line = false;
    }
    out.sort_by_key(|p| p.range.start);
    out
}

/// Length of a list marker at the start of `s` (bullet `-`/`+`/
/// `*` or ordered `1.`/`1)` plus following space), if any.
fn list_marker_len(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.len() >= 2
        && matches!(bytes[0], b'-' | b'+' | b'*')
        && (bytes[1] == b' ' || bytes[1] == b'\t')
    {
        // `---` is a thematic break / setext, not a list item;
        // the space check above already excludes it.
        return Some(2);
    }
    let digits = s.chars().take_while(|c| c.is_ascii_digit()).count();
    if (1..=9).contains(&digits)
        && bytes.len() > digits + 1
        && matches!(bytes[digits], b'.' | b')')
        && (bytes[digits + 1] == b' ' || bytes[digits + 1] == b'\t')
    {
        return Some(digits + 2);
    }
    None
}

// ---------------------------------------------------------------------------
// Inline parser.
// ---------------------------------------------------------------------------

struct Parser<'a> {
    src: &'a str,
    ext: Extensions,
    prefixes: &'a [Prefix],
    line_starts: &'a [usize],
    /// Remaining lookahead bytes for `try_link` / `try_angle`
    /// (see `segments`).
    link_budget: usize,
    angle_budget: usize,
    /// Tag name -> largest limit already searched without
    /// finding its close tag: repeat unclosed tags are O(1).
    dead_angle: std::collections::HashMap<String, usize>,
    /// (start, limit) of a `>` search that found nothing: any
    /// later start within that limit has no `>` either.
    no_gt: Option<(usize, usize)>,
}

impl Parser<'_> {
    /// Prefix (marker) range covering `pos`, if any. Prefixes
    /// are sorted and non-overlapping (one or two per line), so
    /// binary search keeps this O(log lines) per character.
    fn prefix_at(&self, pos: usize) -> Option<&Prefix> {
        let idx = self.prefixes.partition_point(|p| p.range.start <= pos);
        let p = self.prefixes.get(idx.checked_sub(1)?)?;
        (pos < p.range.end).then_some(p)
    }

    /// Base-style flags (quote/heading) in force at `pos`: from
    /// the last prefix anchor on the same line (each prefix
    /// carries the flags accumulated up to it on that line).
    fn line_flags(&self, pos: usize, base: Style) -> Style {
        let idx = self.line_starts.partition_point(|&s| s <= pos);
        let line_start = self.line_starts[idx - 1];
        let mut style = base;
        let idx = self.prefixes.partition_point(|p| p.range.start <= pos);
        if let Some(p) = idx.checked_sub(1).and_then(|i| self.prefixes.get(i)) {
            if p.range.start >= line_start {
                if p.quote {
                    style.quote = true;
                }
                if p.heading.is_some() {
                    style.heading = p.heading;
                    style.bold = true;
                }
            }
        }
        style
    }

    fn push(out: &mut Vec<Seg>, range: Range<usize>, style: Style) {
        if range.start < range.end {
            out.push(Seg { range, style });
        }
    }

    /// Parse inline constructs in `range`, emitting styled runs
    /// that partition it. `base` is the inherited style (bold
    /// inside `**…**`, link inside `[…](…)`, …).
    fn parse_range(
        &mut self,
        range: Range<usize>,
        base: Style,
        depth: usize,
        out: &mut Vec<Seg>,
    ) {
        if depth > 16 {
            Self::push(out, range, base);
            return;
        }
        let src = self.src;
        let mut dead: HashSet<&'static str> = HashSet::new();
        let mut i = range.start;
        let mut plain_start = i;
        macro_rules! flush {
            ($upto:expr) => {
                if plain_start < $upto {
                    // Split the plain run at line boundaries so
                    // quote/heading line flags apply per line.
                    let mut s = plain_start;
                    while s < $upto {
                        let nl = src[s..$upto]
                            .find('\n')
                            .map(|p| s + p + 1)
                            .unwrap_or($upto);
                        let style = self.line_flags(s, base);
                        Self::push(out, s..nl, style);
                        s = nl;
                    }
                }
            };
        }
        while i < range.end {
            // Line-prefix marker bytes: dimmed, and they break
            // plain runs but not constructs spanning the break.
            if let Some(p) = self.prefix_at(i) {
                let p_end = p.range.end.min(range.end);
                let mut style = self.line_flags(i, base);
                style.marker = true;
                flush!(i);
                Self::push(out, i..p_end, style);
                i = p_end;
                plain_start = i;
                continue;
            }
            let rest = &src[i..range.end];
            let c = rest.chars().next().unwrap_or('\0');
            // Backslash escape: the backslash is a marker, the
            // escaped char renders literally.
            if c == '\\' && rest.len() > 1 {
                let next = rest[1..].chars().next().unwrap_or('\0');
                if next.is_ascii_punctuation() {
                    flush!(i);
                    let style = self.line_flags(i, base);
                    Self::push(
                        out,
                        i..i + 1,
                        Style {
                            marker: true,
                            ..style
                        },
                    );
                    Self::push(out, i + 1..i + 1 + next.len_utf8(), style);
                    i += 1 + next.len_utf8();
                    plain_start = i;
                    continue;
                }
                if self.ext.inline_math && rest.starts_with("\\(") {
                    if let Some(close) = rest[2..].find("\\)") {
                        let inner_end = i + 2 + close;
                        let close_end = inner_end + 2;
                        if close_end <= range.end {
                            flush!(i);
                            let style = self.line_flags(i, base);
                            Self::push(
                                out,
                                i..i + 2,
                                Style {
                                    marker: true,
                                    math: true,
                                    ..style
                                },
                            );
                            Self::push(
                                out,
                                i + 2..inner_end,
                                Style {
                                    math: true,
                                    ..style
                                },
                            );
                            Self::push(
                                out,
                                inner_end..close_end,
                                Style {
                                    marker: true,
                                    math: true,
                                    ..style
                                },
                            );
                            i = close_end;
                            plain_start = i;
                            continue;
                        }
                    }
                }
            }
            // Code span: a run of backticks closed by a run of
            // the same length. Content is literal.
            if c == '`' {
                let run = rest.chars().take_while(|ch| *ch == '`').count();
                if let Some(close) = find_code_close(src, i + run, range.end, run) {
                    flush!(i);
                    let style = self.line_flags(i, base);
                    let marker_style = Style {
                        marker: true,
                        code: true,
                        ..style
                    };
                    Self::push(out, i..i + run, marker_style);
                    Self::push(
                        out,
                        i + run..close,
                        Style {
                            code: true,
                            ..style
                        },
                    );
                    Self::push(out, close..close + run, marker_style);
                    i = close + run;
                    plain_start = i;
                    continue;
                }
                i += run;
                continue;
            }
            // Image / link / footnote reference.
            if c == '!' && rest.starts_with("![") || c == '[' {
                if let Some(link) = self.try_link(i, range.end) {
                    flush!(i);
                    let style = self.line_flags(i, base);
                    let marker_style = Style {
                        marker: true,
                        ..style
                    };
                    // Opening `![` or `[`.
                    Self::push(out, i..link.text.start, marker_style);
                    let text_style = if link.image {
                        style
                    } else {
                        Style {
                            link: true,
                            ..style
                        }
                    };
                    if link.footnote {
                        Self::push(
                            out,
                            link.text.clone(),
                            Style {
                                link: true,
                                sup: true,
                                ..style
                            },
                        );
                    } else {
                        self.parse_range(link.text.clone(), text_style, depth + 1, out);
                    }
                    // `](url)` / `][ref]` tail: all marker.
                    Self::push(out, link.text.end..link.end, marker_style);
                    i = link.end;
                    plain_start = i;
                    continue;
                }
                i += c.len_utf8();
                continue;
            }
            // Autolink `<https://…>` / `<a@b.c>` and inline HTML.
            if c == '<' {
                if let Some(end) = self.try_angle(i, range.end, base, depth, out, &mut plain_start)
                {
                    i = end;
                    plain_start = i;
                    continue;
                }
                i += 1;
                continue;
            }
            // Bare URL autolink.
            if (rest.starts_with("http://")
                || rest.starts_with("https://")
                || rest.starts_with("www."))
                && (i == range.start
                    || !src[..i]
                        .chars()
                        .next_back()
                        .is_some_and(|p| p.is_alphanumeric()))
            {
                let mut end = i;
                for ch in rest.chars() {
                    if ch.is_whitespace() || ch == '<' || ch == '>' {
                        break;
                    }
                    end += ch.len_utf8();
                }
                // Trailing punctuation is not part of the URL.
                while end > i
                    && matches!(
                        src.as_bytes()[end - 1],
                        b'.' | b',' | b';' | b':' | b'!' | b'?' | b')' | b']'
                    )
                {
                    end -= 1;
                }
                if end > i + 4 {
                    flush!(i);
                    let style = self.line_flags(i, base);
                    Self::push(
                        out,
                        i..end,
                        Style {
                            link: true,
                            ..style
                        },
                    );
                    i = end;
                    plain_start = i;
                    continue;
                }
            }
            // Delimiter constructs, longest first.
            if let Some((delim, add)) = delimiter_at(rest, &self.ext) {
                let inner_start = i + delim.len();
                let opener_ok = inner_start < range.end
                    && !src[inner_start..].starts_with(|ch: char| ch.is_whitespace())
                    && !(delim.starts_with('_')
                        && i > 0
                        && src[..i]
                            .chars()
                            .next_back()
                            .is_some_and(|p| p.is_alphanumeric()));
                if opener_ok && !dead.contains(delim) {
                    match find_delim_close(src, inner_start, range.end, delim) {
                        Some(close) if close > inner_start => {
                            flush!(i);
                            let style = self.line_flags(i, base);
                            Self::push(
                                out,
                                i..inner_start,
                                Style {
                                    marker: true,
                                    ..add(style)
                                },
                            );
                            self.parse_range(
                                inner_start..close,
                                add(style),
                                depth + 1,
                                out,
                            );
                            Self::push(
                                out,
                                close..close + delim.len(),
                                Style {
                                    marker: true,
                                    ..add(style)
                                },
                            );
                            i = close + delim.len();
                            plain_start = i;
                            continue;
                        }
                        _ => {
                            dead.insert(delim);
                        }
                    }
                }
                i += delim.len();
                continue;
            }
            i += c.len_utf8();
        }
        flush!(range.end);
    }

    /// `[text](url)`, `[text][ref]`, `![alt](src)`, `[^label]`.
    /// Returns the text range and the end of the whole construct.
    fn try_link(&mut self, start: usize, limit: usize) -> Option<LinkParts> {
        if self.link_budget == 0 {
            return None;
        }
        let deadline = start.saturating_add(self.link_budget).min(limit);
        let (link, reached) = self.try_link_scan(start, limit, deadline);
        self.link_budget = self
            .link_budget
            .saturating_sub(reached.saturating_sub(start));
        link
    }

    /// `try_link` bounded by `deadline`: lookahead may examine
    /// bytes up to there (the caller's remaining scan budget).
    /// Returns the link and the furthest byte examined, so the
    /// caller can charge the budget. Without the bound, every
    /// `[` in `[[[…]]]` rescanned to its `]` — quadratic.
    fn try_link_scan(
        &self,
        start: usize,
        limit: usize,
        deadline: usize,
    ) -> (Option<LinkParts>, usize) {
        let src = self.src;
        let image = src[start..].starts_with("![");
        let bracket = if image { start + 1 } else { start };
        // Footnote reference `[^label]` (not a definition: the
        // definition's `[^label]:` is a line prefix already).
        if !image && src[bracket..].starts_with("[^") {
            let Some(rel) = src[bracket..deadline].find(']') else {
                return (None, deadline);
            };
            let close = bracket + rel;
            if close > bracket + 2
                && !src[bracket + 2..close].contains(|ch: char| ch.is_whitespace())
                && !src[close..].starts_with("]:")
            {
                return (
                    Some(LinkParts {
                        text: bracket + 2..close,
                        end: close + 1,
                        image: false,
                        footnote: true,
                    }),
                    close + 1,
                );
            }
            return (None, close + 1);
        }
        // Matching `]` with bracket nesting and escapes; a code
        // span inside the text can contain brackets literally.
        let mut depth = 0usize;
        let mut i = bracket;
        let close = loop {
            if i >= limit {
                return (None, limit);
            }
            if i > deadline {
                return (None, deadline);
            }
            match src.as_bytes()[i] {
                b'\\' => {
                    i += 1 + src[i + 1..].chars().next().map(|c| c.len_utf8()).unwrap_or(0)
                }
                b'`' => {
                    let run = src[i..limit].chars().take_while(|c| *c == '`').count();
                    match find_code_close(src, i + run, deadline, run) {
                        Some(c) => i = c + run,
                        None => i += run,
                    }
                }
                b'[' => {
                    depth += 1;
                    i += 1;
                }
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        break i;
                    }
                    i += 1;
                }
                _ => i += src[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1),
            }
        };
        let after = close + 1;
        if after < limit && src.as_bytes()[after] == b'(' {
            // Inline destination: balanced parens, optional
            // title; may not span a blank line.
            let mut depth = 0usize;
            let mut j = after;
            while j < limit {
                if j > deadline {
                    return (None, deadline);
                }
                match src.as_bytes()[j] {
                    b'\\' => {
                        j += 1 + src[j + 1..].chars().next().map(|c| c.len_utf8()).unwrap_or(0)
                    }
                    b'(' => {
                        depth += 1;
                        j += 1;
                    }
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            return (
                                Some(LinkParts {
                                    text: bracket + 1..close,
                                    end: j + 1,
                                    image,
                                    footnote: false,
                                }),
                                j + 1,
                            );
                        }
                        j += 1;
                    }
                    b'\n' if src[j..].starts_with("\n\n") => return (None, j + 2),
                    _ => j += 1,
                }
            }
            return (None, limit);
        }
        if after < limit && src.as_bytes()[after] == b'[' {
            if let Some(rel) = src[after..deadline.max(after)].find(']') {
                let ref_end = after + rel;
                if !src[after + 1..ref_end].contains('\n') {
                    return (
                        Some(LinkParts {
                            text: bracket + 1..close,
                            end: ref_end + 1,
                            image,
                            footnote: false,
                        }),
                        ref_end + 1,
                    );
                }
            }
            return (None, deadline.max(after + 1).min(limit));
        }
        (None, after)
    }

    /// `<…>`: autolink, or an inline HTML tag pair whose inner
    /// text carries the tag's style. On success the styled runs
    /// are emitted (after flushing plain text up to `start`) and
    /// the end offset is returned.
    fn try_angle(
        &mut self,
        start: usize,
        limit: usize,
        base: Style,
        depth: usize,
        out: &mut Vec<Seg>,
        plain_start: &mut usize,
    ) -> Option<usize> {
        let src = self.src;
        if self.angle_budget == 0 {
            return None;
        }
        if let Some((dead_start, dead_limit)) = self.no_gt {
            if start >= dead_start && limit <= dead_limit {
                return None;
            }
        }
        let deadline = start.saturating_add(self.angle_budget).min(limit);
        let gt = match src[start..deadline].find('>') {
            Some(rel) => start + rel,
            None => {
                if deadline >= limit {
                    self.no_gt = Some((start, limit));
                }
                self.angle_budget = self.angle_budget.saturating_sub(deadline - start);
                return None;
            }
        };
        self.angle_budget = self.angle_budget.saturating_sub(gt + 1 - start);
        let inside = &src[start + 1..gt];
        if inside.contains('\n') || inside.contains('<') {
            return None;
        }
        // Autolink: scheme or email, no spaces.
        let is_autolink = !inside.contains(char::is_whitespace)
            && (inside.contains("://")
                || inside.starts_with("mailto:")
                || (inside.contains('@') && inside.contains('.')));
        if is_autolink {
            if *plain_start < start {
                Self::push(out, *plain_start..start, self.line_flags(*plain_start, base));
            }
            let style = self.line_flags(start, base);
            Self::push(
                out,
                start..start + 1,
                Style {
                    marker: true,
                    link: true,
                    ..style
                },
            );
            Self::push(
                out,
                start + 1..gt,
                Style {
                    link: true,
                    ..style
                },
            );
            Self::push(
                out,
                gt..gt + 1,
                Style {
                    marker: true,
                    link: true,
                    ..style
                },
            );
            return Some(gt + 1);
        }
        // HTML tag: name, optional attributes, not a closer.
        let name_end = inside
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .unwrap_or(inside.len());
        let name = inside[..name_end].to_ascii_lowercase();
        if name.is_empty() || inside.starts_with('/') || inside.ends_with('/') {
            return None;
        }
        let add: fn(Style) -> Style = match name.as_str() {
            "u" | "ins" => |s| Style {
                underline: true,
                ..s
            },
            "b" | "strong" => |s| Style { bold: true, ..s },
            "i" | "em" => |s| Style {
                italic: true,
                ..s
            },
            "s" | "del" | "strike" => |s| Style {
                strike: true,
                ..s
            },
            "mark" => |s| Style {
                highlight: true,
                ..s
            },
            "code" | "kbd" | "samp" => |s| Style { code: true, ..s },
            "sub" => |s| Style { sub: true, ..s },
            "sup" => |s| Style { sup: true, ..s },
            "a" => |s| Style { link: true, ..s },
            "span" | "font" | "small" | "big" => |s| s,
            _ => return None,
        };
        // Close-tag search without copying/lowercasing the rest
        // of the block per tag (that was O(n) allocation per
        // tag, quadratic on a line of tags), bounded by the
        // remaining scan budget, with a dead set for tag names
        // already known to have no closer in range.
        if self.dead_angle.get(&name).is_some_and(|&l| l >= limit) {
            return None;
        }
        let deadline = (gt + 1).saturating_add(self.angle_budget).min(limit);
        let (close, reached) = find_close_tag(src, gt + 1, deadline, &name);
        self.angle_budget = self
            .angle_budget
            .saturating_sub(reached.saturating_sub(gt + 1));
        let Some(inner_end) = close else {
            if deadline >= limit {
                self.dead_angle.insert(name, limit);
            }
            return None;
        };
        let end = inner_end + name.len() + 3;
        if *plain_start < start {
            Self::push(out, *plain_start..start, self.line_flags(*plain_start, base));
        }
        let style = self.line_flags(start, base);
        Self::push(
            out,
            start..gt + 1,
            Style {
                marker: true,
                ..style
            },
        );
        self.parse_range(gt + 1..inner_end, add(style), depth + 1, out);
        Self::push(
            out,
            inner_end..end,
            Style {
                marker: true,
                ..style
            },
        );
        Some(end)
    }
}

struct LinkParts {
    text: Range<usize>,
    end: usize,
    image: bool,
    footnote: bool,
}

/// Delimiter construct starting at the head of `rest`, with the
/// style it adds. Longest first so `***` wins over `**`/`*`.
fn delimiter_at(rest: &str, ext: &Extensions) -> Option<(&'static str, fn(Style) -> Style)> {
    const BOLD_ITALIC: fn(Style) -> Style = |s| Style {
        bold: true,
        italic: true,
        ..s
    };
    const BOLD: fn(Style) -> Style = |s| Style { bold: true, ..s };
    const ITALIC: fn(Style) -> Style = |s| Style {
        italic: true,
        ..s
    };
    const STRIKE: fn(Style) -> Style = |s| Style {
        strike: true,
        ..s
    };
    const HL: fn(Style) -> Style = |s| Style {
        highlight: true,
        ..s
    };
    const SUB: fn(Style) -> Style = |s| Style { sub: true, ..s };
    const SUP: fn(Style) -> Style = |s| Style { sup: true, ..s };
    const MATH: fn(Style) -> Style = |s| Style { math: true, ..s };
    if rest.starts_with("***") {
        Some(("***", BOLD_ITALIC))
    } else if rest.starts_with("___") {
        Some(("___", BOLD_ITALIC))
    } else if rest.starts_with("**") {
        Some(("**", BOLD))
    } else if rest.starts_with("__") {
        Some(("__", BOLD))
    } else if rest.starts_with("~~") {
        Some(("~~", STRIKE))
    } else if ext.highlight && rest.starts_with("==") {
        Some(("==", HL))
    } else if rest.starts_with('*') {
        Some(("*", ITALIC))
    } else if rest.starts_with('_') {
        Some(("_", ITALIC))
    } else if ext.subscript && rest.starts_with('~') {
        Some(("~", SUB))
    } else if ext.superscript && rest.starts_with('^') {
        Some(("^", SUP))
    } else if ext.inline_math && rest.starts_with('$') && !rest.starts_with("$$") {
        Some(("$", MATH))
    } else {
        None
    }
}

/// Find a valid closing delimiter: not escaped, not preceded by
/// whitespace, inner text non-empty; `_` closers may not be
/// intraword; a single `*`/`_` closer skips doubled runs (they
/// belong to a nested bold); `$`/`~`/`^` closers stay on the
/// line and the content may not contain spaces for sub/sup.
fn find_delim_close(src: &str, from: usize, limit: usize, delim: &str) -> Option<usize> {
    let mut i = from;
    while i + delim.len() <= limit {
        let rest = &src[i..limit];
        if rest.starts_with('\\') {
            i += 1 + rest[1..].chars().next().map(|c| c.len_utf8()).unwrap_or(0);
            continue;
        }
        if matches!(delim, "$" | "~" | "^") && rest.starts_with('\n') {
            return None;
        }
        if matches!(delim, "~" | "^") && rest.starts_with(char::is_whitespace) {
            return None;
        }
        if rest.starts_with(delim) {
            let prev_ok = i > from
                && !src[..i]
                    .chars()
                    .next_back()
                    .is_some_and(|p| p.is_whitespace());
            let single_star = delim == "*" || delim == "_";
            let doubled = single_star
                && (src[i + 1..].starts_with(delim)
                    || src[..i].ends_with(delim));
            let intraword = delim.starts_with('_')
                && src[i + delim.len()..]
                    .chars()
                    .next()
                    .is_some_and(|n| n.is_alphanumeric());
            if prev_ok && !doubled && !intraword {
                return Some(i);
            }
        }
        i += rest.chars().next().map(|c| c.len_utf8()).unwrap_or(1);
    }
    None
}

/// Find `</name>` (ASCII case-insensitive) in `src[from..deadline]`
/// without copying the haystack. Returns the match start and
/// the furthest byte examined (for scan-budget charging).
fn find_close_tag(
    src: &str,
    from: usize,
    deadline: usize,
    name: &str,
) -> (Option<usize>, usize) {
    let mut pos = from;
    while pos < deadline {
        let Some(rel) = src[pos..deadline].find("</") else {
            return (None, deadline);
        };
        let cand = pos + rel;
        let name_start = cand + 2;
        let name_end = name_start + name.len();
        if name_end < deadline
            && src
                .get(name_start..name_end)
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
            && src.as_bytes().get(name_end) == Some(&b'>')
        {
            return (Some(cand), name_end + 1);
        }
        pos = cand + 2;
    }
    (None, deadline)
}

/// Find the closing backtick run of exactly `run` ticks.
fn find_code_close(src: &str, from: usize, limit: usize, run: usize) -> Option<usize> {
    let mut i = from;
    while i < limit {
        if src.as_bytes()[i] == b'`' {
            let n = src[i..limit].chars().take_while(|c| *c == '`').count();
            if n == run {
                return Some(i);
            }
            i += n;
        } else {
            i += src[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Layout job.
// ---------------------------------------------------------------------------

/// Fonts/colours the layout job is built with, supplied by the
/// renderer so this module stays free of app state.
pub struct EditTheme {
    pub body_family: FontFamily,
    pub bold_family: FontFamily,
    /// Body font size (already zoomed, as rendered).
    pub size: f32,
    /// Heading sizes by level 1..=6 (already zoomed).
    pub heading_sizes: [f32; 6],
    pub line_height_mult: f32,
    pub text: Color32,
    pub muted: Color32,
    pub heading: Color32,
    pub link: Color32,
    pub code_bg: Color32,
    pub code_text: Color32,
    pub highlight: Color32,
}

/// Build the `LayoutJob` for the focused block: text is `src`
/// verbatim (cursor offsets are source offsets), markers dimmed,
/// content styled exactly as the rendered block — same family,
/// size and line height, so focus/blur does not move the text
/// except for the markers themselves appearing/disappearing.
pub fn layout_job(
    src: &str,
    kind: &BlockKind,
    ext: &Extensions,
    theme: &EditTheme,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    for seg in segments(src, kind, ext) {
        job.append(&src[seg.range.clone()], 0.0, text_format(seg.style, theme));
    }
    if job.text.is_empty() {
        // Keep one section so the caret has the right metrics
        // in an empty block.
        let style = Style {
            heading: match kind {
                BlockKind::Heading(level) => Some(*level),
                _ => None,
            },
            bold: matches!(kind, BlockKind::Heading(_)),
            quote: matches!(kind, BlockKind::BlockQuote),
            ..Style::default()
        };
        job.append("", 0.0, text_format(style, theme));
    }
    job
}

fn text_format(style: Style, theme: &EditTheme) -> egui::text::TextFormat {
    let base_size = match style.heading {
        Some(level) => theme.heading_sizes[(level.clamp(1, 6) - 1) as usize],
        None => theme.size,
    };
    // Sub/superscript content shrinks like the rendered span;
    // its markers stay full size so the caret metrics on the
    // marker match the surrounding text.
    let size = if (style.sub || style.sup) && !style.marker {
        (base_size * 0.72).max(8.0)
    } else {
        base_size
    };
    let family = if style.code {
        if style.bold {
            FontFamily::Name(crate::cjk_fonts::MONO_BOLD_FAMILY.into())
        } else {
            FontFamily::Monospace
        }
    } else if style.bold {
        theme.bold_family.clone()
    } else {
        theme.body_family.clone()
    };
    let color = if style.marker {
        theme.muted
    } else if style.link {
        theme.link
    } else if style.code {
        theme.code_text
    } else if style.heading.is_some() {
        theme.heading
    } else if style.quote {
        theme.muted
    } else {
        theme.text
    };
    let mut format = egui::text::TextFormat {
        font_id: FontId::new(size, family),
        color,
        italics: style.italic && !style.marker,
        // Same line height as rendered spans: focus/blur must
        // not change the block's height.
        line_height: Some(base_size * theme.line_height_mult),
        ..Default::default()
    };
    if style.code {
        format.background = theme.code_bg;
    }
    if style.highlight && !style.marker {
        format.background = theme.highlight;
    }
    if style.strike && !style.marker {
        format.strikethrough = egui::Stroke::new(1.0_f32, color);
    }
    if (style.underline || style.link) && !style.marker {
        format.underline = egui::Stroke::new(1.0_f32, color);
    }
    if (style.sub || style.sup) && !style.marker {
        format.valign = if style.sub {
            egui::Align::Max
        } else {
            egui::Align::Min
        };
    }
    format
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext_all() -> Extensions {
        Extensions {
            inline_math: true,
            subscript: true,
            superscript: true,
            highlight: true,
            diagrams: true,
            callouts: true,
        }
    }

    fn segs(src: &str, kind: &BlockKind) -> Vec<(String, Style)> {
        segments(src, kind, &ext_all())
            .into_iter()
            .map(|s| (src[s.range].to_string(), s.style))
            .collect()
    }

    fn assert_partition(src: &str, kind: &BlockKind, ext: &Extensions) {
        let segs = segments(src, kind, ext);
        let mut pos = 0;
        for seg in &segs {
            assert_eq!(seg.range.start, pos, "gap/overlap in {src:?}: {segs:?}");
            assert!(seg.range.end > seg.range.start);
            assert!(src.is_char_boundary(seg.range.start));
            assert!(src.is_char_boundary(seg.range.end));
            pos = seg.range.end;
        }
        assert_eq!(pos, src.len(), "not covering {src:?}");
        let joined: String = segs.iter().map(|s| &src[s.range.clone()]).collect();
        assert_eq!(joined, src);
    }

    #[test]
    fn partition_invariant_holds() {
        let cases: &[(&str, BlockKind)] = &[
            ("plain text", BlockKind::Paragraph),
            ("a **bold** and *it* and `code`", BlockKind::Paragraph),
            ("# Title **b**", BlockKind::Heading(1)),
            ("Title\n===", BlockKind::Heading(1)),
            ("> quote **b**\n> second", BlockKind::BlockQuote),
            ("> > nested", BlockKind::BlockQuote),
            ("- one\n- [x] done\n  - nested\n1. first", BlockKind::List { ordered: false, start: 1 }),
            ("[text](https://example.com \"t\") and ![alt](img.png)", BlockKind::Paragraph),
            ("~~del~~ ==hl== H~2~O x^2^ $a+b$", BlockKind::Paragraph),
            ("[^a]: note **b**", BlockKind::FootnoteDef { label: "a".into() }),
            ("unmatched **bold and [link]( and `code", BlockKind::Paragraph),
            ("***both*** __b__ _i_ snake_case_name", BlockKind::Paragraph),
            ("<u>under</u> <b>bold</b> <https://example.com>", BlockKind::Paragraph),
            ("中文 **粗体** 链接 [文本](https://example.com)", BlockKind::Paragraph),
            ("", BlockKind::Paragraph),
            ("\n", BlockKind::Paragraph),
            ("> **跨行\n> 粗体** 尾", BlockKind::BlockQuote),
            ("a *b **c** d* e", BlockKind::Paragraph),
            ("``code ` tick`` end", BlockKind::Paragraph),
            ("\\*literal\\* \\# not heading", BlockKind::Paragraph),
            ("\\中文 **b** [a\\中文](https://x.y)", BlockKind::Paragraph),
            ("**a \\中文 b** tail", BlockKind::Paragraph),
        ];
        for (src, kind) in cases {
            assert_partition(src, kind, &ext_all());
            assert_partition(src, kind, &Extensions::default());
        }
    }

    #[test]
    fn heading_marker_dimmed_content_heading_style() {
        let got = segs("## Hello **world**", &BlockKind::Heading(2));
        assert_eq!(got[0].0, "## ");
        assert!(got[0].1.marker);
        assert_eq!(got[0].1.heading, Some(2));
        let hello = got.iter().find(|(t, _)| t == "Hello ").unwrap();
        assert_eq!(hello.1.heading, Some(2));
        assert!(hello.1.bold && !hello.1.marker);
        let world = got.iter().find(|(t, _)| t == "world").unwrap();
        assert!(world.1.bold && world.1.heading == Some(2));
        let markers: Vec<_> = got.iter().filter(|(_, s)| s.marker).map(|(t, _)| t.as_str()).collect();
        assert_eq!(markers, ["## ", "**", "**"]);
    }

    #[test]
    fn setext_and_closing_hashes_are_markers() {
        let got = segs("Title\n===", &BlockKind::Heading(1));
        assert!(got.iter().find(|(t, _)| t == "===").unwrap().1.marker);
        assert_eq!(
            got.iter().find(|(t, _)| t.starts_with("Title")).unwrap().1.heading,
            Some(1)
        );
        let got = segs("## Title ##", &BlockKind::Heading(2));
        let markers: Vec<_> = got
            .iter()
            .filter(|(_, s)| s.marker)
            .map(|(t, _)| t.as_str())
            .collect();
        assert_eq!(markers, ["## ", "##"]);
    }

    #[test]
    fn inline_styles_and_markers() {
        let got = segs(
            "a **b** *i* `c` ~~d~~ ==h== [t](https://x.y) end",
            &BlockKind::Paragraph,
        );
        let find = |text: &str| got.iter().find(|(t, _)| t == text).unwrap().1;
        assert!(find("b").bold && !find("b").marker);
        assert!(find("i").italic);
        assert!(find("c").code);
        assert!(find("d").strike);
        assert!(find("h").highlight);
        assert!(find("t").link);
        // Every marker run is dimmed; the URL is a marker.
        for (text, style) in &got {
            if ["**", "*", "`", "~~", "==", "[", "](https://x.y)"].contains(&text.as_str()) {
                assert!(style.marker, "{text:?} should be a marker");
            }
        }
    }

    #[test]
    fn extension_gated_markers_stay_plain_when_off() {
        let src = "==h== H~2~O $x$";
        let off = segments(src, &BlockKind::Paragraph, &Extensions::default());
        assert!(off.iter().all(|s| !s.style.marker && !s.style.highlight && !s.style.sub && !s.style.math));
        let on = segments(src, &BlockKind::Paragraph, &ext_all());
        assert!(on.iter().any(|s| s.style.highlight && !s.style.marker));
        assert!(on.iter().any(|s| s.style.sub && !s.style.marker));
        assert!(on.iter().any(|s| s.style.math && !s.style.marker));
    }

    #[test]
    fn quote_and_list_prefixes_are_markers() {
        let got = segs("> quoted\n> more", &BlockKind::BlockQuote);
        assert_eq!(got[0].0, "> ");
        assert!(got[0].1.marker && got[0].1.quote);
        assert!(got.iter().find(|(t, _)| t.starts_with("quoted")).unwrap().1.quote);
        assert_eq!(got.iter().filter(|(_, s)| s.marker).count(), 2);

        let got = segs(
            "- one\n- [ ] task\n2. two\n  - nested",
            &BlockKind::List { ordered: false, start: 1 },
        );
        let markers: Vec<_> = got
            .iter()
            .filter(|(_, s)| s.marker)
            .map(|(t, _)| t.as_str())
            .collect();
        assert_eq!(markers, ["- ", "- [ ] ", "2. ", "  - "]);
    }

    #[test]
    fn unmatched_markers_are_plain_not_dimmed() {
        // While typing `**bo` the markers must not pretend the
        // text is bold yet; same for an unfinished link/code.
        for src in ["**bo", "[text](https://x", "`code", "*it", "a ** b ** c"] {
            let got = segments(src, &BlockKind::Paragraph, &ext_all());
            assert!(
                got.iter().all(|s| !s.style.marker),
                "{src:?} should have no markers: {got:?}"
            );
        }
    }

    #[test]
    fn intraword_underscore_and_escapes() {
        let got = segs("snake_case_name and \\*star\\*", &BlockKind::Paragraph);
        assert!(got.iter().all(|s| !s.1.italic));
        // The backslashes are markers, the stars literal text.
        let markers: Vec<_> = got
            .iter()
            .filter(|(_, s)| s.marker)
            .map(|(t, _)| t.as_str())
            .collect();
        assert_eq!(markers, ["\\", "\\"]);
    }

    #[test]
    fn nested_emphasis() {
        let got = segs("**a *b* c** and *d **e** f*", &BlockKind::Paragraph);
        let b = got.iter().find(|(t, _)| t == "b").unwrap().1;
        assert!(b.bold && b.italic);
        let e = got.iter().find(|(t, _)| t == "e").unwrap().1;
        assert!(e.bold && e.italic);
    }

    #[test]
    fn supports_only_text_blocks() {
        assert!(supports(&BlockKind::Paragraph));
        assert!(supports(&BlockKind::Heading(3)));
        assert!(supports(&BlockKind::BlockQuote));
        assert!(supports(&BlockKind::List { ordered: true, start: 1 }));
        assert!(!supports(&BlockKind::CodeBlock { lang: None }));
        assert!(!supports(&BlockKind::Table));
        assert!(!supports(&BlockKind::Math { tex: "x".into() }));
        assert!(!supports(&BlockKind::Diagram { lang: "mermaid".into() }));
        assert!(!supports(&BlockKind::Hr));
    }

    #[test]
    fn click_cursor_mapping() {
        // Block at document offset 10, source "a **粗** b":
        // clicking the rendered 粗 (source offset 10+4) puts the
        // cursor before 粗 in the expanded source, i.e. after
        // the `**` marker — where the user clicked, not at the
        // end of the block.
        let buf = "a **粗** b";
        assert_eq!(click_cursor_byte(10..10 + buf.len(), 14, buf), 4);
        assert_eq!(click_cursor_byte(10..10 + buf.len(), 10, buf), 0);
        // Margin clicks clamp into the block.
        assert_eq!(click_cursor_byte(10..10 + buf.len(), 999, buf), buf.len());
        assert_eq!(click_cursor_byte(10..10 + buf.len(), 0, buf), 0);
        // A hit inside a multi-byte char floors to its start.
        assert_eq!(click_cursor_byte(10..10 + buf.len(), 15, buf), 4);
    }

    #[test]
    fn adversarial_blocks_tokenize_in_linear_time() {
        // Regression: try_link rescanned to `]` per `[`,
        // try_angle lowercased the rest of the block per tag,
        // and line_flags rescanned to the line start per
        // construct — each quadratic on a single long line,
        // freezing the UI when such a paragraph was clicked
        // (the layouter re-tokenizes per frame).
        let cases: Vec<String> = vec![
            format!("{}{}", "[".repeat(32_000), "]".repeat(32_000)),
            "[".repeat(64_000),
            "[^".repeat(32_000),
            "<b>".repeat(16_000),
            format!("{}x{}", "<b>".repeat(8_000), "</b>".repeat(8_000)),
            "<".repeat(64_000),
            "**a** ".repeat(10_000),
            "[a](x ".repeat(10_000),
        ];
        // Alternating quote/continuation lines: the
        // continuation-line anchor check used to rescan every
        // prefix collected so far.
        let quote = "> a\nb\n".repeat(8_000);
        let started = std::time::Instant::now();
        assert_partition(&quote, &BlockKind::BlockQuote, &ext_all());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "tokenizing quote block took {:?}",
            started.elapsed()
        );
        for src in &cases {
            let started = std::time::Instant::now();
            assert_partition(src, &BlockKind::Paragraph, &ext_all());
            assert!(
                started.elapsed() < std::time::Duration::from_secs(2),
                "tokenizing {} bytes took {:?}",
                src.len(),
                started.elapsed()
            );
        }
        // Real constructs still style after the caps: links and
        // case-insensitive HTML pairs in ordinary text.
        let got = segs(
            "a [t](https://x.y) <B>bold</b> <u>under</U> [^n] end",
            &BlockKind::Paragraph,
        );
        assert!(got.iter().any(|(t, s)| t == "t" && s.link));
        assert!(got.iter().any(|(t, s)| t == "bold" && s.bold));
        assert!(got.iter().any(|(t, s)| t == "under" && s.underline));
        assert!(got.iter().any(|(t, s)| t == "n" && s.link && s.sup));
    }

    #[test]
    fn layout_job_text_is_source_verbatim() {
        // Cursor mapping is the identity iff the job text equals
        // the edit buffer byte for byte.
        let theme = EditTheme {
            body_family: FontFamily::Proportional,
            bold_family: FontFamily::Proportional,
            size: 16.0,
            heading_sizes: [29.0, 25.0, 21.0, 18.0, 16.0, 15.0],
            line_height_mult: 1.6,
            text: Color32::BLACK,
            muted: Color32::GRAY,
            heading: Color32::BLACK,
            link: Color32::BLUE,
            code_bg: Color32::LIGHT_GRAY,
            code_text: Color32::BLACK,
            highlight: Color32::YELLOW,
        };
        for src in ["# T **b**", "a [t](https://x.y) `c`", "", "> q"] {
            let kind = if src.starts_with('#') {
                BlockKind::Heading(1)
            } else if src.starts_with('>') {
                BlockKind::BlockQuote
            } else {
                BlockKind::Paragraph
            };
            let job = layout_job(src, &kind, &ext_all(), &theme);
            assert_eq!(job.text, src);
            // Sections partition the text too.
            let mut pos = 0;
            for section in &job.sections {
                assert_eq!(section.byte_range.start, pos);
                pos = section.byte_range.end;
            }
            assert_eq!(pos, src.len());
        }
        // Marker and content share size/line-height (no jump):
        // heading marker at heading size, bold marker at body.
        let job = layout_job("## Hi **b**", &BlockKind::Heading(2), &ext_all(), &theme);
        for section in &job.sections {
            assert_eq!(section.format.font_id.size, 25.0);
            assert_eq!(section.format.line_height, Some(25.0 * 1.6));
        }
        let job = layout_job("a **b**", &BlockKind::Paragraph, &ext_all(), &theme);
        for section in &job.sections {
            assert_eq!(section.format.font_id.size, 16.0);
            assert_eq!(section.format.line_height, Some(16.0 * 1.6));
        }
    }
}
