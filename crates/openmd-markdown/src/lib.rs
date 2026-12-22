//! openmd-markdown: Markdown parsing for OpenMD.
//!
//! Parses CommonMark + GFM with [`pulldown_cmark`] into a top-level block
//! model. Every block keeps its source byte range so the app can do
//! Typora-style live editing (click a rendered block -> edit its source).
//!
//! Extensions (inline math, subscript, superscript, highlight, diagrams,
//! callouts) all default to **off**, matching Typora's defaults.
//!
//! Public API contract (do not change signatures without coordinating with
//! the app crate):
//! - `Extensions` (serde, all-false `Default`)
//! - `BlockKind / InlineSpan / ListItem / Block / HeadingInfo / Footnote`
//! - `CalloutKind`, `FrontMatter`, `parse_front_matter`
//! - `ParsedDoc { blocks, headings, footnotes, front_matter }` +
//!   `ParsedDoc::source_map()`
//! - `SourceMap::block_index_at_offset / block_range`
//! - `parse(text, ext) -> ParsedDoc`
//! - `render_html_body(text, ext) -> String` (fragment, no <html> wrapper)
//! - `export_html(title, text, ext, css) -> String` (single-file document)
//! - `emoji_replace(text) -> String` (common `:name:` -> Unicode)
//! - `tex` module: `parse_tex / tex_to_mathml / tex_to_plain`
//! - `diagram` module: `parse_diagram / layout_flowchart /
//!   layout_sequence / layout_gantt / layout_pie / layout_class /
//!   layout_state / flowchart_to_svg / sequence_to_svg / gantt_to_svg /
//!   pie_to_svg / class_to_svg / state_to_svg`
//!
//! Extension spans: when a switch is on, `~...~` (subscript), `^...^`
//! (superscript), `==...==` (highlight) and `$...$` (inline math) are
//! recognised by an in-house scanner that also matches word-internal forms
//! (`H~2~O`, `X^2^`), which pulldown-cmark's delimiter rules reject.
//! Spaced forms additionally come from pulldown-cmark itself.

use std::borrow::Cow;
use std::ops::Range;

use pulldown_cmark::{
    Alignment, CodeBlockKind, Event, LinkType, MetadataBlockKind, Options, Parser, Tag,
    TagEnd,
};
use serde::{Deserialize, Serialize};

pub mod diagram;
pub mod html2md;
mod incremental;
pub mod pandoc;
pub mod tex;

pub use incremental::{has_reference_definitions, parse_incremental, IncrementalParse};

/// Typora-style extension switches. All default to **off**, matching Typora.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extensions {
    /// Inline math `$...$` (block `$$...$$` is always parsed as a code-ish
    /// block and rendered literally unless a math renderer is added later).
    pub inline_math: bool,
    /// Subscript `~...~`.
    pub subscript: bool,
    /// Superscript `^...^`.
    pub superscript: bool,
    /// Highlight `==...==`.
    pub highlight: bool,
    /// Diagrams (` ```mermaid / ```sequence / ```flow ` code blocks).
    pub diagrams: bool,
    /// Callouts (`> [!NOTE]` etc.).
    pub callouts: bool,
    /// Bare-URL/e-mail autolinks (Typora Markdown page switch).
    /// Defaults on, unlike the six extensions above: GFM
    /// autolinking was always on before the switch was wired.
    #[serde(default = "default_true")]
    pub autolink: bool,
    /// Strict Markdown (Typora Markdown page, D-09): on, a
    /// space is required after heading markers (`# Title`);
    /// off, `#Title` also parses as a heading. List markers
    /// require the space in both modes (R5 measured Typora:
    /// strict off, `-item` is still not a list). Default on.
    #[serde(default = "default_true")]
    pub strict: bool,
    /// Unicode punctuation (Typora Markdown page, D-09):
    /// R5 measured Typora with it on: fullwidth syntax
    /// punctuation (`＃`, `＊＊`, `－`, `＞`, `［］（）`…)
    /// still parses as literal text, so this switch does
    /// not rewrite syntax. Default off.
    #[serde(default)]
    pub unicode_punct: bool,
    /// Math section sub-switches (R7 D-23, Typora Markdown
    /// page below the fold): LaTeX \\(...\\) / \\[...\\]
    /// delimiters (on, as before) and ```math code blocks.
    /// Code-block math is on for new installs
    /// (`Extensions::all_enabled` / the app config default)
    /// but off in this parser-level default and in the serde
    /// fallback: it did not exist before R7, so an existing
    /// config omitting it must not flip ```math code blocks
    /// into formulas (R7 review P1-1, two-layer defaults).
    /// Physics macros and the legacy inline-math parser
    /// (allows `$ x $`) are off.
    #[serde(default = "default_true")]
    pub latex_delimiters: bool,
    #[serde(default)]
    pub code_block_math: bool,
    #[serde(default)]
    pub physics: bool,
    #[serde(default)]
    pub legacy_inline_math: bool,
}

fn default_true() -> bool {
    true
}

impl Default for Extensions {
    fn default() -> Self {
        Self {
            inline_math: false,
            subscript: false,
            superscript: false,
            highlight: false,
            diagrams: false,
            callouts: false,
            autolink: true,
            strict: true,
            unicode_punct: false,
            latex_delimiters: true,
            code_block_math: false,
            physics: false,
            legacy_inline_math: false,
        }
    }
}

impl Extensions {
    /// Every switch on. This is the new-install default the app
    /// layer uses (v18); the parser-level `Default` stays all-off
    /// so existing configs that omit the switches keep the
    /// behaviour they were written under.
    pub fn all_enabled() -> Self {
        Self {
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
        }
    }
}

/// Table column alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// An image reference inside an inline span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub alt: String,
    pub url: String,
    /// Display width in pixels from a `{width=300}` attribute after the
    /// image syntax (Typora-style resize); `None` means natural size.
    pub width: Option<u32>,
    /// Display height in pixels from `{height=200}` / `<img height>`.
    pub height: Option<u32>,
    /// Display width as a percentage from `{width=50%}` (of the
    /// containing column in HTML/PDF, of natural size in preview
    /// when no column width is known — see renderers).
    pub width_pct: Option<u16>,
    /// Display height as a percentage from `{height=50%}`.
    pub height_pct: Option<u16>,
    /// Image title (`![alt](url "title")` / `<img title=…>`).
    pub title: Option<String>,
    /// Display scale from HTML `<img style="zoom:50%">` (Typora's
    /// image-scaling spelling), as a percentage of natural size.
    pub zoom_pct: Option<u16>,
}

/// One run of inline content inside a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSpan {
    /// Rendered text (emoji shortcodes already expanded, unless `code`).
    /// For math spans this holds the TeX source (no `$` delimiters).
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    /// Inline code: render monospace, never expand emoji/links inside.
    pub code: bool,
    /// Inline `<kbd>...</kbd>`: exported as `<kbd>`, not `<code>`
    /// (`code` is also set so the preview keeps monospace styling).
    pub kbd: bool,
    /// Hard line break (`<br>`, trailing two spaces, or `\` at end
    /// of line): `text` is `"\n"` for preview/PDF, HTML export
    /// emits `<br>` and Pandoc a `LineBreak`. Soft breaks are plain
    /// `"\n"` spans without this flag.
    pub hard_break: bool,
    pub strike: bool,
    /// Underline `<u>...</u>` (Typora Ctrl+U writes this HTML form).
    pub underline: bool,
    /// Subscript `~...~` (switch on, incl. word-internal `H~2~O`).
    pub sub: bool,
    /// Superscript `^...^` (switch on, incl. word-internal `X^2^`).
    pub sup: bool,
    /// Highlight `==...==` (switch on).
    pub hl: bool,
    /// Inline math `$...$` / `\(...\)`: `text` is the TeX source.
    pub math: bool,
    /// Link destination, if this span is a link. Footnote references
    /// are structured spans too: `sup` set, `text` the reference
    /// number (assigned by `finalize_footnotes`), and `link` =
    /// `#fn-<label>` pointing at the definition.
    pub link: Option<String>,
    /// Link title (`[text](url "title")`, `[ref]` definition title,
    /// `<a title=…>`), if any. Kept beside `link` so HTML/Pandoc
    /// export and the preview tooltip can show it (v17: previously
    /// dropped at parse time, unlike image titles).
    pub link_title: Option<String>,
    /// Inline HTML text colour (`<span style="color:…">`, `<font
    /// color=…>`), as a validated CSS colour string.
    pub color: Option<String>,
    /// Inline HTML background colour (`background`/`background-color`).
    pub bg: Option<String>,
    /// Inline HTML font size as a percentage of the body size
    /// (`font-size: 150%` / `1.5em` / `24px` at a 16px base, or
    /// `<font size=5>`), clamped to 50..=400.
    pub size_pct: Option<u16>,
    /// Image, if this span is an image (text holds the alt text).
    pub image: Option<ImageRef>,
    /// Verbatim inline raw HTML for inert elements (`<script>…</script>`)
    /// that structured rendering drops. Only an unsanitised HTML/Pandoc
    /// export emits it; Preview/PDF/sanitised export ignore it.
    pub raw_html: Option<String>,
    /// `text` is the verbatim raw source of a subtree degraded at
    /// the nesting cap: render as-is and never reinterpret inline
    /// syntax inside it (a degraded `[^x]: …` definition line must
    /// not become a footnote reference, `\(` stays `\(`).
    pub raw_source: bool,
    /// Byte range of this span in the source document.
    pub source_start: usize,
    pub source_end: usize,
}

impl InlineSpan {
    pub fn plain(text: &str, source_start: usize, source_end: usize) -> Self {
        Self {
            text: text.to_string(),
            bold: false,
            italic: false,
            code: false,
            kbd: false,
            hard_break: false,
            strike: false,
            underline: false,
            sub: false,
            sup: false,
            hl: false,
            math: false,
            link: None,
            link_title: None,
            color: None,
            bg: None,
            size_pct: None,
            image: None,
            raw_html: None,
            raw_source: false,
            source_start,
            source_end,
        }
    }
}

/// Callout kind (`> [!NOTE]` etc.): the GitHub alert styles plus
/// the Obsidian callout types (aliases map onto these).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalloutKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
    Abstract,
    Info,
    Todo,
    Success,
    Question,
    Failure,
    Danger,
    Bug,
    Example,
    Quote,
}

impl CalloutKind {
    pub fn label(self) -> &'static str {
        match self {
            CalloutKind::Note => "Note",
            CalloutKind::Tip => "Tip",
            CalloutKind::Important => "Important",
            CalloutKind::Warning => "Warning",
            CalloutKind::Caution => "Caution",
            CalloutKind::Abstract => "Abstract",
            CalloutKind::Info => "Info",
            CalloutKind::Todo => "Todo",
            CalloutKind::Success => "Success",
            CalloutKind::Question => "Question",
            CalloutKind::Failure => "Failure",
            CalloutKind::Danger => "Danger",
            CalloutKind::Bug => "Bug",
            CalloutKind::Example => "Example",
            CalloutKind::Quote => "Quote",
        }
    }

    /// Accent colour (light theme) shared by HTML/PDF/GUI renderers.
    pub fn accent(self) -> &'static str {
        match self {
            CalloutKind::Note | CalloutKind::Info => "#0969da",
            CalloutKind::Tip | CalloutKind::Success => "#1a7f37",
            CalloutKind::Important | CalloutKind::Abstract | CalloutKind::Example => {
                "#8250df"
            }
            CalloutKind::Warning | CalloutKind::Question => "#9a6700",
            CalloutKind::Caution | CalloutKind::Failure | CalloutKind::Danger
            | CalloutKind::Bug => "#d1242f",
            CalloutKind::Todo => "#0550ae",
            CalloutKind::Quote => "#57606a",
        }
    }

    /// Parse a callout type name (case-insensitive), including
    /// Obsidian aliases (`summary`/`tldr`, `hint`, `check`/`done`,
    /// `help`/`faq`, `attention`, `fail`/`missing`, `error`,
    /// `cite`).
    pub fn from_name(name: &str) -> Option<CalloutKind> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "note" => CalloutKind::Note,
            "tip" | "hint" => CalloutKind::Tip,
            "important" => CalloutKind::Important,
            "warning" | "attention" => CalloutKind::Warning,
            "caution" => CalloutKind::Caution,
            "abstract" | "summary" | "tldr" => CalloutKind::Abstract,
            "info" => CalloutKind::Info,
            "todo" => CalloutKind::Todo,
            "success" | "check" | "done" => CalloutKind::Success,
            "question" | "help" | "faq" => CalloutKind::Question,
            "failure" | "fail" | "missing" => CalloutKind::Failure,
            "danger" | "error" => CalloutKind::Danger,
            "bug" => CalloutKind::Bug,
            "example" => CalloutKind::Example,
            "quote" | "cite" => CalloutKind::Quote,
            _ => return None,
        })
    }
}

/// Kind of a top-level block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockKind {
    Paragraph,
    Heading(u8),
    BlockQuote,
    List { ordered: bool, start: u64 },
    CodeBlock { lang: Option<String> },
    Table,
    Hr,
    FootnoteDef { label: String },
    /// YAML front matter (`---` ... `---` at the start of the document).
    Yaml,
    /// A `[toc]` paragraph: renders as a table of contents.
    Toc,
    /// Raw HTML block: shown as-is.
    Html,
    /// Display math block (`$$...$$` / `\[...\]` paragraph, math switch on).
    /// `source` keeps the full fence; `tex` is the inner TeX source.
    Math { tex: String },
    /// Diagram code block (```mermaid / ```sequence / ```flow, diagrams
    /// switch on). `source` keeps the fenced block; `lang` is the
    /// normalized language ("mermaid" | "sequence" | "flow").
    Diagram { lang: String },
    /// Callout (`> [!NOTE]` etc., callouts switch on). Children hold
    /// the inner blocks; rendering adds the coloured label bar.
    /// `title` is a custom title (`> [!WARNING] My Title`, Obsidian
    /// style; the same-line text is the title, body follows on the
    /// next lines). `fold` is `Some(true)` for `> [!TIP]-`
    /// (foldable, collapsed by default), `Some(false)` for
    /// `> [!TIP]+` (foldable, expanded), `None` when not foldable.
    Callout {
        kind: CalloutKind,
        title: Option<String>,
        fold: Option<bool>,
    },
    /// Definition list (`Term` / `: definition`). `items` holds one
    /// entry per term: `spans` is the term, `children` are the
    /// definition blocks (one child block per definition paragraph /
    /// nested block; several definitions of one term are several
    /// children groups flattened in order).
    DefinitionList,
}

/// YAML front matter keys OpenMD understands (Typora-compatible).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrontMatter {
    /// `typora-copy-images-to`: folder images are copied to on insert.
    pub copy_images_to: Option<String>,
    /// `typora-root-url`: base path for resolving relative image URLs.
    pub root_url: Option<String>,
    /// `title`: document title for native HTML/PDF export metadata.
    pub title: Option<String>,
    /// `author` / `authors`: document author(s) for export metadata
    /// (scalar, inline `[a, b]` list, or `- item` block list; multiple
    /// authors are joined with ", ").
    pub author: Option<String>,
    /// `lang` / `language`: BCP-47 language for HTML export `<html lang>`.
    pub lang: Option<String>,
    /// `date`: publication date string for export metadata
    /// (kept verbatim; YAML dates are not validated).
    pub date: Option<String>,
    /// `tags` / `keywords`: tag list (inline `[a, b]`, block list,
    /// or comma-separated scalar) for export metadata.
    pub tags: Vec<String>,
}

/// Parse the front-matter keys OpenMD cares about out of a YAML block's
/// source (lines between the `---` fences, `key: value` form; values may
/// be single/double quoted).
pub fn parse_front_matter(source: &str) -> FrontMatter {
    // YAML scalar decoding for the subset front matter uses:
    // double-quoted (with backslash escapes), single-quoted (`''`
    // is an escaped quote), and plain (a trailing ` #comment` is
    // stripped, as YAML requires).
    fn unquote(value: &str) -> String {
        let value = value.trim();
        if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            let inner = &value[1..value.len() - 1];
            let mut out = String::with_capacity(inner.len());
            let mut chars = inner.chars();
            while let Some(c) = chars.next() {
                if c != '\\' {
                    out.push(c);
                    continue;
                }
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('0') => out.push('\0'),
                    Some(other) => out.push(other),
                    None => out.push('\\'),
                }
            }
            out
        } else if value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'') {
            value[1..value.len() - 1].replace("''", "'")
        } else {
            let plain = match value.find(" #") {
                Some(i) => &value[..i],
                None => value,
            };
            plain.trim().to_string()
        }
    }
    // Block scalar header: `|`, `>`, with optional chomping /
    // indentation indicators (`|-`, `>+`, `|2`, …) and comment.
    fn block_scalar_style(value: &str) -> Option<char> {
        let v = value.trim();
        let style = v.chars().next()?;
        if style != '|' && style != '>' {
            return None;
        }
        let rest = v[style.len_utf8()..].trim();
        let rest = rest.split('#').next().unwrap_or("").trim();
        if rest.chars().all(|c| matches!(c, '+' | '-' | '0'..='9')) {
            Some(style)
        } else {
            None
        }
    }
    let lines: Vec<&str> = source.lines().collect();
    let mut fm = FrontMatter::default();
    // Duplicate keys: the first occurrence wins (later ones are a
    // YAML error; silently taking the last hid the real value).
    let mut seen: std::collections::HashSet<&'static str> = std::collections::HashSet::new();
    let mut i = 0usize;
    while i < lines.len() {
        let raw = lines[i];
        i += 1;
        let trimmed = raw.trim();
        if trimmed == "---" || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // Only top-level (unindented) keys are front matter. An
        // indented `title:` belongs to a nested mapping
        // (`metadata:` etc.) and must not be read as the document
        // title/author.
        if raw.starts_with(' ') || raw.starts_with('\t') {
            continue;
        }
        let Some((key, value)) = raw.split_once(':') else {
            continue;
        };
        let key = unquote(key.trim());
        let value = value.trim();
        let slot: Option<&'static str> = match key.as_str() {
            "typora-copy-images-to" => Some("copy"),
            "typora-root-url" => Some("root"),
            "title" => Some("title"),
            "author" | "authors" => Some("author"),
            "lang" | "language" => Some("lang"),
            "date" => Some("date"),
            "tags" | "keywords" => Some("tags"),
            _ => None,
        };
        // Consume a block scalar / block list body even for keys we
        // ignore or duplicates, so its indented lines are never
        // mistaken for top-level keys (they are skipped above
        // anyway, but a block list item at column 0 `- x` would
        // otherwise linger).
        let mut scalar: Option<String> = None;
        let mut list: Vec<String> = Vec::new();
        if let Some(style) = block_scalar_style(value) {
            let mut body: Vec<&str> = Vec::new();
            while i < lines.len() {
                let l = lines[i];
                if l.trim() == "---" {
                    break;
                }
                if l.trim().is_empty() || l.starts_with(' ') || l.starts_with('\t') {
                    body.push(l);
                    i += 1;
                } else {
                    break;
                }
            }
            while body.last().is_some_and(|l| l.trim().is_empty()) {
                body.pop();
            }
            let indent = body
                .iter()
                .filter(|l| !l.trim().is_empty())
                .map(|l| l.len() - l.trim_start().len())
                .min()
                .unwrap_or(0);
            let dedented: Vec<String> = body
                .iter()
                .map(|l| {
                    if l.len() >= indent {
                        l[indent..].trim_end().to_string()
                    } else {
                        String::new()
                    }
                })
                .collect();
            scalar = Some(if style == '|' {
                dedented.join("\n")
            } else {
                // Folded style: single newlines become spaces,
                // blank lines stay newlines.
                let mut out = String::new();
                for (n, l) in dedented.iter().enumerate() {
                    if n > 0 {
                        if l.is_empty() || dedented[n - 1].is_empty() {
                            out.push('\n');
                        } else {
                            out.push(' ');
                        }
                    }
                    out.push_str(l);
                }
                out
            });
        } else if value.is_empty() {
            // Possible `- item` block list (author). Items may be
            // indented or at column 0.
            while i < lines.len() {
                let l = lines[i].trim();
                if let Some(item) = l.strip_prefix("- ") {
                    let item = unquote(item);
                    if !item.is_empty() {
                        list.push(item);
                    }
                    i += 1;
                } else if l == "-" {
                    i += 1;
                } else {
                    break;
                }
            }
        }
        let Some(slot) = slot else { continue };
        if seen.contains(slot) {
            continue;
        }
        let text = scalar.unwrap_or_else(|| unquote(value));
        match slot {
            "copy" if !text.is_empty() => fm.copy_images_to = Some(text),
            "root" if !text.is_empty() => fm.root_url = Some(text),
            "title" if !text.trim().is_empty() => fm.title = Some(text.trim().to_string()),
            "author" => {
                if !list.is_empty() {
                    fm.author = Some(list.join(", "));
                } else if value.starts_with('[') && value.ends_with(']') {
                    let names: Vec<String> = value[1..value.len() - 1]
                        .split(',')
                        .map(unquote)
                        .filter(|n| !n.is_empty())
                        .collect();
                    if !names.is_empty() {
                        fm.author = Some(names.join(", "));
                    }
                } else if !text.trim().is_empty() {
                    fm.author = Some(text.trim().to_string());
                }
            }
            "lang" if !text.trim().is_empty() => fm.lang = Some(text.trim().to_string()),
            "date" if !text.trim().is_empty() => fm.date = Some(text.trim().to_string()),
            "tags" => {
                if !list.is_empty() {
                    fm.tags = list.clone();
                } else if value.starts_with('[') && value.ends_with(']') {
                    fm.tags = value[1..value.len() - 1]
                        .split(',')
                        .map(unquote)
                        .filter(|t| !t.is_empty())
                        .collect();
                } else if !text.trim().is_empty() {
                    fm.tags = text
                        .split(',')
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                        .collect();
                }
            }
            _ => {}
        }
        // Only a value that actually landed claims the key, so an
        // empty first occurrence does not block a real later one.
        let landed = match slot {
            "copy" => fm.copy_images_to.is_some(),
            "root" => fm.root_url.is_some(),
            "title" => fm.title.is_some(),
            "lang" => fm.lang.is_some(),
            "date" => fm.date.is_some(),
            "tags" => !fm.tags.is_empty(),
            _ => fm.author.is_some(),
        };
        if landed {
            seen.insert(slot);
        }
    }
    fm
}

/// Heading-anchor slug style. One implementation, two dialects:
/// the GitHub style is what HTML heading `id`s, `[toc]` links, the
/// app outline and in-document anchor jumps all resolve against,
/// so they cannot drift apart; the Pandoc style
/// (`auto_identifiers`) is what Pandoc export writes as explicit
/// heading ids, matching what Pandoc's own readers would assign.
/// The two genuinely differ (Pandoc keeps `_-.`, drops other
/// punctuation instead of hyphenating it, and strips leading
/// non-letters), so the style is a parameter, not a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlugStyle {
    Github,
    Pandoc,
}

/// Slug for a heading anchor in the given style.
///
/// GitHub style: lowercase, alphanumeric kept (CJK included),
/// everything else becomes `-`, runs of `-` collapse and edge `-`s
/// are trimmed; an all-punctuation heading slugs to `"heading"`.
///
/// Pandoc style: lowercase, alphanumerics and `_-.` kept, spaces
/// become `-`, everything else is dropped, leading non-letters are
/// stripped; an empty result slugs to `"section"`.
pub fn heading_slug_with_style(text: &str, style: SlugStyle) -> String {
    match style {
        SlugStyle::Github => {
            let mut slug = String::new();
            for c in text.to_lowercase().chars() {
                if c.is_alphanumeric() {
                    slug.push(c);
                } else if !slug.is_empty() && !slug.ends_with('-') {
                    slug.push('-');
                }
            }
            while slug.ends_with('-') {
                slug.pop();
            }
            if slug.is_empty() {
                slug.push_str("heading");
            }
            slug
        }
        SlugStyle::Pandoc => {
            let mut slug = String::new();
            for ch in text.chars() {
                if ch.is_alphanumeric() || ch == '_' || ch == '-' || ch == '.' {
                    slug.extend(ch.to_lowercase());
                } else if ch.is_whitespace() {
                    slug.push('-');
                }
            }
            let slug = slug.trim_start_matches(|c: char| !c.is_alphabetic());
            if slug.is_empty() {
                "section".to_string()
            } else {
                slug.to_string()
            }
        }
    }
}

/// GitHub-style heading slug; see [`heading_slug_with_style`].
/// This is the one slug the app outline/TOC jump and the HTML
/// exporter share.
pub fn heading_slug(text: &str) -> String {
    heading_slug_with_style(text, SlugStyle::Github)
}

/// Escape `&`, `<`, `>`, `"` and `'` for HTML text/attribute
/// contexts (`'` becomes `&#39;`). Shared by the HTML exporter
/// here and the app's exporters.
pub fn escape_html(text: &str) -> String {
    escape_markup(text, "&#39;")
}

/// Escape `&`, `<`, `>`, `"` and `'` for XML text/attribute
/// contexts (`'` becomes `&apos;`). The one shared implementation
/// for the SVG diagram exporter, MathML and Pandoc raw-OpenXML
/// runs.
pub fn escape_xml(text: &str) -> String {
    escape_markup(text, "&apos;")
}

fn escape_markup(text: &str, apos: &str) -> String {
    let mut out = String::with_capacity(text.len());
    escape_markup_into(text, apos, &mut out);
    out
}

/// Append `text` escaped to `out`. Run-based byte scan: the five
/// special bytes are ASCII and never occur inside a multi-byte
/// UTF-8 sequence, so plain runs (the bulk of CJK prose) copy as
/// one `push_str` instead of decode/encode per char.
fn escape_markup_into(text: &str, apos: &str, out: &mut String) {
    let bytes = text.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        // C0 controls (except tab/LF/CR) and DEL are invalid in
        // HTML/XML output and can smuggle terminal escapes into
        // exported files; drop them (v17). They are single bytes
        // and never occur inside a multi-byte UTF-8 sequence.
        if (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')) || b == 0x7f {
            if start < i {
                out.push_str(&text[start..i]);
            }
            start = i + 1;
            continue;
        }
        let replacement = match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => apos,
            _ => continue,
        };
        out.push_str(&text[start..i]);
        out.push_str(replacement);
        start = i + 1;
    }
    out.push_str(&text[start..]);
}

fn escape_html_into(text: &str, out: &mut String) {
    escape_markup_into(text, "&#39;", out);
}

/// Deduplicated anchors for `headings`, in order: the first heading
/// with a given slug keeps it bare, later duplicates get `-1`, `-2`,
/// … (GitHub style). HTML heading `id`s, `[toc]` links and PDF
/// internal destinations all use this one assignment so they agree.
pub fn heading_anchors(headings: &[HeadingInfo]) -> Vec<String> {
    // GitHub-slugger style: the counter is per base slug, but a
    // generated candidate that collides with an anchor already
    // taken by a *different* heading (Intro / Intro / "Intro 1"
    // would otherwise yield intro, intro-1, intro-1) keeps
    // bumping its own counter until it is unique.
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    headings
        .iter()
        .map(|h| {
            let base = heading_slug(&h.text);
            let n = counts.entry(base.clone()).or_insert(0);
            let mut anchor = if *n == 0 {
                base.clone()
            } else {
                format!("{base}-{n}")
            };
            while used.contains(&anchor) {
                *n += 1;
                anchor = format!("{base}-{n}");
            }
            *n += 1;
            used.insert(anchor.clone());
            anchor
        })
        .collect()
}

/// The literal content of a code/diagram block, with container
/// prefixes removed. A block nested in a blockquote/callout keeps the
/// `> ` markers in its raw `source` (it is a slice of the document),
/// and one nested in a list keeps its indentation; rendering that
/// source verbatim leaks `>` garble into HTML and PDF. This strips
/// the quote markers / common indent and the fence lines themselves
/// (backtick or tilde fences), returning just the code lines.
pub fn code_block_content(block: &Block) -> String {
    // Indented code blocks carry their exact dedented content from
    // the parser (see `Block::indented_code`); `source` cannot
    // reconstruct it reliably.
    if let Some(content) = &block.indented_code {
        return content.clone();
    }
    let raw_lines: Vec<&str> = block.source.lines().collect();
    // Does a line carry blockquote markers (`>`, `> >`, with optional
    // leading spaces)? Returns the line with one marker level removed.
    fn strip_quote_level(line: &str) -> Option<&str> {
        let t = line.trim_start_matches(' ');
        if line.len() - t.len() > 3 {
            return None;
        }
        let rest = t.strip_prefix('>')?;
        Some(rest.strip_prefix(' ').unwrap_or(rest))
    }
    fn quote_depth(line: &str) -> (usize, &str) {
        let mut depth = 0;
        let mut cur = line;
        while let Some(rest) = strip_quote_level(cur) {
            depth += 1;
            cur = rest;
        }
        (depth, cur)
    }
    let is_fence = |line: &str| {
        let t = line.trim_start();
        t.starts_with("```") || t.starts_with("~~~")
    };
    // The container prefix (quote depth + indent) is read off a fence
    // line. The block's source range starts *at* the opening fence,
    // after any `> `/indent prefix, while following lines keep theirs
    // — so the closing fence (when present) is the reliable witness;
    // the opening fence is the fallback for unclosed blocks.
    let prefix_of = |line: &str| -> (usize, usize) {
        let (depth, rest) = quote_depth(line);
        (depth, rest.len() - rest.trim_start_matches(' ').len())
    };
    let mut depth = 0usize;
    let mut indent = 0usize;
    let closing = raw_lines.last().copied().filter(|l| {
        raw_lines.len() > 1 && is_fence(quote_depth(l).1)
    });
    match closing {
        Some(line) => (depth, indent) = prefix_of(line),
        None => {
            if let Some(first) = raw_lines.first() {
                if is_fence(quote_depth(first).1) {
                    (depth, indent) = prefix_of(first);
                }
            }
        }
    }
    let mut lines: Vec<String> = raw_lines
        .iter()
        .map(|line| {
            let mut cur = *line;
            for _ in 0..depth {
                match strip_quote_level(cur) {
                    Some(rest) => cur = rest,
                    // The opening fence line and blank quote lines may
                    // omit the marker entirely.
                    None => break,
                }
            }
            cur.to_string()
        })
        .collect();
    // A lone fence-looking line with trailing words and no language
    // is indented-code content (or `<pre>` text), not an opening
    // fence: a real fence's info string would have set `lang`.
    let lone_fence_content = lines.len() == 1
        && matches!(&block.kind, BlockKind::CodeBlock { lang: None })
        && lines[0].trim_start().trim_start_matches(['`', '~']).trim().contains(char::is_whitespace);
    if !lone_fence_content && lines.first().is_some_and(|l| is_fence(l)) {
        lines.remove(0);
        if lines.last().is_some_and(|l| is_fence(l)) {
            lines.pop();
        }
    } else if depth == 0 && indent == 0 {
        // Indented code block: dedent by the common indent.
        indent = lines
            .iter()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.len() - l.trim_start_matches(' ').len())
            .min()
            .unwrap_or(0);
    }
    if indent > 0 {
        for line in lines.iter_mut() {
            let cut = line
                .char_indices()
                .take_while(|(i, c)| *i < indent && *c == ' ')
                .last()
                .map(|(i, _)| i + 1)
                .unwrap_or(0);
            line.drain(..cut);
        }
    }
    lines.join("\n")
}

/// One item of a list block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    /// `Some(true/false)` for task-list items, `None` otherwise.
    pub checked: Option<bool>,
    pub spans: Vec<InlineSpan>,
    /// Nested blocks (sub-lists, etc.) belonging to this item.
    pub children: Vec<Block>,
    pub source_start: usize,
    pub source_end: usize,
}

/// One top-level block. Only the fields relevant to `kind` are filled:
/// - Paragraph / Heading / BlockQuote / FootnoteDef: `spans` (BlockQuote
///   additionally keeps its inner blocks in `children`).
/// - List: `items`.
/// - CodeBlock / Yaml / Toc / Html / Hr: `source` only.
/// - Table: `rows` + `aligns`.
/// - Math: `source` (full fence) + `tex` in the kind.
/// - Diagram: `source` (fenced block) + `lang` in the kind.
/// - Callout: `children` (inner blocks), like BlockQuote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub kind: BlockKind,
    /// Byte range of the block in the source document.
    pub source_start: usize,
    pub source_end: usize,
    /// Raw source text of the block (without trailing blank lines).
    pub source: String,
    pub spans: Vec<InlineSpan>,
    pub children: Vec<Block>,
    pub items: Vec<ListItem>,
    /// Table rows: rows -> cells -> inline spans.
    pub rows: Vec<Vec<Vec<InlineSpan>>>,
    pub aligns: Vec<Align>,
    /// Block alignment from HTML (`<div align="center">`,
    /// `style="text-align:…"`) or a centred container; `None` is
    /// the default left alignment.
    pub align: Option<Align>,
    /// Loose list (CommonMark): item paragraphs keep their `<p>`
    /// wrapper in HTML export and `Para` in Pandoc export. Only
    /// meaningful for `BlockKind::List`.
    pub loose: bool,
    /// Exact literal content of an *indented* code block, as the
    /// parser dedented it. `source` alone cannot reconstruct it:
    /// the first line's range already starts past the container
    /// prefix + 4-space marker while later lines keep theirs, and
    /// indented text that looks like a fence (```` ``` ````) is
    /// content, not a fence. `None` for fenced blocks and blocks
    /// built by hand; `code_block_content` falls back to stripping
    /// `source` then.
    pub indented_code: Option<String>,
}

impl Block {
    pub fn new(kind: BlockKind, source_start: usize, source_end: usize, source: String) -> Self {
        Self {
            kind,
            source_start,
            source_end,
            source,
            spans: Vec::new(),
            children: Vec::new(),
            items: Vec::new(),
            rows: Vec::new(),
            aligns: Vec::new(),
            align: None,
            loose: false,
            indented_code: None,
        }
    }
}

/// A heading, for the outline sidebar and the TOC block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadingInfo {
    pub level: u8,
    pub text: String,
    pub source_start: usize,
}

/// A footnote definition, collected for the footnote list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Footnote {
    pub label: String,
    pub spans: Vec<InlineSpan>,
    pub source_start: usize,
}

/// One link reference definition (`[label]: dest "title"`), as
/// extracted by the parser's first pass. Kept on [`ParsedDoc`] so
/// the incremental parser can tell whether an edit changed any
/// definition without re-extracting them from the whole document
/// on every keystroke commit (v13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefDef {
    pub label: String,
    pub dest: String,
    pub title: Option<String>,
}

/// Parsed document: top-level blocks plus heading/footnote indexes.
#[derive(Debug, Clone, Default)]
pub struct ParsedDoc {
    pub blocks: Vec<Block>,
    pub headings: Vec<HeadingInfo>,
    pub footnotes: Vec<Footnote>,
    /// YAML front matter keys (`typora-copy-images-to`, `typora-root-url`).
    pub front_matter: FrontMatter,
    /// Link reference definitions in the document (first definition
    /// of a label wins, as in CommonMark), sorted by label.
    pub ref_defs: Vec<RefDef>,
}

impl ParsedDoc {
    /// Build the source map for this parse.
    pub fn source_map(&self) -> SourceMap {
        SourceMap {
            ranges: self
                .blocks
                .iter()
                .map(|b| (b.source_start, b.source_end))
                .collect(),
        }
    }
}

/// Bidirectional map between rendered blocks and source byte offsets.
#[derive(Debug, Clone, Default)]
pub struct SourceMap {
    /// `(source_start, source_end)` per block, in block order.
    pub ranges: Vec<(usize, usize)>,
}

impl SourceMap {
    /// Index of the block containing `byte_offset`, if any.
    pub fn block_index_at_offset(&self, byte_offset: usize) -> Option<usize> {
        self.ranges
            .iter()
            .position(|(s, e)| byte_offset >= *s && byte_offset < *e)
    }

    /// Source byte range of block `idx`.
    pub fn block_range(&self, idx: usize) -> Option<(usize, usize)> {
        self.ranges.get(idx).copied()
    }

    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Parser options
// ---------------------------------------------------------------------------

/// Map [`Extensions`] onto pulldown-cmark [`Options`].
///
/// Always on (GFM core, matching Typora defaults): tables, footnotes,
/// strikethrough, task lists, YAML-style metadata blocks.
///
/// Mapped when the matching switch is on: inline math (`ENABLE_MATH`),
/// subscript, superscript, callouts (`ENABLE_GFM`, which enables the
/// `> [!NOTE]` blockquote kinds).
///
/// No pulldown-cmark option exists for highlight (`==...==`) or diagrams,
/// so those stay literal text / plain fenced code blocks regardless of the
/// switch; the app layer interprets them from the block model instead.
fn parser_options(ext: &Extensions) -> Options {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_FOOTNOTES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_YAML_STYLE_METADATA_BLOCKS);
    opts.insert(Options::ENABLE_DEFINITION_LIST);
    if ext.inline_math {
        opts.insert(Options::ENABLE_MATH);
    }
    if ext.subscript {
        opts.insert(Options::ENABLE_SUBSCRIPT);
    }
    if ext.superscript {
        opts.insert(Options::ENABLE_SUPERSCRIPT);
    }
    if ext.callouts {
        opts.insert(Options::ENABLE_GFM);
    }
    opts
}

// ---------------------------------------------------------------------------
// Event cursor
// ---------------------------------------------------------------------------

/// Flat event stream from `Parser::into_offset_iter`, consumed by the
/// recursive block parser.
struct Cursor<'a> {
    events: Vec<(Event<'a>, Range<usize>)>,
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn peek(&self) -> Option<&(Event<'a>, Range<usize>)> {
        self.events.get(self.pos)
    }

    fn next(&mut self) -> Option<(Event<'a>, Range<usize>)> {
        // Move the event out instead of cloning it (a cloned
        // Link/Image tag allocates its destination string; this
        // runs once per event in the document). Consumed slots
        // are never revisited — `pos` only moves forward.
        let slot = self.events.get_mut(self.pos)?;
        self.pos += 1;
        Some(std::mem::replace(slot, (Event::HardBreak, 0..0)))
    }
}

/// Indexes filled while parsing (headings / footnotes live at any depth).
#[derive(Default)]
struct Accum {
    headings: Vec<HeadingInfo>,
    footnotes: Vec<Footnote>,
    front_matter: FrontMatter,
}

/// Maximum container nesting depth (mirrors the markdown-it `maxNesting`
/// idea Winc uses: prevents pathological `>` / list nesting from blowing
/// the stack). Content nested deeper is not dropped: the too-deep
/// subtree degrades to a single paragraph holding its raw source text
/// (see `parse_one_block`), so no text is silently lost.
const MAX_NESTING: usize = 100;

/// Compare two `TagEnd`s by variant only, ignoring payloads (e.g. the
/// `BlockQuoteKind` or heading level carried by the end tag).
fn end_matches(a: &TagEnd, b: &TagEnd) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

/// Trim trailing blank lines / line endings off a block's source range.
/// pulldown-cmark block ranges include the terminating newline(s); the
/// block `source` must not include them.

/// Parse a callout marker on the first line of a blockquote source:
/// `> [!TYPE]`, `> [!TYPE]-`, `> [!TYPE]+ Custom title`,
/// `>> [!note] title` (nested). Returns (kind, title, fold).
fn parse_callout_marker(
    source: &str,
) -> Option<(CalloutKind, Option<String>, Option<bool>)> {
    let first = source.lines().next()?.trim_start();
    // Strip exactly one blockquote marker: `>> [!NOTE]` is a
    // callout nested inside a quote, handled by the inner block.
    let rest = first.strip_prefix('>')?;
    if rest.trim_start().starts_with('>') {
        return None;
    }
    let rest = rest.trim_start().strip_prefix("[!")?;
    let close = rest.find(']')?;
    let kind = CalloutKind::from_name(&rest[..close])?;
    let mut tail = &rest[close + 1..];
    let mut fold = None;
    if let Some(r) = tail.strip_prefix('-') {
        fold = Some(true);
        tail = r;
    } else if let Some(r) = tail.strip_prefix('+') {
        fold = Some(false);
        tail = r;
    }
    let title = tail.trim();
    // A title must be separated from the marker (or fold sign) by
    // whitespace; `[!NOTE]foo` is not a callout title.
    if !title.is_empty() && !tail.starts_with(char::is_whitespace) {
        return None;
    }
    Some((
        kind,
        if title.is_empty() {
            None
        } else {
            Some(title.to_string())
        },
        fold,
    ))
}

/// Remove the `[!TYPE]...` marker line from the first child
/// paragraph of a blockquote that pulldown-cmark did not recognise
/// as a callout. Everything up to the first soft/hard break (the
/// marker plus any custom title) is dropped; a paragraph left
/// empty is removed.
fn strip_callout_marker_line(children: &mut Vec<Block>) {
    let Some(first) = children.first_mut() else {
        return;
    };
    if !matches!(first.kind, BlockKind::Paragraph) || first.spans.is_empty() {
        return;
    }
    // Spans may be merged across the soft break, so look for the
    // first newline inside span text, not just a lone "\n" span.
    let mut cut: Option<(usize, usize)> = None; // (span idx, byte idx after \n)
    for (i, span) in first.spans.iter().enumerate() {
        if let Some(nl) = span.text.find('\n') {
            cut = Some((i, nl + 1));
            break;
        }
    }
    match cut {
        Some((i, after)) => {
            let rest = first.spans[i].text[after..].trim_start().to_string();
            first.spans.drain(..i);
            if rest.is_empty() {
                first.spans.remove(0);
            } else {
                first.spans[0].text = rest;
            }
        }
        None => first.spans.clear(),
    }
    // Trim a leading break/space left behind.
    while first
        .spans
        .first()
        .is_some_and(|sp| sp.text.trim().is_empty())
    {
        first.spans.remove(0);
    }
    if first.spans.is_empty() {
        children.remove(0);
    }
}

fn trimmed_source(text: &str, range: &Range<usize>) -> (usize, usize, String) {
    let mut end = range.end;
    while end > range.start {
        let b = text.as_bytes()[end - 1];
        if b == b'\n' || b == b'\r' {
            end -= 1;
        } else {
            break;
        }
    }
    (range.start, end, text[range.start..end].to_string())
}

fn is_block_start(tag: &Tag) -> bool {
    matches!(
        tag,
        Tag::Paragraph
            | Tag::Heading { .. }
            | Tag::BlockQuote(_)
            | Tag::CodeBlock(_)
            | Tag::HtmlBlock
            | Tag::List(_)
            | Tag::FootnoteDefinition(_)
            | Tag::Table(_)
            | Tag::TableHead
            | Tag::TableRow
            | Tag::TableCell
            | Tag::MetadataBlock(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
    )
}

// ---------------------------------------------------------------------------
// Inline spans
// ---------------------------------------------------------------------------

/// Current inline style while collecting spans.
#[derive(Default, Clone)]
struct InlineStyle {
    bold: usize,
    italic: usize,
    strike: usize,
    underline: usize,
    sub: usize,
    sup: usize,
    /// Inline `<code>` nesting (Markdown code spans pass `code`
    /// explicitly; this covers the HTML form).
    code: usize,
    /// Inline `<kbd>` nesting.
    kbd: usize,
    /// Inline `<mark>` nesting.
    hl: usize,
    /// Stack of enclosing link destinations (innermost last);
    /// `None` entries are `<a>` tags whose href was missing or
    /// rejected (e.g. `javascript:`), so they shadow outer links
    /// without producing one themselves.
    links: Vec<Option<(String, Option<String>)>>,
    /// `<span style>` / `<font>` colour stacks (innermost last;
    /// `None` = that element set no colour).
    colors: Vec<Option<String>>,
    bgs: Vec<Option<String>>,
    sizes: Vec<Option<u16>>,
    /// Per-`<span>`/`<font>` style-counter flags (bold, italic,
    /// underline, strike) so the close tag can balance them, plus
    /// the colour/bg/size stack lengths before the element opened
    /// (only `Some` values are pushed, so closing truncates back).
    span_flags: Vec<(bool, bool, bool, bool, usize, usize, usize)>,
    /// Inline HTML elements opened beyond `MAX_HTML_DEPTH`: their
    /// opens were ignored (flattened), so their closes are ignored
    /// too instead of popping a real ancestor's style.
    html_overflow: usize,
}

/// Maximum HTML element nesting honoured structurally. Deeper
/// elements are flattened to their text/inline content instead of
/// recursing (a 5000-deep `<div>` nest used to overflow the stack)
/// or growing the style stacks without bound.
const MAX_HTML_DEPTH: usize = 64;

impl InlineStyle {
    /// Build a span from the current style stack.
    fn span(&self, text: String, code: bool, math: bool, start: usize, end: usize) -> InlineSpan {
        InlineSpan {
            text,
            bold: self.bold > 0,
            italic: self.italic > 0,
            code: code || self.code > 0 || self.kbd > 0,
            kbd: self.kbd > 0,
            hard_break: false,
            strike: self.strike > 0,
            underline: self.underline > 0,
            sub: self.sub > 0,
            sup: self.sup > 0,
            hl: self.hl > 0,
            math,
            link: self
                .links
                .last()
                .cloned()
                .flatten()
                .map(|(dest, _)| dest),
            link_title: self
                .links
                .last()
                .cloned()
                .flatten()
                .and_then(|(_, title)| title),
            color: self.colors.iter().rev().find_map(|c| c.clone()),
            bg: self.bgs.iter().rev().find_map(|c| c.clone()),
            size_pct: self.sizes.iter().rev().find_map(|s| *s),
            image: None,
            raw_html: None,
            raw_source: false,
            source_start: start,
            source_end: end,
        }
    }
}

/// One segment of raw inline text after extension scanning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegKind {
    Plain,
    Sub,
    Sup,
    Hl,
    Math,
}

/// Scan raw inline text for Typora extension syntax and split it into
/// segments: `~...~` (subscript), `^...^` (superscript), `==...==`
/// (highlight), `$...$` (inline math). Only the switches that are on in
/// `ext` are scanned. Unlike pulldown-cmark's delimiter rules, this also
/// matches word-internal forms (`H~2~O`, `X^2^`, `==高亮==`).
///
/// Returns `(byte_range_in_text, kind)` segments covering the whole text
/// in order. Delimiters without a closing partner stay literal text.
/// A `$...$` pair whose closing `$` is followed by a digit is rejected
/// (avoids `$5 and $10` becoming math).
fn split_extension_text(text: &str, ext: &Extensions) -> Vec<(std::ops::Range<usize>, SegKind)> {
    let b = text.as_bytes();
    let mut out: Vec<(std::ops::Range<usize>, SegKind)> = Vec::new();
    let mut seg_start = 0usize;
    let mut i = 0usize;
    // Byte length of the UTF-8 char starting at `i`.
    let char_len = |i: usize| -> usize {
        let c = b[i];
        if c < 0x80 {
            1
        } else if c >> 5 == 0b110 {
            2
        } else if c >> 4 == 0b1110 {
            3
        } else {
            4
        }
    };
    // Find the closing delimiter `close` after `from`; the content must be
    // non-empty and contain no newline (and no `close` byte inside).
    let find_close = |from: usize, close: u8| -> Option<usize> {
        let mut j = from;
        while j < b.len() {
            if b[j] == b'\n' {
                return None;
            }
            if b[j] == close {
                return Some(j);
            }
            j += char_len(j);
        }
        None
    };
    while i < b.len() {
        let c = b[i];
        // Highlight `==...==`.
        if ext.highlight && c == b'=' && i + 1 < b.len() && b[i + 1] == b'=' {
            // Find the next `==` pair after i+2 (content non-empty, no
            // newline); a lone `=` inside the content is fine.
            let mut j = i + 2;
            let mut close = None;
            while j + 1 < b.len() {
                if b[j] == b'\n' {
                    break;
                }
                if b[j] == b'=' && b[j + 1] == b'=' {
                    close = Some(j);
                    break;
                }
                j += char_len(j);
            }
            if let Some(close) = close {
                if close > i + 2 {
                    if seg_start < i {
                        out.push((seg_start..i, SegKind::Plain));
                    }
                    out.push((i + 2..close, SegKind::Hl));
                    i = close + 2;
                    seg_start = i;
                    continue;
                }
            }
            i += 2;
            continue;
        }
        // Inline math `$...$`.
        if ext.inline_math && c == b'$' {
            // Price glued to display math (`$10$$x$$`): the amount
            // stays literal; the `$$` is display handling's.
            if b.get(i + 1).is_some_and(|d| d.is_ascii_digit()) {
                let mut j = i + 1;
                while j < b.len() && (b[j].is_ascii_digit() || matches!(b[j], b'.' | b',')) {
                    j += 1;
                }
                while j > i + 1 && matches!(b[j - 1], b'.' | b',') {
                    j -= 1;
                }
                if b.get(j) == Some(&b'$') && b.get(j + 1) == Some(&b'$') {
                    i = j;
                    continue;
                }
            }
            // `$$` is display math: leave it for block-level handling.
            if i + 1 < b.len() && b[i + 1] == b'$' {
                i += 2;
                continue;
            }
            if let Some(close) = find_close(i + 1, b'$') {
                if close > i + 1 {
                    // Reject when the closing `$` is followed by a digit
                    // (`$5 and $10` is prices, not math).
                    let after = if close + 1 < b.len() {
                        b[close + 1]
                    } else {
                        0
                    };
                    if !after.is_ascii_digit() {
                        if seg_start < i {
                            out.push((seg_start..i, SegKind::Plain));
                        }
                        out.push((i + 1..close, SegKind::Math));
                        i = close + 1;
                        seg_start = i;
                        continue;
                    }
                }
            }
            i += 1;
            continue;
        }
        // Subscript `~...~` (single `~`; `~~` is strikethrough, handled
        // by pulldown-cmark before this text is seen).
        if ext.subscript && c == b'~' {
            if i + 1 < b.len() && b[i + 1] == b'~' {
                i += 2;
                continue;
            }
            if let Some(close) = find_close(i + 1, b'~') {
                if close > i + 1 {
                    if seg_start < i {
                        out.push((seg_start..i, SegKind::Plain));
                    }
                    out.push((i + 1..close, SegKind::Sub));
                    i = close + 1;
                    seg_start = i;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        // Superscript `^...^`.
        if ext.superscript && c == b'^' {
            if let Some(close) = find_close(i + 1, b'^') {
                if close > i + 1 {
                    if seg_start < i {
                        out.push((seg_start..i, SegKind::Plain));
                    }
                    out.push((i + 1..close, SegKind::Sup));
                    i = close + 1;
                    seg_start = i;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        i += char_len(i);
    }
    if seg_start < b.len() {
        out.push((seg_start..b.len(), SegKind::Plain));
    }
    out
}

/// Build the `![alt](dest)` Markdown for an inserted / pasted / dropped
/// image so it always parses back to the same alt and destination.
///
/// * Alt text: `\`, `[` and `]` are backslash-escaped (a file named
///   `a]b.png` used to terminate the alt early), newlines become spaces.
/// * Destination: written bare when it is a plain path/URL (the common
///   case stays byte-identical to before). When it contains spaces,
///   parentheses, angle brackets, quotes, backslashes or controls —
///   e.g. `my pic (1).png`, which as a bare destination does not parse
///   as an image at all — it is wrapped in `<...>` with `\`, `<`, `>`
///   escaped, per CommonMark. For local paths, `%`, `#` and `?` are
///   additionally percent-encoded inside the angle form so the
///   resolver's fragment/query stripping and percent-decoding round-trip
///   to the literal file name; remote (`http(s):`/`data:`) destinations
///   keep their `%`/`#`/`?` untouched (they are URL syntax there).
pub fn image_markdown(alt: &str, dest: &str) -> String {
    let mut alt_esc = String::with_capacity(alt.len());
    for c in alt.chars() {
        match c {
            '\\' | '[' | ']' => {
                alt_esc.push('\\');
                alt_esc.push(c);
            }
            '\n' | '\r' => alt_esc.push(' '),
            _ => alt_esc.push(c),
        }
    }
    let lower = dest.get(..8).unwrap_or(dest).to_ascii_lowercase();
    let remote = lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:");
    let needs_angle = dest.is_empty()
        || dest.chars().any(|c| {
            c <= ' '
                || matches!(c, '(' | ')' | '<' | '>' | '"' | '\\')
                || (!remote && matches!(c, '%' | '#' | '?'))
        });
    if !needs_angle {
        return format!("![{alt_esc}]({dest})");
    }
    let mut d = String::with_capacity(dest.len() + 2);
    d.push('<');
    for c in dest.chars() {
        match c {
            '\\' | '<' | '>' => {
                d.push('\\');
                d.push(c);
            }
            '%' | '#' | '?' if !remote => {
                d.push_str(&format!("%{:02X}", c as u32));
            }
            c if c <= ' ' && c != ' ' => {
                // Controls (incl. newlines in file names) cannot appear
                // literally in an angle destination; percent-encode so
                // the resolver decodes them back.
                let mut buf = [0u8; 4];
                for b in c.encode_utf8(&mut buf).bytes() {
                    d.push_str(&format!("%{b:02X}"));
                }
            }
            _ => d.push(c),
        }
    }
    d.push('>');
    format!("![{alt_esc}]({d})")
}


/// Find bare URLs / e-mail addresses in plain inline text (GFM
/// autolink extension): `http://…`, `https://…`, `ftp://…`, `www.…`
/// and `name@host.tld`. Returns `(byte_range_in_text, destination)`
/// pairs in order; `www.` destinations gain an `https://` prefix and
/// e-mails a `mailto:` prefix, while the rendered text stays as
/// written. Trailing sentence punctuation and unbalanced closing
/// brackets are not part of the link. Callers must not run this on
/// code spans or inside an explicit link's text.
pub fn find_autolinks(text: &str) -> Vec<(Range<usize>, String)> {
    let b = text.as_bytes();
    let mut out: Vec<(Range<usize>, String)> = Vec::new();
    // E-mail candidates need an '@' somewhere in the segment;
    // without one, skip the per-word e-mail scan entirely (the
    // common case in prose).
    let has_at = text.contains('@');
    let mut i = 0usize;
    while i < b.len() {
        // A candidate can only start with an ASCII alphanumeric or
        // one of `_ % + -` (e-mail local part / scheme / www.) at a
        // word boundary: not glued to a preceding alphanumeric /
        // `@` / `.` / `/` / `_` / `-` (so `xwww.a.com`,
        // `ahttp://x` and the tail of an address never re-match).
        // Byte scan: non-ASCII bytes can never start a candidate.
        let c = b[i];
        if !(c.is_ascii_alphanumeric() || matches!(c, b'_' | b'%' | b'+' | b'-')) {
            i += 1;
            continue;
        }
        if i > 0 {
            let prev = b[i - 1];
            let blocked = if prev < 0x80 {
                prev.is_ascii_alphanumeric()
                    || matches!(prev, b'@' | b'.' | b'/' | b'_' | b'-')
            } else {
                // Preceding char is non-ASCII: decode it (rare:
                // only at an ASCII word right after e.g. CJK text;
                // CJK chars are alphanumeric, so a candidate glued
                // to them does not start).
                let p = text[..i].chars().next_back().unwrap_or(' ');
                p.is_alphanumeric() || matches!(p, '@' | '.' | '/' | '_' | '-')
            };
            if blocked {
                i += 1;
                continue;
            }
        }
        let rest = &text[i..];
        // Only h/f/w can start a scheme or www.; compare
        // case-insensitively in place instead of allocating a
        // lowercased prefix for every such word.
        // Each scheme compares at its own length: `ftp://` is 6
        // bytes, `http://` 7, `https://` 8 (comparing `ftp://`
        // against a 7-byte slice can never match).
        let scheme_len = if matches!(c, b'h' | b'H')
            && rest.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        {
            Some(8)
        } else if matches!(c, b'h' | b'H')
            && rest.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        {
            Some(7)
        } else if matches!(c, b'f' | b'F')
            && rest.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("ftp://"))
        {
            Some(6)
        } else {
            None
        };
        if let Some(slen) = scheme_len {
            let end = scan_url_end(text, i);
            let host = &text[i + slen..end];
            let host = host.split(['/', '?', '#']).next().unwrap_or("");
            // Host name without a `:port` suffix, for the
            // localhost check (`ftp://localhost:21`); the dot
            // check below stays on the full host as before.
            let host_name = host.split(':').next().unwrap_or(host);
            // Bracketed IPv6 literal ([::1], [2001:db8::1]:8080)
            // has no dot but is a valid host.
            let ipv6 = host.starts_with('[')
                && host
                    .find(']')
                    .is_some_and(|close| {
                        let inner = &host[1..close];
                        inner.contains(':')
                            && inner
                                .chars()
                                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
                    });
            if host.contains('.')
                || host_name.eq_ignore_ascii_case("localhost")
                || ipv6
            {
                out.push((i..end, text[i..end].to_string()));
                i = end;
                continue;
            }
        } else if matches!(c, b'w' | b'W')
            && rest.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("www."))
        {
            let end = scan_url_end(text, i);
            let host = text[i..end].split(['/', '?', '#']).next().unwrap_or("");
            // www.<label>.<tld>: at least two dots in the host part.
            if host.matches('.').count() >= 2 && valid_host(host) {
                out.push((i..end, format!("https://{}", &text[i..end])));
                i = end;
                continue;
            }
        } else if has_at {
            if let Some(end) = scan_email_end(text, i) {
                out.push((i..end, format!("mailto:{}", &text[i..end])));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Host labels: alphanumerics, `-`, `.`; no empty label, TLD at least
/// two ASCII letters.
fn valid_host(host: &str) -> bool {
    let host = host.split(':').next().unwrap_or(host);
    let mut labels = host.split('.');
    let Some(tld) = host.rsplit('.').next() else {
        return false;
    };
    if tld.len() < 2 || !tld.bytes().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    labels.all(|l| {
        !l.is_empty()
            && l.bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    })
}

/// End of a bare URL starting at `start`: runs to whitespace or a
/// delimiter, then trims trailing sentence punctuation and closing
/// brackets that have no matching opener inside the URL.
fn scan_url_end(text: &str, start: usize) -> usize {
    let b = text.as_bytes();
    let mut end = start;
    while end < b.len() {
        let c = b[end];
        if c <= b' ' || matches!(c, b'<' | b'>' | b'"' | b'\'' | b'`' | b'|' | b'\\') {
            break;
        }
        // Stop before CJK punctuation / full-width brackets.
        if c >= 0x80 {
            let ch = text[end..].chars().next().unwrap_or(' ');
            if matches!(
                ch,
                '。' | '，' | '、' | '；' | '：' | '？' | '！' | '（' | '）' | '【' | '】'
                    | '《' | '》' | '“' | '”' | '‘' | '’'
            ) {
                break;
            }
            end += ch.len_utf8();
        } else {
            end += 1;
        }
    }
    loop {
        if end <= start {
            break;
        }
        let last = b[end - 1];
        if matches!(last, b'.' | b',' | b';' | b':' | b'!' | b'?' | b'*' | b'_' | b'~') {
            end -= 1;
            continue;
        }
        let opener = match last {
            b')' => Some(b'('),
            b']' => Some(b'['),
            b'}' => Some(b'{'),
            _ => None,
        };
        if let Some(open) = opener {
            let slice = &b[start..end];
            let opens = slice.iter().filter(|&&c| c == open).count();
            let closes = slice.iter().filter(|&&c| c == last).count();
            if closes > opens {
                end -= 1;
                continue;
            }
        }
        break;
    }
    end
}

/// If an e-mail address starts at `start`, return its end offset.
/// Local part: `A-Za-z0-9._%+-` (not starting/ending with a dot);
/// domain must be a valid host with a dot.
fn scan_email_end(text: &str, start: usize) -> Option<usize> {
    let b = text.as_bytes();
    let mut i = start;
    while i < b.len()
        && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'.' | b'_' | b'%' | b'+' | b'-'))
    {
        i += 1;
    }
    if i == start || i >= b.len() || b[i] != b'@' {
        return None;
    }
    let local = &text[start..i];
    if local.starts_with('.') || local.ends_with('.') || local.contains("..") {
        return None;
    }
    let domain_start = i + 1;
    let mut j = domain_start;
    while j < b.len() && (b[j].is_ascii_alphanumeric() || matches!(b[j], b'.' | b'-')) {
        j += 1;
    }
    // Trim trailing dots/hyphens that belong to the sentence.
    while j > domain_start && matches!(b[j - 1], b'.' | b'-') {
        j -= 1;
    }
    let domain = &text[domain_start..j];
    if !domain.contains('.') || !valid_host(domain) {
        return None;
    }
    Some(j)
}

/// Push a span, merging it into the previous one when the style is
/// identical (keeps e.g. `[TOC]` — emitted as three `Text` events — as a
/// single span, and joins text across soft breaks).
fn push_span(spans: &mut Vec<InlineSpan>, span: InlineSpan) {
    // Empty text spans carry nothing to render and are dropped — except
    // image spans, whose text is the alt text: `![](red.png)` has an
    // empty alt but must still produce a span, or the image vanishes
    // from the preview, HTML export and PDF alike. (An empty-text link
    // `[](url)` has no visible content either way and stays dropped;
    // a link wrapping an image keeps the image span, link style and
    // all, through this same exception.)
    if span.text.is_empty() && span.image.is_none() && span.raw_html.is_none() {
        return;
    }
    if let Some(last) = spans.last_mut() {
        if last.bold == span.bold
            && last.italic == span.italic
            && last.code == span.code
            && last.kbd == span.kbd
            && !last.hard_break
            && !span.hard_break
            && last.strike == span.strike
            && last.underline == span.underline
            && last.sub == span.sub
            && last.sup == span.sup
            && last.hl == span.hl
            && last.math == span.math
            && last.link == span.link
            && last.link_title == span.link_title
            && last.color == span.color
            && last.bg == span.bg
            && last.size_pct == span.size_pct
            // Footnote references never merge into a neighbour (two
            // adjacent refs would fuse into one number).
            && !last.link.as_deref().is_some_and(|l| l.starts_with("#fn-"))
            && last.image.is_none()
            && span.image.is_none()
            && last.raw_html.is_none()
            && span.raw_html.is_none()
            && last.raw_source == span.raw_source
        {
            last.text.push_str(&span.text);
            last.source_end = span.source_end;
            return;
        }
    }
    spans.push(span);
}

/// Collect inline spans until `End(end)`, or — when `stop_at_block_start`
/// is set — until a block-level `Start` tag or `End(end)` is peeked.
///
/// With `stop_at_block_start` the terminating event is left unconsumed so
/// the caller (tight list items, whose content is bare inline events) can
/// see `End(Item)` / the nested block start itself. Otherwise the
/// terminating `End(end)` is consumed.
///
/// While inside `![...](...)`, text events are accumulated as the image's
/// alt text and emitted as a single span on `End(Image)`.
fn collect_inline(
    cur: &mut Cursor,
    end: TagEnd,
    stop_at_block_start: bool,
    ext: &Extensions,
) -> Vec<InlineSpan> {
    let mut spans: Vec<InlineSpan> = Vec::new();
    let mut style = InlineStyle::default();
    // Image capture state: (url, title, alt text, alt start, alt end).
    let mut image: Option<(String, String, String, usize, usize)> = None;
    // Inert-content HTML (`<script>`, `<style>`, …): while set,
    // everything up to the matching close tag is swallowed so the
    // content is neither rendered nor executed. (name, depth)
    let mut skip_html: Option<(String, usize)> = None;

    loop {
        // Peek by reference and consume by move: cloning the
        // peeked event (then cloning again in next()) allocated
        // per event, twice for link/image tags.
        let Some((peeked, _)) = cur.peek() else { break };
        if matches!(peeked, Event::End(e) if end_matches(e, &end)) {
            if !stop_at_block_start {
                cur.next();
            }
            break;
        }
        if stop_at_block_start
            && skip_html.is_none()
            && matches!(peeked, Event::Start(tag) if is_block_start(tag))
        {
            break;
        }
        let (event, range) = cur.next().unwrap();
        match event {
            _ if skip_html.is_some() => {
                // Preserve the swallowed inert element verbatim for
                // an explicitly unsanitised export.
                let literal = match &event {
                    Event::Html(html) | Event::InlineHtml(html) => Some(html.to_string()),
                    Event::Text(text) | Event::Code(text) => Some(text.to_string()),
                    Event::SoftBreak | Event::HardBreak => Some("\n".to_string()),
                    _ => None,
                };
                if let Some(literal) = literal {
                    if let Some(last) = spans.last_mut() {
                        if let Some(raw) = &mut last.raw_html {
                            raw.push_str(&literal);
                            last.source_end = range.end;
                        }
                    }
                }
                if let Event::Html(html) | Event::InlineHtml(html) = &event {
                    if let Some(tag) = parse_html_tag(html) {
                        let (name, depth) = skip_html.as_mut().unwrap();
                        if tag.name == *name {
                            if tag.closing {
                                *depth -= 1;
                                if *depth == 0 {
                                    skip_html = None;
                                }
                            } else if !tag.self_closing {
                                *depth += 1;
                            }
                        }
                    }
                }
            }
            Event::End(e) => {
                match e {
                    TagEnd::Strong => style.bold = style.bold.saturating_sub(1),
                    TagEnd::Emphasis => style.italic = style.italic.saturating_sub(1),
                    TagEnd::Strikethrough => style.strike = style.strike.saturating_sub(1),
                    TagEnd::Subscript => style.sub = style.sub.saturating_sub(1),
                    TagEnd::Superscript => style.sup = style.sup.saturating_sub(1),
                    TagEnd::Link => {
                        style.links.pop();
                    }
                    TagEnd::Image => {
                        if let Some((url, title, alt, alt_start, alt_end)) = image.take() {
                            let rendered = emoji_replace(&alt);
                            let mut span =
                                style.span(rendered.clone(), false, false, alt_start, alt_end);
                            span.image = Some(ImageRef {
                                alt: rendered,
                                url,
                                width: None,
                                height: None,
                                width_pct: None,
                                height_pct: None,
                                title: (!title.is_empty()).then_some(title),
                                zoom_pct: None,
                            });
                            push_span(&mut spans, span);
                        }
                    }
                    _ => {}
                }
            }
            Event::Start(tag) => {
                match tag {
                    Tag::Strong => style.bold += 1,
                    Tag::Emphasis => style.italic += 1,
                    Tag::Strikethrough => style.strike += 1,
                    Tag::Subscript => style.sub += 1,
                    Tag::Superscript => style.sup += 1,
                    Tag::Link {
                        link_type,
                        dest_url,
                        title,
                        ..
                    } => {
                        // `<user@mail.com>` autolinks carry the bare
                        // address as destination; the href needs the
                        // `mailto:` scheme (CommonMark). An explicit
                        // `[text](user@mail.com)` is a relative link
                        // and stays as written.
                        let dest = dest_url.into_string();
                        let dest = if link_type == LinkType::Email
                            && !dest
                                .get(..7)
                                .is_some_and(|p| p.eq_ignore_ascii_case("mailto:"))
                        {
                            format!("mailto:{dest}")
                        } else {
                            dest
                        };
                        let title = title.into_string();
                        style.links.push(Some((
                            dest,
                            (!title.is_empty()).then_some(title),
                        )));
                    }
                    Tag::Image { dest_url, title, .. } => {
                        image = Some((
                            dest_url.into_string(),
                            title.into_string(),
                            String::new(),
                            range.start,
                            range.end,
                        ));
                    }
                    _ => {}
                }
            }
            Event::Text(text) => {
                // pulldown-cmark splits text runs at rejected delimiters
                // (e.g. the closing `^` of `X^2^` becomes its own Text
                // event), so an extension pattern can straddle two Text
                // events. Merge immediately following Text events whose
                // source ranges are contiguous and whose text is
                // byte-identical in length to its range (no entity
                // decoding), so the scanner sees the whole run and
                // segment source offsets stay exact.
                let mut end = range.end;
                let mut merged: Option<String> = None;
                if text.len() == end - range.start {
                    loop {
                        let contiguous = match cur.peek() {
                            Some((Event::Text(next), next_range))
                                if next_range.start == end
                                    && next.len() == next_range.end - next_range.start =>
                            {
                                Some(next_range.end)
                            }
                            _ => None,
                        };
                        let Some(next_end) = contiguous else { break };
                        let (Event::Text(next), _) = cur.next().unwrap() else {
                            unreachable!()
                        };
                        merged
                            .get_or_insert_with(|| text.as_ref().to_string())
                            .push_str(&next);
                        end = next_end;
                    }
                }
                let merged_range = range.start..end;
                // Move the text through when it is already owned
                // (merged run / entity-decoded), borrow otherwise:
                // the span allocation is then the only copy.
                let cow: Cow<str> = match merged {
                    Some(m) => Cow::Owned(m),
                    None => match text {
                        pulldown_cmark::CowStr::Borrowed(s) => Cow::Borrowed(s),
                        other => Cow::Owned(other.into_string()),
                    },
                };
                push_inline_text(
                    &mut spans,
                    &mut image,
                    &style,
                    cow,
                    &merged_range,
                    false,
                    ext,
                );
            }
            Event::Code(text) => {
                push_inline_text(
                    &mut spans,
                    &mut image,
                    &style,
                    Cow::Borrowed(text.as_ref()),
                    &range,
                    true,
                    ext,
                );
            }
            Event::InlineMath(text) => {
                // Inline math: the span text is the TeX source (no `$`).
                push_span(
                    &mut spans,
                    style.span(text.to_string(), false, true, range.start, range.end),
                );
            }
            Event::DisplayMath(text) => {
                // Mid-paragraph display math: render inline as math. A
                // whole-paragraph `$$...$$` is caught at block level and
                // becomes a Math block instead.
                push_span(
                    &mut spans,
                    style.span(text.to_string(), false, true, range.start, range.end),
                );
            }
            Event::FootnoteReference(label) => {
                // Structured reference: superscript number (the
                // label for now; `finalize_footnotes` renumbers by
                // first-reference order) linking to the definition.
                // pulldown-cmark only emits this when a definition
                // exists, so undefined `[^x]` stays literal text.
                // A definition nested past MAX_NESTING is not
                // registered, though; finalize downgrades such a
                // reference back to literal instead of leaving a
                // dead link.
                let mut span = style.span(
                    label.as_ref().to_string(),
                    false,
                    false,
                    range.start,
                    range.end,
                );
                span.sup = true;
                span.link = Some(format!("#fn-{}", label.as_ref()));
                push_span(&mut spans, span);
            }
            Event::SoftBreak | Event::HardBreak => {
                if image.is_none() {
                    let mut span =
                        style.span("\n".to_string(), false, false, range.start, range.end);
                    span.hard_break = matches!(event, Event::HardBreak);
                    push_span(&mut spans, span);
                }
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                // Inline HTML renders as its safe subset (b/i/u/
                // sub/sup/span style/a/img/br/…); script/style and
                // friends are inert — tag and content swallowed.
                // Inside an image alt, tags contribute nothing.
                if image.is_none() {
                    if let Some(tag) = parse_html_tag(&html) {
                        if is_inert_html_tag(&tag.name) && !tag.closing {
                            let mut raw_span =
                                style.span(String::new(), false, false, range.start, range.end);
                            raw_span.raw_html = Some(html.to_string());
                            push_span(&mut spans, raw_span);
                        }
                        apply_inline_html_tag(
                            &tag,
                            &mut style,
                            &mut spans,
                            &mut skip_html,
                            range.start,
                            range.end,
                        );
                    }
                }
            }
            Event::TaskListMarker(_) | Event::Rule => {
                // Only meaningful at item level; ignore inside inline runs.
            }
        }
    }

    // Merge a `{width=300}` attribute following an image into the image
    // span (Typora-style resize); the attribute text is not rendered.
    merge_image_width(&mut spans);
    spans
}

/// One parsed `{width=… height=…}` image attribute block.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub struct ImageSizeAttr {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub width_pct: Option<u16>,
    pub height_pct: Option<u16>,
}

/// Parse a `{width=300}` / `{width=50%}` / `{width=300 height=200}` /
/// `{height="200px"}` attribute block (Pandoc/Typora spelling, keys in
/// any order, extra keys ignored). `None` when the block carries no
/// recognised size key, so ordinary `{…}` text stays literal.
pub fn parse_image_size_attr(text: &str) -> Option<ImageSizeAttr> {
    let inner = text.trim().strip_prefix('{')?.strip_suffix('}')?;
    let mut out = ImageSizeAttr::default();
    let mut found = false;
    for part in inner.split(|c: char| c.is_whitespace() || c == ',') {
        let Some((key, value)) = part.split_once('=') else { continue };
        let value = value.trim().trim_matches(['"', '\'']);
        // Clamp like the GUI resize handles (40..=1200 px,
        // percentages capped at 100%): an unclamped
        // `{width=99999999999}` saturated to u32::MAX in HTML/PDF
        // export, and `{width=500%}` blew up page layout.
        let (px, pct) = if let Some(p) = value.strip_suffix('%') {
            (None, p.trim().parse::<f32>().ok()
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| v.round().clamp(1.0, 100.0) as u16))
        } else {
            (value.trim_end_matches("px").trim().parse::<f32>().ok()
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| v.round().clamp(40.0, 1200.0) as u32), None)
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "width" if px.is_some() || pct.is_some() => { out.width = px; out.width_pct = pct; found = true; }
            "height" if px.is_some() || pct.is_some() => { out.height = px; out.height_pct = pct; found = true; }
            _ => {}
        }
    }
    found.then_some(out)
}

/// If a plain span right after an image span starts with a
/// `{width=…}`/`{height=…}` attribute, fold it into the image span
/// and drop (or trim) the attribute text. The following span may
/// carry the link of a linked image (`[![a](x){width=50%}](url)` is
/// not valid Markdown, but `[![](x)](url){width=…}`-style trailing
/// attrs and link-styled neighbours must not block the merge).
fn merge_image_width(spans: &mut Vec<InlineSpan>) {
    let mut i = 0;
    while i + 1 < spans.len() {
        if spans[i].image.is_some() {
            let next = spans[i + 1].clone();
            if !next.code && next.image.is_none() {
                let text = next.text.as_str();
                let trimmed = text.trim_start();
                if trimmed.starts_with('{') {
                    if let Some(close) = trimmed.find('}') {
                        let attr = &trimmed[..=close];
                        if let Some(size) = parse_image_size_attr(attr) {
                            if let Some(img) = &mut spans[i].image {
                                if size.width.is_some() { img.width = size.width; img.width_pct = None; }
                                if size.width_pct.is_some() { img.width_pct = size.width_pct; img.width = None; }
                                if size.height.is_some() { img.height = size.height; img.height_pct = None; }
                                if size.height_pct.is_some() { img.height_pct = size.height_pct; img.height = None; }
                            }
                            let attr_len = text.len() - trimmed.len() + close + 1;
                            if attr_len >= text.len() {
                                spans.remove(i + 1);
                            } else {
                                spans[i + 1].text = text[attr_len..].to_string();
                                spans[i + 1].source_start += attr_len;
                            }
                            continue;
                        }
                    }
                }
            }
        }
        i += 1;
    }
}

/// Feed one text/code run into `spans` (or into the pending image alt
/// text when an image is being captured). Emoji shortcodes are expanded
/// for plain text only, never for code.
fn push_inline_text(
    spans: &mut Vec<InlineSpan>,
    image: &mut Option<(String, String, String, usize, usize)>,
    style: &InlineStyle,
    text: Cow<str>,
    range: &Range<usize>,
    is_code: bool,
    ext: &Extensions,
) {
    if let Some((_, _, alt, alt_start, alt_end)) = image.as_mut() {
        if alt.is_empty() {
            *alt_start = range.start;
        }
        alt.push_str(&text);
        *alt_end = range.end;
        return;
    }
    if is_code {
        push_span(
            spans,
            style.span(text.into_owned(), true, false, range.start, range.end),
        );
        return;
    }
    // Plain text: split on Typora extension syntax first (word-internal
    // forms included), then expand emoji per segment. Math segments keep
    // the raw TeX source; emoji is not expanded inside them.
    let any_ext = ext.subscript || ext.superscript || ext.highlight || ext.inline_math;
    if !any_ext {
        push_plain_with_autolinks(spans, style, text, range.start, ext.autolink);
        return;
    }
    let segments = split_extension_text(&text, ext);
    // Whole run is one plain segment: move the owned text through
    // instead of copying the slice.
    if segments.len() == 1
        && matches!(segments[0].1, SegKind::Plain)
        && segments[0].0.start == 0
        && segments[0].0.end == text.len()
    {
        push_plain_with_autolinks(spans, style, text, range.start, ext.autolink);
        return;
    }
    for (seg_range, kind) in segments {
        let raw = &text[seg_range.clone()];
        let start = range.start + seg_range.start;
        let end = range.start + seg_range.end;
        match kind {
            SegKind::Plain => {
                push_plain_with_autolinks(spans, style, Cow::Borrowed(raw), start, ext.autolink);
            }
            SegKind::Sub => {
                let mut span = style.span(emoji_replace(raw), false, false, start, end);
                span.sub = true;
                push_span(spans, span);
            }
            SegKind::Sup => {
                let mut span = style.span(emoji_replace(raw), false, false, start, end);
                span.sup = true;
                push_span(spans, span);
            }
            SegKind::Hl => {
                let mut span = style.span(emoji_replace(raw), false, false, start, end);
                span.hl = true;
                push_span(spans, span);
            }
            SegKind::Math => {
                push_span(spans, style.span(raw.to_string(), false, true, start, end));
            }
        }
    }
}


/// Push one plain-text segment, splitting out bare URLs / e-mails as
/// link spans (GFM autolink). Inside an explicit link's text the
/// segment is pushed whole — nested links are not a thing. Emoji
/// shortcodes expand in the non-link pieces only.
fn push_plain_with_autolinks(
    spans: &mut Vec<InlineSpan>,
    style: &InlineStyle,
    text: Cow<str>,
    source_start: usize,
    autolink: bool,
) {
    if !autolink || !style.links.is_empty() {
        let end = source_start + text.len();
        push_span(
            spans,
            style.span(emoji_replace_cow(text), false, false, source_start, end),
        );
        return;
    }
    let links = find_autolinks(&text);
    if links.is_empty() {
        let end = source_start + text.len();
        push_span(
            spans,
            style.span(emoji_replace_cow(text), false, false, source_start, end),
        );
        return;
    }
    let text: &str = &text;
    let mut cursor = 0usize;
    for (range, dest) in links {
        if range.start > cursor {
            push_span(
                spans,
                style.span(
                    emoji_replace(&text[cursor..range.start]),
                    false,
                    false,
                    source_start + cursor,
                    source_start + range.start,
                ),
            );
        }
        let mut span = style.span(
            text[range.clone()].to_string(),
            false,
            false,
            source_start + range.start,
            source_start + range.end,
        );
        span.link = Some(dest);
        push_span(spans, span);
        cursor = range.end;
    }
    if cursor < text.len() {
        push_span(
            spans,
            style.span(
                emoji_replace(&text[cursor..]),
                false,
                false,
                source_start + cursor,
                source_start + text.len(),
            ),
        );
    }
}

// ---------------------------------------------------------------------------
// Raw HTML (safe subset)
// ---------------------------------------------------------------------------
//
// Preview renders the common, inert subset of raw HTML instead of
// showing the markup as grey code text: div/p/span style/img/br/
// sub/sup/u/a/table/lists/headings/… (Typora renders these too).
// Anything active — script/style/iframe/object/svg/math/form
// controls, event-handler attributes, `javascript:` URLs — is
// dropped or neutralised: it is never executed, and script/style
// content is not shown either. HTML export keeps emitting the raw
// block source (browsers render it); this subset only feeds the
// block model the Preview (and PDF span text) draws from.

/// One parsed HTML tag: `<span style="color:red">`, `</div>`, `<br/>`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HtmlTag {
    /// Lower-cased tag name (`!--` for comments, `!doctype`, …).
    name: String,
    closing: bool,
    self_closing: bool,
    /// Lower-cased attribute names, entity-decoded values.
    attrs: Vec<(String, String)>,
}

impl HtmlTag {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Parse a single tag's source (`<…>`). Returns `None` when the
/// text is not a tag at all (`a < b`, `<3`).
fn parse_html_tag(src: &str) -> Option<HtmlTag> {
    let s = src.trim();
    let inner = s.strip_prefix('<')?.strip_suffix('>')?;
    if let Some(rest) = inner.strip_prefix("!--") {
        let _ = rest;
        return Some(HtmlTag {
            name: "!--".to_string(),
            closing: false,
            self_closing: true,
            attrs: Vec::new(),
        });
    }
    let (closing, inner) = match inner.strip_prefix('/') {
        Some(rest) => (true, rest),
        None => (false, inner),
    };
    let inner = inner.trim_start();
    // Tag name: letter followed by alphanumerics / `-` / `:`.
    let name_len = inner
        .char_indices()
        .take_while(|(i, c)| {
            if *i == 0 {
                c.is_ascii_alphabetic() || *c == '!'
            } else {
                c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | '_')
            }
        })
        .map(|(i, c)| i + c.len_utf8())
        .last()
        .unwrap_or(0);
    if name_len == 0 {
        return None;
    }
    let name = inner[..name_len].to_ascii_lowercase();
    let rest = &inner[name_len..];
    let self_closing = rest.trim_end().ends_with('/');
    // Attributes: name, name=value (quoted or bare). Event-handler
    // attributes (onclick=…) are parsed but never used anywhere.
    let mut attrs = Vec::new();
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == start {
            i += 1;
            continue;
        }
        let attr_name = rest[start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let vstart = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                value = rest[vstart..i].to_string();
                i = (i + 1).min(bytes.len());
            } else {
                let vstart = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                value = rest[vstart..i].to_string();
            }
        }
        attrs.push((attr_name, decode_entities(&value)));
    }
    Some(HtmlTag {
        name,
        closing,
        self_closing,
        attrs,
    })
}

/// Decode the common HTML entities (`&amp; &lt; &gt; &quot; &apos;
/// &nbsp;` and numeric `&#123;` / `&#x1F600;`). Unknown entities
/// stay literal.
fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let Some(semi) = tail.find(';').filter(|&s| s <= 12) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let entity = &tail[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            "copy" => Some('©'),
            "reg" => Some('®'),
            "hellip" => Some('…'),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "lsquo" => Some('\u{2018}'),
            "rsquo" => Some('\u{2019}'),
            "ldquo" => Some('\u{201c}'),
            "rdquo" => Some('\u{201d}'),
            _ => {
                let num = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                    .map(|h| u32::from_str_radix(h, 16))
                    .or_else(|| entity.strip_prefix('#').map(|d| d.parse::<u32>()));
                num.and_then(|r| r.ok()).and_then(char::from_u32)
            }
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// URL allow-list for HTML links/images: http(s), mailto/tel,
/// fragments and relative paths pass; `javascript:`, `vbscript:`,
/// `data:text/html` and friends are rejected. `data:image/…` is
/// allowed for images only.
pub(crate) fn sanitize_html_url(url: &str, is_image: bool) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    // Browsers ignore embedded tabs/newlines in schemes
    // (`java\tscript:`); check the compacted form. Any other C0
    // control (e.g. `&#1;javascript:` — browsers strip leading C0
    // controls before scheme parsing) or DEL rejects the URL
    // outright: no legitimate link carries them.
    let compact: String = url
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    if compact.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
        return None;
    }
    let lower = compact.to_ascii_lowercase();
    if let Some(colon) = lower.find(':') {
        let scheme = &lower[..colon];
        let scheme_like = !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        // A colon after a `/`, `?` or `#` is path syntax, not a scheme.
        let path_first = lower
            .find(['/', '?', '#'])
            .is_some_and(|p| p < colon);
        if scheme_like && !path_first {
            let ok = matches!(scheme, "http" | "https" | "ftp" | "mailto" | "tel")
                || (is_image && lower.starts_with("data:image/"));
            if !ok {
                return None;
            }
        }
    }
    Some(compact)
}

/// Link-destination variant of [`sanitize_html_url`]: an empty
/// destination is a real link (`[empty]()` → `<a href="">`), not a
/// rejected URL, so it passes through as `""`.
pub(crate) fn sanitize_link_url(url: &str, sanitize: bool) -> Option<String> {
    if url.is_empty() {
        Some(String::new())
    } else if sanitize {
        sanitize_html_url(url, false)
    } else {
        Some(url.to_string())
    }
}

/// Is this a CSS colour we are willing to carry into the model?
/// `#rgb`/`#rrggbb`(+alpha), `rgb()/rgba()`, and plain colour
/// keywords. Anything with `url(`, `expression(` etc. is rejected
/// by construction (it matches none of the shapes).
pub(crate) fn valid_css_color(value: &str) -> Option<String> {
    let v = value.trim().to_ascii_lowercase();
    if let Some(hex) = v.strip_prefix('#') {
        if matches!(hex.len(), 3 | 4 | 6 | 8) && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(v);
        }
        return None;
    }
    if (v.starts_with("rgb(") || v.starts_with("rgba(")) && v.ends_with(')') {
        let inner = &v[v.find('(').unwrap() + 1..v.len() - 1];
        if inner
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '%' | '/' | ' '))
        {
            return Some(v);
        }
        return None;
    }
    if !v.is_empty() && v.chars().all(|c| c.is_ascii_alphabetic()) {
        return Some(v);
    }
    None
}

/// `font-size` value → percentage of body size. Percentages and
/// em/rem scale directly; px/pt resolve against a 16px base;
/// keywords map to the usual browser steps.
fn font_size_pct(value: &str) -> Option<u16> {
    let v = value.trim().to_ascii_lowercase();
    let pct = match v.as_str() {
        "xx-small" => 60.0,
        "x-small" => 75.0,
        "small" => 89.0,
        "medium" => 100.0,
        "large" => 120.0,
        "x-large" => 150.0,
        "xx-large" => 200.0,
        "smaller" => 83.0,
        "larger" => 120.0,
        _ => {
            let (num, unit) = v.split_at(
                v.find(|c: char| !(c.is_ascii_digit() || c == '.'))
                    .unwrap_or(v.len()),
            );
            let n: f32 = num.parse().ok()?;
            match unit.trim() {
                "%" => n,
                "em" | "rem" => n * 100.0,
                "px" => n / 16.0 * 100.0,
                "pt" => n * 96.0 / 72.0 / 16.0 * 100.0,
                "" => n / 16.0 * 100.0,
                _ => return None,
            }
        }
    };
    Some((pct.round() as i32).clamp(50, 400) as u16)
}

/// The rendering-relevant declarations of a `style="…"` attribute.
#[derive(Default, Clone)]
struct HtmlStyleDecl {
    color: Option<String>,
    bg: Option<String>,
    size_pct: Option<u16>,
    align: Option<Align>,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    /// `zoom: 50%` / `zoom: 0.5` (Typora image scaling).
    zoom_pct: Option<u16>,
    /// `width: 300px` / `width: 50%`.
    width_px: Option<u32>,
    width_pct: Option<u16>,
    height_px: Option<u32>,
    height_pct: Option<u16>,
}

fn parse_style_attr(style: &str) -> HtmlStyleDecl {
    let mut out = HtmlStyleDecl::default();
    for decl in style.split(';') {
        let Some((prop, value)) = decl.split_once(':') else {
            continue;
        };
        let prop = prop.trim().to_ascii_lowercase();
        let value = value.trim().trim_end_matches("!important").trim();
        match prop.as_str() {
            "color" => out.color = valid_css_color(value),
            "background" | "background-color" => {
                // `background: red url(…)` — take a leading colour
                // token if there is one, ignore the rest.
                out.bg = valid_css_color(value)
                    .or_else(|| value.split_whitespace().find_map(valid_css_color));
            }
            "font-size" => out.size_pct = font_size_pct(value),
            "text-align" => {
                out.align = match value.to_ascii_lowercase().as_str() {
                    "center" => Some(Align::Center),
                    "right" | "end" => Some(Align::Right),
                    "left" | "start" | "justify" => Some(Align::Left),
                    _ => None,
                }
            }
            "font-weight" => {
                let v = value.to_ascii_lowercase();
                out.bold = matches!(v.as_str(), "bold" | "bolder")
                    || v.parse::<u32>().is_ok_and(|w| w >= 600);
            }
            "font-style" => {
                out.italic = matches!(
                    value.to_ascii_lowercase().as_str(),
                    "italic" | "oblique"
                );
            }
            "text-decoration" | "text-decoration-line" => {
                let v = value.to_ascii_lowercase();
                out.underline = v.contains("underline");
                out.strike = v.contains("line-through");
            }
            "zoom" => {
                let v = value.trim();
                out.zoom_pct = if let Some(p) = v.strip_suffix('%') {
                    p.trim().parse::<f32>().ok()
                } else {
                    v.parse::<f32>().ok().map(|f| f * 100.0)
                }
                .map(|p| (p.round() as i32).clamp(5, 400) as u16);
            }
            "width" | "height" => {
                let v = value.trim().to_ascii_lowercase();
                let (px, pct) = if let Some(p) = v.strip_suffix('%') {
                    (None, p.trim().parse::<f32>().ok()
                        .filter(|f| f.is_finite() && *f > 0.0)
                        .map(|f| f.round().clamp(1.0, 100.0) as u16))
                } else {
                    (v.strip_suffix("px").unwrap_or(&v).trim().parse::<f32>().ok()
                        .filter(|f| f.is_finite() && *f > 0.0)
                        .map(|f| f.round().clamp(40.0, 1200.0) as u32), None)
                };
                if prop == "width" { out.width_px = px; out.width_pct = pct; }
                else { out.height_px = px; out.height_pct = pct; }
            }
            _ => {}
        }
    }
    out
}

/// Style declarations carried by a tag: its `style` attribute plus
/// the presentational attributes (`color`, `bgcolor`, `align`,
/// `<font size>`).
fn tag_style(tag: &HtmlTag) -> HtmlStyleDecl {
    let mut decl = tag.attr("style").map(parse_style_attr).unwrap_or_default();
    if decl.color.is_none() {
        decl.color = tag.attr("color").and_then(valid_css_color);
    }
    if decl.bg.is_none() {
        decl.bg = tag.attr("bgcolor").and_then(valid_css_color);
    }
    if decl.align.is_none() {
        decl.align = match tag.attr("align").map(|a| a.to_ascii_lowercase()).as_deref() {
            Some("center") | Some("middle") => Some(Align::Center),
            Some("right") => Some(Align::Right),
            Some("left") => Some(Align::Left),
            _ => None,
        };
    }
    if decl.size_pct.is_none() && tag.name == "font" {
        // Legacy <font size=1..7> (3 = body size), ±n relative.
        if let Some(size) = tag.attr("size") {
            let size = size.trim();
            let n: Option<i32> = if let Some(rel) = size.strip_prefix(['+', '-']) {
                rel.parse::<i32>()
                    .ok()
                    .map(|r| 3 + if size.starts_with('-') { -r } else { r })
            } else {
                size.parse().ok()
            };
            decl.size_pct = n.map(|n| match n.clamp(1, 7) {
                1 => 63,
                2 => 83,
                3 => 100,
                4 => 120,
                5 => 150,
                6 => 200,
                _ => 300,
            });
        }
    }
    decl
}

/// Tags whose content is inert and must not render at all.
fn is_inert_html_tag(name: &str) -> bool {
    matches!(
        name,
        "script"
            | "style"
            | "iframe"
            | "object"
            | "noscript"
            | "template"
            | "svg"
            | "math"
            | "head"
            | "title"
            | "textarea"
            | "select"
            | "video"
            | "audio"
            | "canvas"
            | "map"
    )
}

/// Void elements (never have a close tag / content).
fn is_void_html_tag(name: &str) -> bool {
    matches!(
        name,
        "br" | "hr" | "img" | "input" | "meta" | "link" | "col" | "wbr" | "source" | "track"
            | "area" | "base" | "embed" | "param"
    )
}

/// Build the image span for an `<img>` tag, or `None` when the src
/// is missing/rejected (caller falls back to the alt text).
fn html_img_span(
    tag: &HtmlTag,
    style: &InlineStyle,
    start: usize,
    end: usize,
) -> Option<InlineSpan> {
    let src = sanitize_html_url(tag.attr("src")?, true)?;
    let alt = tag.attr("alt").unwrap_or("").to_string();
    let decl = tag_style(tag);
    let dim = |name: &str| -> (Option<u32>, Option<u16>) {
        match tag.attr(name) {
            Some(v) => {
                let v = v.trim();
                if let Some(p) = v.strip_suffix('%') {
                    (None, p.trim().parse::<f32>().ok()
                        .filter(|f| f.is_finite() && *f > 0.0)
                        .map(|f| f.round().clamp(1.0, 100.0) as u16))
                } else {
                    (v.trim_end_matches("px").trim().parse::<f32>().ok()
                        .filter(|f| f.is_finite() && *f > 0.0)
                        .map(|f| f.round().clamp(40.0, 1200.0) as u32), None)
                }
            }
            None => (None, None),
        }
    };
    let (width, width_pct) = dim("width");
    let (height, height_pct) = dim("height");
    let mut span = style.span(alt.clone(), false, false, start, end);
    span.image = Some(ImageRef {
        alt,
        url: src,
        width: width.or(decl.width_px),
        height: height.or(decl.height_px),
        width_pct: width_pct.or(decl.width_pct),
        height_pct: height_pct.or(decl.height_pct),
        title: tag.attr("title").filter(|t| !t.is_empty()).map(|t| t.to_string()),
        zoom_pct: decl.zoom_pct,
    });
    Some(span)
}

/// Apply one inline HTML tag to the style stack / span list.
/// `skip` is set when an inert element opens (its content is then
/// swallowed by the caller until the matching close).
fn apply_inline_html_tag(
    tag: &HtmlTag,
    style: &mut InlineStyle,
    spans: &mut Vec<InlineSpan>,
    skip: &mut Option<(String, usize)>,
    start: usize,
    end: usize,
) {
    let name = tag.name.as_str();
    // Depth cap for the stack-carrying inline elements: beyond it
    // opens/closes are flattened away (content still renders).
    if matches!(name, "a" | "span" | "font" | "small" | "big") {
        if tag.closing && style.html_overflow > 0 {
            style.html_overflow -= 1;
            return;
        }
        if !tag.closing
            && !tag.self_closing
            && style.links.len() + style.span_flags.len() + style.sizes.len()
                >= MAX_HTML_DEPTH * 2
        {
            style.html_overflow += 1;
            return;
        }
    }
    if is_inert_html_tag(name) {
        if !tag.closing && !tag.self_closing {
            *skip = Some((name.to_string(), 1));
        }
        return;
    }
    // Counter helper: open increments, close decrements (clamped).
    fn bump(counter: &mut usize, closing: bool) {
        if closing {
            *counter = counter.saturating_sub(1);
        } else {
            *counter += 1;
        }
    }
    match name {
        "b" | "strong" => bump(&mut style.bold, tag.closing),
        "i" | "em" | "cite" | "dfn" | "var" => bump(&mut style.italic, tag.closing),
        "s" | "del" | "strike" => bump(&mut style.strike, tag.closing),
        "u" | "ins" => bump(&mut style.underline, tag.closing),
        "sub" => bump(&mut style.sub, tag.closing),
        "sup" => bump(&mut style.sup, tag.closing),
        "code" | "samp" | "tt" => bump(&mut style.code, tag.closing),
        "kbd" => bump(&mut style.kbd, tag.closing),
        "mark" => bump(&mut style.hl, tag.closing),
        "small" => {
            if tag.closing {
                style.sizes.pop();
            } else {
                style.sizes.push(Some(83));
            }
        }
        "big" => {
            if tag.closing {
                style.sizes.pop();
            } else {
                style.sizes.push(Some(120));
            }
        }
        "a" => {
            if tag.closing {
                style.links.pop();
            } else {
                let href = tag
                    .attr("href")
                    .and_then(|h| sanitize_link_url(h, true))
                    .map(|h| {
                        (
                            h,
                            tag.attr("title")
                                .filter(|t| !t.is_empty())
                                .map(|t| t.to_string()),
                        )
                    });
                style.links.push(href);
            }
        }
        "span" | "font" => {
            if tag.closing {
                if let Some((b, i, u, st, nc, nb, ns)) = style.span_flags.pop() {
                    style.colors.truncate(nc);
                    style.bgs.truncate(nb);
                    style.sizes.truncate(ns);
                    if b {
                        style.bold = style.bold.saturating_sub(1);
                    }
                    if i {
                        style.italic = style.italic.saturating_sub(1);
                    }
                    if u {
                        style.underline = style.underline.saturating_sub(1);
                    }
                    if st {
                        style.strike = style.strike.saturating_sub(1);
                    }
                }
            } else {
                let decl = tag_style(tag);
                style.span_flags.push((
                    decl.bold,
                    decl.italic,
                    decl.underline,
                    decl.strike,
                    style.colors.len(),
                    style.bgs.len(),
                    style.sizes.len(),
                ));
                // Only `Some` values enter the stacks: a nest of
                // unstyled spans must not grow them (or make every
                // span() lookup scan past thousands of `None`s).
                if let Some(c) = decl.color {
                    style.colors.push(Some(c));
                }
                if let Some(b) = decl.bg {
                    style.bgs.push(Some(b));
                }
                if let Some(z) = decl.size_pct {
                    style.sizes.push(Some(z));
                }
                if decl.bold {
                    style.bold += 1;
                }
                if decl.italic {
                    style.italic += 1;
                }
                if decl.underline {
                    style.underline += 1;
                }
                if decl.strike {
                    style.strike += 1;
                }
            }
        }
        "br" => {
            if !tag.closing {
                let mut span = style.span("\n".to_string(), false, false, start, end);
                span.hard_break = true;
                push_span(spans, span);
            }
        }
        "wbr" => {}
        "img" => {
            if !tag.closing {
                match html_img_span(tag, style, start, end) {
                    Some(span) => push_span(spans, span),
                    None => {
                        let alt = tag.attr("alt").unwrap_or("");
                        if !alt.is_empty() {
                            push_span(
                                spans,
                                style.span(alt.to_string(), false, false, start, end),
                            );
                        }
                    }
                }
            }
        }
        "input" => {
            if !tag.closing
                && tag
                    .attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("checkbox"))
            {
                let mark = if tag.attr("checked").is_some() {
                    "☑ "
                } else {
                    "☐ "
                };
                push_span(spans, style.span(mark.to_string(), false, false, start, end));
            }
        }
        // Block-level tags inside a paragraph: a line break is the
        // closest inline rendering.
        "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" | "tr" | "blockquote"
        | "pre" | "table" | "ul" | "ol" | "section" | "article" | "header" | "footer"
        | "nav" | "aside" | "figure" | "figcaption" | "hr" | "center" | "details"
        | "summary" => {
            push_span(spans, style.span("\n".to_string(), false, false, start, end));
        }
        // Everything else (unknown/custom tags, form/button/label,
        // abbr/q/time/…): transparent — content renders as text.
        _ => {}
    }
}


/// One token of an HTML block's source.
enum HtmlTok {
    Text(String, usize, usize),
    Tag(HtmlTag, usize, usize),
}

/// Tokenize HTML source (offsets are absolute: `base` + local).
/// Comments and doctypes become inert tags; a `<` that does not
/// start a tag stays text.
fn tokenize_html(source: &str, base: usize) -> Vec<HtmlTok> {
    let bytes = source.as_bytes();
    let mut toks = Vec::new();
    let mut i = 0;
    let mut text_start = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            // Comment: <!-- ... -->
            if source[i..].starts_with("<!--") {
                if let Some(close) = source[i + 4..].find("-->") {
                    if text_start < i {
                        toks.push(HtmlTok::Text(
                            source[text_start..i].to_string(),
                            base + text_start,
                            base + i,
                        ));
                    }
                    let end = i + 4 + close + 3;
                    toks.push(HtmlTok::Tag(
                        HtmlTag {
                            name: "!--".to_string(),
                            closing: false,
                            self_closing: true,
                            attrs: Vec::new(),
                        },
                        base + i,
                        base + end,
                    ));
                    i = end;
                    text_start = i;
                    continue;
                }
            }
            // Tag: scan to the closing `>`, honouring quotes.
            let mut j = i + 1;
            let mut quote = 0u8;
            while j < bytes.len() {
                let c = bytes[j];
                if quote != 0 {
                    if c == quote {
                        quote = 0;
                    }
                } else if c == b'"' || c == b'\'' {
                    quote = c;
                } else if c == b'>' {
                    break;
                }
                j += 1;
            }
            if j < bytes.len() {
                if let Some(tag) = parse_html_tag(&source[i..=j]) {
                    if text_start < i {
                        toks.push(HtmlTok::Text(
                            source[text_start..i].to_string(),
                            base + text_start,
                            base + i,
                        ));
                    }
                    toks.push(HtmlTok::Tag(tag, base + i, base + j + 1));
                    i = j + 1;
                    text_start = i;
                    continue;
                }
            }
        }
        i += 1;
    }
    if text_start < bytes.len() {
        toks.push(HtmlTok::Text(
            source[text_start..].to_string(),
            base + text_start,
            base + bytes.len(),
        ));
    }
    toks
}


/// Filter a `style="…"` attribute for raw-HTML export: layout /
/// typography declarations with validated values survive; anything
/// that can load or execute (`url(`, `expression(`, bindings,
/// escapes) is dropped declaration by declaration.
fn sanitize_style_attr(style: &str) -> Option<String> {
    fn length_token(tok: &str) -> bool {
        if matches!(tok, "auto" | "0" | "inherit" | "initial" | "unset") {
            return true;
        }
        let split = tok
            .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
            .unwrap_or(tok.len());
        let (num, unit) = tok.split_at(split);
        num.parse::<f32>().is_ok()
            && matches!(
                unit,
                "px" | "em" | "rem" | "%" | "pt" | "pc" | "vh" | "vw" | "vmin" | "vmax"
                    | "ch" | "ex" | "cm" | "mm" | "in"
            )
    }
    fn keyword_tokens(value: &str) -> bool {
        !value.is_empty()
            && value
                .split_whitespace()
                .all(|t| t.chars().all(|c| c.is_ascii_alphabetic() || c == '-'))
    }
    let mut kept: Vec<String> = Vec::new();
    for decl in style.split(';') {
        let Some((prop, value)) = decl.split_once(':') else {
            continue;
        };
        let prop = prop.trim().to_ascii_lowercase();
        let value = value.trim().trim_end_matches("!important").trim();
        let lower = value.to_ascii_lowercase();
        if value.is_empty()
            || lower.contains("url(")
            || lower.contains("expression(")
            || lower.contains("javascript:")
            || lower.contains("vbscript:")
            || lower.contains("behavior")
            || lower.contains("-moz-binding")
            || lower.contains("/*")
            || value.contains(['\\', '<', '>', '@'])
            || value.chars().any(|c| (c as u32) < 0x20)
        {
            continue;
        }
        let ok_value: Option<String> = match prop.as_str() {
            "color" | "background-color" | "border-color" | "outline-color" => {
                valid_css_color(value)
            }
            "background" => valid_css_color(value)
                .or_else(|| value.split_whitespace().find_map(valid_css_color))
                .filter(|_| value.split_whitespace().count() == 1),
            "font-size" => font_size_pct(value).map(|p| format!("{p}%")),
            "text-align" | "vertical-align" | "float" | "clear" | "display"
            | "white-space" | "overflow" | "overflow-x" | "overflow-y"
            | "list-style-type" | "font-style" | "text-transform" | "visibility"
            | "box-sizing" | "word-break" | "overflow-wrap"
            | "border-collapse" | "table-layout" | "caption-side" => {
                keyword_tokens(&lower).then(|| lower.clone())
            }
            "font-weight" => (matches!(
                lower.as_str(),
                "normal" | "bold" | "bolder" | "lighter"
            ) || lower
                .parse::<u32>()
                .is_ok_and(|w| (100..=900).contains(&w)))
            .then(|| lower.clone()),
            "text-decoration" | "text-decoration-line" => {
                keyword_tokens(&lower).then(|| lower.clone())
            }
            "font-family" => value
                .chars()
                .all(|c| {
                    c.is_alphanumeric() || matches!(c, ' ' | ',' | '-' | '_' | '\'' | '"')
                })
                .then(|| value.to_string()),
            "line-height" | "opacity" | "zoom" => {
                let v = lower.trim_end_matches('%');
                v.parse::<f32>()
                    .is_ok()
                    .then(|| lower.clone())
                    .or_else(|| length_token(&lower).then(|| lower.clone()))
            }
            "width" | "height" | "max-width" | "max-height" | "min-width"
            | "min-height" | "margin" | "margin-top" | "margin-bottom"
            | "margin-left" | "margin-right" | "padding" | "padding-top"
            | "padding-bottom" | "padding-left" | "padding-right" | "text-indent"
            | "letter-spacing" | "word-spacing" | "border-radius"
            | "gap" => value
                .split_whitespace()
                .all(length_token)
                .then(|| lower.clone()),
            "border" | "border-top" | "border-bottom" | "border-left"
            | "border-right" | "outline" => value
                .split_whitespace()
                .all(|t| {
                    length_token(t)
                        || keyword_tokens(&t.to_ascii_lowercase())
                        || valid_css_color(t).is_some()
                })
                .then(|| lower.clone()),
            _ => None,
        };
        if let Some(v) = ok_value {
            kept.push(format!("{prop}: {v}"));
        }
    }
    if kept.is_empty() {
        None
    } else {
        Some(kept.join("; "))
    }
}

/// Sanitise a raw HTML block for export. The preview already
/// renders only a safe subset; export must not re-emit the raw
/// source verbatim (a `<script>` / `onclick=` / `srcdoc=` in the
/// document would execute in whoever opens the exported file).
/// Allow-list based: known inert/layout tags and attributes are
/// rebuilt with escaped values, dangerous elements drop with
/// their content, unknown tags are transparent (text kept), and
/// URL attributes go through `sanitize_html_url`. Legitimate
/// raw HTML (styled divs, tables, details, images, links) is
/// preserved.
pub(crate) fn sanitize_raw_html(source: &str) -> String {
    const ALLOWED: &[&str] = &[
        "a", "abbr", "article", "aside", "b", "blockquote", "br", "caption", "center",
        "cite", "code", "col", "colgroup", "dd", "del", "details", "div", "dl", "dt",
        "em", "figcaption", "figure", "font", "footer", "h1", "h2", "h3", "h4", "h5",
        "h6", "header", "hr", "i", "img", "ins", "kbd", "li", "main", "mark", "nav",
        "ol", "p", "pre", "q", "s", "section", "small", "span", "strong", "sub",
        "summary", "sup", "table", "tbody", "td", "tfoot", "th", "thead", "time", "tr",
        "u", "ul", "wbr",
    ];
    /// Elements dropped together with their content.
    const DROP_SUBTREE: &[&str] = &[
        "script", "style", "iframe", "object", "embed", "svg", "math", "template",
        "noscript", "head", "title", "frame", "frameset", "applet", "audio", "video",
        "canvas", "map", "select", "textarea", "link", "meta", "base", "source",
        "track", "area", "param",
    ];
    fn numeric(value: &str) -> bool {
        !value.is_empty() && value.chars().all(|c| c.is_ascii_digit())
    }
    fn dimension(value: &str) -> bool {
        let v = value.trim().trim_end_matches("px");
        numeric(v) || v.strip_suffix('%').is_some_and(numeric)
    }
    let mut out = String::with_capacity(source.len());
    let mut skip: Vec<String> = Vec::new();
    for tok in tokenize_html(source, 0) {
        match tok {
            HtmlTok::Text(text, ..) => {
                if skip.is_empty() {
                    out.push_str(&escape_html(&decode_entities(&text)));
                }
            }
            HtmlTok::Tag(tag, ..) => {
                let name = tag.name.as_str();
                if !skip.is_empty() {
                    if tag.closing {
                        if let Some(pos) = skip.iter().rposition(|n| n == name) {
                            skip.truncate(pos);
                        }
                    } else if !tag.self_closing
                        && !is_void_html_tag(name)
                        && DROP_SUBTREE.contains(&name)
                    {
                        skip.push(name.to_string());
                    }
                    continue;
                }
                if DROP_SUBTREE.contains(&name) {
                    if !tag.closing && !tag.self_closing && !is_void_html_tag(name) {
                        skip.push(name.to_string());
                    }
                    continue;
                }
                // Checkbox inputs (task lists in raw HTML) survive
                // in a fixed safe form; every other input drops.
                if name == "input" {
                    if !tag.closing
                        && tag
                            .attr("type")
                            .is_some_and(|t| t.eq_ignore_ascii_case("checkbox"))
                    {
                        out.push_str("<input type=\"checkbox\" disabled");
                        if tag.attr("checked").is_some() {
                            out.push_str(" checked");
                        }
                        out.push('>');
                    }
                    continue;
                }
                if !ALLOWED.contains(&name) {
                    // Unknown / form / button / label / custom
                    // tags: transparent, content still renders.
                    continue;
                }
                if tag.closing {
                    if !is_void_html_tag(name) {
                        out.push_str(&format!("</{name}>"));
                    }
                    continue;
                }
                out.push('<');
                out.push_str(name);
                let mut target_blank = false;
                for (attr, value) in &tag.attrs {
                    let kept: Option<String> = match attr.as_str() {
                        "class" | "id" | "title" | "lang" | "dir" => {
                            Some(value.clone())
                        }
                        "align" => matches!(
                            value.to_ascii_lowercase().as_str(),
                            "left" | "right" | "center" | "justify" | "middle"
                        )
                        .then(|| value.to_ascii_lowercase()),
                        "style" => sanitize_style_attr(value),
                        "href" if name == "a" => sanitize_html_url(value, false),
                        "cite" if matches!(name, "blockquote" | "q" | "del" | "ins") => {
                            sanitize_html_url(value, false)
                        }
                        "target" if name == "a" => {
                            let v = value.to_ascii_lowercase();
                            target_blank = v == "_blank";
                            matches!(v.as_str(), "_blank" | "_self" | "_parent" | "_top")
                                .then_some(v)
                        }
                        "src" if name == "img" => sanitize_html_url(value, true),
                        "alt" if name == "img" => Some(value.clone()),
                        "loading" if name == "img" => {
                            matches!(value.as_str(), "lazy" | "eager")
                                .then(|| value.clone())
                        }
                        "width" | "height"
                            if matches!(name, "img" | "table" | "td" | "th" | "col") =>
                        {
                            dimension(value).then(|| value.trim().to_string())
                        }
                        "colspan" | "rowspan" | "span"
                            if matches!(name, "td" | "th" | "col" | "colgroup") =>
                        {
                            numeric(value.trim()).then(|| value.trim().to_string())
                        }
                        "start" if name == "ol" => {
                            value.trim().parse::<i64>().ok().map(|n| n.to_string())
                        }
                        "value" if name == "li" => {
                            value.trim().parse::<i64>().ok().map(|n| n.to_string())
                        }
                        "type" if name == "ol" => {
                            matches!(value.as_str(), "1" | "a" | "A" | "i" | "I")
                                .then(|| value.clone())
                        }
                        "type" if name == "ul" => {
                            matches!(value.as_str(), "disc" | "circle" | "square")
                                .then(|| value.clone())
                        }
                        "open" if name == "details" => Some(String::new()),
                        "datetime" if name == "time" => Some(value.clone()),
                        "color" if name == "font" => valid_css_color(value),
                        "bgcolor" => valid_css_color(value),
                        _ => None,
                    };
                    if let Some(v) = kept {
                        if v.is_empty() && attr == "open" {
                            out.push_str(" open");
                        } else {
                            out.push_str(&format!(" {attr}=\"{}\"", escape_html(&v)));
                        }
                    }
                }
                if target_blank {
                    out.push_str(" rel=\"noopener noreferrer\"");
                }
                out.push('>');
                if tag.self_closing && !is_void_html_tag(name) {
                    out.push_str(&format!("</{name}>"));
                }
            }
        }
    }
    out
}

/// Inherited rendering context while walking an HTML block.
#[derive(Clone, Default)]
struct HtmlCtx {
    style: InlineStyle,
    align: Option<Align>,
}

struct HtmlBlockParser {
    toks: Vec<HtmlTok>,
    pos: usize,
}

/// Collapse HTML whitespace runs to single spaces (nbsp kept).
fn collapse_html_ws(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_space = false;
    for c in text.chars() {
        if matches!(c, ' ' | '\t' | '\r' | '\n' | '\x0c') {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(c);
            last_space = false;
        }
    }
    out
}

/// Trim edge whitespace off a span list (paragraph edges).
fn trim_spans(spans: &mut Vec<InlineSpan>) {
    while let Some(first) = spans.first_mut() {
        if first.image.is_some() {
            break;
        }
        let trimmed = first.text.trim_start_matches([' ', '\n']).to_string();
        if trimmed.is_empty() {
            spans.remove(0);
        } else {
            first.text = trimmed;
            break;
        }
    }
    while let Some(last) = spans.last_mut() {
        if last.image.is_some() {
            break;
        }
        let trimmed = last.text.trim_end_matches([' ', '\n']).to_string();
        if trimmed.is_empty() {
            spans.pop();
        } else {
            last.text = trimmed;
            break;
        }
    }
}

impl HtmlBlockParser {
    /// Skip an inert element's subtree (pos is just past its open
    /// tag). Nested same-name elements are depth-counted.
    fn skip_subtree(&mut self, name: &str) {
        let mut depth = 1usize;
        while self.pos < self.toks.len() {
            if let HtmlTok::Tag(tag, ..) = &self.toks[self.pos] {
                if tag.name == name {
                    if tag.closing {
                        depth -= 1;
                        if depth == 0 {
                            self.pos += 1;
                            return;
                        }
                    } else if !tag.self_closing && !is_void_html_tag(name) {
                        depth += 1;
                    }
                }
            }
            self.pos += 1;
        }
    }

    /// Consume the subtree of an element opened just before `pos`
    /// *iteratively*, flattening it to paragraphs of its text /
    /// inline content. Used past `MAX_HTML_DEPTH`, where recursing
    /// per element would overflow the stack on a pathological nest
    /// (5000 `<div>`s). Same-name nesting is depth-counted; an
    /// ancestor's close tag in `stop` ends the flattening without
    /// being consumed, so malformed crossings stay contained.
    fn flatten_subtree(&mut self, name: &str, ctx: &HtmlCtx, stop: &[&str]) -> Vec<Block> {
        let mut blocks: Vec<Block> = Vec::new();
        let mut style = ctx.style.clone();
        let mut pending: Vec<InlineSpan> = Vec::new();
        let mut pending_start = 0usize;
        let mut pending_end = 0usize;
        macro_rules! flush {
            () => {
                if !pending.is_empty() {
                    let mut spans = std::mem::take(&mut pending);
                    trim_spans(&mut spans);
                    if !spans.is_empty() {
                        let mut b = Block::new(
                            BlockKind::Paragraph,
                            pending_start,
                            pending_end,
                            String::new(),
                        );
                        b.spans = spans;
                        b.align = ctx.align;
                        blocks.push(b);
                    }
                }
            };
        }
        let mut depth = 1usize;
        while self.pos < self.toks.len() {
            match &self.toks[self.pos] {
                HtmlTok::Text(text, start, end) => {
                    let (text, start, end) = (text.clone(), *start, *end);
                    self.pos += 1;
                    let rendered = collapse_html_ws(&decode_entities(&text));
                    if rendered.trim().is_empty() && pending.is_empty() {
                        continue;
                    }
                    if pending.is_empty() {
                        pending_start = start;
                    }
                    pending_end = end;
                    push_span(
                        &mut pending,
                        style.span(emoji_replace(&rendered), false, false, start, end),
                    );
                }
                HtmlTok::Tag(tag, start, end) => {
                    let (tag, start, end) = (tag.clone(), *start, *end);
                    let tname = tag.name.as_str();
                    if tag.closing && depth == 1 && tname != name && stop.contains(&tname) {
                        break;
                    }
                    self.pos += 1;
                    if tname == name {
                        if tag.closing {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        } else if !tag.self_closing && !is_void_html_tag(name) {
                            depth += 1;
                        }
                        continue;
                    }
                    if is_inert_html_tag(tname) {
                        if !tag.closing && !tag.self_closing {
                            self.skip_subtree(tname);
                        }
                        continue;
                    }
                    match tname {
                        "!--" | "!doctype" | "meta" | "link" | "base" => {}
                        "hr" => flush!(),
                        "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li"
                        | "tr" | "blockquote" | "pre" | "table" | "ul" | "ol" | "section"
                        | "article" | "header" | "footer" | "nav" | "aside" | "figure"
                        | "figcaption" | "center" | "details" | "summary" | "main"
                        | "address" | "fieldset" | "form" => flush!(),
                        _ => {
                            if pending.is_empty() {
                                pending_start = start;
                            }
                            pending_end = end;
                            let mut skip = None;
                            apply_inline_html_tag(
                                &tag,
                                &mut style,
                                &mut pending,
                                &mut skip,
                                start,
                                end,
                            );
                            if let Some((skip_name, _)) = skip {
                                self.skip_subtree(&skip_name);
                            }
                        }
                    }
                }
            }
        }
        flush!();
        blocks
    }

    /// Parse block-level nodes until a close tag in `stop` (left
    /// unconsumed) or end of input. Inline content accumulates
    /// into paragraphs. `depth` is the HTML element nesting depth;
    /// past `MAX_HTML_DEPTH` containers flatten (see
    /// `flatten_subtree`) instead of recursing.
    fn parse_nodes(&mut self, ctx: &HtmlCtx, stop: &[&str], depth: usize) -> Vec<Block> {
        let mut blocks: Vec<Block> = Vec::new();
        let mut style = ctx.style.clone();
        let mut pending: Vec<InlineSpan> = Vec::new();
        let mut pending_start = 0usize;
        let mut pending_end = 0usize;

        macro_rules! flush {
            () => {
                if !pending.is_empty() {
                    let mut spans = std::mem::take(&mut pending);
                    trim_spans(&mut spans);
                    if !spans.is_empty() {
                        let mut b = Block::new(
                            BlockKind::Paragraph,
                            pending_start,
                            pending_end,
                            String::new(),
                        );
                        b.spans = spans;
                        b.align = ctx.align;
                        blocks.push(b);
                    }
                }
            };
        }

        while self.pos < self.toks.len() {
            match &self.toks[self.pos] {
                HtmlTok::Text(text, start, end) => {
                    let (text, start, end) = (text.clone(), *start, *end);
                    self.pos += 1;
                    let rendered = collapse_html_ws(&decode_entities(&text));
                    if rendered.trim().is_empty() && pending.is_empty() {
                        continue;
                    }
                    // Span range excludes edge whitespace so the
                    // paragraph range/source stay trimmed.
                    let lead = text.len() - text.trim_start().len();
                    let trail = text.len() - text.trim_end().len();
                    let (span_start, span_end) = (start + lead, end - trail);
                    if pending.is_empty() {
                        pending_start = span_start;
                    }
                    pending_end = span_end;
                    push_span(
                        &mut pending,
                        style.span(
                            emoji_replace(&rendered),
                            false,
                            false,
                            span_start,
                            span_end,
                        ),
                    );
                }
                HtmlTok::Tag(tag, start, end) => {
                    let (tag, start, end) = (tag.clone(), *start, *end);
                    let name = tag.name.as_str();
                    if tag.closing && stop.contains(&name) {
                        break;
                    }
                    self.pos += 1;
                    if is_inert_html_tag(name) {
                        if !tag.closing && !tag.self_closing {
                            self.skip_subtree(name);
                        }
                        continue;
                    }
                    match name {
                        "!--" | "!doctype" | "meta" | "link" | "base" => {}
                        "br" | "wbr" | "img" | "input" => {
                            if pending.is_empty() {
                                pending_start = start;
                            }
                            pending_end = end;
                            let mut skip = None;
                            apply_inline_html_tag(
                                &tag,
                                &mut style,
                                &mut pending,
                                &mut skip,
                                start,
                                end,
                            );
                        }
                        "hr" => {
                            flush!();
                            blocks.push(Block::new(BlockKind::Hr, start, end, String::new()));
                        }
                        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                            flush!();
                            let level = name[1..].parse::<u8>().unwrap_or(1);
                            let inner = if depth >= MAX_HTML_DEPTH {
                                self.flatten_subtree(name, ctx, stop)
                            } else {
                                self.parse_nodes(ctx, &[name], depth + 1)
                            };
                            let close_end = self.eat_close(name).unwrap_or(end);
                            let mut b = Block::new(
                                BlockKind::Heading(level),
                                start,
                                close_end,
                                String::new(),
                            );
                            b.spans = flatten_spans(&inner);
                            trim_spans(&mut b.spans);
                            b.align = tag_style(&tag).align.or(ctx.align);
                            blocks.push(b);
                        }
                        "p" | "div" | "section" | "article" | "main" | "header" | "footer"
                        | "nav" | "aside" | "figure" | "figcaption" | "center" | "details"
                        | "summary" | "address" | "fieldset" | "form" | "li" => {
                            if tag.closing {
                                continue;
                            }
                            flush!();
                            let decl = tag_style(&tag);
                            let align = if name == "center" {
                                Some(Align::Center)
                            } else {
                                decl.align.or(ctx.align)
                            };
                            let styled = decl.color.is_some()
                                || decl.bg.is_some()
                                || decl.size_pct.is_some()
                                || decl.bold
                                || decl.italic
                                || decl.underline
                                || decl.strike;
                            let inner = if tag.self_closing {
                                Vec::new()
                            } else if depth >= MAX_HTML_DEPTH {
                                self.flatten_subtree(name, ctx, stop)
                            } else if !styled && align == ctx.align {
                                // Unstyled container: recurse with
                                // the parent's context as-is — no
                                // per-layer clone of the style stack
                                // for a nest of plain `<div>`s.
                                let inner = self.parse_nodes(ctx, &[name], depth + 1);
                                self.eat_close(name);
                                inner
                            } else {
                                let mut inner_ctx = ctx.clone();
                                inner_ctx.align = align;
                                // Container style (colour/size/
                                // weight) inherits into its
                                // paragraphs; only `Some` values
                                // enter the stacks.
                                if let Some(c) = decl.color {
                                    inner_ctx.style.colors.push(Some(c));
                                }
                                if let Some(b) = decl.bg {
                                    inner_ctx.style.bgs.push(Some(b));
                                }
                                if let Some(z) = decl.size_pct {
                                    inner_ctx.style.sizes.push(Some(z));
                                }
                                if decl.bold {
                                    inner_ctx.style.bold += 1;
                                }
                                if decl.italic {
                                    inner_ctx.style.italic += 1;
                                }
                                if decl.underline {
                                    inner_ctx.style.underline += 1;
                                }
                                if decl.strike {
                                    inner_ctx.style.strike += 1;
                                }
                                let inner =
                                    self.parse_nodes(&inner_ctx, &[name], depth + 1);
                                self.eat_close(name);
                                inner
                            };
                            blocks.extend(inner);
                        }
                        "blockquote" => {
                            if tag.closing {
                                continue;
                            }
                            flush!();
                            let inner = if depth >= MAX_HTML_DEPTH {
                                self.flatten_subtree("blockquote", ctx, stop)
                            } else {
                                self.parse_nodes(ctx, &["blockquote"], depth + 1)
                            };
                            let close_end = self.eat_close("blockquote").unwrap_or(end);
                            let mut b = Block::new(
                                BlockKind::BlockQuote,
                                start,
                                close_end,
                                String::new(),
                            );
                            b.spans = flatten_spans(&inner);
                            b.children = inner;
                            blocks.push(b);
                        }
                        "ul" | "ol" => {
                            if tag.closing {
                                continue;
                            }
                            flush!();
                            let ordered = name == "ol";
                            let list_start = tag
                                .attr("start")
                                .and_then(|s| s.parse::<u64>().ok())
                                .unwrap_or(1);
                            let items = if depth >= MAX_HTML_DEPTH {
                                // Flattened list: one item holding
                                // the flattened paragraphs.
                                let inner = self.flatten_subtree(name, ctx, stop);
                                let mut spans = Vec::new();
                                let mut children = Vec::new();
                                for (i, b) in inner.into_iter().enumerate() {
                                    if i == 0 && matches!(b.kind, BlockKind::Paragraph) {
                                        spans = b.spans;
                                    } else {
                                        children.push(b);
                                    }
                                }
                                vec![ListItem {
                                    checked: None,
                                    spans,
                                    children,
                                    source_start: start,
                                    source_end: end,
                                }]
                            } else {
                                self.parse_list_items(ctx, name, depth + 1)
                            };
                            let close_end = self.eat_close(name).unwrap_or(end);
                            let mut b = Block::new(
                                BlockKind::List {
                                    ordered,
                                    start: list_start,
                                },
                                start,
                                close_end,
                                String::new(),
                            );
                            b.items = items;
                            blocks.push(b);
                        }
                        "table" => {
                            if tag.closing {
                                continue;
                            }
                            flush!();
                            let (rows, aligns) = if depth >= MAX_HTML_DEPTH {
                                let inner = self.flatten_subtree("table", ctx, stop);
                                let spans = flatten_spans(&inner);
                                if spans.is_empty() {
                                    (Vec::new(), Vec::new())
                                } else {
                                    (vec![vec![spans]], vec![Align::Left])
                                }
                            } else {
                                self.parse_table(ctx, depth + 1)
                            };
                            let close_end = self.eat_close("table").unwrap_or(end);
                            if !rows.is_empty() {
                                let mut b = Block::new(
                                    BlockKind::Table,
                                    start,
                                    close_end,
                                    String::new(),
                                );
                                b.rows = rows;
                                b.aligns = aligns;
                                blocks.push(b);
                            }
                        }
                        "pre" => {
                            if tag.closing {
                                continue;
                            }
                            flush!();
                            // Source slice is filled in by
                            // parse_html_block; the renderer strips
                            // the <pre> wrapper for display.
                            let close_end = {
                                let before = self.pos;
                                self.skip_subtree("pre");
                                if self.pos > before {
                                    match &self.toks[self.pos - 1] {
                                        HtmlTok::Tag(_, _, e) => *e,
                                        HtmlTok::Text(_, _, e) => *e,
                                    }
                                } else {
                                    end
                                }
                            };
                            blocks.push(Block::new(
                                BlockKind::CodeBlock { lang: None },
                                start,
                                close_end,
                                String::new(),
                            ));
                        }
                        // Inline tags mutate the pending style/spans.
                        _ => {
                            if pending.is_empty() {
                                pending_start = start;
                            }
                            pending_end = end;
                            let mut skip = None;
                            apply_inline_html_tag(
                                &tag,
                                &mut style,
                                &mut pending,
                                &mut skip,
                                start,
                                end,
                            );
                            if let Some((skip_name, _)) = skip {
                                self.skip_subtree(&skip_name);
                            }
                        }
                    }
                }
            }
        }
        flush!();
        blocks
    }

    /// Consume `</name>` if present; returns its end offset.
    fn eat_close(&mut self, name: &str) -> Option<usize> {
        if let Some(HtmlTok::Tag(tag, _, end)) = self.toks.get(self.pos) {
            if tag.closing && tag.name == name {
                let end = *end;
                self.pos += 1;
                return Some(end);
            }
        }
        None
    }

    /// `<li>` items until `</ul>`/`</ol>` (left unconsumed).
    fn parse_list_items(&mut self, ctx: &HtmlCtx, list_name: &str, depth: usize) -> Vec<ListItem> {
        let mut items = Vec::new();
        while self.pos < self.toks.len() {
            match &self.toks[self.pos] {
                HtmlTok::Tag(tag, start, end) => {
                    let (tag, start, end) = (tag.clone(), *start, *end);
                    if tag.closing && tag.name == list_name {
                        break;
                    }
                    self.pos += 1;
                    if tag.name == "li" && !tag.closing {
                        let inner = self.parse_nodes(ctx, &["li", list_name], depth + 1);
                        self.eat_close("li");
                        // First paragraph becomes the item spans;
                        // nested lists/blocks stay children.
                        let mut spans = Vec::new();
                        let mut children = Vec::new();
                        for (i, b) in inner.into_iter().enumerate() {
                            if i == 0 && matches!(b.kind, BlockKind::Paragraph) {
                                spans = b.spans;
                            } else {
                                children.push(b);
                            }
                        }
                        items.push(ListItem {
                            checked: None,
                            spans,
                            children,
                            source_start: start,
                            source_end: end,
                        });
                    } else if is_inert_html_tag(&tag.name) && !tag.closing && !tag.self_closing {
                        self.skip_subtree(&tag.name.clone());
                    }
                }
                HtmlTok::Text(..) => {
                    self.pos += 1;
                }
            }
        }
        items
    }

    /// Table rows until `</table>` (left unconsumed). Header cells
    /// (`<th>`) form the first row when present.
    fn parse_table(
        &mut self,
        ctx: &HtmlCtx,
        depth: usize,
    ) -> (Vec<Vec<Vec<InlineSpan>>>, Vec<Align>) {
        let mut rows: Vec<Vec<Vec<InlineSpan>>> = Vec::new();
        let mut aligns: Vec<Align> = Vec::new();
        while self.pos < self.toks.len() {
            match &self.toks[self.pos] {
                HtmlTok::Tag(tag, ..) => {
                    let tag = tag.clone();
                    if tag.closing && tag.name == "table" {
                        break;
                    }
                    self.pos += 1;
                    match tag.name.as_str() {
                        "tr" if !tag.closing => {
                            let (row, row_aligns) = self.parse_table_row(ctx, depth + 1);
                            if aligns.is_empty() {
                                aligns = row_aligns;
                            }
                            if !row.is_empty() {
                                rows.push(row);
                            }
                        }
                        name if is_inert_html_tag(name) && !tag.closing && !tag.self_closing => {
                            self.skip_subtree(name);
                        }
                        _ => {}
                    }
                }
                HtmlTok::Text(..) => {
                    self.pos += 1;
                }
            }
        }
        let width = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        aligns.resize(width, Align::Left);
        (rows, aligns)
    }

    fn parse_table_row(
        &mut self,
        ctx: &HtmlCtx,
        depth: usize,
    ) -> (Vec<Vec<InlineSpan>>, Vec<Align>) {
        let mut row = Vec::new();
        let mut aligns = Vec::new();
        while self.pos < self.toks.len() {
            match &self.toks[self.pos] {
                HtmlTok::Tag(tag, ..) => {
                    let tag = tag.clone();
                    if tag.closing && (tag.name == "tr" || tag.name == "table") {
                        if tag.name == "tr" {
                            self.pos += 1;
                        }
                        break;
                    }
                    self.pos += 1;
                    if (tag.name == "td" || tag.name == "th") && !tag.closing {
                        let cell_name = tag.name.clone();
                        let decl = tag_style(&tag);
                        let inner = if tag.name == "th" {
                            let mut cell_ctx = ctx.clone();
                            cell_ctx.style.bold += 1;
                            self.parse_nodes(&cell_ctx, &[&cell_name, "tr"], depth + 1)
                        } else {
                            self.parse_nodes(ctx, &[&cell_name, "tr"], depth + 1)
                        };
                        self.eat_close(&cell_name);
                        let mut spans = flatten_spans(&inner);
                        trim_spans(&mut spans);
                        row.push(spans);
                        aligns.push(decl.align.unwrap_or(Align::Left));
                    }
                }
                HtmlTok::Text(..) => {
                    self.pos += 1;
                }
            }
        }
        (row, aligns)
    }
}

/// Parse a raw HTML block's source into renderable child blocks
/// (the safe subset). Empty when the block is only inert content
/// (script/style/comments) — the caller then shows nothing rather
/// than the markup.
fn parse_html_block(source: &str, base: usize) -> Vec<Block> {
    let mut parser = HtmlBlockParser {
        toks: tokenize_html(source, base),
        pos: 0,
    };
    let mut blocks = parser.parse_nodes(&HtmlCtx::default(), &[], 0);
    // Fill each child block's source from its slice, keeping the
    // block-model invariant (source == text[start..end], no
    // trailing newline) for HTML children too.
    fn fill(blocks: &mut [Block], source: &str, base: usize) {
        for b in blocks {
            if b.source.is_empty() {
                let (s, e) = (
                    b.source_start.saturating_sub(base).min(source.len()),
                    b.source_end.saturating_sub(base).min(source.len()),
                );
                if s <= e {
                    let slice = &source[s..e];
                    let trimmed = slice.trim_end_matches(['\n', '\r']);
                    b.source_end -= slice.len() - trimmed.len();
                    b.source = trimmed.to_string();
                }
            }
            fill(&mut b.children, source, base);
            for item in &mut b.items {
                fill(&mut item.children, source, base);
            }
        }
    }
    fill(&mut blocks, source, base);
    blocks
}

// ---------------------------------------------------------------------------
// Block parsing
// ---------------------------------------------------------------------------

/// Skip events until the matching `End(end)` (balanced for the same tag).
fn skip_balanced(cur: &mut Cursor, end: TagEnd) {
    let mut depth = 0usize;
    while let Some((event, _)) = cur.next() {
        match event {
            Event::Start(tag) if end_matches(&tag.to_end(), &end) => depth += 1,
            Event::End(e) if end_matches(&e, &end) => {
                if depth == 0 {
                    return;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
}

/// Flatten the inline spans of a block tree (paragraphs, headings,
/// footnote defs, list items) — used for `BlockQuote.spans`.
///
/// A container block's own `spans` is itself this flattening of its
/// children/items (BlockQuote / Callout / FootnoteDef / Html /
/// DefinitionList), so it must NOT be added on top of recursing into
/// the children: doing both doubles the span count at every nesting
/// level — a 20-deep blockquote produced 2^20 spans (seconds and
/// hundreds of MB for a 47-byte input). Leaf blocks contribute their
/// spans; containers contribute their descendants exactly once.
/// Iterative (explicit stack) so deep trees cannot overflow the call
/// stack here.
fn flatten_spans(blocks: &[Block]) -> Vec<InlineSpan> {
    enum Work<'a> {
        Block(&'a Block),
        Item(&'a ListItem),
        Spans(&'a [InlineSpan]),
    }
    let mut out = Vec::new();
    let mut stack: Vec<Work> = blocks.iter().rev().map(Work::Block).collect();
    while let Some(work) = stack.pop() {
        match work {
            Work::Spans(spans) => out.extend(spans.iter().cloned()),
            Work::Item(item) => {
                // An item's spans are its own first paragraph, not a
                // flattening of its children: both count.
                out.extend(item.spans.iter().cloned());
                for child in item.children.iter().rev() {
                    stack.push(Work::Block(child));
                }
            }
            Work::Block(b) => {
                if b.children.is_empty() && b.items.is_empty() && b.rows.is_empty() {
                    out.extend(b.spans.iter().cloned());
                } else {
                    // Push in reverse of the visit order
                    // (items, then children, then table rows).
                    for row in b.rows.iter().rev() {
                        for cell in row.iter().rev() {
                            stack.push(Work::Spans(cell));
                        }
                    }
                    for child in b.children.iter().rev() {
                        stack.push(Work::Block(child));
                    }
                    for item in b.items.iter().rev() {
                        stack.push(Work::Item(item));
                    }
                }
            }
        }
    }
    out
}

/// Parse a single block whose `Start(tag)` event (with `range`) has
/// already been consumed. Consumes everything through its matching `End`.
/// Returns `None` for tags that produce no block (definition lists).
/// `text` is the math-preprocessed source the events index into;
/// `original` is the author's text (same byte length), used where
/// raw source is shown verbatim.
fn parse_one_block(
    cur: &mut Cursor,
    text: &str,
    original: &str,
    acc: &mut Accum,
    depth: usize,
    ext: &Extensions,
    tag: Tag,
    range: Range<usize>,
) -> Option<Block> {
    if depth >= MAX_NESTING {
        // Too deep to represent structurally (and recursing further
        // risks the stack), but the content must not silently
        // vanish — it used to: a 101+-level list or 100+-level
        // blockquote exported with everything past the cap missing
        // and no warning. Degrade the whole subtree to one
        // paragraph holding its raw source text: markers and
        // indentation stay visible, every word survives in the
        // preview, HTML/PDF/Pandoc export and search. Headings /
        // footnote definitions inside the degraded subtree are not
        // registered (their text is still present; a footnote
        // reference to one downgrades to literal in finalize).
        // Slice from `original`, not the preprocessed `text`, so
        // the span shows the author's `\(` / currency `$` verbatim
        // instead of the `$ ` / placeholder replacements (block
        // sources are restored later, spans are not).
        skip_balanced(cur, tag.to_end());
        if !is_block_start(&tag) {
            return None;
        }
        let (s, e, source) = trimmed_source(original, &range);
        if source.trim().is_empty() {
            return None;
        }
        let mut b = Block::new(BlockKind::Paragraph, s, e, source.clone());
        let mut span = InlineSpan::plain(&source, s, e);
        span.raw_source = true;
        b.spans = vec![span];
        return Some(b);
    }
    match tag {
        Tag::Paragraph => {
            let spans = collect_inline(cur, TagEnd::Paragraph, false, ext);
            let (s, e, source) = trimmed_source(text, &range);
            let kind = if source.trim().eq_ignore_ascii_case("[toc]") {
                BlockKind::Toc
            } else if ext.inline_math {
                match display_math_tex(&source) {
                    Some(tex) => BlockKind::Math { tex },
                    None => BlockKind::Paragraph,
                }
            } else {
                BlockKind::Paragraph
            };
            let mut b = Block::new(kind, s, e, source);
            b.spans = spans;
            Some(b)
        }
        Tag::Heading { level, .. } => {
            let lvl = level as u8;
            let spans = collect_inline(cur, TagEnd::Heading(level), false, ext);
            let (s, e, source) = trimmed_source(text, &range);
            // Image spans carry alt text; it is not heading text
            // (toc/outline/anchor must not gain the alt).
            let heading_text: String = spans
                .iter()
                .filter(|sp| sp.image.is_none())
                .map(|sp| sp.text.as_str())
                .collect();
            acc.headings.push(HeadingInfo {
                level: lvl,
                text: heading_text,
                source_start: s,
            });
            let mut b = Block::new(BlockKind::Heading(lvl), s, e, source);
            b.spans = spans;
            Some(b)
        }
        Tag::BlockQuote(kind) => {
            let children = parse_blocks(
                cur,
                text,
                original,
                acc,
                depth + 1,
                ext,
                Some(TagEnd::BlockQuote(None)),
            );
            let (s, e, source) = trimmed_source(text, &range);
            // pulldown-cmark's GFM mode only recognises the five
            // GitHub kinds with a bare marker. Obsidian types,
            // custom titles, fold markers and same-line text arrive
            // as a plain blockquote whose first line still carries
            // `[!TYPE]...`; detect those from the source so they
            // become callouts too (callouts switch on).
            let detected = if ext.callouts {
                parse_callout_marker(&source)
            } else {
                None
            };
            let mut children = children;
            let block_kind = match (kind, detected) {
                (_, Some((ckind, title, fold))) => {
                    if kind.is_none() {
                        // The marker line is still in the children:
                        // drop it (and the title text) from the
                        // first paragraph.
                        strip_callout_marker_line(&mut children);
                    }
                    BlockKind::Callout {
                        kind: ckind,
                        title,
                        fold,
                    }
                }
                (Some(pulldown_cmark::BlockQuoteKind::Note), None) => BlockKind::Callout {
                    kind: CalloutKind::Note,
                    title: None,
                    fold: None,
                },
                (Some(pulldown_cmark::BlockQuoteKind::Tip), None) => BlockKind::Callout {
                    kind: CalloutKind::Tip,
                    title: None,
                    fold: None,
                },
                (Some(pulldown_cmark::BlockQuoteKind::Important), None) => {
                    BlockKind::Callout {
                        kind: CalloutKind::Important,
                        title: None,
                        fold: None,
                    }
                }
                (Some(pulldown_cmark::BlockQuoteKind::Warning), None) => {
                    BlockKind::Callout {
                        kind: CalloutKind::Warning,
                        title: None,
                        fold: None,
                    }
                }
                (Some(pulldown_cmark::BlockQuoteKind::Caution), None) => {
                    BlockKind::Callout {
                        kind: CalloutKind::Caution,
                        title: None,
                        fold: None,
                    }
                }
                (None, None) => BlockKind::BlockQuote,
            };
            let mut b = Block::new(block_kind, s, e, source);
            b.spans = flatten_spans(&children);
            b.children = children;
            Some(b)
        }
        Tag::List(start) => {
            let (s, e, source) = trimmed_source(text, &range);
            let ordered = start.is_some();
            let mut b = Block::new(
                BlockKind::List {
                    ordered,
                    start: start.unwrap_or(0),
                },
                s,
                e,
                source,
            );
            let (items, loose) = parse_list_items(cur, text, original, acc, depth + 1, ext);
            b.items = items;
            b.loose = loose;
            Some(b)
        }
        Tag::CodeBlock(kind) => {
            let lang = match &kind {
                CodeBlockKind::Fenced(info) if !info.is_empty() => {
                    // The info string may carry extra words
                    // (e.g. ` ```rust linenums `); keep the first.
                    Some(info.split_whitespace().next().unwrap_or("").to_string())
                }
                _ => None,
            };
            // Consume the code text. Fenced blocks keep it only via
            // `source` (the fence lines delimit it exactly), but an
            // indented block's dedented content cannot be rebuilt
            // from `source` — keep the parser's literal text.
            let indented = matches!(kind, CodeBlockKind::Indented);
            let mut literal = String::new();
            while let Some((ev, _)) = cur.peek() {
                match ev {
                    Event::End(TagEnd::CodeBlock) => {
                        cur.next();
                        break;
                    }
                    Event::Text(t) if indented => {
                        literal.push_str(t);
                        cur.next();
                    }
                    _ => {
                        cur.next();
                    }
                }
            }
            let (s, e, source) = trimmed_source(text, &range);
            let block_kind = match lang.as_deref().map(str::to_lowercase).as_deref() {
                Some("mermaid") if ext.diagrams => BlockKind::Diagram {
                    lang: "mermaid".to_string(),
                },
                Some("sequence") if ext.diagrams => BlockKind::Diagram {
                    lang: "sequence".to_string(),
                },
                Some("flow") if ext.diagrams => BlockKind::Diagram {
                    lang: "flow".to_string(),
                },
                // Code Block Math (R7 D-23): a ```math fence
                // is a display-math block, not code.
                Some("math") if ext.code_block_math => BlockKind::Math {
                    tex: fence_body(&source),
                },
                _ => BlockKind::CodeBlock { lang },
            };
            let mut b = Block::new(block_kind, s, e, source);
            if indented {
                // Match the fenced path's shape: no trailing newline
                // (the block source is trimmed the same way).
                while literal.ends_with('\n') || literal.ends_with('\r') {
                    literal.pop();
                }
                b.indented_code = Some(literal);
            }
            Some(b)
        }
        Tag::Table(aligns) => {
            let aligns = aligns
                .iter()
                .map(|a| match a {
                    Alignment::Left | Alignment::None => Align::Left,
                    Alignment::Center => Align::Center,
                    Alignment::Right => Align::Right,
                })
                .collect::<Vec<_>>();
            let rows = parse_table(cur, ext);
            let (s, e, source) = trimmed_source(text, &range);
            let mut b = Block::new(BlockKind::Table, s, e, source);
            b.aligns = aligns;
            b.rows = rows;
            Some(b)
        }
        Tag::FootnoteDefinition(label) => {
            let label = label.into_string();
            let children = parse_blocks(
                cur,
                text,
                original,
                acc,
                depth + 1,
                ext,
                Some(TagEnd::FootnoteDefinition),
            );
            let (s, e, source) = trimmed_source(text, &range);
            // Multi-paragraph definitions keep a paragraph
            // separator between child blocks; flattening bare
            // concatenated "first parasecond para" (v17).
            let mut spans: Vec<InlineSpan> = Vec::new();
            for (n, child) in children.iter().enumerate() {
                if n > 0 {
                    spans.push(InlineSpan::plain(
                        "\n\n",
                        child.source_start,
                        child.source_start,
                    ));
                }
                spans.extend(flatten_spans(std::slice::from_ref(child)));
            }
            acc.footnotes.push(Footnote {
                label: label.clone(),
                spans: spans.clone(),
                source_start: s,
            });
            let mut b = Block::new(BlockKind::FootnoteDef { label }, s, e, source);
            b.spans = spans;
            b.children = children;
            Some(b)
        }
        Tag::MetadataBlock(kind) => {
            skip_balanced(cur, TagEnd::MetadataBlock(kind));
            let (s, e, source) = trimmed_source(text, &range);
            // A YAML metadata block only occurs at the document start.
            acc.front_matter = parse_front_matter(&source);
            let block_kind = match kind {
                MetadataBlockKind::YamlStyle => BlockKind::Yaml,
                // `+++` blocks are not enabled; treat as YAML anyway if
                // one ever appears.
                MetadataBlockKind::PlusesStyle => BlockKind::Yaml,
            };
            Some(Block::new(block_kind, s, e, source))
        }
        Tag::HtmlBlock => {
            skip_balanced(cur, TagEnd::HtmlBlock);
            let (s, e, source) = trimmed_source(text, &range);
            // Parse the safe subset into child blocks for the
            // Preview; `source` keeps the raw HTML (click-to-edit,
            // HTML export). Inert-only blocks (script/style) get
            // no children and render as nothing.
            let mut b = Block::new(BlockKind::Html, s, e, source.clone());
            b.children = parse_html_block(&source, s);
            b.spans = flatten_spans(&b.children);
            Some(b)
        }
        Tag::DefinitionList => {
            // Items: one per term. Consecutive titles share the
            // definitions that follow them (cloned per term, the
            // same way HTML/Pandoc repeat the term); consecutive
            // definitions accumulate onto the pending terms.
            let mut items: Vec<ListItem> = Vec::new();
            let mut pending_terms: Vec<(Vec<InlineSpan>, usize, usize)> = Vec::new();
            let mut pending_defs: Vec<Block> = Vec::new();
            let flush = |items: &mut Vec<ListItem>,
                         terms: &mut Vec<(Vec<InlineSpan>, usize, usize)>,
                         defs: &mut Vec<Block>| {
                for (spans, ts, te) in terms.drain(..) {
                    items.push(ListItem {
                        checked: None,
                        spans,
                        children: defs.clone(),
                        source_start: ts,
                        source_end: te,
                    });
                }
                defs.clear();
            };
            while let Some((event, range)) = cur.next() {
                match event {
                    Event::End(TagEnd::DefinitionList) => {
                        break;
                    }
                    Event::Start(Tag::DefinitionListTitle) => {
                        // A new term after definitions closes the
                        // previous term group.
                        if !pending_defs.is_empty() {
                            flush(&mut items, &mut pending_terms, &mut pending_defs);
                        }
                        let spans = collect_inline(
                            cur,
                            TagEnd::DefinitionListTitle,
                            false,
                            ext,
                        );
                        // Several terms sharing one definition
                        // arrive as one title with newline-separated
                        // lines; split into one term per line.
                        let mut term: Vec<InlineSpan> = Vec::new();
                        let mut terms: Vec<Vec<InlineSpan>> = Vec::new();
                        for span in spans {
                            let mut parts = span.text.split('\n').peekable();
                            while let Some(part) = parts.next() {
                                if !part.is_empty() {
                                    let mut piece = span.clone();
                                    piece.text = part.to_string();
                                    term.push(piece);
                                }
                                if parts.peek().is_some() {
                                    terms.push(std::mem::take(&mut term));
                                }
                            }
                        }
                        terms.push(term);
                        for term in terms {
                            if !term.is_empty() {
                                pending_terms.push((term, range.start, range.end));
                            }
                        }
                    }
                    Event::Start(Tag::DefinitionListDefinition) => {
                        // Tight definitions carry bare inline
                        // events (no Paragraph wrapper, like tight
                        // list items); loose ones carry blocks.
                        // Anything that is not a block start (and
                        // not the end of the definition) is bare
                        // inline content: Text/Code, emphasis/
                        // strong/link/image, but also strikethrough,
                        // sub/superscript, inline HTML, inline/
                        // display math, footnote references and
                        // breaks. Enumerating inline kinds here
                        // silently dropped definitions starting
                        // with one of the unlisted kinds.
                        let bare_inline = match cur.peek().map(|(ev, _)| ev) {
                            Some(Event::Start(tag)) => !is_block_start(tag),
                            Some(Event::End(_)) | None => false,
                            Some(_) => true,
                        };
                        if bare_inline {
                            let spans = collect_inline(
                                cur,
                                TagEnd::DefinitionListDefinition,
                                false,
                                ext,
                            );
                            let (s, e, source) =
                                trimmed_source(text, &range);
                            let mut para =
                                Block::new(BlockKind::Paragraph, s, e, source);
                            para.spans = spans;
                            pending_defs.push(para);
                        } else {
                            let children = parse_blocks(
                                cur,
                                text,
                                original,
                                acc,
                                depth + 1,
                                ext,
                                Some(TagEnd::DefinitionListDefinition),
                            );
                            pending_defs.extend(children);
                        }
                    }
                    Event::Start(other) => {
                        skip_balanced(cur, other.to_end());
                    }
                    _ => {}
                }
            }
            flush(&mut items, &mut pending_terms, &mut pending_defs);
            let (s, e, source) = trimmed_source(text, &range);
            // The parser's range for the list can run past its last
            // definition (a following orphan `: ...` paragraph the
            // guard rejected is inside the range but is its own
            // block); overlapping block ranges would break the
            // source map, so end the block at its last definition.
            let content_end = items
                .iter()
                .flat_map(|item| {
                    std::iter::once(item.source_end)
                        .chain(item.children.iter().map(|c| c.source_end))
                })
                .max()
                .unwrap_or(e)
                .min(e);
            let (s, e, source) = if content_end > s && content_end < e {
                trimmed_source(text, &(s..content_end))
            } else {
                (s, e, source)
            };
            let mut b = Block::new(BlockKind::DefinitionList, s, e, source);
            b.spans = items
                .iter()
                .flat_map(|item| {
                    let mut spans = item.spans.clone();
                    spans.extend(flatten_spans(&item.children));
                    spans
                })
                .collect();
            b.items = items;
            Some(b)
        }
        // Stray title/definition outside a list: skip.
        Tag::DefinitionListTitle | Tag::DefinitionListDefinition => {
            skip_balanced(cur, tag.to_end());
            None
        }
        // Inline-only tags at block level: skip the whole span.
        Tag::Item
        | Tag::Emphasis
        | Tag::Strong
        | Tag::Strikethrough
        | Tag::Superscript
        | Tag::Subscript
        | Tag::Link { .. }
        | Tag::Image { .. }
        | Tag::TableHead
        | Tag::TableRow
        | Tag::TableCell => {
            skip_balanced(cur, tag.to_end());
            None
        }
    }
}

/// If `source` (trimmed) is a whole-paragraph display-math fence
/// (`$$...$$` or `\[...\]`), return the inner TeX source.
fn display_math_tex(source: &str) -> Option<String> {
    let t = source.trim();
    if t.len() >= 4 && t.starts_with("$$") && t.ends_with("$$") {
        return Some(t[2..t.len() - 2].trim().to_string());
    }
    if t.len() >= 4 && t.starts_with("\\[") && t.ends_with("\\]") {
        return Some(t[2..t.len() - 2].trim().to_string());
    }
    None
}

/// CommonMark interrupts a display-math paragraph when a TeX line
/// starts with a block marker (`+ x`, `- x`, `# x`, … — the classic
/// `multline` continuation). Re-join such a run of blocks back into
/// one Math block when the source between the fences has no blank
/// line. Headings swallowed this way leave the outline too.
fn merge_interrupted_math(
    blocks: Vec<Block>,
    text: &str,
    acc: &mut Accum,
    ext: &Extensions,
) -> Vec<Block> {
    if !ext.inline_math {
        return blocks;
    }
    let mut out: Vec<Block> = Vec::with_capacity(blocks.len());
    let mut i = 0;
    while i < blocks.len() {
        let b = &blocks[i];
        let t = b.source.trim();
        let open = if t.starts_with("$$") {
            Some("$$")
        } else if t.starts_with("\\[") {
            Some("\\]")
        } else {
            None
        };
        let mut merged = None;
        if let (Some(close), BlockKind::Paragraph) = (open, &b.kind) {
            if display_math_tex(t).is_none() {
                let mut j = i + 1;
                while j < blocks.len() {
                    let gap = &text[blocks[j - 1].source_end..blocks[j].source_start];
                    if gap.contains("\n\n") || gap.contains("\r\n\r\n") {
                        break;
                    }
                    let combined = &text[b.source_start..blocks[j].source_end];
                    if combined.trim_end().ends_with(close) {
                        if let Some(tex) = display_math_tex(combined) {
                            merged = Some((j, tex));
                        }
                        break;
                    }
                    j += 1;
                }
            }
        }
        match merged {
            Some((j, tex)) => {
                let (s0, e0) = (b.source_start, blocks[j].source_end);
                acc.headings
                    .retain(|h| h.source_start < s0 || h.source_start >= e0);
                out.push(Block::new(
                    BlockKind::Math { tex },
                    s0,
                    e0,
                    text[s0..e0].to_string(),
                ));
                i = j + 1;
            }
            None => {
                out.push(blocks[i].clone());
                i += 1;
            }
        }
    }
    out
}

/// Parse blocks until end of stream or `End(stop)` (consumed).
/// `depth` is the container nesting depth, capped by `MAX_NESTING`.
fn parse_blocks(
    cur: &mut Cursor,
    text: &str,
    original: &str,
    acc: &mut Accum,
    depth: usize,
    ext: &Extensions,
    stop: Option<TagEnd>,
) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    while let Some((event, range)) = cur.next() {
        match event {
            Event::End(e) => {
                if let Some(stop) = &stop {
                    if end_matches(&e, stop) {
                        return merge_interrupted_math(blocks, text, acc, ext);
                    }
                }
                // Stray end tag: ignore.
            }
            Event::Start(tag) => {
                if let Some(b) = parse_one_block(cur, text, original, acc, depth, ext, tag, range) {
                    blocks.push(b);
                }
            }
            Event::Rule => {
                let (s, e, source) = trimmed_source(text, &range);
                blocks.push(Block::new(BlockKind::Hr, s, e, source));
            }
            // Bare inline events at top level (should not happen): skip.
            _ => {}
        }
    }
    merge_interrupted_math(blocks, text, acc, ext)
}

/// Parse list items until `End(List)` (consumed).
/// Returns the items and whether the list is loose (CommonMark:
/// blank lines between items / block content in an item — the
/// parser signals it by wrapping item paragraphs in `Paragraph`
/// tags instead of bare inline events).
fn parse_list_items(
    cur: &mut Cursor,
    text: &str,
    original: &str,
    acc: &mut Accum,
    depth: usize,
    ext: &Extensions,
) -> (Vec<ListItem>, bool) {
    let mut items: Vec<ListItem> = Vec::new();
    let mut loose = false;
    while let Some((event, range)) = cur.next() {
        match event {
            Event::End(TagEnd::List(_)) => {
                return (items, loose);
            }
            Event::Start(Tag::Item) => {
                let mut item = ListItem {
                    checked: None,
                    spans: Vec::new(),
                    children: Vec::new(),
                    source_start: range.start,
                    source_end: range.end,
                };
                // Item body: inline events (tight list) and/or nested blocks.
                // Peek by reference and classify first: the bare
                // inline arm must leave the event for collect_inline,
                // the others consume it by move (no event clones).
                loop {
                    enum Act {
                        EndItem(Range<usize>),
                        Task(bool),
                        Para(Range<usize>),
                        Block,
                        Inline,
                        Rule(Range<usize>),
                        Skip,
                        Eof,
                    }
                    let act = match cur.peek() {
                        None => Act::Eof,
                        Some((ev, r)) => match ev {
                            Event::End(TagEnd::Item) => Act::EndItem(r.clone()),
                            Event::TaskListMarker(checked) => Act::Task(*checked),
                            Event::Start(Tag::Paragraph) => Act::Para(r.clone()),
                            Event::Start(tag)
                                if matches!(
                                    tag,
                                    Tag::BlockQuote(_)
                                        | Tag::CodeBlock(_)
                                        | Tag::Heading { .. }
                                        | Tag::HtmlBlock
                                        | Tag::List(_)
                                        | Tag::Table(_)
                                        | Tag::FootnoteDefinition(_)
                                        | Tag::MetadataBlock(_)
                                        // Definition list nested in an
                                        // item (tight or loose form);
                                        // without this its start tag
                                        // was skipped and term/definition
                                        // degraded to plain paragraphs.
                                        | Tag::DefinitionList
                                ) =>
                            {
                                Act::Block
                            }
                            Event::Start(Tag::Strong)
                            | Event::Start(Tag::Emphasis)
                            | Event::Start(Tag::Strikethrough)
                            | Event::Start(Tag::Superscript)
                            | Event::Start(Tag::Subscript)
                            | Event::Start(Tag::Link { .. })
                            | Event::Start(Tag::Image { .. })
                            | Event::Text(_)
                            | Event::Code(_)
                            | Event::SoftBreak
                            | Event::HardBreak
                            | Event::Html(_)
                            | Event::InlineHtml(_)
                            | Event::InlineMath(_)
                            | Event::DisplayMath(_)
                            | Event::FootnoteReference(_) => Act::Inline,
                            Event::Rule => Act::Rule(r.clone()),
                            _ => Act::Skip,
                        },
                    };
                    match act {
                        Act::Eof => break,
                        Act::EndItem(r) => {
                            cur.next();
                            let (_, e, _) = trimmed_source(text, &r);
                            item.source_end = e;
                            break;
                        }
                        Act::Task(checked) => {
                            cur.next();
                            item.checked = Some(checked);
                        }
                        Act::Para(r) => {
                            loose = true;
                            cur.next();
                            // Loose list (blank line between items —
                            // e.g. a task list adjacent to a plain
                            // list, which CommonMark merges into one
                            // loose list): the TaskListMarker lands
                            // *inside* the item's paragraph instead of
                            // at item level, and collect_inline would
                            // drop it, losing the checkbox everywhere
                            // (GUI/HTML/Pandoc/PDF). Claim it here.
                            if matches!(
                                cur.peek().map(|(ev, _)| ev),
                                Some(Event::TaskListMarker(_))
                            ) {
                                if let Some((Event::TaskListMarker(checked), _)) = cur.next() {
                                    item.checked = Some(checked);
                                }
                            }
                            let spans = collect_inline(cur, TagEnd::Paragraph, false, ext);
                            let (s, e, source) = trimmed_source(text, &r);
                            if item.spans.is_empty() && item.children.is_empty() {
                                item.spans = spans;
                            } else {
                                let mut b = Block::new(BlockKind::Paragraph, s, e, source);
                                b.spans = spans;
                                item.children.push(b);
                            }
                        }
                        Act::Block => {
                            let (Event::Start(tag), r) = cur.next().unwrap() else {
                                unreachable!()
                            };
                            if let Some(b) = parse_one_block(cur, text, original, acc, depth, ext, tag, r) {
                                item.children.push(b);
                            }
                        }
                        Act::Inline => {
                            // Bare inline content (tight list): collect
                            // until End(Item) or a block start.
                            let spans = collect_inline(cur, TagEnd::Item, true, ext);
                            if item.spans.is_empty() {
                                item.spans = spans;
                            } else {
                                for sp in spans {
                                    push_span(&mut item.spans, sp);
                                }
                            }
                        }
                        Act::Rule(r) => {
                            cur.next();
                            let (s, e, source) = trimmed_source(text, &r);
                            item.children
                                .push(Block::new(BlockKind::Hr, s, e, source));
                        }
                        Act::Skip => {
                            cur.next();
                        }
                    }
                }
                // Trim trailing newlines off the item range.
                let (_, e, _) = trimmed_source(text, &(item.source_start..item.source_end));
                item.source_end = e;
                items.push(item);
            }
            _ => {}
        }
    }
    (items, loose)
}

/// Parse table head + body rows until `End(Table)` (consumed).
/// The header row is kept as `rows[0]`.
fn parse_table(cur: &mut Cursor, ext: &Extensions) -> Vec<Vec<Vec<InlineSpan>>> {
    let mut rows: Vec<Vec<Vec<InlineSpan>>> = Vec::new();
    while let Some((event, _)) = cur.next() {
        match event {
            Event::End(TagEnd::Table) => {
                return rows;
            }
            Event::Start(Tag::TableHead) | Event::Start(Tag::TableRow) => {
                let end = if matches!(event, Event::Start(Tag::TableHead)) {
                    TagEnd::TableHead
                } else {
                    TagEnd::TableRow
                };
                let mut row: Vec<Vec<InlineSpan>> = Vec::new();
                while let Some((ev, _)) = cur.next() {
                    match ev {
                        Event::End(e) if end_matches(&e, &end) => {
                            break;
                        }
                        Event::Start(Tag::TableCell) => {
                            let cell = collect_inline(cur, TagEnd::TableCell, false, ext);
                            row.push(cell);
                        }
                        _ => {}
                    }
                }
                rows.push(row);
            }
            _ => {}
        }
    }
    rows
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Parse `text` into top-level blocks.
///
/// Rules (Typora-aligned):
/// - CommonMark + GFM: tables, task lists, strikethrough, footnotes.
/// - A paragraph whose trimmed source is exactly `[toc]` (case-insensitive)
///   becomes a `Toc` block.
/// - YAML front matter at the very start becomes a `Yaml` block, and its
///   `typora-copy-images-to` / `typora-root-url` keys land in
///   `ParsedDoc::front_matter`.
// ---------------------------------------------------------------------------
// \(...\) / \[...\] delimiters + document-level TeX state
// ---------------------------------------------------------------------------

/// Rewrite LaTeX math delimiters to dollar delimiters, byte-length
/// preserving (`\(` -> `$ `, `\)` -> ` $`, `\[`/`\]` -> `$$`), so
/// every source range pulldown-cmark reports stays valid in the
/// original text (block sources are restored from it afterwards).
/// Code fences, inline code, YAML front matter, existing `$...$` /
/// `$$...$$` math, escaped `\\(` / `\$`, and currency amounts
/// (`$5 and $10`) are left alone; an unclosed `\(` stays literal.
/// Matching `]` for the `[` at `open` (nested brackets and `\x`
/// escapes honoured), or `None`. Used to keep `\(` conversion out
/// of link destinations and image alt text, where a converted `$`
/// would destroy the link/image.
fn find_link_text_close(b: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// Index just past the matching `)` for the `(` at `open` in a link
/// destination `(url "title")`: nested parens, `\(`-style escapes,
/// `<...>` destinations and quoted titles are honoured.
fn find_link_dest_end(b: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open;
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            b'\\' => i += 2,
            b'<' if depth == 1 => {
                // Angle-bracket destination: no paren counting inside.
                while i < b.len() && b[i] != b'>' && b[i] != b'\n' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'"' | b'\'' if i > open && (b[i - 1].is_ascii_whitespace() || b[i - 1] == b'(') => {
                quote = Some(c);
                i += 1;
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => i += 1,
        }
    }
    None
}


/// Definition-list guard: pulldown-cmark's definition-list syntax
/// is looser than Pandoc / PHP Markdown Extra / Typora — it accepts
/// `:smile: emoji` after a paragraph line as a definition (colon
/// glued to the text) and absorbs a blank-line-separated `: orphan`
/// into the previous list. A real definition marker is `: ` (colon,
/// then space/tab, then content) on the line immediately after its
/// term or the previous definition — or Pandoc's loose form, a
/// blank line followed by `:   ` (colon plus three spaces, aligning
/// the definition under the term), which also covers loose lists
/// nested in a list item / blockquote. A one-space `: orphan` after
/// a blank line stays an orphan paragraph.
///
/// Lines that look like markers but fail those rules have their
/// colon parked as a placeholder control byte (same byte length,
/// so every source range stays valid; restored to `:` in spans and
/// block sources after parsing, like the currency placeholder in
/// [`preprocess_math_delimiters`]). Returns the rewritten text and
/// the placeholder used, or the original text and `None` when
/// nothing needed rewriting. Fenced code and YAML front matter are
/// left alone; a rewritten colon inside indented code / raw HTML
/// is restored from the original source afterwards.
fn guard_definition_list_markers(text: &str) -> (Cow<'_, str>, Option<char>) {
    // Strip container prefixes (`> ` quote markers, any indent) and
    // return the remaining line content plus the byte offset of the
    // first content byte within the line.
    fn strip_containers(line: &str) -> (usize, &str) {
        let mut rest = line;
        loop {
            let trimmed = rest.trim_start_matches([' ', '\t']);
            if let Some(after) = trimmed.strip_prefix('>') {
                rest = after.strip_prefix(' ').unwrap_or(after);
            } else {
                return (line.len() - trimmed.len(), trimmed);
            }
        }
    }
    // Fast path: a marker colon is the first content byte of its
    // line after container prefixes, so everything between the
    // line start and the colon is spaces/tabs/`>`. When no colon
    // in the document has that shape, no position can be recorded
    // and the per-line scan below is skipped entirely (it ran on
    // every parse, chunk and incremental slice).
    {
        let bytes = text.as_bytes();
        let mut from = 0;
        let mut possible = false;
        while let Some(rel) = text[from..].find(':') {
            let at = from + rel;
            let mut i = at;
            while i > 0 && matches!(bytes[i - 1], b' ' | b'\t' | b'>') {
                i -= 1;
            }
            if i == 0 || bytes[i - 1] == b'\n' {
                possible = true;
                break;
            }
            from = at + 1;
        }
        if !possible {
            return (Cow::Borrowed(text), None);
        }
    }
    let mut positions: Vec<usize> = Vec::new();
    let mut prev_blank = true; // start of document: no term above
    let mut fence: Option<(u8, usize)> = None;
    // Front matter only when a closing delimiter actually exists:
    // a document opening with `---` / `+++` and never closing it is
    // a thematic break plus body (pulldown-cmark agrees), so the
    // guard must stay active for the whole document instead of
    // treating every line as metadata. The closer must match the
    // opener (`---` closes with `---` / `...`, `+++` with `+++`).
    let front_matter_closers: &[&str] = match text.lines().next() {
        Some("---") => &["---", "..."],
        Some("+++") => &["+++"],
        _ => &[],
    };
    let has_front_matter = !front_matter_closers.is_empty()
        && text
            .lines()
            .skip(1)
            .any(|l| front_matter_closers.contains(&l));
    let mut in_front_matter = false;
    let mut offset = 0usize;
    for (idx, line) in text.split_inclusive('\n').enumerate() {
        let line_start = offset;
        offset += line.len();
        let content = line.trim_end_matches(['\n', '\r']);
        // YAML/TOML front matter at the very start: not Markdown body.
        if idx == 0 && has_front_matter {
            in_front_matter = true;
            prev_blank = true;
            continue;
        }
        if in_front_matter {
            if front_matter_closers.contains(&content) {
                in_front_matter = false;
            }
            prev_blank = true;
            continue;
        }
        let (indent, rest) = strip_containers(content);
        // Fenced code: track ``` / ~~~ runs indented at most 3
        // spaces past the container prefix.
        let fence_run = |ch: u8| rest.bytes().take_while(|&c| c == ch).count();
        let mut fence_line = fence.is_some();
        match fence {
            None => {
                if indent <= 3 {
                    for ch in [b'`', b'~'] {
                        let n = fence_run(ch);
                        if n >= 3 {
                            fence = Some((ch, n));
                            fence_line = true;
                            break;
                        }
                    }
                }
            }
            Some((ch, n)) => {
                if fence_run(ch) >= n && rest[n..].trim().is_empty() {
                    fence = None;
                }
            }
        }
        if fence_line {
            prev_blank = false;
            continue;
        }
        if let Some(after_colon) = rest.strip_prefix(':') {
            // Tight marker: adjacent to its term, colon + space/tab.
            // Loose (Pandoc) marker: blank line, then colon + three
            // spaces. Where no term precedes it (document start,
            // after a heading / thematic break / code block) the
            // loose form is let through unparked and pulldown-cmark
            // itself leaves it a plain paragraph, so no extra state
            // is needed here; the one-space orphan is still parked.
            let valid_marker = !after_colon.trim().is_empty()
                && ((!prev_blank
                    && (after_colon.starts_with(' ') || after_colon.starts_with('\t')))
                    || after_colon.starts_with("   "));
            if !valid_marker {
                positions.push(line_start + indent);
            }
        }
        // A heading / thematic break cannot be a definition term,
        // and a blank line breaks tight adjacency: a one-space
        // marker after either is an orphan, not a definition.
        prev_blank = rest.trim().is_empty()
            || rest.starts_with('#')
            || matches!(rest.trim(), "---" | "***" | "___");
    }
    if positions.is_empty() {
        return (Cow::Borrowed(text), None);
    }
    // Pick a placeholder byte absent from the text (and not the
    // currency placeholder `\u{2}`).
    let Some(placeholder) = ['\u{3}', '\u{4}', '\u{5}', '\u{6}', '\u{7}', '\u{e}', '\u{f}']
        .into_iter()
        .find(|c| !text.contains(*c))
    else {
        return (Cow::Borrowed(text), None);
    };
    let mut out = text.as_bytes().to_vec();
    for pos in positions {
        out[pos] = placeholder as u8;
    }
    match String::from_utf8(out) {
        Ok(s) => (Cow::Owned(s), Some(placeholder)),
        Err(_) => (Cow::Borrowed(text), None),
    }
}

/// Body of a fenced block's source (lines between the
/// opening and closing fences; unclosed = to the end).
/// A fence nested in a blockquote keeps the container
/// prefix on its body/closing source lines (`> x^2`,
/// `> ``` `); that prefix is stripped from each body line
/// so the TeX is not corrupted by `>` markers (R7
/// review). Only as many quote levels / indent columns as
/// the fence lines themselves carry are stripped, so TeX
/// that legitimately starts with `>` inside a top-level
/// fence survives.
fn fence_body(source: &str) -> String {
    let mut lines: Vec<&str> = source.lines().collect();
    if lines.is_empty() {
        return String::new();
    }
    let opening = lines.remove(0);
    // Container shape of the opening line: quote levels and
    // the indent before the fence itself (list nesting).
    let mut rest = opening;
    let mut quote_levels = 0usize;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t']);
        match trimmed.strip_prefix('>') {
            Some(after) => {
                quote_levels += 1;
                rest = after.strip_prefix(' ').unwrap_or(after);
            }
            None => {
                rest = trimmed;
                break;
            }
        }
    }
    let mut fence_indent = opening.len() - opening.trim_start_matches([' ', '\t']).len();
    // The block source range starts at the fence itself, so
    // a quoted fence's opening line carries no `>` while
    // every following line does (measured: source is
    // "```math\n> x^2\n> ```"). The closing fence line
    // then carries the container shape instead.
    if quote_levels == 0 {
        if let Some(last) = lines.last() {
            let mut rest = *last;
            let mut levels = 0usize;
            loop {
                let trimmed = rest.trim_start_matches([' ', '\t']);
                match trimmed.strip_prefix('>') {
                    Some(after) => {
                        levels += 1;
                        rest = after.strip_prefix(' ').unwrap_or(after);
                    }
                    None => {
                        rest = trimmed;
                        break;
                    }
                }
            }
            if rest.starts_with("```") || rest.starts_with("~~~") {
                quote_levels = levels;
                if fence_indent == 0 && levels == 0 {
                    fence_indent =
                        last.len() - last.trim_start_matches([' ', '\t']).len();
                }
            }
        }
    }
    fn strip_container<'a>(line: &'a str, quote_levels: usize, fence_indent: usize) -> &'a str {
        let mut s = line;
        for _ in 0..quote_levels {
            let trimmed = s.trim_start_matches([' ', '\t']);
            match trimmed.strip_prefix('>') {
                Some(after) => s = after.strip_prefix(' ').unwrap_or(after),
                // Lazy continuation line without the marker:
                // keep it as-is rather than eating content.
                None => break,
            }
        }
        if quote_levels == 0 && fence_indent > 0 {
            // List-nested fence: body lines carry the same
            // indent; strip up to that many columns.
            let mut n = 0;
            while n < fence_indent && s.as_bytes().get(n) == Some(&b' ') {
                n += 1;
            }
            s = &s[n..];
        }
        s
    }
    let _ = rest;
    let mut body: Vec<&str> = lines
        .iter()
        .map(|l| strip_container(l, quote_levels, fence_indent))
        .collect();
    if body
        .last()
        .is_some_and(|l| l.trim_start().starts_with("```") || l.trim_start().starts_with("~~~"))
    {
        body.pop();
    }
    body.join("\n")
}

/// Expand the common physics-package macros Typora's
/// MathJax physics extension provides (\\qty, \\abs,
/// \\norm, \\dv, \\pdv, \\bra, \\ket, \\braket) into
/// plain TeX our renderer understands. Only runs when
/// the physics switch is on (R7 D-23).
pub(crate) fn expand_physics(tex: &str) -> String {
    fn arg(s: &str, mut i: usize) -> Option<(&str, usize)> {
        let b = s.as_bytes();
        while i < b.len() && b[i] == b' ' {
            i += 1;
        }
        if i >= b.len() || b[i] != b'{' {
            return None;
        }
        let mut depth = 0usize;
        let start = i + 1;
        while i < b.len() {
            match b[i] {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((&s[start..i], i + 1));
                    }
                }
                _ => {}
            }
            i += 1;
        }
        None
    }
    let mut out = String::with_capacity(tex.len());
    let mut rest = tex;
    loop {
        let Some(pos) = rest.find('\\') else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        let name_len = after.bytes().take_while(|c| c.is_ascii_alphabetic()).count();
        let name = &after[..name_len];
        let args_at = pos + 1 + name_len;
        let expanded: Option<(String, usize)> = match name {
            "qty" => arg(rest, args_at).and_then(|(a, n)| {
                arg(rest, n).map(|(b, m)| (format!("{a}\\,\\mathrm{{{b}}}"), m))
            }),
            "abs" => arg(rest, args_at).map(|(a, n)| (format!("|{a}|"), n)),
            "norm" => arg(rest, args_at).map(|(a, n)| (format!("\\|{a}\\|"), n)),
            "dv" => arg(rest, args_at).and_then(|(a, n)| {
                arg(rest, n).map(|(b, m)| (format!("\\frac{{d{a}}}{{d{b}}}"), m))
            }),
            "pdv" => arg(rest, args_at).and_then(|(a, n)| {
                arg(rest, n)
                    .map(|(b, m)| (format!("\\frac{{\\partial {a}}}{{\\partial {b}}}"), m))
            }),
            "bra" => arg(rest, args_at).map(|(a, n)| (format!("\\langle {a}|"), n)),
            "ket" => arg(rest, args_at).map(|(a, n)| (format!("|{a}\\rangle"), n)),
            "braket" => arg(rest, args_at).and_then(|(a, n)| {
                arg(rest, n).map(|(b, m)| (format!("\\langle {a}|{b}\\rangle"), m))
            }),
            _ => None,
        };
        match expanded {
            Some((text, next)) => {
                out.push_str(&expand_physics(&text));
                rest = &rest[next..];
            }
            None => {
                out.push('\\');
                rest = &rest[pos + 1..];
            }
        }
    }
    out
}

fn preprocess_math_delimiters<'a>(text: &'a str, ext: &Extensions) -> (Cow<'a, str>, Option<char>) {
    // Borrowed when there is nothing to rewrite: the common case
    // used to copy the whole document on every parse (per chunk /
    // incremental slice too).
    // Also run for a currency amount glued to display math
    // (`$10$$x$$`): pulldown pairs the price `$` with the display
    // opener and swallows the amount into math. Parking the price
    // `$` (below) keeps both intact.
    let glued_currency = text.contains("$$")
        && text
            .as_bytes()
            .windows(2)
            .any(|w| w[0] == b'$' && w[1].is_ascii_digit());
    if !(ext.latex_delimiters && (text.contains("\\(") || text.contains("\\[")))
        && !(ext.legacy_inline_math && text.contains("$ "))
        && !glued_currency
    {
        return (Cow::Borrowed(text), None);
    }
    // Currency placeholder: a control byte absent from the text,
    // so a literal U+0002 the author wrote is never rewritten to
    // `$` on restore (v17; previously always U+0002).
    let currency_ph = ['\u{2}', '\u{3}', '\u{4}', '\u{5}', '\u{6}', '\u{7}', '\u{e}', '\u{f}']
        .into_iter()
        .find(|c| !text.contains(*c));
    let mut currency_used = false;
    let b = text.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0usize;
    // YAML front matter at the very start.
    if text.starts_with("---\n") || text.starts_with("---\r\n") {
        if let Some(end) = text[3..].find("\n---") {
            i = 3 + end + 4;
        }
    }
    let mut fence: Option<(u8, usize)> = None;
    // Link destination ranges `](...)` queued while scanning the
    // link text (math there converts; the destination must not).
    let mut skip_ranges: Vec<(usize, usize)> = Vec::new();
    while i < b.len() {
        if let Some(&(_, end)) = skip_ranges.iter().find(|&&(s, e)| i >= s && i < e) {
            i = end;
            continue;
        }
        // Fenced code blocks: track at line starts.
        if i == 0 || b[i - 1] == b'\n' {
            let line_end = text[i..].find('\n').map(|e| i + e).unwrap_or(b.len());
            let line = text[i..line_end].trim_start();
            let fence_run = |ch: u8| -> usize {
                line.bytes().take_while(|&c| c == ch).count()
            };
            let mut fence_line = fence.is_some();
            match fence {
                None => {
                    for ch in [b'`', b'~'] {
                        let n = fence_run(ch);
                        if n >= 3 {
                            fence = Some((ch, n));
                            fence_line = true;
                            break;
                        }
                    }
                }
                Some((ch, n)) => {
                    if fence_run(ch) >= n {
                        fence = None;
                    }
                }
            }
            if fence_line {
                i = if line_end < b.len() { line_end + 1 } else { line_end };
                continue;
            }
        }
        match b[i] {
            // Image `![alt](url)`: alt text and destination stay
            // literal — converting `\(` there would leak `$` into
            // the alt and break the URL. Link `[text](url)`: math
            // in the text still converts, the destination (with
            // any escaped `\(` parens) is queued as a skip range.
            b'!' if i + 1 < b.len() && b[i + 1] == b'[' => {
                match find_link_text_close(b, i + 1)
                    .filter(|&close| b.get(close + 1) == Some(&b'('))
                    .and_then(|close| find_link_dest_end(b, close + 1))
                {
                    Some(end) => i = end,
                    None => i += 1,
                }
            }
            b'[' => {
                // Link reference definition at line start
                // (`[id]: url\(x\)`): the destination runs to the
                // end of the line and must not convert. Footnote
                // definitions (`[^1]: ... \(x\)`) are prose and
                // do convert.
                let line_start = text[..i].rfind('\n').map(|p| p + 1).unwrap_or(0);
                let prefix = &text[line_start..i];
                let at_block_start = prefix.trim_start_matches([' ', '>']).is_empty()
                    && prefix.len() <= 8;
                if at_block_start && b.get(i + 1) != Some(&b'^') {
                    if let Some(close) = find_link_text_close(b, i) {
                        if b.get(close + 1) == Some(&b':') {
                            let line_end = text[i..]
                                .find('\n')
                                .map(|e| i + e)
                                .unwrap_or(b.len());
                            i = line_end;
                            continue;
                        }
                    }
                }
                match find_link_text_close(b, i)
                    .filter(|&close| b.get(close + 1) == Some(&b'('))
                    .and_then(|close| find_link_dest_end(b, close + 1).map(|end| (close, end)))
                {
                    Some((close, end)) => {
                        skip_ranges.push((close, end));
                        i += 1;
                    }
                    None => i += 1,
                }
            }
            // Inline HTML tag / autolink: attribute values are not
            // math (`<span title="\(x\)">`).
            b'<' if i + 1 < b.len()
                && (b[i + 1].is_ascii_alphabetic() || matches!(b[i + 1], b'/' | b'!' | b'?')) =>
            {
                let line_end = text[i..].find('\n').map(|e| i + e).unwrap_or(b.len());
                match text[i..line_end].find('>') {
                    Some(rel) => i += rel + 1,
                    None => i += 1,
                }
            }
            b'\\' if ext.latex_delimiters && i + 1 < b.len() && (b[i + 1] == b'(' || b[i + 1] == b'[') => {
                let open = b[i + 1];
                let close = if open == b'(' { b')' } else { b']' };
                // Find the matching close delimiter.
                let mut j = i + 2;
                let mut found = None;
                while j + 1 < b.len() {
                    if b[j] == b'\\' && b[j + 1] == close && b[j - 1] != b'\\' {
                        found = Some(j);
                        break;
                    }
                    j += 1;
                }
                let valid = found.map(|j| {
                    let content = &text[i + 2..j];
                    if content.trim().is_empty()
                        || content.contains('$')
                        || content.contains("\n\n")
                        || content.contains("\r\n\r\n")
                    {
                        return false;
                    }
                    // `\[not link\]` mid-paragraph is escaped
                    // brackets holding prose, not display math.
                    // The prose test is deliberately tight so real
                    // TeX written with bare names survives: every
                    // word must be at least three letters (single-
                    // and two-letter words are variables: `\[x y\]`),
                    // no word may be a Greek-letter name (`\[alpha
                    // beta\]`, also in a list item), and words are
                    // letters with at most internal apostrophes
                    // (`\[don't stop\]` is prose). CJK words count
                    // from two characters, as each carries a
                    // syllable/morpheme. `\[x+y\]`, `\[x + y\]` and
                    // a whole-paragraph `\[...\]` (display position)
                    // stay math.
                    if open == b'[' {
                        const GREEK_NAMES: &[&str] = &[
                            "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta",
                            "theta", "iota", "kappa", "lambda", "mu", "nu", "xi", "omicron",
                            "pi", "rho", "sigma", "tau", "upsilon", "phi", "chi", "psi",
                            "omega", "varepsilon", "vartheta", "varpi", "varrho", "varsigma",
                            "varphi", "varkappa", "digamma",
                        ];
                        let line_start =
                            text[..i].rfind('\n').map(|p| p + 1).unwrap_or(0);
                        let before = &text[line_start..i];
                        let line_end = text[j + 2..]
                            .find('\n')
                            .map(|e| j + 2 + e)
                            .unwrap_or(text.len());
                        let after = &text[j + 2..line_end];
                        let display_position =
                            before.trim_start_matches([' ', '>']).is_empty()
                                && after.trim().is_empty();
                        let words: Vec<&str> = content.split_whitespace().collect();
                        let prose = words.len() >= 2
                            && words.iter().all(|w| {
                                let w = w.trim_matches(|c: char| {
                                    matches!(
                                        c,
                                        '.' | ',' | ';' | ':' | '!' | '?' | '"' | '\''
                                            | '\u{201c}' | '\u{201d}' | '\u{2018}'
                                            | '\u{2019}'
                                    )
                                });
                                let letters = w.chars().filter(|c| c.is_alphabetic()).count();
                                let cjk = w.chars().any(|c| {
                                    matches!(c,
                                        '\u{3040}'..='\u{30ff}'
                                        | '\u{3400}'..='\u{9fff}'
                                        | '\u{ac00}'..='\u{d7af}')
                                });
                                !w.is_empty()
                                    && w.chars().next().is_some_and(|c| c.is_alphabetic())
                                    && w.chars().last().is_some_and(|c| c.is_alphabetic())
                                    && w.chars().all(|c| {
                                        c.is_alphabetic() || c == '\'' || c == '\u{2019}'
                                    })
                                    && (letters >= 3 || (cjk && letters >= 2))
                                    && !GREEK_NAMES
                                        .contains(&w.to_ascii_lowercase().as_str())
                            });
                        if prose && !display_position {
                            return false;
                        }
                    }
                    true
                }).unwrap_or(false);
                if let (true, Some(j)) = (valid, found) {
                    // Multi-line `\(x +\n y\)`: pulldown-cmark does
                    // not recognise `$ ... $` spanning a newline
                    // (the `$`s would leak as literal text), so fold
                    // newlines inside the formula to spaces — byte
                    // length is preserved and block sources are
                    // restored from the original afterwards.
                    for k in i + 2..j {
                        if out[k] == b'\n' || out[k] == b'\r' {
                            out[k] = b' ';
                        }
                    }
                    if open == b'(' {
                        out[i] = b'$';
                        out[i + 1] = b' ';
                        out[j] = b' ';
                        out[j + 1] = b'$';
                    } else {
                        out[i] = b'$';
                        out[i + 1] = b'$';
                        out[j] = b'$';
                        out[j + 1] = b'$';
                    }
                    i = j + 2;
                    continue;
                }
                i += 2;
            }
            // Escaped punctuation (\\, \$, \`, \( handled above when
            // it opens math): never a delimiter.
            b'\\' if i + 1 < b.len() && b[i + 1].is_ascii_punctuation() => {
                i += 2;
            }
            // Inline code span: skip to the matching backtick run.
            b'`' => {
                let run = b[i..].iter().take_while(|&&c| c == b'`').count();
                let mut j = i + run;
                let mut closed = None;
                while j < b.len() {
                    if b[j] == b'`' {
                        let r = b[j..].iter().take_while(|&&c| c == b'`').count();
                        if r == run {
                            closed = Some(j + r);
                            break;
                        }
                        j += r;
                    } else {
                        j += 1;
                    }
                }
                i = closed.unwrap_or(i + run);
            }
            // Existing dollar math: skip its content so \( inside
            // stays a TeX command. Currency ($5 and $10) is not math:
            // a closing $ followed by a digit rejects the pair.
            b'$' => {
                if ext.legacy_inline_math
                    && b.get(i + 1) == Some(&b' ')
                    && b.get(i + 2).is_some_and(|c| *c != b' ' && *c != b'\n')
                {
                    // Legacy inline parser (Typora compat
                    // mode): `$ x $` is math. Shift the
                    // content left over the padding spaces
                    // and move the closing $ up, padding
                    // after it — byte length is preserved.
                    let line_end = text[i..].find('\n').map(|e| i + e).unwrap_or(b.len());
                    if let Some(rel) = text[i + 2..line_end].find(" $") {
                        let close = i + 2 + rel; // space before $
                        let content = &text[i + 2..close];
                        if !content.contains('$') && !content.trim().is_empty() {
                            let n = content.len();
                            out[i + 1..i + 1 + n].copy_from_slice(content.as_bytes());
                            out[i + 1 + n] = b'$';
                            for k in i + 2 + n..close + 2 {
                                out[k] = b' ';
                            }
                            i = close + 2;
                            continue;
                        }
                    }
                    i += 1;
                } else if i + 1 < b.len() && b[i + 1] == b'$' {
                    // Display math $$...$$ (may span lines).
                    let mut j = i + 2;
                    let mut closed = None;
                    while j + 1 < b.len() {
                        if b[j] == b'$' && b[j + 1] == b'$' {
                            closed = Some(j + 2);
                            break;
                        }
                        j += 1;
                    }
                    i = closed.unwrap_or(i + 2);
                } else if b.get(i + 1).is_some_and(|c| c.is_ascii_digit()) && {
                    // Amount directly followed by `$$`: a price
                    // glued to display math, not inline math.
                    let mut j = i + 1;
                    while j < b.len() && (b[j].is_ascii_digit() || matches!(b[j], b'.' | b',')) {
                        j += 1;
                    }
                    while j > i + 1 && matches!(b[j - 1], b'.' | b',') {
                        j -= 1;
                    }
                    b.get(j) == Some(&b'$') && b.get(j + 1) == Some(&b'$')
                } {
                    if let Some(ph) = currency_ph {
                        out[i] = ph as u8;
                        currency_used = true;
                    }
                    i += 1;
                } else {
                    let mut j = i + 1;
                    let mut closed = None;
                    while j < b.len() && b[j] != b'\n' {
                        if b[j] == b'$' {
                            let after_digit =
                                b.get(j + 1).map(|c| c.is_ascii_digit()).unwrap_or(false);
                            let content = &text[i + 1..j];
                            if !after_digit
                                && !content.is_empty()
                                && !content.starts_with(char::is_whitespace)
                                && !content.ends_with(char::is_whitespace)
                            {
                                closed = Some(j + 1);
                            }
                            break;
                        }
                        j += 1;
                    }
                    match closed {
                        Some(end) => i = end,
                        None => {
                            // A currency amount ($5, $10) must not
                            // pair with a converted \\( delimiter:
                            // park it as a placeholder byte, restored
                            // to `$` in the spans after parsing.
                            if b.get(i + 1).map(|c| c.is_ascii_digit()).unwrap_or(false) {
                                if let Some(ph) = currency_ph {
                                    out[i] = ph as u8;
                                    currency_used = true;
                                }
                            }
                            i += 1;
                        }
                    }
                }
            }
            _ => {
                i += 1;
            }
        }
    }
    // Replacements are ASCII-for-ASCII at the same offsets, so the
    // result is still valid UTF-8.
    let cow = match String::from_utf8(out) {
        Ok(s) => Cow::Owned(s),
        Err(_) => Cow::Borrowed(text),
    };
    (cow, currency_used.then_some(currency_ph).flatten())
}

/// Restore block `source` fields from the original text after
/// [`preprocess_math_delimiters`] (same byte length, so ranges line
/// up): editing a block shows the author's `\(` again, not `$ `.
fn restore_block_sources(blocks: &mut [Block], original: &str) {
    for block in blocks {
        if block.source_end <= original.len() && block.source_start <= block.source_end {
            // Only re-allocate when preprocessing actually changed
            // this block's source; most blocks are untouched.
            let want = &original[block.source_start..block.source_end];
            if block.source != want {
                block.source = want.to_string();
            }
        }
        restore_block_sources(&mut block.children, original);
        for item in &mut block.items {
            restore_block_sources(&mut item.children, original);
        }
    }
}


/// Restore preprocessing placeholders in span text / links /
/// images: currency `$` (see [`preprocess_math_delimiters`]) and,
/// when the definition-list guard rewrote a colon, that placeholder
/// back to `:`. Each placeholder is `Some` only when the matching
/// rewrite actually parked a byte, so literal control characters
/// in the source survive untouched.
fn fix(
    s: &mut String,
    dl_placeholder: Option<char>,
    currency_placeholder: Option<char>,
) {
    if let Some(ph) = currency_placeholder {
        if s.contains(ph) {
            *s = s.replace(ph, "$");
        }
    }
    if let Some(ph) = dl_placeholder {
        if s.contains(ph) {
            *s = s.replace(ph, ":");
        }
    }
}
fn fix_placeholder_spans(
    spans: &mut [InlineSpan],
    dl_placeholder: Option<char>,
    currency_placeholder: Option<char>,
) {
    for span in spans {
        // Verbatim degraded spans already hold the author's
        // text; a literal placeholder byte in it is theirs.
        if span.raw_source {
            continue;
        }
        fix(&mut span.text, dl_placeholder, currency_placeholder);
        // A parked colon can be the opening colon of an emoji
        // shortcode (`:smile:` at line start): it was not a
        // colon while spans were built, so expand now. Code /
        // math / verbatim spans never expand emoji.
        if dl_placeholder.is_some()
            && !span.code
            && !span.math
            && !span.raw_source
            && span.image.is_none()
            && span.text.contains(':')
        {
            span.text = emoji_replace(&span.text);
        }
        if let Some(link) = &mut span.link {
            fix(link, dl_placeholder, currency_placeholder);
        }
        if let Some(title) = &mut span.link_title {
            fix(title, dl_placeholder, currency_placeholder);
        }
        if let Some(img) = &mut span.image {
            fix(&mut img.alt, dl_placeholder, currency_placeholder);
            fix(&mut img.url, dl_placeholder, currency_placeholder);
        }
    }
}

fn restore_placeholders(
    blocks: &mut [Block],
    footnotes: &mut [Footnote],
    headings: &mut [HeadingInfo],
    dl_placeholder: Option<char>,
    currency_placeholder: Option<char>,
) {
    fn walk(
        blocks: &mut [Block],
        dl_placeholder: Option<char>,
        currency_placeholder: Option<char>,
    ) {
        for block in blocks {
            fix_placeholder_spans(&mut block.spans, dl_placeholder, currency_placeholder);
            if let Some(code) = &mut block.indented_code {
                fix(code, dl_placeholder, currency_placeholder);
            }
            for row in &mut block.rows {
                for cell in row {
                    fix_placeholder_spans(cell, dl_placeholder, currency_placeholder);
                }
            }
            for item in &mut block.items {
                fix_placeholder_spans(&mut item.spans, dl_placeholder, currency_placeholder);
                walk(&mut item.children, dl_placeholder, currency_placeholder);
            }
            walk(&mut block.children, dl_placeholder, currency_placeholder);
        }
    }
    walk(blocks, dl_placeholder, currency_placeholder);
    for footnote in footnotes {
        fix_placeholder_spans(&mut footnote.spans, dl_placeholder, currency_placeholder);
    }
    for heading in headings {
        fix(&mut heading.text, dl_placeholder, currency_placeholder);
    }
}

/// Visit every math TeX string in document order (Math blocks and
/// math spans, including tables / lists / quotes). A block with
/// children carries a flattened copy of their spans; that copy is
/// rebuilt from the children instead of visited twice.
fn walk_math_tex(blocks: &mut [Block], f: &mut dyn FnMut(&mut String)) {
    for block in blocks {
        if let BlockKind::Math { tex } = &mut block.kind {
            f(tex);
        }
        let has_children = !block.children.is_empty();
        // A Math block's spans duplicate its kind tex; visit once.
        if !has_children && !matches!(block.kind, BlockKind::Math { .. }) {
            for span in &mut block.spans {
                if span.math {
                    f(&mut span.text);
                }
            }
        }
        for row in &mut block.rows {
            for cell in row {
                for span in cell {
                    if span.math {
                        f(&mut span.text);
                    }
                }
            }
        }
        for item in &mut block.items {
            for span in &mut item.spans {
                if span.math {
                    f(&mut span.text);
                }
            }
            walk_math_tex(&mut item.children, f);
        }
        walk_math_tex(&mut block.children, f);
        if has_children && !block.spans.is_empty() {
            block.spans = flatten_spans(&block.children);
        }
    }
}

fn contains_numbered_env(tex: &str) -> bool {
    [
        "\\begin{align}",
        "\\begin{flalign}",
        "\\begin{eqnarray}",
        "\\begin{alignat}",
        "\\begin{xalignat}",
        "\\begin{gather}",
        "\\begin{equation}",
        "\\begin{multline}",
    ]
    .iter()
    .any(|e| tex.contains(e))
}

/// Document-level TeX pass: macros defined in one formula block are
/// expanded in later blocks, `\ref`/`\eqref` resolve against every
/// `\label` in the document (forward references included, also in
/// plain text), and `align`-style numbering continues across blocks
/// (via an injected `\setcounter{equation}{n}`; authors can reset
/// it themselves with the same command in any math block). The
/// stored TeX is rewritten, so GUI / HTML / PDF all agree; block
/// `source` keeps the author's original text.
fn apply_document_tex(blocks: &mut [Block], footnotes: &mut [Footnote]) {
    let mut texes: Vec<String> = Vec::new();
    walk_math_tex(blocks, &mut |t| texes.push(t.clone()));
    if texes.is_empty() {
        return;
    }
    // Pass 1: collect macros, labels and the counter progression.
    let mut ctx = crate::tex::TexContext::new();
    let mut starts: Vec<usize> = Vec::with_capacity(texes.len());
    for t in &texes {
        starts.push(ctx.eq_counter);
        let _ = crate::tex::parse_tex_with_context(t, &mut ctx);
    }
    let labels = ctx.labels.clone();
    // Pass 2: expand macros in order, resolve refs, pin numbering.
    let mut macros = std::collections::HashMap::new();
    let transformed: Vec<String> = texes
        .iter()
        .zip(starts.iter())
        .map(|(t, start)| {
            let expanded = crate::tex::expand_tex_macros(t, &mut macros);
            let resolved = crate::tex::resolve_tex_refs(&expanded, &labels);
            let trimmed = resolved.trim().to_string();
            if *start > 0 && contains_numbered_env(&trimmed) {
                format!("\\setcounter{{equation}}{{{}}}{}", start, trimmed)
            } else {
                trimmed
            }
        })
        .collect();
    let mut iter = transformed.into_iter();
    walk_math_tex(blocks, &mut |t| {
        *t = iter.next().unwrap_or_default();
    });
    // Plain-text \ref / \eqref (outside math) resolve too.
    fn resolve_plain(blocks: &mut [Block], labels: &std::collections::HashMap<String, String>) {
        for block in blocks {
            for span in &mut block.spans {
                if !span.math && !span.code && !span.raw_source && span.text.contains('\\') {
                    span.text = crate::tex::resolve_tex_refs(&span.text, labels);
                }
            }
            for row in &mut block.rows {
                for cell in row {
                    for span in cell {
                        if !span.math && !span.code && !span.raw_source && span.text.contains('\\') {
                            span.text = crate::tex::resolve_tex_refs(&span.text, labels);
                        }
                    }
                }
            }
            for item in &mut block.items {
                for span in &mut item.spans {
                    if !span.math && !span.code && !span.raw_source && span.text.contains('\\') {
                        span.text = crate::tex::resolve_tex_refs(&span.text, labels);
                    }
                }
                resolve_plain(&mut item.children, labels);
            }
            resolve_plain(&mut block.children, labels);
        }
    }
    if !labels.is_empty() {
        resolve_plain(blocks, &labels);
    }
    // Footnote spans are a second copy of the definition blocks.
    // Sync them from the (already transformed) FootnoteDef blocks
    // so the macro scope is the one at the definition's position
    // in the document — expanding with the final macro table made
    // the footnote list disagree with the definition block when a
    // macro was redefined after the definition.
    fn collect_footnote_defs(
        blocks: &[Block],
        out: &mut std::collections::HashMap<usize, Vec<InlineSpan>>,
    ) {
        for block in blocks {
            if matches!(block.kind, BlockKind::FootnoteDef { .. }) {
                out.insert(block.source_start, block.spans.clone());
            }
            collect_footnote_defs(&block.children, out);
            for item in &block.items {
                collect_footnote_defs(&item.children, out);
            }
        }
    }
    let mut def_spans = std::collections::HashMap::new();
    collect_footnote_defs(blocks, &mut def_spans);
    for footnote in footnotes {
        if let Some(spans) = def_spans.get(&footnote.source_start) {
            footnote.spans = spans.clone();
            continue;
        }
        // No matching definition block (should not happen): fall
        // back to expanding with the final macro table.
        for span in &mut footnote.spans {
            if span.math {
                let mut m = macros.clone();
                let expanded = crate::tex::expand_tex_macros(&span.text, &mut m);
                span.text = crate::tex::resolve_tex_refs(&expanded, &labels)
                    .trim()
                    .to_string();
            } else if !span.code && span.text.contains('\\') && !labels.is_empty() {
                span.text = crate::tex::resolve_tex_refs(&span.text, &labels);
            }
        }
    }
}

/// - With `ext.inline_math` on, a whole-paragraph `$$...$$` / `\[...\]`
///   becomes a `Math` block; `$...$` inside text becomes a math span.
/// - With `ext.diagrams` on, ```mermaid / ```sequence / ```flow code
///   blocks become `Diagram` blocks.
/// - With `ext.callouts` on, `> [!NOTE]` etc. become `Callout` blocks.
/// - With the sub/sup/highlight switches on, `~...~` / `^...^` /
///   `==...==` become flagged spans, including word-internal forms
///   (`H~2~O`, `X^2^`) that pulldown-cmark rejects.
/// - Emoji shortcodes (`:smile:` etc.) are expanded in plain text spans.
/// Does `text` use document-level TeX state (macro definitions,
/// labels/refs, equation counters or numbered environments)? Such
/// state is order-dependent across the whole document: the parallel
/// parser must not split it into chunks and the incremental parser
/// must not splice a slice into a previously transformed document
/// (macros / numbering / refs outside the slice would go stale).
/// Conservative substring scan — a false positive (e.g. `\let` in
/// prose, a marker inside a code fence) only costs the slower
/// full/single-threaded parse, never correctness.
pub(crate) fn has_document_tex(text: &str) -> bool {
    // Single pass over backslash positions (memchr-accelerated
    // `find`) instead of one full-text substring scan per marker:
    // this runs on every `parse` (twice, via `parse_parallel`) and
    // on both texts of every incremental edit, so 26 scans of a
    // multi-MB document dominated small-edit latency. The marker
    // set and semantics are unchanged.
    const MARKERS: &[&str] = &[
        "newcommand",
        "renewcommand",
        "providecommand",
        "DeclareRobustCommand",
        "def",
        "gdef",
        "edef",
        "xdef",
        "let",
        "label{",
        "ref{",
        "eqref",
        "cref{",
        "Cref{",
        "autoref{",
        "pageref{",
        "setcounter",
        "addtocounter",
        "begin{align",
        "begin{gather}",
        "begin{equation}",
        "begin{multline}",
        "begin{flalign}",
        "begin{eqnarray}",
        "begin{alignat",
        "begin{xalignat",
    ];
    let mut from = 0;
    while let Some(rel) = text[from..].find('\\') {
        let rest = &text[from + rel + 1..];
        // Cheap second-byte dispatch: most backslashes in prose /
        // code start none of the markers.
        let candidates: &[&str] = match rest.as_bytes().first() {
            Some(b'n') => &MARKERS[0..1],
            Some(b'r') => &["renewcommand", "ref{"],
            Some(b'p') => &["providecommand", "pageref{"],
            Some(b'D') => &MARKERS[3..4],
            Some(b'd') => &MARKERS[4..5],
            Some(b'g') => &MARKERS[5..6],
            Some(b'e') => &["edef", "eqref"],
            Some(b'x') => &MARKERS[7..8],
            Some(b'l') => &["let", "label{"],
            Some(b'a') => &["autoref{", "addtocounter"],
            Some(b'c') => &MARKERS[12..13],
            Some(b'C') => &MARKERS[13..14],
            Some(b's') => &MARKERS[16..17],
            Some(b'b') => &MARKERS[18..],
            _ => &[],
        };
        if candidates.iter().any(|m| rest.starts_with(m)) {
            return true;
        }
        from += rel + 1;
    }
    false
}

// ---------------------------------------------------------------------------
// Strict-mode preprocessing (D-09).
//
// Typora's Markdown settings, as measured in R5: "Strict
// mode" on requires a space after heading markers; with it
// off, `#Title` parses as a heading, but `-item` / `1.item`
// are still not lists. "Unicode punctuation" on still
// leaves fullwidth syntax punctuation (＃＊－＞［］（）…)
// literal, so it rewrites nothing. Non-strict heading
// spacing is a source rewrite before the real parse, with
// every output byte mapped back to its original offset so
// block/span source ranges and `source` text stay in
// original coordinates. Fenced code, display math and YAML
// front matter are left untouched.
// ---------------------------------------------------------------------------

fn needs_syntax_rewrite(ext: &Extensions) -> bool {
    !ext.strict
}

/// Rewrite `text` for non-strict heading parsing.
/// Returns the rewritten text and a map from each output byte
/// offset to the original byte offset (plus a final sentinel
/// for the end offset).
fn rewrite_syntax(text: &str, ext: &Extensions) -> (String, Vec<usize>) {
    // (char, original byte start)
    let mut out: Vec<(char, usize)> = Vec::with_capacity(text.len());
    let mut in_fence: Option<(char, usize)> = None; // (fence char, run)
    let mut in_math = false;
    let mut in_yaml = false;
    let mut first_line = true;
    let mut offset = 0usize;
    while offset < text.len() {
        let line_end = text[offset..]
            .find('\n')
            .map(|i| offset + i)
            .unwrap_or(text.len());
        let line = &text[offset..line_end];
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        let fence_probe: &str = trimmed;
        let fence_run = |probe: &str| -> Option<(char, usize)> {
            if indent > 3 {
                return None;
            }
            let ch = probe.chars().next()?;
            if ch != '`' && ch != '~' {
                return None;
            }
            let run = probe.chars().take_while(|&c| c == ch).count();
            (run >= 3).then_some((ch, run))
        };
        let mut verbatim = false;
        if first_line && trimmed == "---" {
            in_yaml = true;
            verbatim = true;
        } else if in_yaml {
            verbatim = true;
            if trimmed == "---" || trimmed == "..." {
                in_yaml = false;
            }
        } else if let Some((fch, flen)) = in_fence {
            verbatim = true;
            if let Some((ch, run)) = fence_run(fence_probe) {
                if ch == fch && run >= flen {
                    in_fence = None;
                }
            }
        } else if in_math {
            verbatim = true;
            if trimmed.starts_with("$$") {
                in_math = false;
            }
        } else if let Some(f) = fence_run(fence_probe) {
            in_fence = Some(f);
        } else if trimmed.starts_with("$$") {
            in_math = true;
            verbatim = true;
        }
        first_line = false;
        if verbatim {
            for (b, c) in line.char_indices() {
                out.push((c, offset + b));
            }
        } else {
            rewrite_line(line, offset, ext, &mut out);
        }
        if line_end < text.len() {
            out.push(('\n', line_end));
            offset = line_end + 1;
        } else {
            offset = line_end;
        }
    }
    let mut rewritten = String::with_capacity(text.len());
    let mut map = Vec::with_capacity(text.len() + 1);
    for (c, orig) in out {
        for _ in 0..c.len_utf8() {
            map.push(orig);
        }
        rewritten.push(c);
    }
    map.push(text.len());
    (rewritten, map)
}

fn rewrite_line(
    line: &str,
    offset: usize,
    ext: &Extensions,
    out: &mut Vec<(char, usize)>,
) {
    // (char, original byte start). Fullwidth syntax
    // punctuation is never converted (D-09: Typora with
    // Unicode punctuation on still shows it literally).
    let mut chars: Vec<(char, usize)> = line
        .char_indices()
        .map(|(b, c)| (c, offset + b))
        .collect();
    // Non-strict marker spacing: find the marker position
    // after indentation and quote prefixes, and insert a
    // space after a heading marker glued to its content.
    // List markers are deliberately excluded: Typora with
    // strict off still does not parse `-item` as a list.
    if !ext.strict {
        let mut p = 0usize;
        while p < chars.len() && chars[p].0 == ' ' && p < 4 {
            p += 1;
        }
        // Quote prefixes: `>`, `>>`, `> >` (space optional in
        // either mode; only the inner marker needs help).
        loop {
            let mut q = p;
            while q < chars.len() && chars[q].0 == ' ' {
                q += 1;
            }
            if q < chars.len() && chars[q].0 == '>' {
                p = q + 1;
                if p < chars.len() && chars[p].0 == ' ' {
                    p += 1;
                }
            } else {
                break;
            }
        }
        if let Some(pos) = nonstrict_insert_pos(&chars, p) {
            let orig = chars[pos].1;
            chars.insert(pos, (' ', orig));
        }
    }
    out.extend(chars);
}

/// Index in `chars` where a space must be inserted so a glued
/// heading marker at `p` parses, or `None`.
fn nonstrict_insert_pos(chars: &[(char, usize)], p: usize) -> Option<usize> {
    let at = |i: usize| chars.get(i).map(|&(c, _)| c);
    if at(p)? != '#' {
        return None;
    }
    let mut n = 0usize;
    while at(p + n) == Some('#') {
        n += 1;
    }
    // `#Title` yes; `#######x` (7+), `# Title` and a bare
    // `#` no. `-item` / `1.item` never (D-09, see above).
    let glued = matches!(at(p + n), Some(c) if c != ' ' && c != '\t' && c != '#');
    (n <= 6 && glued).then_some(p + n)
}

/// Map every source offset in a document parsed from rewritten
/// text back to original coordinates, restoring block sources.
fn remap_rewritten(doc: &mut ParsedDoc, original: &str, map: &[usize]) {
    fn at(map: &[usize], pos: usize) -> usize {
        map.get(pos).copied().unwrap_or_else(|| *map.last().unwrap_or(&0))
    }
    fn spans(spans: &mut [InlineSpan], map: &[usize]) {
        for span in spans {
            span.source_start = at(map, span.source_start);
            span.source_end = at(map, span.source_end);
        }
    }
    fn remap_block(block: &mut Block, original: &str, map: &[usize]) {
        block.source_start = at(map, block.source_start);
        block.source_end = at(map, block.source_end);
        if block.source_start <= block.source_end
            && block.source_end <= original.len()
        {
            block.source =
                original[block.source_start..block.source_end].to_string();
        }
        spans(&mut block.spans, map);
        for child in &mut block.children {
            remap_block(child, original, map);
        }
        for item in &mut block.items {
            item.source_start = at(map, item.source_start);
            item.source_end = at(map, item.source_end);
            spans(&mut item.spans, map);
            for child in &mut item.children {
                remap_block(child, original, map);
            }
        }
        for row in &mut block.rows {
            for cell in row {
                spans(cell, map);
            }
        }
    }
    for b in &mut doc.blocks {
        remap_block(b, original, map);
    }
    for h in &mut doc.headings {
        h.source_start = at(map, h.source_start);
    }
    for f in &mut doc.footnotes {
        f.source_start = at(map, f.source_start);
        spans(&mut f.spans, map);
    }
}

pub fn parse(text: &str, ext: &Extensions) -> ParsedDoc {
    if needs_syntax_rewrite(ext) {
        let (rewritten, map) = rewrite_syntax(text, ext);
        let neutral = Extensions { strict: true, unicode_punct: false, ..*ext };
        let mut doc = parse(&rewritten, &neutral);
        remap_rewritten(&mut doc, text, &map);
        return doc;
    }
    // Document-level TeX state (macros / labels / equation
    // numbering) is order-dependent across the whole document, so
    // documents using it take the single-threaded path.
    let document_tex = ext.inline_math && has_document_tex(text);
    if !document_tex {
        // Large documents parse in parallel chunks split at heading
        // lines when that is provably identical (see incremental.rs);
        // everything else takes the single-threaded path.
        // Both paths finalize footnotes exactly once themselves
        // (parse_parallel on the merged document, parse_single at
        // its end); re-finalizing here used to walk and re-merge
        // every span in the document a second time.
        if let Some(doc) = incremental::parse_parallel(text, ext) {
            return doc;
        }
    }
    parse_single(text, ext)
}

/// Number footnote references by first-reference order and order
/// the definition list the same way (unreferenced definitions
/// last). Duplicate definitions of one label stay in the list
/// (first wins at render time; dropping them here would lose the
/// surviving copy when an incremental edit deletes the first).
/// Reference spans carry
/// `link = #fn-<label>` and `sup`; their text starts as the label
/// and becomes the number here. Runs on the whole document (not
/// per incremental slice, where a definition may live in another
/// slice), so `parse` / `parse_incremental` call it last.
pub(crate) fn finalize_footnotes(doc: &mut ParsedDoc) {
    // No early return when `footnotes` is empty: structured
    // references whose definition is not registered — deleted by
    // an incremental edit, or nested past MAX_NESTING and degraded
    // to raw text — must downgrade to literal `[^label]` text.
    // Owned labels: the set is borrowed while footnote spans are
    // mutated below, so it cannot borrow from `doc.footnotes`.
    let defined: std::collections::HashSet<String> =
        doc.footnotes.iter().map(|f| f.label.clone()).collect();

    fn number_for(
        label: &str,
        numbers: &mut std::collections::HashMap<String, usize>,
        order: &mut Vec<String>,
    ) -> usize {
        if let Some(&n) = numbers.get(label) {
            return n;
        }
        let next = numbers.len() + 1;
        numbers.insert(label.to_string(), next);
        order.push(label.to_string());
        next
    }
    fn walk_spans(
        spans: &mut Vec<InlineSpan>,
        defined: &std::collections::HashSet<String>,
        numbers: &mut std::collections::HashMap<String, usize>,
        order: &mut Vec<String>,
    ) {
        let mut changed = false;
        let mut i = 0;
        while i < spans.len() {
            // Structured reference: renumber when its definition
            // still exists; downgrade to literal `[^label]` when
            // the definition was deleted (incremental splice). The
            // source-range guard (range is exactly `[^label]`)
            // keeps a hand-written HTML `<sup><a href="#fn-x">`
            // from being mistaken for a footnote reference.
            if spans[i].sup {
                // Decide with the label borrowed, then mutate: the
                // label used to be cloned for every sup span.
                enum Act {
                    None,
                    Renumber(usize),
                    Downgrade(String),
                }
                let act = match spans[i]
                    .link
                    .as_deref()
                    .and_then(|l| l.strip_prefix("#fn-"))
                {
                    Some(label) => {
                        let structured = spans[i].source_end - spans[i].source_start
                            == label.len() + 3
                            && (spans[i].text == label
                                || spans[i]
                                    .text
                                    .chars()
                                    .all(|c| c.is_ascii_digit()));
                        if defined.contains(label) {
                            if structured || !spans[i].text.is_empty() {
                                Act::Renumber(number_for(label, numbers, order))
                            } else {
                                Act::None
                            }
                        } else if structured {
                            Act::Downgrade(format!("[^{label}]"))
                        } else {
                            Act::None
                        }
                    }
                    None => Act::None,
                };
                match act {
                    Act::Renumber(n) => {
                        let text = n.to_string();
                        if spans[i].text != text {
                            spans[i].text = text;
                            changed = true;
                        }
                        i += 1;
                        continue;
                    }
                    Act::Downgrade(text) => {
                        spans[i].text = text;
                        spans[i].sup = false;
                        spans[i].link = None;
                        changed = true;
                        i += 1;
                        continue;
                    }
                    Act::None => {
                        if spans[i]
                            .link
                            .as_deref()
                            .is_some_and(|l| l.starts_with("#fn-"))
                        {
                            i += 1;
                            continue;
                        }
                    }
                }
            }
            // Literal `[^label]` in plain text: a slice/chunk parse
            // whose definition lived outside the slice leaves the
            // reference unparsed. Convert it now that the whole
            // document's definitions are known. Guards: plain span
            // only (not code/link/math/image), label defined, and
            // source range no longer than the text (an escaped
            // `\[^1\]` has a longer range and stays literal).
            // An undefined reference earlier in the same span does
            // not block a defined one after it.
            let span = &spans[i];
            let convertible = !span.code
                && !span.math
                && !span.raw_source
                && span.link.is_none()
                && span.image.is_none()
                && !defined.is_empty()
                && span.text.contains("[^")
                && span.source_end - span.source_start <= span.text.len();
            if !convertible {
                i += 1;
                continue;
            }
            let span = spans.remove(i);
            let text = span.text.clone();
            let mut inserted = 0usize;
            let mut seg_start = 0usize; // byte offset in `text`
            let mut scan = 0usize;
            let push_plain = |spans: &mut Vec<InlineSpan>,
                                  inserted: &mut usize,
                                  from: usize,
                                  to: usize| {
                if from < to {
                    let mut plain = span.clone();
                    plain.text = text[from..to].to_string();
                    plain.source_start = span.source_start + from;
                    plain.source_end = span.source_start + to;
                    spans.insert(i + *inserted, plain);
                    *inserted += 1;
                }
            };
            while let Some(rel) = text[scan..].find("[^") {
                let start = scan + rel;
                let after = &text[start + 2..];
                let Some(close) = after.find(']') else { break };
                let label = &after[..close];
                if label.is_empty()
                    || label.contains(|c: char| matches!(c, '[' | ']' | '\n'))
                    || !defined.contains(label)
                {
                    // Not a defined reference: keep it literal and
                    // keep scanning past it.
                    scan = start + 2 + close + 1;
                    continue;
                }
                push_plain(spans, &mut inserted, seg_start, start);
                let mut reference = span.clone();
                reference.text = number_for(label, numbers, order).to_string();
                reference.sup = true;
                reference.link = Some(format!("#fn-{label}"));
                reference.source_start = span.source_start + start;
                reference.source_end = span.source_start + start + close + 3;
                spans.insert(i + inserted, reference);
                inserted += 1;
                seg_start = start + close + 3;
                scan = seg_start;
            }
            push_plain(spans, &mut inserted, seg_start, text.len());
            if inserted == 0 {
                // Nothing converted: put the span back untouched.
                spans.insert(i, span);
                inserted = 1;
            } else {
                changed = true;
            }
            i += inserted;
        }
        // Re-merge neighbours a downgrade/conversion made identical
        // in style (literal text either side of a deleted
        // definition). Only when this vec actually changed:
        // re-merging unconditionally allocated a fresh Vec for
        // every span list in the document on every finalize, which
        // dominated incremental-edit cost on footnote-free docs.
        if changed {
            let mut merged: Vec<InlineSpan> = Vec::with_capacity(spans.len());
            for span in spans.drain(..) {
                push_span(&mut merged, span);
            }
            *spans = merged;
        }
    }
    fn walk_block(
        block: &mut Block,
        defined: &std::collections::HashSet<String>,
        numbers: &mut std::collections::HashMap<String, usize>,
        order: &mut Vec<String>,
    ) {
        walk_spans(&mut block.spans, defined, numbers, order);
        for row in &mut block.rows {
            for cell in row {
                walk_spans(cell, defined, numbers, order);
            }
        }
        for item in &mut block.items {
            walk_spans(&mut item.spans, defined, numbers, order);
            for child in &mut item.children {
                walk_block(child, defined, numbers, order);
            }
        }
        for child in &mut block.children {
            walk_block(child, defined, numbers, order);
        }
    }

    let mut numbers = std::collections::HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for block in &mut doc.blocks {
        walk_block(block, &defined, &mut numbers, &mut order);
    }
    // References inside definitions themselves.
    for fnote in &mut doc.footnotes {
        walk_spans(&mut fnote.spans, &defined, &mut numbers, &mut order);
    }
    // Definition list in reference order; unreferenced last
    // (stable for equal keys).
    doc.footnotes.sort_by_key(|f| {
        order
            .iter()
            .position(|l| l == &f.label)
            .unwrap_or(usize::MAX)
    });
}

/// Whether any leaf span is a structured footnote reference
/// (`sup` + `#fn-<label>` link). Container blocks carry a
/// flattened copy of their descendants' spans, so only leaf
/// blocks / table cells / list-item spans are scanned — every
/// span is still seen exactly once. Cheap: most spans fail the
/// `sup` check immediately.
pub(crate) fn has_structured_footnote_ref(blocks: &[Block]) -> bool {
    fn spans_have_ref(spans: &[InlineSpan]) -> bool {
        spans.iter().any(|s| {
            s.sup
                && s.link
                    .as_deref()
                    .is_some_and(|l| l.starts_with("#fn-"))
        })
    }
    let mut stack: Vec<&Block> = blocks.iter().collect();
    while let Some(block) = stack.pop() {
        if block.children.is_empty() && block.items.is_empty() && block.rows.is_empty() {
            if spans_have_ref(&block.spans) {
                return true;
            }
        }
        for row in &block.rows {
            for cell in row {
                if spans_have_ref(cell) {
                    return true;
                }
            }
        }
        for item in &block.items {
            if spans_have_ref(&item.spans) {
                return true;
            }
            stack.extend(item.children.iter());
        }
        stack.extend(block.children.iter());
    }
    false
}

/// Finalize a freshly parsed document. With no footnote
/// definitions there is usually nothing to do: literal
/// `[^label]` conversion needs a definition, and structured
/// references are only created when pulldown saw a definition.
/// The exception is a definition nested past `MAX_NESTING`: it
/// degrades to raw text without registering, yet its reference
/// is still structured — finalize must run to downgrade that
/// reference to literal `[^label]` instead of leaving a
/// superscript linking to a nonexistent anchor. `may_have_refs`
/// (the source contains `[^`) gates the scan so footnote-free
/// documents keep skipping the whole-tree walk. The incremental
/// path, which can carry structured references over from a
/// previous parse whose definitions were deleted, calls
/// `finalize_footnotes` directly under its own guard.
pub(crate) fn finalize_fresh(doc: &mut ParsedDoc, may_have_refs: bool) {
    if !doc.footnotes.is_empty()
        || (may_have_refs && has_structured_footnote_ref(&doc.blocks))
    {
        finalize_footnotes(doc);
    }
}

/// Single-threaded parse; see [`parse`] for the rules.
/// Exposed (hidden) for the parse benchmark example.
#[doc(hidden)]

/// An unclosed `<script>` / `<style>` / `<pre>` / `<textarea>`
/// HTML block swallows the rest of the document under CommonMark's
/// type-1 HTML block rule, so every following paragraph vanished
/// from preview and export. Recover: when such a block has no
/// closing tag and contains a blank line, the inert element ends
/// at the first blank line and the remainder is re-parsed as
/// normal Markdown (v17). A properly closed element is untouched.
fn split_unclosed_inert_html(
    blocks: &mut Vec<Block>,
    text: &str,
    ext: &Extensions,
    acc: &mut Accum,
) {
    // Headings collected from re-parsed tails belong in document
    // order for the outline/anchors, but the sort must run once
    // here at the top level, and only when a split actually
    // appended headings out of order. Sorting inside the
    // recursive walk re-sorted the whole heading list for every
    // block in the document — quadratic on heading-dense large
    // files (36 MB / 91k headings took ~3x the v16 parse CPU).
    if split_unclosed_inert_html_inner(blocks, text, ext, acc) {
        acc.headings.sort_by_key(|h| h.source_start);
    }
}

/// Recursive walk for [`split_unclosed_inert_html`]; returns
/// true when at least one block was split (headings/footnotes
/// appended to `acc`).
fn split_unclosed_inert_html_inner(
    blocks: &mut Vec<Block>,
    text: &str,
    ext: &Extensions,
    acc: &mut Accum,
) -> bool {
    fn shift_block(block: &mut Block, by: usize) {
        block.source_start += by;
        block.source_end += by;
        for span in &mut block.spans {
            span.source_start += by;
            span.source_end += by;
        }
        for row in &mut block.rows {
            for cell in row {
                for span in cell {
                    span.source_start += by;
                    span.source_end += by;
                }
            }
        }
        for item in &mut block.items {
            item.source_start += by;
            item.source_end += by;
            for span in &mut item.spans {
                span.source_start += by;
                span.source_end += by;
            }
            for child in &mut item.children {
                shift_block(child, by);
            }
        }
        for child in &mut block.children {
            shift_block(child, by);
        }
    }
    let mut changed = false;
    let mut i = 0;
    while i < blocks.len() {
        // Recurse into containers first (quote/list children).
        {
            let block = &mut blocks[i];
            changed |= split_unclosed_inert_html_inner(&mut block.children, text, ext, acc);
            for item in &mut block.items {
                changed |= split_unclosed_inert_html_inner(&mut item.children, text, ext, acc);
            }
        }
        let block = &blocks[i];
        let split_at = if matches!(block.kind, BlockKind::Html) {
            let src = block.source.trim_start();
            let lower = src.to_ascii_lowercase();
            let inert = ["script", "style", "pre", "textarea"].into_iter().find(|name| {
                lower.starts_with(&format!("<{name}"))
                    && lower[1 + name.len()..]
                        .chars()
                        .next()
                        .is_some_and(|c| c == '>' || c.is_whitespace())
                    && !lower.contains(&format!("</{name}"))
            });
            inert.and_then(|_| {
                // First blank line inside the block source.
                let mut offset = 0usize;
                for line in block.source.split_inclusive('\n') {
                    if line.trim().is_empty() && offset > 0 {
                        return Some(offset);
                    }
                    offset += line.len();
                }
                None
            })
        } else {
            None
        };
        let Some(rel) = split_at else {
            i += 1;
            continue;
        };
        let block = blocks.remove(i);
        let head_src = block.source[..rel].trim_end().to_string();
        let rest_rel = rel
            + block.source[rel..]
                .find(|c: char| !c.is_whitespace())
                .unwrap_or(block.source.len() - rel);
        if rest_rel >= block.source.len() {
            blocks.insert(i, block);
            i += 1;
            continue;
        }
        let rest_start = block.source_start + rest_rel;
        let rest_text = &text[rest_start..block.source_end.min(text.len())];
        let mut head = Block::new(
            BlockKind::Html,
            block.source_start,
            block.source_start + head_src.len(),
            head_src.clone(),
        );
        head.children = parse_html_block(&head_src, block.source_start);
        head.spans = flatten_spans(&head.children);
        let mut sub = parse_single_impl(rest_text, ext, false, false);
        for b in &mut sub.blocks {
            shift_block(b, rest_start);
        }
        for h in &mut sub.headings {
            h.source_start += rest_start;
        }
        for f in &mut sub.footnotes {
            f.source_start += rest_start;
        }
        acc.headings.extend(sub.headings);
        acc.footnotes.extend(sub.footnotes);
        changed = true;
        let n = sub.blocks.len();
        blocks.insert(i, head);
        for (k, b) in sub.blocks.into_iter().enumerate() {
            blocks.insert(i + 1 + k, b);
        }
        i += 1 + n;
    }
    changed
}

/// Typora's YAML Front Matter insert writes an empty
/// block — `---\n\n---` (R20 D-219). pulldown-cmark's
/// metadata block does not survive the blank line, so
/// it yields two thematic breaks; merge that exact
/// shape (opener, only blank lines, closer, at the
/// document start) back into one Yaml block. Only a
/// true document start may merge (dyn9 review P2-1):
/// an incremental slice or inert-HTML sub-parse that
/// happens to begin mid-document with `---\n\n---`
/// is two thematic breaks, not front matter — the
/// caller passes `at_doc_start` to say which. A
/// leading BOM and trailing spaces/tabs on the fence
/// lines are tolerated, as pulldown-cmark tolerates
/// them on a non-empty metadata block.
fn merge_empty_front_matter(blocks: &mut Vec<Block>, text: &str) {
    let bom = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let mut lines = text[bom..].split_inclusive('\n');
    let Some(first) = lines.next() else { return };
    if first.trim_end_matches(['\n', '\r']).trim_end() != "---" {
        return;
    }
    let mut offset = bom + first.len();
    let mut blanks = 0usize;
    let closer = loop {
        let Some(line) = lines.next() else { return };
        let content = line.trim_end_matches(['\n', '\r']);
        if content.trim().is_empty() {
            blanks += 1;
            offset += line.len();
        } else if content.trim_end() == "---" && blanks > 0 {
            break (offset, offset + content.len());
        } else {
            return;
        }
    };
    // Without a BOM the opener parses as a thematic
    // break at 0; with one it parses as a paragraph
    // holding the BOM and dashes (pulldown-cmark does
    // not strip the BOM), which is the same opener.
    let opener_ok = blocks.first().is_some_and(|b| {
        b.source_start == 0
            && ((bom == 0 && matches!(b.kind, BlockKind::Hr))
                || (bom > 0
                    && matches!(b.kind, BlockKind::Paragraph)
                    && b.source.trim_end() == "\u{feff}---"))
    });
    let closer_ok = blocks.get(1).is_some_and(|b| {
        matches!(b.kind, BlockKind::Hr) && b.source_start == closer.0
    });
    if opener_ok && closer_ok {
        let yaml = Block::new(
            BlockKind::Yaml,
            0,
            closer.1,
            text[..closer.1].to_string(),
        );
        blocks.splice(0..2, [yaml]);
    }
}

pub fn parse_single(text: &str, ext: &Extensions) -> ParsedDoc {
    if needs_syntax_rewrite(ext) {
        let (rewritten, map) = rewrite_syntax(text, ext);
        let neutral = Extensions { strict: true, unicode_punct: false, ..*ext };
        let mut doc = parse_single_impl(&rewritten, &neutral, true, true);
        remap_rewritten(&mut doc, text, &map);
        return doc;
    }
    parse_single_impl(text, ext, true, true)
}

/// `finalize` is false for slice/chunk parses whose caller runs
/// the whole-document finalize after splicing/merging: numbering
/// here would be provisional anyway, and references whose
/// definition lives outside the slice are converted there.
/// `at_doc_start` is true only when `text` begins at the true
/// document start (a full parse, or a slice/chunk starting at
/// offset 0): empty front matter merges only there (dyn9
/// review P2-1), never in a mid-document slice or sub-parse.
pub(crate) fn parse_single_impl(
    text: &str,
    ext: &Extensions,
    finalize: bool,
    at_doc_start: bool,
) -> ParsedDoc {
    // Definition-list guard first (invalid `:marker` colons parked
    // as placeholders), then `\(...\)` / `\[...\]` become dollar
    // delimiters. Both rewrites are byte-length preserving;
    // sources and placeholders are restored below.
    let original = text;
    let (guarded, dl_placeholder) = guard_definition_list_markers(text);
    let processed;
    let mut currency_placeholder = None;
    let text: &str = if ext.inline_math {
        let (cow, ph) = preprocess_math_delimiters(&guarded, ext);
        processed = cow;
        currency_placeholder = ph;
        &processed
    } else {
        &guarded
    };
    let options = parser_options(ext);
    let parser = Parser::new_ext(text, options);
    // The first pass already extracted the reference definitions;
    // keep them on the doc for the incremental parser (see RefDef).
    // Documents without `]:` cannot have any, so they skip the clone.
    let mut ref_defs: Vec<RefDef> = if text.contains("]:") {
        parser
            .reference_definitions()
            .iter()
            .map(|(label, def)| RefDef {
                label: label.to_string(),
                dest: def.dest.to_string(),
                title: def.title.as_ref().map(|t| t.to_string()),
            })
            .collect()
    } else {
        Vec::new()
    };
    ref_defs.sort_by(|a, b| a.label.cmp(&b.label));
    if let Some(ph) = dl_placeholder {
        for def in &mut ref_defs {
            if def.dest.contains(ph) {
                def.dest = def.dest.replace(ph, ":");
            }
            if let Some(title) = &mut def.title {
                if title.contains(ph) {
                    *title = title.replace(ph, ":");
                }
            }
        }
    }
    let events: Vec<(Event, Range<usize>)> = parser.into_offset_iter().collect();
    let mut cur = Cursor { events, pos: 0 };
    let mut acc = Accum::default();
    let mut blocks = parse_blocks(&mut cur, text, original, &mut acc, 0, ext, None);
    if at_doc_start {
        merge_empty_front_matter(&mut blocks, original);
    }
    split_unclosed_inert_html(&mut blocks, text, ext, &mut acc);
    if ext.inline_math || dl_placeholder.is_some() {
        restore_block_sources(&mut blocks, original);
        restore_placeholders(
            &mut blocks,
            &mut acc.footnotes,
            &mut acc.headings,
            dl_placeholder,
            currency_placeholder,
        );
    }
    if ext.inline_math {
        apply_document_tex(&mut blocks, &mut acc.footnotes);
    }
    if ext.physics {
        walk_math_tex(&mut blocks, &mut |t| *t = expand_physics(t));
    }
    let mut doc = ParsedDoc {
        blocks,
        headings: acc.headings,
        footnotes: acc.footnotes,
        front_matter: acc.front_matter,
        ref_defs,
    };
    if finalize {
        finalize_fresh(&mut doc, original.contains("[^"));
    }
    doc
}

/// Render `text` to an HTML fragment (no `<html>` wrapper).
///
/// Unlike v1 (which delegated to pulldown-cmark's HTML writer), this
/// renders from OpenMD's own block model, so app rendering and HTML
/// export agree: extension spans (sub/sup/highlight/math), callouts,
/// diagrams (SVG) and image widths are all honoured. YAML front matter
/// is metadata and is not emitted.
pub fn render_html_body(text: &str, ext: &Extensions) -> String {
    render_html_body_with_options(text, ext, &HtmlExportOptions::default())
}

/// Options for HTML export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlExportOptions {
    /// Sanitise raw HTML and dangerous URLs (default on, v12
    /// behaviour). Turning it off is an explicit opt-in to verbatim
    /// raw-HTML passthrough (script/onerror/javascript: included),
    /// matching classic Markdown→HTML converters.
    pub sanitize_html: bool,
    /// `<html lang>` when front matter has no `lang:` (default "en").
    pub lang: String,
    /// Emit a responsive viewport meta tag.
    pub viewport: bool,
    /// Render math as inline SVG instead of MathML
    /// (Typora's plain-HTML "Use SVG"; default MathML,
    /// which is what styled export and the library default
    /// have always emitted). The app sets this only on the
    /// plain-HTML paths (copy / export without styles)
    /// when the setting says SVG (R7 review P1-2).
    pub math_svg: bool,
    /// Auto-number display equations `(1)`, `(2)`, … in
    /// document order (Typora's Math auto-numbering).
    /// Equations carrying their own `\tag` / `\notag` or a
    /// numbered `align` environment are not renumbered and
    /// do not consume a number.
    pub math_auto_number: bool,
}

impl Default for HtmlExportOptions {
    fn default() -> Self {
        Self {
            sanitize_html: true,
            lang: "en".to_string(),
            viewport: true,
            math_svg: false,
            math_auto_number: false,
        }
    }
}

/// Per-render HTML context threaded through the block/span
/// renderers (the equation counter needs interior
/// mutability: numbering follows document order through
/// nested quote/list/callout children).
struct HtmlRenderCtx {
    sanitize: bool,
    math_svg: bool,
    math_auto_number: bool,
    eq_counter: std::cell::Cell<usize>,
}

impl HtmlRenderCtx {
    fn from_options(opts: &HtmlExportOptions) -> Self {
        HtmlRenderCtx {
            sanitize: opts.sanitize_html,
            math_svg: opts.math_svg,
            math_auto_number: opts.math_auto_number,
            eq_counter: std::cell::Cell::new(0),
        }
    }
    /// Render one parsed formula in the configured format.
    fn math_html(&self, doc: &crate::tex::TexDoc) -> String {
        if self.math_svg {
            crate::tex::tex_to_svg(doc)
        } else {
            crate::tex::tex_to_mathml(doc)
        }
    }
}

pub fn render_html_body_with_options(
    text: &str,
    ext: &Extensions,
    opts: &HtmlExportOptions,
) -> String {
    let doc = parse(text, ext);
    // HTML runs larger than the source (tags per block/span);
    // pre-size to avoid grow-copying a multi-MB body.
    let mut out = String::with_capacity(text.len() + text.len() / 2);
    render_blocks_html(&doc, &HtmlRenderCtx::from_options(opts), &mut out);
    out
}


/// Parse a one-line inline Markdown fragment (callout titles) into
/// spans. Block wrappers the fragment might imply (heading/list
/// markers) are ignored; only inline content is kept.
pub fn parse_inline_fragment(text: &str, ext: &Extensions) -> Vec<InlineSpan> {
    let processed;
    let mut currency_placeholder = None;
    let text: &str = if ext.inline_math {
        let (cow, ph) = preprocess_math_delimiters(text, ext);
        processed = cow;
        currency_placeholder = ph;
        &processed
    } else {
        text
    };
    let parser = Parser::new_ext(text, parser_options(ext));
    let events: Vec<(Event, Range<usize>)> = parser.into_offset_iter().collect();
    let mut cur = Cursor { events, pos: 0 };
    let mut spans = collect_inline(&mut cur, TagEnd::Paragraph, false, ext);
    // B7 (v17 fix2): the currency placeholder parked by
    // preprocess_math_delimiters (e.g. the price in a callout
    // title `$10$$x$$`) must be restored in the spans, exactly
    // as the whole-document path does — dropping it leaked a
    // literal control byte into the rendered title.
    if currency_placeholder.is_some() {
        fix_placeholder_spans(&mut spans, None, currency_placeholder);
    }
    if ext.physics {
        for span in &mut spans {
            if span.math {
                span.text = expand_physics(&span.text);
            }
        }
    }
    spans
}

fn render_blocks_html(doc: &ParsedDoc, ctx: &HtmlRenderCtx, out: &mut String) {
    // Heading anchors assigned once (deduplicated) so heading `id`s
    // and `[toc]` links always agree.
    let anchors = heading_anchors(&doc.headings);
    let anchor_of: std::collections::HashMap<usize, &str> = doc
        .headings
        .iter()
        .zip(anchors.iter())
        .map(|(h, a)| (h.source_start, a.as_str()))
        .collect();
    for block in &doc.blocks {
        // Footnote definitions render once, in the footnotes section below.
        if matches!(block.kind, BlockKind::FootnoteDef { .. }) {
            continue;
        }
        render_block_html(doc, block, &anchor_of, &anchors, ctx, out);
    }
    if !doc.footnotes.is_empty() {
        out.push_str("<div class=\"footnotes\">\n<hr>\n<ol>\n");
        let mut seen_labels = std::collections::HashSet::new();
        for fnote in doc
            .footnotes
            .iter()
            .filter(|f| seen_labels.insert(f.label.clone()))
        {
            out.push_str(&format!(
                "<li id=\"fn-{}\">",
                escape_html(&fnote.label)
            ));
            // Paragraph separators (multi-paragraph definitions)
            // become real <p> breaks instead of glued text.
            let mut para: Vec<InlineSpan> = Vec::new();
            let mut paras: Vec<Vec<InlineSpan>> = Vec::new();
            for span in &fnote.spans {
                if span.text == "\n\n" && span.link.is_none() && span.image.is_none() {
                    paras.push(std::mem::take(&mut para));
                } else {
                    para.push(span.clone());
                }
            }
            paras.push(para);
            if paras.len() > 1 {
                for p in &paras {
                    out.push_str("<p>");
                    render_spans_html(p, ctx, out);
                    out.push_str("</p>");
                }
            } else {
                render_spans_html(&fnote.spans, ctx, out);
            }
            out.push_str("</li>\n");
        }
        out.push_str("</ol>\n</div>\n");
    }
}

/// Parse `src` as a diagram in language `lang` and render it to SVG.
/// Returns `None` when the source does not parse. Text is measured with a
/// rough width estimate (no font metrics in this crate): CJK chars ~15px,
/// Latin ~8px at the 15px baseline size the layout uses.
pub fn diagram_svg(lang: &str, src: &str) -> Option<String> {
    let diagram = crate::diagram::parse_diagram(lang, src).ok()?;
    let measure = |text: &str| -> f32 {
        text.chars()
            .map(|c| if (c as u32) >= 0x2E80 { 15.0 } else { 8.0 })
            .sum()
    };
    match diagram {
        crate::diagram::Diagram::Flow(d) => {
            let layout = crate::diagram::layout_flowchart(&d, &measure);
            Some(crate::diagram::flowchart_to_svg(&layout))
        }
        crate::diagram::Diagram::Seq(d) => {
            let layout = crate::diagram::layout_sequence(&d, &measure);
            Some(crate::diagram::sequence_to_svg(&layout))
        }
        crate::diagram::Diagram::Gantt(d) => {
            let layout = crate::diagram::layout_gantt(&d, &measure);
            Some(crate::diagram::gantt_to_svg(&layout))
        }
        crate::diagram::Diagram::Pie(d) => {
            let layout = crate::diagram::layout_pie(&d, &measure);
            Some(crate::diagram::pie_to_svg(&layout))
        }
        crate::diagram::Diagram::Class(d) => {
            let layout = crate::diagram::layout_class(&d, &measure);
            Some(crate::diagram::class_to_svg(&layout))
        }
        crate::diagram::Diagram::State(d) => {
            let layout = crate::diagram::layout_state(&d, &measure);
            Some(crate::diagram::state_to_svg(&layout))
        }
        // Scene diagrams (gitGraph / mindmap / journey / radar /
        // treemap) arrive already laid out; no text measurement needed.
        crate::diagram::Diagram::Scene(d) => Some(crate::diagram::scene_to_svg(&d)),
    }
}

fn render_block_html(
    doc: &ParsedDoc,
    block: &Block,
    anchor_of: &std::collections::HashMap<usize, &str>,
    anchors: &[String],
    ctx: &HtmlRenderCtx,
    out: &mut String,
) {
    match &block.kind {
        BlockKind::Paragraph => {
            out.push_str("<p>");
            render_spans_html(&block.spans, ctx, out);
            out.push_str("</p>\n");
        }
        BlockKind::Heading(level) => {
            let anchor = anchor_of
                .get(&block.source_start)
                .map(|a| a.to_string())
                .unwrap_or_else(|| {
                    heading_slug(&block.spans.iter().map(|sp| sp.text.as_str()).collect::<String>())
                });
            {
                use std::fmt::Write as _;
                let _ = write!(out, "<h{level} id=\"");
            }
            escape_html_into(&anchor, out);
            out.push_str("\">");
            render_spans_html(&block.spans, ctx, out);
            {
                use std::fmt::Write as _;
                let _ = write!(out, "</h{level}>\n");
            }
        }
        BlockKind::BlockQuote => {
            out.push_str("<blockquote>\n");
            for child in &block.children {
                render_block_html(doc, child, anchor_of, anchors, ctx, out);
            }
            if block.children.is_empty() {
                out.push_str("<p>");
                render_spans_html(&block.spans, ctx, out);
                out.push_str("</p>\n");
            }
            out.push_str("</blockquote>\n");
        }
        BlockKind::Callout { kind, title, fold } => {
            let color = kind.accent();
            let shown_title = title.as_deref().unwrap_or_else(|| kind.label());
            // Custom titles are inline Markdown (Obsidian style):
            // **bold** / links in the title render, not literal.
            let title_html = {
                let ext = Extensions {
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
                };
                let spans = parse_inline_fragment(shown_title, &ext);
                let mut h = String::new();
                render_spans_html(&spans, ctx, &mut h);
                h
            };
            match fold {
                // Foldable callouts export as <details> (collapsed
                // for `-`, open for `+`).
                Some(collapsed) => {
                    out.push_str(&format!(
                        "<details class=\"callout callout-{}\" style=\"border-left-color: {}\"{}>\n<summary class=\"callout-title\">{}</summary>\n",
                        kind.label().to_lowercase(),
                        color,
                        if *collapsed { "" } else { " open" },
                        title_html
                    ));
                }
                None => {
                    out.push_str(&format!(
                        "<div class=\"callout callout-{}\" style=\"border-left-color: {}\">\n<div class=\"callout-title\">{}</div>\n",
                        kind.label().to_lowercase(),
                        color,
                        title_html
                    ));
                }
            }
            for child in &block.children {
                render_block_html(doc, child, anchor_of, anchors, ctx, out);
            }
            if block.children.is_empty() {
                out.push_str("<p>");
                render_spans_html(&block.spans, ctx, out);
                out.push_str("</p>\n");
            }
            out.push_str(if fold.is_some() {
                "</details>\n"
            } else {
                "</div>\n"
            });
        }
        BlockKind::List { ordered, start } => {
            if *ordered {
                out.push_str(&format!("<ol start=\"{}\">\n", start));
            } else {
                out.push_str("<ul>\n");
            }
            for item in &block.items {
                out.push_str("<li>");
                // Loose list (CommonMark): the item's paragraph keeps
                // its <p> wrapper; tight items render bare.
                if block.loose && !item.spans.is_empty() {
                    out.push_str("<p>");
                }
                if let Some(checked) = item.checked {
                    if checked {
                        out.push_str("<input disabled type=\"checkbox\" checked> ");
                    } else {
                        out.push_str("<input disabled type=\"checkbox\"> ");
                    }
                }
                render_spans_html(&item.spans, ctx, out);
                if block.loose && !item.spans.is_empty() {
                    out.push_str("</p>");
                }
                for child in &item.children {
                    out.push('\n');
                    render_block_html(doc, child, anchor_of, anchors, ctx, out);
                }
                out.push_str("</li>\n");
            }
            if *ordered {
                out.push_str("</ol>\n");
            } else {
                out.push_str("</ul>\n");
            }
        }
        BlockKind::CodeBlock { lang } => {
            let inner = code_block_content(block);
            match lang {
                Some(l) => {
                    out.push_str("<pre><code class=\"language-");
                    escape_html_into(l, out);
                    out.push_str("\">");
                    escape_html_into(&inner, out);
                    out.push_str("</code></pre>\n");
                }
                None => {
                    out.push_str("<pre><code>");
                    escape_html_into(&inner, out);
                    out.push_str("</code></pre>\n");
                }
            }
        }
        BlockKind::Diagram { lang } => {
            // Render to SVG from the parsed diagram model; fall back to a
            // code block when the source does not parse.
            let inner = code_block_content(block);
            match diagram_svg(lang, &inner) {
                Some(svg) => {
                    out.push_str("<div class=\"diagram\">\n");
                    out.push_str(&svg);
                    out.push_str("\n</div>\n");
                }
                None => {
                    out.push_str("<pre><code class=\"language-");
                    escape_html_into(lang, out);
                    out.push_str("\">");
                    escape_html_into(&inner, out);
                    out.push_str("</code></pre>\n");
                }
            }
        }
        BlockKind::Table => {
            out.push_str("<table>\n");
            for (ri, row) in block.rows.iter().enumerate() {
                let tag = if ri == 0 { "th" } else { "td" };
                out.push_str("<tr>");
                for (ci, cell) in row.iter().enumerate() {
                    let align = match block.aligns.get(ci).copied().unwrap_or(Align::Left) {
                        Align::Left => "left",
                        Align::Center => "center",
                        Align::Right => "right",
                    };
                    out.push('<');
                    out.push_str(tag);
                    out.push_str(" style=\"text-align: ");
                    out.push_str(align);
                    out.push_str("\">");
                    render_spans_html(cell, ctx, out);
                    out.push_str("</");
                    out.push_str(tag);
                    out.push('>');
                }
                out.push_str("</tr>\n");
            }
            out.push_str("</table>\n");
        }
        BlockKind::Hr => {
            out.push_str("<hr>\n");
        }
        BlockKind::FootnoteDef { .. } => {
            // Rendered once in the footnotes section (see
            // `render_blocks_html`); nothing inline.
        }
        BlockKind::Yaml => {
            // Metadata: not emitted.
        }
        BlockKind::Toc => {
            out.push_str("<div class=\"toc\">\n<ul>\n");
            for (h, anchor) in doc.headings.iter().zip(anchors.iter()) {
                out.push_str(&format!(
                    "<li class=\"toc-level-{}\"><a href=\"#{}\">{}</a></li>\n",
                    h.level,
                    escape_html(anchor),
                    escape_html(&h.text)
                ));
            }
            out.push_str("</ul>\n</div>\n");
        }
        BlockKind::Html => {
            // Never emit raw HTML verbatim: script/iframe/event
            // attributes in the document must not execute in the
            // exported file. Legitimate markup is preserved by
            // the allow-list sanitiser.
            if ctx.sanitize {
                out.push_str(&sanitize_raw_html(&block.source));
            } else {
                out.push_str(&block.source);
            }
            out.push('\n');
        }
        BlockKind::DefinitionList => {
            out.push_str("<dl>\n");
            // Consecutive terms sharing one definition (cloned
            // children with identical source ranges) render as
            // dt/dt/dd once, not the definition repeated per term.
            let mut idx = 0;
            while idx < block.items.len() {
                let item = &block.items[idx];
                let mut group_end = idx + 1;
                if !item.children.is_empty() {
                    while group_end < block.items.len() {
                        let other = &block.items[group_end];
                        let same = other.children.len() == item.children.len()
                            && other
                                .children
                                .iter()
                                .zip(item.children.iter())
                                .all(|(a, b)| {
                                    a.source_start == b.source_start
                                        && a.source_end == b.source_end
                                });
                        if !same {
                            break;
                        }
                        group_end += 1;
                    }
                }
                for term in &block.items[idx..group_end] {
                    out.push_str("<dt>");
                    render_spans_html(&term.spans, ctx, out);
                    out.push_str("</dt>\n");
                }
                idx = group_end;
                if item.children.is_empty() {
                    out.push_str("<dd></dd>\n");
                }
                for child in &item.children {
                    out.push_str("<dd>");
                    if matches!(child.kind, BlockKind::Paragraph) {
                        render_spans_html(&child.spans, ctx, out);
                    } else {
                        render_block_html(doc, child, anchor_of, anchors, ctx, out);
                    }
                    out.push_str("</dd>\n");
                }
            }
            out.push_str("</dl>\n");
        }
        BlockKind::Math { tex } => {
            out.push_str("<div class=\"math-display\">");
            match crate::tex::parse_tex(tex) {
                Ok(doc) => {
                    out.push_str(&ctx.math_html(&doc));
                    // Auto-numbering (R7 review P1-2): skip
                    // equations with their own \tag/\notag or
                    // a numbered align environment (those
                    // already show numbers); they do not
                    // consume a counter value either.
                    let own_number = doc.nodes.iter().any(|n| {
                        matches!(
                            n,
                            crate::tex::TexNode::Tag(_)
                                | crate::tex::TexNode::NoTag
                                | crate::tex::TexNode::Align { numbered: true, .. }
                        )
                    });
                    if ctx.math_auto_number && !own_number {
                        let n = ctx.eq_counter.get() + 1;
                        ctx.eq_counter.set(n);
                        out.push_str(&format!(
                            "<span class=\"math-number\" style=\"float:right\">({n})</span>"
                        ));
                    }
                }
                Err(_) => out.push_str(&escape_html(&format!("$${}$$", tex))),
            }
            out.push_str("</div>\n");
        }
    }
}

fn render_spans_html(spans: &[InlineSpan], ctx: &HtmlRenderCtx, out: &mut String) {
    for span in spans {
        if let Some(raw) = &span.raw_html {
            if !ctx.sanitize {
                out.push_str(raw);
            }
            continue;
        }
        if let Some(img) = &span.image {
            // Markdown image destinations are document-controlled:
            // a `data:text/html` / `javascript:` src must not reach
            // the exported file. Rejected images render as alt text.
            let src_opt = if ctx.sanitize {
                sanitize_html_url(&img.url, true)
            } else {
                Some(img.url.clone())
            };
            let Some(src) = src_opt else {
                out.push_str(&escape_html(&img.alt));
                continue;
            };
            let mut attrs = format!(
                "src=\"{}\" alt=\"{}\"",
                escape_html(&src),
                escape_html(&img.alt)
            );
            if let Some(title) = &img.title {
                attrs.push_str(&format!(" title=\"{}\"", escape_html(title)));
            }
            if let Some(w) = img.width {
                attrs.push_str(&format!(" width=\"{}\"", w));
            }
            if let Some(h) = img.height {
                attrs.push_str(&format!(" height=\"{}\"", h));
            }
            let mut style = String::new();
            if let Some(p) = img.width_pct {
                style.push_str(&format!("width: {}%;", p));
            }
            if let Some(p) = img.height_pct {
                style.push_str(&format!("height: {}%;", p));
            }
            if let Some(zoom) = img.zoom_pct {
                style.push_str(&format!("zoom: {}%;", zoom));
            }
            if !style.is_empty() {
                attrs.push_str(&format!(" style=\"{}\"", escape_html(&style)));
            }
            let tag = format!("<img {}>", attrs);
            // Linked image (badge): keep the wrapping link (and
            // its title).
            match span.link.as_deref().and_then(|u| sanitize_link_url(u, ctx.sanitize)) {
                Some(url) => {
                    let title_attr = match &span.link_title {
                        Some(t) => format!(" title=\"{}\"", escape_html(t)),
                        None => String::new(),
                    };
                    out.push_str(&format!(
                        "<a href=\"{}\"{}>{}</a>",
                        escape_html(&url),
                        title_attr,
                        tag
                    ));
                }
                None => out.push_str(&tag),
            }
            continue;
        }
        if span.math {
            match crate::tex::parse_tex(&span.text) {
                Ok(doc) => out.push_str(&ctx.math_html(&doc)),
                Err(_) => out.push_str(&escape_html(&format!("${}$", span.text))),
            }
            continue;
        }
        // Footnote references are structured spans (sup + #fn-
        // link + number text) and render through the generic path
        // below; an undefined `[^x]` is plain text and stays
        // literal — no dead link.
        // Write directly into `out` (open tags outermost-first,
        // the reverse of the wrapping order this replaced): the
        // old code allocated a fresh String per span plus one
        // `format!` copy per style flag.
        let is_footnote_ref = span
            .link
            .as_deref()
            .is_some_and(|l| l.starts_with("#fn-"));
        let safe_color = span.color.as_deref().and_then(valid_css_color);
        let safe_bg = span.bg.as_deref().and_then(valid_css_color);
        let has_style = safe_color.is_some() || safe_bg.is_some() || span.size_pct.is_some();
        // Markdown link destinations are document-controlled too:
        // `javascript:` / C0-prefixed schemes render as plain text.
        let safe_link = span
            .link
            .as_deref()
            .and_then(|u| sanitize_link_url(u, ctx.sanitize));
        if let Some(url) = &safe_link {
            if url.starts_with("#fn-") {
                out.push_str("<sup><a class=\"footnote-reference\" href=\"");
                escape_html_into(url, out);
                out.push_str("\">");
            } else {
                out.push_str("<a href=\"");
                escape_html_into(url, out);
                out.push('"');
                if let Some(title) = &span.link_title {
                    out.push_str(" title=\"");
                    escape_html_into(title, out);
                    out.push('"');
                }
                out.push('>');
            }
        }
        if has_style {
            let mut style = String::new();
            if let Some(color) = &safe_color {
                style.push_str(&format!("color: {};", color));
            }
            if let Some(bg) = &safe_bg {
                style.push_str(&format!("background-color: {};", bg));
            }
            if let Some(pct) = span.size_pct {
                style.push_str(&format!("font-size: {}%;", pct));
            }
            out.push_str("<span style=\"");
            escape_html_into(&style, out);
            out.push_str("\">");
        }
        if span.italic {
            out.push_str("<em>");
        }
        if span.bold {
            out.push_str("<strong>");
        }
        if span.hl {
            out.push_str("<mark>");
        }
        if span.underline {
            out.push_str("<u>");
        }
        if span.strike {
            out.push_str("<del>");
        }
        if span.sup && !is_footnote_ref {
            out.push_str("<sup>");
        }
        if span.sub {
            out.push_str("<sub>");
        }
        if span.kbd {
            out.push_str("<kbd>");
        } else if span.code {
            out.push_str("<code>");
        }
        if span.hard_break {
            out.push_str("<br>");
        } else {
            escape_html_into(&span.text, out);
        }
        if span.kbd {
            out.push_str("</kbd>");
        } else if span.code {
            out.push_str("</code>");
        }
        if span.sub {
            out.push_str("</sub>");
        }
        if span.sup && !is_footnote_ref {
            out.push_str("</sup>");
        }
        if span.strike {
            out.push_str("</del>");
        }
        if span.underline {
            out.push_str("</u>");
        }
        if span.hl {
            out.push_str("</mark>");
        }
        if span.bold {
            out.push_str("</strong>");
        }
        if span.italic {
            out.push_str("</em>");
        }
        if has_style {
            out.push_str("</span>");
        }
        if let Some(url) = &safe_link {
            if url.starts_with("#fn-") {
                out.push_str("</a></sup>");
            } else {
                out.push_str("</a>");
            }
        }
    }
}

/// Render a complete single-file HTML document: `<!DOCTYPE html>` +
/// `<style>{css}</style>` + rendered body. `css` is supplied by the caller
/// (the app's theme CSS); this function never embeds Typora resources.
pub fn export_html(title: &str, text: &str, ext: &Extensions, css: &str) -> String {
    export_html_with_options(title, text, ext, css, &HtmlExportOptions::default())
}

/// [`export_html`] with explicit options. An empty `css` yields the
/// no-styles export (no `<style>` element at all).
pub fn export_html_with_options(
    title: &str,
    text: &str,
    ext: &Extensions,
    css: &str,
    opts: &HtmlExportOptions,
) -> String {
    let doc = parse(text, ext);
    // Front matter wins over the caller-supplied (file-name) title.
    let title = doc.front_matter.title.as_deref().unwrap_or(title);
    let author_meta = match &doc.front_matter.author {
        Some(author) => format!(
            "<meta name=\"author\" content=\"{}\">\n",
            escape_html(author)
        ),
        None => String::new(),
    };
    let mut body = String::with_capacity(text.len() + text.len() / 2);
    render_blocks_html(&doc, &HtmlRenderCtx::from_options(opts), &mut body);
    let lang = doc
        .front_matter
        .lang
        .as_deref()
        .filter(|l| !l.trim().is_empty())
        .unwrap_or(if opts.lang.trim().is_empty() { "en" } else { opts.lang.trim() });
    let viewport = if opts.viewport {
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n"
    } else {
        ""
    };
    let mut out = String::with_capacity(body.len() + css.len() + 256);
    out.push_str("<!DOCTYPE html>\n<html lang=\"");
    escape_html_into(lang, &mut out);
    out.push_str("\">\n<head>\n<meta charset=\"utf-8\">\n");
    out.push_str(viewport);
    out.push_str("<title>");
    escape_html_into(title, &mut out);
    out.push_str("</title>\n");
    out.push_str(&author_meta);
    if let Some(date) = &doc.front_matter.date {
        out.push_str("<meta name=\"date\" content=\"");
        escape_html_into(date, &mut out);
        out.push_str("\">\n");
    }
    if !doc.front_matter.tags.is_empty() {
        out.push_str("<meta name=\"keywords\" content=\"");
        escape_html_into(&doc.front_matter.tags.join(", "), &mut out);
        out.push_str("\">\n");
    }
    if !css.trim().is_empty() {
        out.push_str("<style>\n");
        out.push_str(css);
        out.push_str("\n</style>\n");
    }
    out.push_str("</head>\n<body>\n");
    out.push_str(&body);
    out.push_str("</body>\n</html>\n");
    out
}

// ---------------------------------------------------------------------------
// Emoji
// ---------------------------------------------------------------------------

/// Look up a single shortcode (without the surrounding colons).
fn emoji_lookup(name: &str) -> Option<&'static str> {
    Some(match name {
        "smile" => "😊",
        "grin" => "😁",
        "grinning" => "😀",
        "joy" => "😂",
        "laughing" => "😆",
        "wink" => "😉",
        "blush" => "😳",
        "sweat_smile" => "😅",
        "cry" => "😢",
        "sob" => "😭",
        "angry" => "😠",
        "rage" => "😡",
        "confused" => "😕",
        "thinking" => "🤔",
        "sleepy" => "😪",
        "neutral_face" => "😐",
        "sunglasses" => "😎",
        "yum" => "😋",
        "kissing_heart" => "😘",
        "innocent" => "😇",
        "partying_face" => "🥳",
        "heart" => "❤️",
        "broken_heart" => "💔",
        "star" => "⭐",
        "fire" => "🔥",
        "thumbsup" | "+1" => "👍",
        "thumbsdown" | "-1" => "👎",
        "ok_hand" => "👌",
        "pray" => "🙏",
        "clap" => "👏",
        "muscle" => "💪",
        "eyes" => "👀",
        "sparkles" => "✨",
        "tada" => "🎉",
        "rocket" => "🚀",
        "check" | "white_check_mark" => "✅",
        "heavy_check_mark" => "✔️",
        "x" | "cross" => "❌",
        "warning" => "⚠️",
        "question" => "❓",
        "exclamation" => "❗",
        "bulb" => "💡",
        "book" => "📖",
        "pencil" => "✏️",
        "coffee" => "☕",
        "sun" => "☀️",
        "moon" => "🌙",
        "rainbow" => "🌈",
        "flower" => "🌸",
        "dog" => "🐶",
        "cat" => "🐱",
        "smile_cat" => "😸",
        "wave" => "👋",
        "point_up" => "☝️",
        "raised_hands" => "🙌",
        "gift" => "🎁",
        "balloon" => "🎈",
        "zap" => "⚡",
        "snowflake" => "❄️",
        "umbrella" => "☂️",
        "apple" => "🍎",
        "pizza" => "🍕",
        "beer" => "🍺",
        "car" => "🚗",
        "airplane" => "✈️",
        "computer" => "💻",
        "phone" => "📱",
        "moneybag" => "💰",
        "crown" => "👑",
        "gem" => "💎",
        "hundred" => "💯",
        "skull" => "💀",
        "ghost" => "👻",
        "alien" => "👽",
        "robot" => "🤖",
                // -- expanded set (GitHub shortcodes) --
        "smiley" => "😃", "sweat" => "😓", "weary" => "😩",
        "tired_face" => "😫", "fearful" => "😨", "scream" => "😱",
        "astonished" => "😲", "flushed" => "😳", "dizzy_face" => "😵",
        "mask" => "😷", "thermometer_face" => "🤒", "head_bandage" => "🤕",
        "nauseated_face" => "🤢", "sneezing_face" => "🤧", "hot_face" => "🥵",
        "cold_face" => "🥶", "woozy_face" => "🥴", "exploding_head" => "🤯",
        "cowboy_hat_face" => "🤠", "disguised_face" => "🥸", "nerd_face" => "🤓",
        "monocle_face" => "🧐", "shushing_face" => "🤫", "yawning_face" => "🥱",
        "saluting_face" => "🫡", "melting_face" => "🫠", "pleading_face" => "🥺",
        "face_with_tears_of_joy" => "😂", "rofl" => "🤣", "slightly_smiling_face" => "🙂",
        "upside_down_face" => "🙃", "relieved" => "😌", "heart_eyes" => "😍",
        "star_struck" => "🤩", "kissing" => "😗", "kissing_smiling_eyes" => "😙",
        "kissing_closed_eyes" => "😚", "stuck_out_tongue" => "😛",
        "stuck_out_tongue_winking_eye" => "😜", "zany_face" => "🤪",
        "stuck_out_tongue_closed_eyes" => "😝", "money_mouth_face" => "🤑",
        "hugs" => "🤗", "hand_over_mouth" => "🤭", "zipper_mouth_face" => "🤐",
        "raised_eyebrow" => "🤨", "expressionless" => "😑", "unamused" => "😒",
        "roll_eyes" => "🙄", "grimacing" => "😬", "lying_face" => "🤥",
        "pensive" => "😔", "drooling_face" => "🤤", "sleeping" => "😴",
        "face_with_spiral_eyes" => "😵", "no_mouth" => "😶", "smirk" => "😏",
        "persevere" => "😣", "disappointed" => "😞", "worried" => "😟",
        "triumph" => "😤", "open_mouth" => "😮", "hushed" => "😯",
        "anguished" => "😧", "frowning" => "😦",
        "disappointed_relieved" => "😥", "sweat_drops" => "💦", "dash" => "💨",
        "hole" => "🕳️", "bomb" => "💣", "speech_balloon" => "💬",
        "thought_balloon" => "💭", "zzz" => "💤", "poop" | "shit" => "💩",
        "clown_face" => "🤡", "japanese_ogre" => "👹", "japanese_goblin" => "👺",
        "imp" => "👿", "smiling_imp" => "😈", "see_no_evil" => "🙈",
        "hear_no_evil" => "🙉", "speak_no_evil" => "🙊", "love_letter" => "💌",
        "cupid" => "💘", "gift_heart" => "💝", "sparkling_heart" => "💖",
        "heartpulse" => "💗", "heartbeat" => "💓", "revolving_hearts" => "💞",
        "two_hearts" => "💕", "heart_decoration" => "💟", "heavy_heart_exclamation" => "❣️",
        "orange_heart" => "🧡", "yellow_heart" => "💛", "green_heart" => "💚",
        "blue_heart" => "💙", "purple_heart" => "💜", "brown_heart" => "🤎",
        "black_heart" => "🖤", "white_heart" => "🤍", "pink_heart" => "🩷",
        "kiss" => "💋", "anger" => "💢", "boom" | "collision" => "💥",
        "dizzy" => "💫", "raised_hand" => "✋", "vulcan_salute" => "🖖",
        "pinched_fingers" => "🤌", "pinching_hand" => "🤏", "v" => "✌️",
        "crossed_fingers" => "🤞", "love_you_gesture" => "🤟", "metal" => "🤘",
        "call_me_hand" => "🤙", "point_left" => "👈", "point_right" => "👉",
        "point_up_2" => "👆", "middle_finger" => "🖕", "point_down" => "👇",
        "fist" => "✊", "facepunch" | "punch" => "👊", "fist_left" => "🤛",
        "fist_right" => "🤜", "raised_back_of_hand" => "🤚", "handshake" => "🤝",
        "writing_hand" => "✍️", "nail_care" => "💅", "selfie" => "🤳",
        "brain" => "🧠", "bone" => "🦴", "tooth" => "🦷", "tongue" => "👅",
        "lips" => "👄", "baby" => "👶", "child" => "🧒", "boy" => "👦",
        "girl" => "👧", "adult" => "🧑", "man" => "👨", "woman" => "👩",
        "older_adult" => "🧓", "old_man" => "👴", "old_woman" => "👵",
        "policeman" => "👮", "construction_worker" => "👷", "guard" => "💂",
        "detective" => "🕵️", "scientist" => "🧑‍🔬", "teacher" => "🧑‍🏫",
        "farmer" => "🧑‍🌾", "cook" => "🧑‍🍳", "artist" => "🧑‍🎨",
        "firefighter" => "🧑‍🚒", "astronaut" => "🧑‍🚀", "superhero" => "🦸",
        "mage" => "🧙", "fairy" => "🧚", "vampire" => "🧛", "zombie" => "🧟",
        "genie" => "🧞", "elf" => "🧝", "angel" => "👼", "santa" => "🎅",
        "christmas_tree" => "🎄", "snowman" => "⛄", "jack_o_lantern" => "🎃",
        "fireworks" => "🎆", "sparkler" => "🎇", "firecracker" => "🧨",
        "red_envelope" => "🧧", "ribbon" => "🎀", "ticket" => "🎫",
        "medal" => "🏅", "trophy" => "🏆", "soccer" => "⚽", "baseball" => "⚾",
        "basketball" => "🏀", "football" => "🏈", "tennis" => "🎾",
        "volleyball" => "🏐", "rugby_football" => "🏉", "8ball" => "🎱",
        "ping_pong" => "🏓", "badminton" => "🏸", "goal_net" => "🥅",
        "ice_hockey" => "🏒", "golf" => "⛳", "fishing_pole_and_fish" => "🎣",
        "running_shirt_with_sash" => "🎽", "ski" => "🎿", "dart" => "🎯",
        "video_game" => "🎮", "game_die" => "🎲", "spades" => "♠️",
        "hearts" => "♥️", "diamonds" => "♦️", "clubs" => "♣️",
        "chess_pawn" => "♟️", "joker" => "🃏", "mahjong" => "🀄",
        "performing_arts" => "🎭", "art" => "🎨", "thread" => "🧵",
        "yarn" => "🧶", "eyeglasses" => "👓", "dark_sunglasses" => "🕶️",
        "necktie" => "👔", "shirt" => "👕", "jeans" => "👖", "dress" => "👗",
        "kimono" => "👘", "bikini" => "👙", "purse" => "👛", "handbag" => "👜",
        "school_satchel" => "🎒", "mans_shoe" => "👞", "athletic_shoe" => "👟",
        "high_heel" => "👠", "sandal" => "👡", "boot" => "👢",
        "lipstick" => "💄", "ring" => "💍", "closed_umbrella" => "🌂",
        "briefcase" => "💼", "watch" => "⌚",
        "iphone" => "📱", "calling" => "📲", "telephone" => "☎️",
        "telephone_receiver" => "📞", "pager" => "📟", "fax" => "📠",
        "battery" => "🔋", "electric_plug" => "🔌", "desktop_computer" => "🖥️",
        "printer" => "🖨️", "keyboard" => "⌨️", "computer_mouse" => "🖱️",
        "trackball" => "🖲️", "minidisc" => "💽", "floppy_disk" => "💾",
        "cd" => "💿", "dvd" => "📀", "movie_camera" => "🎥", "film_strip" => "🎞️",
        "film_projector" => "📽️", "clapper" => "🎬", "tv" => "📺",
        "camera" => "📷", "camera_flash" => "📸", "video_camera" => "📹",
        "vhs" => "📼", "mag" => "🔍", "mag_right" => "🔎", "candle" => "🕯️",
        "flashlight" => "🔦", "lantern" => "🏮", "notebook" => "📓",
        "closed_book" => "📕", "green_book" => "📗", "blue_book" => "📘",
        "orange_book" => "📙", "books" => "📚", "notebook_with_decorative_cover" => "📔",
        "ledger" => "📒", "page_with_curl" => "📃", "scroll" => "📜",
        "page_facing_up" => "📄", "newspaper" => "📰", "bookmark_tabs" => "📑",
        "bookmark" => "🔖", "label" => "🏷️", "money_with_wings" => "💸",
        "dollar" => "💵", "yen" => "💴", "euro" => "💶", "pound" => "💷",
        "credit_card" => "💳", "chart" => "💹", "email" | "e-mail" => "📧",
        "envelope" => "✉️", "inbox_tray" => "📥", "outbox_tray" => "📤",
        "package" => "📦", "mailbox" => "📫", "postbox" => "📮",
        "memo" => "📝", "clipboard" => "📋", "calendar" => "📅",
        "chart_with_upwards_trend" => "📈", "chart_with_downwards_trend" => "📉",
        "bar_chart" => "📊", "pushpin" => "📌", "round_pushpin" => "📍",
        "paperclip" => "📎", "straight_ruler" => "📏", "triangular_ruler" => "📐",
        "scissors" => "✂️", "lock" => "🔒", "unlock" => "🔓",
        "lock_with_ink_pen" => "🔏", "closed_lock_with_key" => "🔐",
        "key" => "🔑", "hammer" => "🔨", "wrench" => "🔧", "gear" => "⚙️",
        "link" => "🔗", "chains" => "⛓️", "gun" => "🔫", "knife" => "🔪",
        "pill" => "💊", "syringe" => "💉", "microscope" => "🔬",
        "telescope" => "🔭", "satellite" => "🛰️", "door" => "🚪",
        "bed" => "🛏️", "couch_and_lamp" => "🛋️", "toilet" => "🚽",
        "shower" => "🚿", "bathtub" => "🛁", "hourglass" => "⌛",
        "alarm_clock" => "⏰", "stopwatch" => "⏱️", "timer_clock" => "⏲️",
        "thermometer" => "🌡️", "sunny" => "☀️", "cloud" => "☁️",
        "partly_sunny" => "⛅", "thunder_cloud_and_rain" => "⛈️",
        "cloud_with_rain" => "🌧️", "cloud_with_snow" => "🌨️",
        "cloud_with_lightning" => "🌩️", "tornado" => "🌪️", "fog" => "🌫️",
        "wind_face" => "🌬️", "cyclone" => "🌀", "ocean" => "🌊",
        "earth_africa" => "🌍", "earth_americas" => "🌎", "earth_asia" => "🌏",
        "globe_with_meridians" => "🌐", "new_moon" => "🌑", "full_moon" => "🌕",
        "crescent_moon" => "🌙", "star2" => "🌟", "stars" => "🌠",
        "milky_way" => "🌌", "seedling" => "🌱", "evergreen_tree" => "🌲",
        "deciduous_tree" => "🌳", "palm_tree" => "🌴", "cactus" => "🌵",
        "tulip" => "🌷", "cherry_blossom" => "🌸", "rose" => "🌹",
        "hibiscus" => "🌺", "sunflower" => "🌻", "blossom" => "🌼",
        "corn" => "🌽", "ear_of_rice" => "🌾", "herb" => "🌿",
        "four_leaf_clover" => "🍀", "maple_leaf" => "🍁", "fallen_leaf" => "🍂",
        "leaves" => "🍃", "mushroom" => "🍄", "chestnut" => "🌰",
        "grapes" => "🍇", "melon" => "🍈", "watermelon" => "🍉",
        "tangerine" => "🍊", "lemon" => "🍋", "banana" => "🍌",
        "pineapple" => "🍍", "mango" => "🥭", "green_apple" => "🍏",
        "pear" => "🍐", "peach" => "🍑", "cherries" => "🍒",
        "strawberry" => "🍓", "kiwifruit" => "🥝", "tomato" => "🍅",
        "coconut" => "🥥", "avocado" => "🥑", "eggplant" => "🍆",
        "potato" => "🥔", "carrot" => "🥕", "hot_pepper" => "🌶️",
        "cucumber" => "🥒", "broccoli" => "🥦", "garlic" => "🧄",
        "onion" => "🧅", "peanuts" => "🥜", "bread" => "🍞",
        "croissant" => "🥐", "baguette_bread" => "🥖", "pretzel" => "🥨",
        "cheese" => "🧀", "egg" => "🥚", "bacon" => "🥓", "pancakes" => "🥞",
        "waffle" => "🧇", "meat_on_bone" => "🍖", "poultry_leg" => "🍗",
        "hamburger" => "🍔", "fries" => "🍟", "hotdog" => "🌭",
        "sandwich" => "🥪", "taco" => "🌮", "burrito" => "🌯",
        "salad" => "🥗", "popcorn" => "🍿", "ramen" => "🍜",
        "spaghetti" => "🍝", "sushi" => "🍣", "bento" => "🍱",
        "curry" => "🍛", "rice" => "🍚", "icecream" => "🍦",
        "ice_cream" => "🍨", "doughnut" => "🍩", "cookie" => "🍪",
        "birthday" => "🎂", "cake" => "🍰", "cupcake" => "🧁",
        "chocolate_bar" => "🍫", "candy" => "🍬", "lollipop" => "🍭",
        "honey_pot" => "🍯", "baby_bottle" => "🍼", "milk_glass" => "🥛",
        "tea" => "🍵", "sake" => "🍶", "wine_glass" => "🍷",
        "cocktail" => "🍸", "tropical_drink" => "🍹", "beers" => "🍻",
        "clinking_glasses" => "🥂", "whisky" => "🥃", "bubble_tea" => "🧋",
        "house" => "🏠", "house_with_garden" => "🏡", "office" => "🏢",
        "hospital" => "🏥", "school" => "🏫", "hotel" => "🏨",
        "convenience_store" => "🏪", "factory" => "🏭", "castle" => "🏰",
        "wedding" => "💒", "tokyo_tower" => "🗼", "statue_of_liberty" => "🗽",
        "church" => "⛪", "mosque" => "🕌", "synagogue" => "🕍",
        "fountain" => "⛲", "tent" => "⛺", "foggy" => "🌁",
        "night_with_stars" => "🌃", "city_sunrise" => "🌇", "city_sunset" => "🌆",
        "bridge_at_night" => "🌉", "hotsprings" => "♨️", "carousel_horse" => "🎠",
        "ferris_wheel" => "🎡", "roller_coaster" => "🎢", "barber" => "💈",
        "circus_tent" => "🎪", "steam_locomotive" => "🚂", "train" => "🚆",
        "metro" => "🚇", "bus" => "🚌", "trolleybus" => "🚎",
        "minibus" => "🚐", "ambulance" => "🚑", "fire_engine" => "🚒",
        "police_car" => "🚓", "taxi" => "🚕", "red_car" => "🚗",
        "blue_car" => "🚙", "truck" => "🚚", "articulated_lorry" => "🚛",
        "tractor" => "🚜", "bike" => "🚲", "motorcycle" => "🏍️",
        "fuelpump" => "⛽", "rotating_light" => "🚨", "traffic_light" => "🚥",
        "vertical_traffic_light" => "🚦", "construction" => "🚧",
        "anchor" => "⚓", "boat" | "sailboat" => "⛵", "speedboat" => "🚤",
        "ship" => "🚢", "helicopter" => "🚁",
        "mountain_cableway" => "🚠", "aerial_tramway" => "🚡",
        "dog2" => "🐕", "cat2" => "🐈", "mouse" => "🐭", "hamster" => "🐹",
        "rabbit" => "🐰", "fox_face" => "🦊", "bear" => "🐻",
        "panda_face" => "🐼", "koala" => "🐨", "tiger" => "🐯",
        "lion" => "🦁", "cow" => "🐮", "pig" => "🐷", "frog" => "🐸",
        "monkey_face" => "🐵", "monkey" => "🐒", "chicken" => "🐔",
        "penguin" => "🐧", "bird" => "🐦", "duck" => "🦆", "eagle" => "🦅",
        "owl" => "🦉", "bat" => "🦇", "wolf" => "🐺", "boar" => "🐗",
        "horse" => "🐴", "unicorn" => "🦄", "bee" | "honeybee" => "🐝",
        "bug" => "🐛", "butterfly" => "🦋", "snail" => "🐌",
        "lady_beetle" => "🐞", "ant" => "🐜", "spider" => "🕷️",
        "scorpion" => "🦂", "turtle" => "🐢", "snake" => "🐍",
        "lizard" => "🦎", "dragon" => "🐉", "whale" => "🐳",
        "dolphin" => "🐬", "fish" => "🐟", "tropical_fish" => "🐠",
        "shark" => "🦈", "octopus" => "🐙", "shell" => "🐚",
        "crab" => "🦀", "shrimp" => "🦐", "squid" => "🦑",
        "elephant" => "🐘", "camel" => "🐫", "giraffe" => "🦒",
        "zebra" => "🦓", "deer" => "🦌", "kangaroo" => "🦘",
        "pig2" => "🐖", "ram" => "🐏", "sheep" => "🐑", "goat" => "🐐",
        "llama" => "🦙", "peacock" => "🦚", "swan" => "🦢",
        "flamingo" => "🦩", "paw_prints" => "🐾", "bouquet" => "💐",
        "100" => "💯", "1234" => "🔢", "abc" => "🔤", "abcd" => "🔡",
        "capital_abcd" => "🔠", "symbols" => "🔣", "musical_note" => "🎵",
        "notes" => "🎶", "heavy_plus_sign" => "➕", "heavy_minus_sign" => "➖",
        "heavy_division_sign" => "➗", "heavy_multiplication_x" => "✖️",
        "infinity" => "♾️", "bangbang" => "‼️", "interrobang" => "⁉️",
        "grey_question" => "❔", "grey_exclamation" => "❕",
        "arrow_up" => "⬆️", "arrow_down" => "⬇️", "arrow_left" => "⬅️",
        "arrow_right" => "➡️", "arrow_upper_right" => "↗️",
        "arrow_lower_right" => "↘️", "arrow_lower_left" => "↙️",
        "arrow_upper_left" => "↖️", "arrow_up_down" => "↕️",
        "left_right_arrow" => "↔️", "leftwards_arrow_with_hook" => "↩️",
        "arrow_right_hook" => "↪️", "arrow_heading_up" => "⤴️",
        "arrow_heading_down" => "⤵️", "arrows_clockwise" => "🔃",
        "arrows_counterclockwise" => "🔄", "back" => "🔙", "end" => "🔚",
        "on" => "🔛", "soon" => "🔜", "top" => "🔝",
        "place_of_worship" => "🛐", "atom_symbol" => "⚛️", "om" => "🕉️",
        "wheel_of_dharma" => "☸️", "yin_yang" => "☯️", "peace_symbol" => "☮️",
        "radioactive" => "☢️", "biohazard" => "☣️", "aries" => "♈",
        "taurus" => "♉", "gemini" => "♊", "cancer" => "♋",
        "leo" => "♌", "virgo" => "♍", "libra" => "♎",
        "scorpius" => "♏", "sagittarius" => "♐", "capricorn" => "♑",
        "aquarius" => "♒", "pisces" => "♓", "shuffle_tracks_button" => "🔀",
        "repeat" => "🔁", "repeat_one" => "🔂", "arrow_forward" => "▶️",
        "fast_forward" => "⏩", "arrow_backward" => "◀️", "rewind" => "⏪",
        "arrow_up_small" => "🔼", "arrow_double_up" => "⏫",
        "arrow_down_small" => "🔽", "arrow_double_down" => "⏬",
        "pause_button" => "⏸️", "stop_button" => "⏹️", "record_button" => "⏺️",
        "eject_button" => "⏏️", "cinema" => "🎦", "low_brightness" => "🔅",
        "high_brightness" => "🔆", "signal_strength" => "📶",
        "vibration_mode" => "📳", "mobile_phone_off" => "📴",
        "recycle" => "♻️", "wheelchair" => "♿", "no_smoking" => "🚭",
        "potable_water" => "🚰", "mens" => "🚹", "womens" => "🚺",
        "restroom" => "🚻", "baby_symbol" => "🚼", "wc" => "🚾",
        "passport_control" => "🛂", "customs" => "🛃", "baggage_claim" => "🛄",
        "left_luggage" => "🛅", "ballot_box_with_check" => "☑️",
        "radio_button" => "🔘", "red_circle" => "🔴", "orange_circle" => "🟠",
        "yellow_circle" => "🟡", "green_circle" => "🟢", "blue_circle" => "🔵",
        "purple_circle" => "🟣", "brown_circle" => "🟤", "black_circle" => "⚫",
        "white_circle" => "⚪", "red_square" => "🟥", "orange_square" => "🟧",
        "yellow_square" => "🟨", "green_square" => "🟩", "blue_square" => "🟦",
        "purple_square" => "🟪", "brown_square" => "🟫", "black_large_square" => "⬛",
        "white_large_square" => "⬜", "black_medium_square" => "◼️",
        "white_medium_square" => "◻️", "black_small_square" => "▪️",
        "white_small_square" => "▫️", "large_orange_diamond" => "🔶",
        "large_blue_diamond" => "🔷", "small_orange_diamond" => "🔸",
        "small_blue_diamond" => "🔹", "small_red_triangle" => "🔺",
        "small_red_triangle_down" => "🔻", "diamond_shape_with_a_dot_inside" => "💠",
        "loop" => "➿", "white_square_button" => "🔳", "black_square_button" => "🔲",
        "checkered_flag" => "🏁", "triangular_flag_on_post" => "🚩",
        "crossed_flags" => "🎌", "black_flag" => "🏴", "white_flag" => "🏳️",
        "rainbow_flag" => "🏳️‍🌈", "pirate_flag" => "🏴‍☠️",
        "woman_technologist" => "👩‍💻", "man_technologist" => "👨‍💻",
        "woman_scientist" => "👩‍🔬", "man_scientist" => "👨‍🔬",
        "woman_teacher" => "👩‍🏫", "man_teacher" => "👨‍🏫",
        // -- v15: common GitHub shortcodes that were missing --
        "date" => "📅", "spiral_calendar" => "🗓️", "spiral_notepad" => "🗒️",
        "hourglass_flowing_sand" => "⏳", "clock1" => "🕐", "clock2" => "🕑",
        "clock3" => "🕒", "clock4" => "🕓", "clock5" => "🕔", "clock6" => "🕕",
        "clock7" => "🕖", "clock8" => "🕗", "clock9" => "🕘", "clock10" => "🕙",
        "clock11" => "🕚", "clock12" => "🕛", "clock130" => "🕜",
        "clock230" => "🕝", "clock330" => "🕞", "clock430" => "🕟",
        "clock530" => "🕠", "clock630" => "🕡", "clock730" => "🕢",
        "clock830" => "🕣", "clock930" => "🕤", "clock1030" => "🕥",
        "clock1130" => "🕦", "clock1230" => "🕧",
        "info" => "ℹ️", "bell" => "🔔", "no_bell" => "🔕",
        "loudspeaker" => "📢", "mega" => "📣", "postal_horn" => "📯",
        "speaker" => "🔈", "mute" => "🔇", "sound" => "🔉", "loud_sound" => "🔊",
        "microphone" => "🎤", "headphones" => "🎧", "radio" => "📻",
        "musical_score" => "🎼", "saxophone" => "🎷", "guitar" => "🎸",
        "musical_keyboard" => "🎹", "trumpet" => "🎺", "violin" => "🎻",
        "drum" => "🥁", "banjo" => "🪕", "accordion" => "🪗",
        "file_folder" => "📁", "open_file_folder" => "📂", "card_index" => "📇",
        "card_index_dividers" => "🗂️", "card_file_box" => "🗃️",
        "file_cabinet" => "🗄️", "wastebasket" => "🗑️", "newspaper_roll" => "🗞️",
        "ballot_box_with_ballot" => "🗳️", "abacus" => "🧮",
        "pencil2" => "✏️", "pen" => "🖊️", "fountain_pen" => "🖋️",
        "black_nib" => "✒️", "paintbrush" => "🖌️", "crayon" => "🖍️",
        "paperclips" => "🖇️", "hocho" => "🔪",
        "hammer_and_wrench" => "🛠️", "screwdriver" => "🪛",
        "nut_and_bolt" => "🔩", "toolbox" => "🧰", "magnet" => "🧲",
        "ladder" => "🪜", "hook" => "🪝", "carpentry_saw" => "🪚",
        "test_tube" => "🧪", "petri_dish" => "🧫", "dna" => "🧬",
        "alembic" => "⚗️", "level_slider" => "🎚️", "control_knobs" => "🎛️",
        "joystick" => "🕹️",
        "tm" => "™️", "copyright" => "©️", "registered" => "®️",
        "no_entry" => "⛔", "no_entry_sign" => "🚫", "o" => "⭕",
        "new" => "🆕", "free" => "🆓", "cool" => "🆒", "sos" => "🆘",
        "id" => "🆔", "vs" => "🆚", "accept" => "🉑",
        "heavy_dollar_sign" => "💲", "currency_exchange" => "💱",
        "zero" => "0️⃣", "one" => "1️⃣", "two" => "2️⃣", "three" => "3️⃣",
        "four" => "4️⃣", "five" => "5️⃣", "six" => "6️⃣", "seven" => "7️⃣",
        "eight" => "8️⃣", "nine" => "9️⃣", "hash" => "#️⃣",
        "asterisk" => "*️⃣", "keycap_ten" => "🔟",
        "open_hands" => "👐", "folded_hands" => "🙏",
        "ear" => "👂", "nose" => "👃", "eye" => "👁️",
        "leg" => "🦵", "foot" => "🦶", "family" => "👪",
        "footprints" => "👣", "running" => "🏃", "walking" => "🚶",
        "dancer" => "💃", "dancers" => "👯", "bath" => "🛀",
        "person_in_bed" => "🛌",
        _ => return None,

    })
}

/// Every shortcode name [`emoji_lookup`] knows (kept in sync by
/// the `emoji_names_all_lookup` test), for completion UIs.
pub const EMOJI_NAMES: &[&str] = &[
    "smile", "grin", "grinning", "joy", "laughing", "wink", "blush", "sweat_smile",
    "cry", "sob", "angry", "rage", "confused", "thinking", "sleepy", "neutral_face",
    "sunglasses", "yum", "kissing_heart", "innocent", "partying_face", "heart", "broken_heart", "star",
    "fire", "+1", "-1", "ok_hand", "pray", "clap", "muscle", "eyes",
    "sparkles", "tada", "rocket", "white_check_mark", "heavy_check_mark", "cross", "warning", "question",
    "exclamation", "bulb", "book", "pencil", "coffee", "sun", "moon", "rainbow",
    "flower", "dog", "cat", "smile_cat", "wave", "point_up", "raised_hands", "gift",
    "balloon", "zap", "snowflake", "umbrella", "apple", "pizza", "beer", "car",
    "airplane", "computer", "phone", "moneybag", "crown", "gem", "hundred", "skull",
    "ghost", "alien", "robot", "smiley", "sweat", "weary", "tired_face", "fearful",
    "scream", "astonished", "flushed", "dizzy_face", "mask", "thermometer_face", "head_bandage", "nauseated_face",
    "sneezing_face", "hot_face", "cold_face", "woozy_face", "exploding_head", "cowboy_hat_face", "disguised_face", "nerd_face",
    "monocle_face", "shushing_face", "yawning_face", "saluting_face", "melting_face", "pleading_face", "face_with_tears_of_joy", "rofl",
    "slightly_smiling_face", "upside_down_face", "relieved", "heart_eyes", "star_struck", "kissing", "kissing_smiling_eyes", "kissing_closed_eyes",
    "stuck_out_tongue", "stuck_out_tongue_winking_eye", "zany_face", "stuck_out_tongue_closed_eyes", "money_mouth_face", "hugs", "hand_over_mouth", "zipper_mouth_face",
    "raised_eyebrow", "expressionless", "unamused", "roll_eyes", "grimacing", "lying_face", "pensive", "drooling_face",
    "sleeping", "face_with_spiral_eyes", "no_mouth", "smirk", "persevere", "disappointed", "worried", "triumph",
    "open_mouth", "hushed", "anguished", "frowning", "disappointed_relieved", "sweat_drops", "dash", "hole",
    "bomb", "speech_balloon", "thought_balloon", "zzz", "shit", "clown_face", "japanese_ogre", "japanese_goblin",
    "imp", "smiling_imp", "see_no_evil", "hear_no_evil", "speak_no_evil", "love_letter", "cupid", "gift_heart",
    "sparkling_heart", "heartpulse", "heartbeat", "revolving_hearts", "two_hearts", "heart_decoration", "heavy_heart_exclamation", "orange_heart",
    "yellow_heart", "green_heart", "blue_heart", "purple_heart", "brown_heart", "black_heart", "white_heart", "pink_heart",
    "kiss", "anger", "collision", "dizzy", "raised_hand", "vulcan_salute", "pinched_fingers", "pinching_hand",
    "v", "crossed_fingers", "love_you_gesture", "metal", "call_me_hand", "point_left", "point_right", "point_up_2",
    "middle_finger", "point_down", "fist", "punch", "fist_left", "fist_right", "raised_back_of_hand", "handshake",
    "writing_hand", "nail_care", "selfie", "brain", "bone", "tooth", "tongue", "lips",
    "baby", "child", "boy", "girl", "adult", "man", "woman", "older_adult",
    "old_man", "old_woman", "policeman", "construction_worker", "guard", "detective", "scientist", "teacher",
    "farmer", "cook", "artist", "firefighter", "astronaut", "superhero", "mage", "fairy",
    "vampire", "zombie", "genie", "elf", "angel", "santa", "christmas_tree", "snowman",
    "jack_o_lantern", "fireworks", "sparkler", "firecracker", "red_envelope", "ribbon", "ticket", "medal",
    "trophy", "soccer", "baseball", "basketball", "football", "tennis", "volleyball", "rugby_football",
    "8ball", "ping_pong", "badminton", "goal_net", "ice_hockey", "golf", "fishing_pole_and_fish", "running_shirt_with_sash",
    "ski", "dart", "video_game", "game_die", "spades", "hearts", "diamonds", "clubs",
    "chess_pawn", "joker", "mahjong", "performing_arts", "art", "thread", "yarn", "eyeglasses",
    "dark_sunglasses", "necktie", "shirt", "jeans", "dress", "kimono", "bikini", "purse",
    "handbag", "school_satchel", "mans_shoe", "athletic_shoe", "high_heel", "sandal", "boot", "lipstick",
    "ring", "closed_umbrella", "briefcase", "watch", "iphone", "calling", "telephone", "telephone_receiver",
    "pager", "fax", "battery", "electric_plug", "desktop_computer", "printer", "keyboard", "computer_mouse",
    "trackball", "minidisc", "floppy_disk", "cd", "dvd", "movie_camera", "film_strip", "film_projector",
    "clapper", "tv", "camera", "camera_flash", "video_camera", "vhs", "mag", "mag_right",
    "candle", "flashlight", "lantern", "notebook", "closed_book", "green_book", "blue_book", "orange_book",
    "books", "notebook_with_decorative_cover", "ledger", "page_with_curl", "scroll", "page_facing_up", "newspaper", "bookmark_tabs",
    "bookmark", "label", "money_with_wings", "dollar", "yen", "euro", "pound", "credit_card",
    "chart", "e-mail", "envelope", "inbox_tray", "outbox_tray", "package", "mailbox", "postbox",
    "memo", "clipboard", "calendar", "chart_with_upwards_trend", "chart_with_downwards_trend", "bar_chart", "pushpin", "round_pushpin",
    "paperclip", "straight_ruler", "triangular_ruler", "scissors", "lock", "unlock", "lock_with_ink_pen", "closed_lock_with_key",
    "key", "hammer", "wrench", "gear", "link", "chains", "gun", "knife",
    "pill", "syringe", "microscope", "telescope", "satellite", "door", "bed", "couch_and_lamp",
    "toilet", "shower", "bathtub", "hourglass", "alarm_clock", "stopwatch", "timer_clock", "thermometer",
    "sunny", "cloud", "partly_sunny", "thunder_cloud_and_rain", "cloud_with_rain", "cloud_with_snow", "cloud_with_lightning", "tornado",
    "fog", "wind_face", "cyclone", "ocean", "earth_africa", "earth_americas", "earth_asia", "globe_with_meridians",
    "new_moon", "full_moon", "crescent_moon", "star2", "stars", "milky_way", "seedling", "evergreen_tree",
    "deciduous_tree", "palm_tree", "cactus", "tulip", "cherry_blossom", "rose", "hibiscus", "sunflower",
    "blossom", "corn", "ear_of_rice", "herb", "four_leaf_clover", "maple_leaf", "fallen_leaf", "leaves",
    "mushroom", "chestnut", "grapes", "melon", "watermelon", "tangerine", "lemon", "banana",
    "pineapple", "mango", "green_apple", "pear", "peach", "cherries", "strawberry", "kiwifruit",
    "tomato", "coconut", "avocado", "eggplant", "potato", "carrot", "hot_pepper", "cucumber",
    "broccoli", "garlic", "onion", "peanuts", "bread", "croissant", "baguette_bread", "pretzel",
    "cheese", "egg", "bacon", "pancakes", "waffle", "meat_on_bone", "poultry_leg", "hamburger",
    "fries", "hotdog", "sandwich", "taco", "burrito", "salad", "popcorn", "ramen",
    "spaghetti", "sushi", "bento", "curry", "rice", "icecream", "ice_cream", "doughnut",
    "cookie", "birthday", "cake", "cupcake", "chocolate_bar", "candy", "lollipop", "honey_pot",
    "baby_bottle", "milk_glass", "tea", "sake", "wine_glass", "cocktail", "tropical_drink", "beers",
    "clinking_glasses", "whisky", "bubble_tea", "house", "house_with_garden", "office", "hospital", "school",
    "hotel", "convenience_store", "factory", "castle", "wedding", "tokyo_tower", "statue_of_liberty", "church",
    "mosque", "synagogue", "fountain", "tent", "foggy", "night_with_stars", "city_sunrise", "city_sunset",
    "bridge_at_night", "hotsprings", "carousel_horse", "ferris_wheel", "roller_coaster", "barber", "circus_tent", "steam_locomotive",
    "train", "metro", "bus", "trolleybus", "minibus", "ambulance", "fire_engine", "police_car",
    "taxi", "red_car", "blue_car", "truck", "articulated_lorry", "tractor", "bike", "motorcycle",
    "fuelpump", "rotating_light", "traffic_light", "vertical_traffic_light", "construction", "anchor", "sailboat", "speedboat",
    "ship", "helicopter", "mountain_cableway", "aerial_tramway", "dog2", "cat2", "mouse", "hamster",
    "rabbit", "fox_face", "bear", "panda_face", "koala", "tiger", "lion", "cow",
    "pig", "frog", "monkey_face", "monkey", "chicken", "penguin", "bird", "duck",
    "eagle", "owl", "bat", "wolf", "boar", "horse", "unicorn", "honeybee",
    "bug", "butterfly", "snail", "lady_beetle", "ant", "spider", "scorpion", "turtle",
    "snake", "lizard", "dragon", "whale", "dolphin", "fish", "tropical_fish", "shark",
    "octopus", "shell", "crab", "shrimp", "squid", "elephant", "camel", "giraffe",
    "zebra", "deer", "kangaroo", "pig2", "ram", "sheep", "goat", "llama",
    "peacock", "swan", "flamingo", "paw_prints", "bouquet", "100", "1234", "abc",
    "abcd", "capital_abcd", "symbols", "musical_note", "notes", "heavy_plus_sign", "heavy_minus_sign", "heavy_division_sign",
    "heavy_multiplication_x", "infinity", "bangbang", "interrobang", "grey_question", "grey_exclamation", "arrow_up", "arrow_down",
    "arrow_left", "arrow_right", "arrow_upper_right", "arrow_lower_right", "arrow_lower_left", "arrow_upper_left", "arrow_up_down", "left_right_arrow",
    "leftwards_arrow_with_hook", "arrow_right_hook", "arrow_heading_up", "arrow_heading_down", "arrows_clockwise", "arrows_counterclockwise", "back", "end",
    "on", "soon", "top", "place_of_worship", "atom_symbol", "om", "wheel_of_dharma", "yin_yang",
    "peace_symbol", "radioactive", "biohazard", "aries", "taurus", "gemini", "cancer", "leo",
    "virgo", "libra", "scorpius", "sagittarius", "capricorn", "aquarius", "pisces", "shuffle_tracks_button",
    "repeat", "repeat_one", "arrow_forward", "fast_forward", "arrow_backward", "rewind", "arrow_up_small", "arrow_double_up",
    "arrow_down_small", "arrow_double_down", "pause_button", "stop_button", "record_button", "eject_button", "cinema", "low_brightness",
    "high_brightness", "signal_strength", "vibration_mode", "mobile_phone_off", "recycle", "wheelchair", "no_smoking", "potable_water",
    "mens", "womens", "restroom", "baby_symbol", "wc", "passport_control", "customs", "baggage_claim",
    "left_luggage", "ballot_box_with_check", "radio_button", "red_circle", "orange_circle", "yellow_circle", "green_circle", "blue_circle",
    "purple_circle", "brown_circle", "black_circle", "white_circle", "red_square", "orange_square", "yellow_square", "green_square",
    "blue_square", "purple_square", "brown_square", "black_large_square", "white_large_square", "black_medium_square", "white_medium_square", "black_small_square",
    "white_small_square", "large_orange_diamond", "large_blue_diamond", "small_orange_diamond", "small_blue_diamond", "small_red_triangle", "small_red_triangle_down", "diamond_shape_with_a_dot_inside",
    "loop", "white_square_button", "black_square_button", "checkered_flag", "triangular_flag_on_post", "crossed_flags", "black_flag", "white_flag",
    "rainbow_flag", "pirate_flag", "woman_technologist", "man_technologist", "woman_scientist", "man_scientist", "woman_teacher", "man_teacher",
    "date", "spiral_calendar", "spiral_notepad", "hourglass_flowing_sand", "clock1", "clock2", "clock3", "clock4",
    "clock5", "clock6", "clock7", "clock8", "clock9", "clock10", "clock11", "clock12",
    "clock130", "clock230", "clock330", "clock430", "clock530", "clock630", "clock730", "clock830",
    "clock930", "clock1030", "clock1130", "clock1230", "info", "bell", "no_bell", "loudspeaker",
    "mega", "postal_horn", "speaker", "mute", "sound", "loud_sound", "microphone", "headphones",
    "radio", "musical_score", "saxophone", "guitar", "musical_keyboard", "trumpet", "violin", "drum",
    "banjo", "accordion", "file_folder", "open_file_folder", "card_index", "card_index_dividers", "card_file_box", "file_cabinet",
    "wastebasket", "newspaper_roll", "ballot_box_with_ballot", "abacus", "pencil2", "pen", "fountain_pen", "black_nib",
    "paintbrush", "crayon", "paperclips", "hocho", "hammer_and_wrench", "screwdriver", "nut_and_bolt", "toolbox",
    "magnet", "ladder", "hook", "carpentry_saw", "test_tube", "petri_dish", "dna", "alembic",
    "level_slider", "control_knobs", "joystick", "tm", "copyright", "registered", "no_entry", "no_entry_sign",
    "o", "new", "free", "cool", "sos", "id", "vs", "accept",
    "heavy_dollar_sign", "currency_exchange", "zero", "one", "two", "three", "four", "five",
    "six", "seven", "eight", "nine", "hash", "asterisk", "keycap_ten", "open_hands",
    "folded_hands", "ear", "nose", "eye", "leg", "foot", "family", "footprints",
    "running", "walking", "dancer", "dancers", "bath", "person_in_bed",
];

/// Emoji completion candidates for a partial shortcode:
/// prefix matches first, then substring matches, at most
/// `limit`, as (name, emoji) pairs.
pub fn emoji_suggestions(query: &str, limit: usize) -> Vec<(&'static str, &'static str)> {
    let q = query.to_ascii_lowercase();
    let mut prefix = Vec::new();
    let mut substring = Vec::new();
    for name in EMOJI_NAMES {
        if name.starts_with(&q) {
            prefix.push(*name);
        } else if name.contains(&q) {
            substring.push(*name);
        }
    }
    prefix.extend(substring);
    prefix
        .into_iter()
        .take(limit)
        .filter_map(|name| emoji_lookup(name).map(|e| (name, e)))
        .collect()
}

/// Expand common emoji shortcodes (`:smile:`, `:heart:`, ...) to Unicode.
/// Unknown codes are left untouched. Never applied inside code spans
/// (the parser applies it only to plain text).
/// `emoji_replace` for an owned/borrowed run: with no ':' the
/// owned string moves through with no extra copy.
fn emoji_replace_cow(text: Cow<str>) -> String {
    if text.contains(':') {
        emoji_replace(&text)
    } else {
        text.into_owned()
    }
}

pub fn emoji_replace(text: &str) -> String {
    // Fast path: no ':' means no shortcode; avoid the
    // char-by-char copy (this runs on every plain-text span).
    if !text.contains(':') {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b':' {
            // Scan a candidate `:name:` (names are [a-z0-9_+-], <= 48 chars).
            let mut j = i + 1;
            while j < bytes.len()
                && j - i <= 49
                && (bytes[j].is_ascii_alphanumeric()
                    || bytes[j] == b'_'
                    || bytes[j] == b'+'
                    || bytes[j] == b'-')
            {
                j += 1;
            }
            if j > i + 1 && j < bytes.len() && bytes[j] == b':' {
                if let Some(emoji) = emoji_lookup(&text[i + 1..j]) {
                    out.push_str(emoji);
                    i = j + 1;
                    continue;
                }
            }
        }
        // Copy one UTF-8 char verbatim.
        let ch_len = utf8_len(bytes[i]);
        out.push_str(&text[i..i + ch_len]);
        i += ch_len;
    }
    out
}

/// Length in bytes of the UTF-8 sequence starting with `b`.
fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("../../../research/sample.md");
    const SAMPLE2: &str = include_str!("../../../research/sample2.md");

    fn plain_text(spans: &[InlineSpan]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    fn find_kind<'a>(doc: &'a ParsedDoc, pred: impl Fn(&BlockKind) -> bool) -> Option<&'a Block> {
        doc.blocks.iter().find(|b| pred(&b.kind))
    }

    /// Every block's stored source must equal the slice of the original
    /// text at its range, and every span must lie inside its block.
    fn assert_sources_consistent(text: &str, doc: &ParsedDoc) {
        fn check_block(text: &str, b: &Block) {
            assert_eq!(
                &text[b.source_start..b.source_end],
                b.source,
                "block source mismatch: {b:?}"
            );
            assert!(
                !b.source.ends_with('\n'),
                "block source has trailing newline: {:?}",
                b.source
            );
            for sp in &b.spans {
                assert!(
                    sp.source_start >= b.source_start && sp.source_end <= b.source_end,
                    "span {sp:?} outside block {b:?}"
                );
                assert!(sp.source_start <= sp.source_end);
            }
            for item in &b.items {
                assert!(item.source_start >= b.source_start && item.source_end <= b.source_end);
                for sp in &item.spans {
                    assert!(
                        sp.source_start >= item.source_start && sp.source_end <= item.source_end,
                        "item span {sp:?} outside item {item:?}"
                    );
                }
                for child in &item.children {
                    check_block(text, child);
                }
            }
            for child in &b.children {
                check_block(text, child);
            }
            for row in &b.rows {
                for cell in row {
                    for sp in cell {
                        assert!(
                            sp.source_start >= b.source_start && sp.source_end <= b.source_end,
                            "cell span {sp:?} outside table {b:?}"
                        );
                    }
                }
            }
        }
        for b in &doc.blocks {
            check_block(text, b);
        }
        // Spans inside one block must not overlap (checked in order).
        fn check_no_overlap(spans: &[InlineSpan]) {
            let mut prev_end = 0usize;
            for sp in spans {
                assert!(sp.source_start >= prev_end, "overlapping spans: {spans:?}");
                prev_end = sp.source_end;
            }
        }
        fn check_tree(b: &Block) {
            check_no_overlap(&b.spans);
            for item in &b.items {
                check_no_overlap(&item.spans);
                for child in &item.children {
                    check_tree(child);
                }
            }
            for child in &b.children {
                check_tree(child);
            }
            for row in &b.rows {
                for cell in row {
                    check_no_overlap(cell);
                }
            }
        }
        for b in &doc.blocks {
            check_tree(b);
        }
    }

    #[test]
    fn sample_blocks_and_headings() {
        let doc = parse(SAMPLE, &Extensions::default());
        // H1, paragraph, H2, quote, ul, ol, table, code, math para, TOC.
        assert_eq!(
            doc.blocks.len(),
            10,
            "blocks: {:?}",
            doc.blocks.iter().map(|b| &b.kind).collect::<Vec<_>>()
        );
        assert!(matches!(doc.blocks[0].kind, BlockKind::Heading(1)));
        assert!(matches!(doc.blocks[2].kind, BlockKind::Heading(2)));
        assert_eq!(doc.headings.len(), 2);
        assert_eq!(doc.headings[0].level, 1);
        assert_eq!(doc.headings[0].text, "Typora 研究样例");
        assert_eq!(doc.headings[1].level, 2);
        assert_eq!(doc.headings[1].text, "二级标题");
        assert!(matches!(doc.blocks[9].kind, BlockKind::Toc));
    }

    #[test]
    fn underline_html_tag_parses_and_exports() {
        let doc = parse("a <u>under **bold**</u> b\n", &Extensions::default());
        let para = &doc.blocks[0];
        assert!(para.spans.iter().any(|s| s.underline && s.text.contains("under")));
        assert!(para.spans.iter().any(|s| s.underline && s.bold));
        assert!(!plain_text(&para.spans).contains("<u>"));
        let html = render_html_body("a <u>under</u> b\n", &Extensions::default());
        assert!(html.contains("<u>under</u>"), "{html}");
    }

    #[test]
    fn sample_inline_styles() {
        let doc = parse(SAMPLE, &Extensions::default());
        let para = &doc.blocks[1];
        assert!(matches!(para.kind, BlockKind::Paragraph));
        let text = plain_text(&para.spans);
        assert!(text.contains("粗体"), "{text}");
        assert!(text.contains("斜体"), "{text}");
        assert!(text.contains("行内代码"), "{text}");
        assert!(text.contains("删除线"), "{text}");
        assert!(text.contains("链接"), "{text}");
        assert!(para.spans.iter().any(|s| s.bold && s.text.contains("粗体")));
        assert!(para.spans.iter().any(|s| s.italic && s.text.contains("斜体")));
        assert!(para.spans.iter().any(|s| s.code && s.text.contains("行内代码")));
        assert!(para.spans.iter().any(|s| s.strike && s.text.contains("删除线")));
        assert!(para
            .spans
            .iter()
            .any(|s| s.link.as_deref() == Some("https://typora.io")));
    }

    #[test]
    fn sample_task_list_and_nested_list() {
        let doc = parse(SAMPLE, &Extensions::default());
        let list = find_kind(&doc, |k| matches!(k, BlockKind::List { ordered: false, .. }))
            .expect("unordered list");
        assert_eq!(list.items.len(), 4);
        assert_eq!(list.items[0].checked, None);
        assert_eq!(plain_text(&list.items[0].spans), "无序列表项一");
        assert_eq!(list.items[2].checked, Some(false));
        assert_eq!(plain_text(&list.items[2].spans), "待办事项");
        assert_eq!(list.items[3].checked, Some(true));
        assert_eq!(plain_text(&list.items[3].spans), "已完成事项");
        // Nested list lives in the second item's children.
        assert_eq!(list.items[1].children.len(), 1);
        let nested = &list.items[1].children[0];
        assert!(matches!(nested.kind, BlockKind::List { ordered: false, .. }));
        assert_eq!(nested.items.len(), 1);
        assert_eq!(plain_text(&nested.items[0].spans), "嵌套项");
        // Ordered list.
        let ol = find_kind(&doc, |k| matches!(k, BlockKind::List { ordered: true, .. }))
            .expect("ordered list");
        assert_eq!(ol.items.len(), 2);
        assert_eq!(plain_text(&ol.items[0].spans), "有序列表");
    }

    #[test]
    fn sample_table() {
        let doc = parse(SAMPLE, &Extensions::default());
        let table = find_kind(&doc, |k| matches!(k, BlockKind::Table)).expect("table");
        assert_eq!(table.aligns, vec![Align::Left, Align::Right, Align::Center]);
        assert_eq!(table.rows.len(), 3, "header + 2 body rows");
        assert_eq!(plain_text(&table.rows[0][0]), "姓名");
        assert_eq!(plain_text(&table.rows[1][0]), "张三");
        assert_eq!(plain_text(&table.rows[2][2]), "上海");
    }

    #[test]
    fn sample_code_block_and_quote() {
        let doc = parse(SAMPLE, &Extensions::default());
        let code = find_kind(&doc, |k| matches!(k, BlockKind::CodeBlock { .. })).expect("code");
        assert!(matches!(code.kind, BlockKind::CodeBlock { lang: Some(ref l) } if l == "rust"));
        assert!(code.source.contains("fn main()"));
        let quote = find_kind(&doc, |k| matches!(k, BlockKind::BlockQuote)).expect("quote");
        assert_eq!(quote.children.len(), 1);
        assert!(plain_text(&quote.spans).contains("这是一段引用"));
    }

    #[test]
    fn sample_math_literal_by_default() {
        let doc = parse(SAMPLE, &Extensions::default());
        let math_para = &doc.blocks[8];
        assert!(matches!(math_para.kind, BlockKind::Paragraph));
        assert_eq!(plain_text(&math_para.spans).trim(), "$$E = mc^2$$");
    }

    #[test]
    fn sample2_blocks() {
        let doc = parse(SAMPLE2, &Extensions::default());
        // code, math para, TOC, H1, H2, H3.
        assert_eq!(doc.blocks.len(), 6);
        assert!(matches!(doc.blocks[0].kind, BlockKind::CodeBlock { .. }));
        assert!(matches!(doc.blocks[2].kind, BlockKind::Toc));
        assert_eq!(
            doc.headings.iter().map(|h| h.level).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(doc.headings[0].text, "一级标题");
        assert_eq!(doc.headings[2].text, "三级标题");
    }

    #[test]
    fn source_ranges_match_text() {
        for text in [SAMPLE, SAMPLE2] {
            let doc = parse(text, &Extensions::default());
            assert_sources_consistent(text, &doc);
        }
        // A document with YAML, footnotes, HTML and a list exercises the
        // remaining block kinds.
        let text = "---\ntitle: Hi\n---\n\nText[^1].\n\n[^1]: note text\n\n<div>\nraw\n</div>\n\n- a\n- b\n";
        let doc = parse(text, &Extensions::default());
        assert_sources_consistent(text, &doc);
        assert!(matches!(doc.blocks[0].kind, BlockKind::Yaml));
        assert_eq!(doc.blocks[0].source, "---\ntitle: Hi\n---");
        assert_eq!(doc.footnotes.len(), 1);
        assert_eq!(doc.footnotes[0].label, "1");
        assert_eq!(plain_text(&doc.footnotes[0].spans), "note text");
        assert!(matches!(
            doc.blocks.iter().find(|b| matches!(b.kind, BlockKind::FootnoteDef { .. })),
            Some(_)
        ));
        assert!(matches!(
            doc.blocks.iter().find(|b| matches!(b.kind, BlockKind::Html)),
            Some(_)
        ));
    }

    #[test]
    fn source_map_round_trip() {
        let doc = parse(SAMPLE, &Extensions::default());
        let map = doc.source_map();
        assert_eq!(map.len(), doc.blocks.len());
        assert!(!map.is_empty());
        for (i, b) in doc.blocks.iter().enumerate() {
            assert_eq!(map.block_range(i), Some((b.source_start, b.source_end)));
            assert_eq!(map.block_index_at_offset(b.source_start), Some(i));
        }
        assert_eq!(map.block_index_at_offset(SAMPLE.len()), None);
    }

    #[test]
    fn emoji_names_all_lookup_and_suggestions() {
        for name in EMOJI_NAMES {
            assert!(emoji_lookup(name).is_some(), "{name} in EMOJI_NAMES but not lookup");
        }
        let sug = emoji_suggestions("smi", 8);
        assert!(sug.iter().any(|(n, _)| *n == "smile"), "{sug:?}");
        assert!(sug.len() <= 8);
        assert!(emoji_suggestions("zzzznope", 8).is_empty());
    }

    #[test]
    fn emoji_replace_known_and_unknown() {
        assert_eq!(emoji_replace(":smile:"), "😊");
        assert_eq!(emoji_replace("hi :heart: and :fire:!"), "hi ❤️ and 🔥!");
        assert_eq!(
            emoji_replace(":thumbsup: :star: :check: :x: :warning: :rocket: :tada:"),
            "👍 ⭐ ✅ ❌ ⚠️ 🚀 🎉"
        );
        assert_eq!(emoji_replace(":grinning: :joy: :cry: :ok_hand:"), "😀 😂 😢 👌");
        assert_eq!(emoji_replace(":unknown_code: stays"), ":unknown_code: stays");
        assert_eq!(emoji_replace(":thinking: :trophy: :dog2:"), "🤔 🏆 🐕");
        assert_eq!(emoji_replace(":woman_technologist: :+1:"), "👩‍💻 👍");
        assert_eq!(emoji_replace(":chart_with_upwards_trend:"), "📈");
        assert_eq!(emoji_replace("12:30 is not emoji"), "12:30 is not emoji");
        assert_eq!(emoji_replace(""), "");
    }

    #[test]
    fn emoji_expanded_in_text_not_in_code() {
        let doc = parse("Hello :rocket: and `:smile:` done\n", &Extensions::default());
        assert_eq!(doc.blocks.len(), 1);
        let text = plain_text(&doc.blocks[0].spans);
        assert!(text.contains('🚀'), "{text}");
        assert!(text.contains(":smile:"), "{text}");
        assert!(doc.blocks[0]
            .spans
            .iter()
            .any(|s| s.code && s.text == ":smile:"));
        assert!(!doc.blocks[0]
            .spans
            .iter()
            .any(|s| s.code && s.text.contains('😊')));
    }

    #[test]
    fn extensions_off_keep_literal() {
        let text = "==高亮== and H~2~O and X^2^ and $x$\n";
        let doc = parse(text, &Extensions::default());
        let joined = plain_text(&doc.blocks[0].spans);
        assert!(joined.contains("==高亮=="), "{joined}");
        assert!(joined.contains("H~2~O"), "{joined}");
        assert!(joined.contains("X^2^"), "{joined}");
        assert!(joined.contains("$x$"), "{joined}");

        // Switches on: math / sub / superscript / highlight are parsed,
        // including word-internal forms (the in-house scanner covers what
        // pulldown-cmark's delimiter rules reject).
        let mut ext = Extensions::default();
        ext.inline_math = true;
        ext.subscript = true;
        ext.superscript = true;
        ext.highlight = true;
        let doc = parse(text, &ext);
        let spans = &doc.blocks[0].spans;
        assert!(spans.iter().any(|s| s.hl && s.text == "高亮"), "{spans:?}");
        assert!(spans.iter().any(|s| s.sub && s.text == "2"), "{spans:?}");
        assert!(spans.iter().any(|s| s.sup && s.text == "2"), "{spans:?}");
        assert!(spans.iter().any(|s| s.math && s.text == "x"), "{spans:?}");
        // No literal markers remain in the span text.
        let joined = plain_text(spans);
        assert!(!joined.contains("=="), "{joined}");
        assert!(!joined.contains('~'), "{joined}");
        assert!(!joined.contains('^'), "{joined}");
        assert!(!joined.contains('$'), "{joined}");

        // Spaced forms also parse (via pulldown-cmark's own tags).
        let doc = parse("H ~2~ O and X ^2^ and $x$\n", &ext);
        let spans = &doc.blocks[0].spans;
        assert!(spans.iter().any(|s| s.sub && s.text == "2"), "{spans:?}");
        assert!(spans.iter().any(|s| s.sup && s.text == "2"), "{spans:?}");
        assert!(spans.iter().any(|s| s.math && s.text == "x"), "{spans:?}");
    }

    #[test]
    fn render_html_body_basic() {
        let html = render_html_body("# Hi\n\n**bold** and ~~strike~~\n", &Extensions::default());
        assert!(html.contains("<h1 id=\"hi\">Hi</h1>"), "{html}");
        assert!(html.contains("<strong>bold</strong>"), "{html}");
        assert!(html.contains("<del>strike</del>"), "{html}");
        assert!(!html.contains("<html>"), "{html}");
        let html = render_html_body("- [x] done\n", &Extensions::default());
        assert!(html.contains("checked"), "{html}");
    }

    #[test]
    fn autolink_bare_urls_and_email() {
        let doc = parse(
            "See www.example.com/docs, https://rust-lang.org/learn. Mail bob.smith+tag@example.co.uk!\n",
            &Extensions::default(),
        );
        let links: Vec<(&str, &str)> = doc.blocks[0]
            .spans
            .iter()
            .filter_map(|s| s.link.as_deref().map(|l| (s.text.as_str(), l)))
            .collect();
        assert_eq!(
            links,
            vec![
                ("www.example.com/docs", "https://www.example.com/docs"),
                ("https://rust-lang.org/learn", "https://rust-lang.org/learn"),
                ("bob.smith+tag@example.co.uk", "mailto:bob.smith+tag@example.co.uk"),
            ]
        );
        // Source ranges cover exactly the written text.
        for span in &doc.blocks[0].spans {
            if span.link.is_some() {
                let src = "See www.example.com/docs, https://rust-lang.org/learn. Mail bob.smith+tag@example.co.uk!\n";
                assert_eq!(&src[span.source_start..span.source_end], span.text);
            }
        }
        // HTML export autolinks too.
        let html = render_html_body("go www.example.com or a@b.io\n", &Extensions::default());
        assert!(html.contains("<a href=\"https://www.example.com\">www.example.com</a>"), "{html}");
        assert!(html.contains("<a href=\"mailto:a@b.io\">a@b.io</a>"), "{html}");
    }

    #[test]
    fn autolink_boundaries_and_exclusions() {
        // Trailing punctuation / unbalanced paren trimmed; balanced kept.
        let found = find_autolinks("(see https://en.wikipedia.org/wiki/Rust_(language)) and www.a.io/x).");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].1, "https://en.wikipedia.org/wiki/Rust_(language)");
        assert_eq!(found[1].1, "https://www.a.io/x");
        // No boundary / no TLD / bare host without dot: not links.
        assert!(find_autolinks("xwww.example.com ahttps://x.io www.example http://nodot").is_empty());
        // Autolink switch off: bare URL stays plain text.
        let off = Extensions { autolink: false, ..Default::default() };
        let doc = parse("see https://example.org now\n", &off);
        assert!(doc.blocks[0].spans.iter().all(|sp| sp.link.is_none()));
        let doc = parse("see https://example.org now\n", &Extensions::default());
        assert!(doc.blocks[0].spans.iter().any(|sp| sp.link.is_some()));
        assert!(find_autolinks("mail a@b or a@.io or @x.io").is_empty());
        // Code spans and explicit link text never autolink inside.
        let doc = parse(
            "`www.example.com` and [www.example.com](https://real.example)\n",
            &Extensions::default(),
        );
        let links: Vec<&str> = doc.blocks[0]
            .spans
            .iter()
            .filter_map(|s| s.link.as_deref())
            .collect();
        assert_eq!(links, vec!["https://real.example"]);
        assert!(doc.blocks[0].spans.iter().any(|s| s.code && s.text == "www.example.com"));
        // Bracketed IPv6 hosts autolink too.
        let found = find_autolinks("see http://[::1]:8080/x and https://[2001:db8::1]/y end");
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].1, "http://[::1]:8080/x");
        // ftp:// autolinks (regression: the 6-byte scheme was
        // compared against a 7-byte slice, so it never matched;
        // the host slice was also off by one, breaking
        // ftp://localhost). Case is preserved in the destination.
        let found = find_autolinks("ftp://example.com/file");
        assert_eq!(found, vec![(0..22, "ftp://example.com/file".to_string())]);
        let found = find_autolinks("see FTP://Files.Example.org/a.txt end");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].1, "FTP://Files.Example.org/a.txt");
        let found = find_autolinks("ftp://localhost/x and ftp://localhost:21/y");
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].1, "ftp://localhost/x");
        assert_eq!(found[1].1, "ftp://localhost:21/y");
        // Balanced parens kept, unbalanced trailing paren trimmed.
        let found = find_autolinks("(ftp://example.com/a_(b))");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].1, "ftp://example.com/a_(b)");
        // No boundary / no dot in host: not links, same as http.
        assert!(find_autolinks("xftp://example.com ftp://nodot/path").is_empty());
        // HTML export autolinks ftp too.
        let html = render_html_body("get ftp://example.com/file now\n", &Extensions::default());
        assert!(
            html.contains("<a href=\"ftp://example.com/file\">ftp://example.com/file</a>"),
            "{html}"
        );
    }

    #[test]
    fn html_export_extensions() {
        let mut ext = Extensions::default();
        ext.inline_math = true;
        ext.subscript = true;
        ext.superscript = true;
        ext.highlight = true;
        ext.callouts = true;
        let html = render_html_body(
            "H~2~O and X^2^ and ==hi== and $\\frac{1}{2}$\n\n> [!NOTE]\n> Be careful\n\n![alt](img.png){width=300}\n",
            &ext,
        );
        assert!(html.contains("<sub>2</sub>"), "{html}");
        assert!(html.contains("<sup>2</sup>"), "{html}");
        assert!(html.contains("<mark>hi</mark>"), "{html}");
        assert!(html.contains("<math"), "{html}");
        assert!(html.contains("mfrac"), "{html}");
        assert!(html.contains("callout-note"), "{html}");
        assert!(html.contains("Be careful"), "{html}");
        assert!(html.contains("<img src=\"img.png\" alt=\"alt\" width=\"300\">"), "{html}");

        // Display math block -> MathML in a display div.
        let html = render_html_body("$$E=mc^2$$\n", &ext);
        assert!(html.contains("math-display"), "{html}");
        assert!(html.contains("<math"), "{html}");

        // Extensions off: literal text, no MathML/markup.
        let html = render_html_body("H~2~O and ==hi== and $x$\n", &Extensions::default());
        assert!(html.contains("H~2~O"), "{html}");
        assert!(html.contains("==hi=="), "{html}");
        assert!(!html.contains("<math"), "{html}");
        assert!(!html.contains("<mark>"), "{html}");
    }

    #[test]
    fn html_export_diagram_svg() {
        let mut ext = Extensions::default();
        ext.diagrams = true;
        let html = render_html_body(
            "```mermaid\ngraph TD\n    A[开始] --> B{判断}\n    B -->|是| C[结束]\n```\n",
            &ext,
        );
        assert!(html.contains("<svg"), "{html}");
        assert!(html.contains("开始"), "{html}");
        assert!(html.contains("判断"), "{html}");
        // Sequence diagram also exports as SVG.
        let html = render_html_body(
            "```mermaid\nsequenceDiagram\n    Alice->>Bob: Hello\n    Bob-->>Alice: Hi\n```\n",
            &ext,
        );
        assert!(html.contains("<svg"), "{html}");
        assert!(html.contains("Alice"), "{html}");
        // Diagrams off: source code block instead.
        let html = render_html_body(
            "```mermaid\ngraph TD\n    A --> B\n```\n",
            &Extensions::default(),
        );
        assert!(!html.contains("<svg"), "{html}");
        assert!(html.contains("graph TD"), "{html}");
    }

    #[test]
    fn html_export_footnote_section() {
        let html = render_html_body("Text[^1].\n\n[^1]: note text\n", &Extensions::default());
        assert!(html.contains("footnote-reference"), "{html}");
        assert!(html.contains("note text"), "{html}");
        // The definition renders once (in the footnotes section).
        assert_eq!(html.matches("note text").count(), 1, "{html}");
    }

    #[test]
    fn export_html_document() {
        let css = "body { color: red; }";
        let html = export_html("A <B> & \"C\"", "# Title\n\nHello\n", &Extensions::default(), css);
        assert!(html.starts_with("<!DOCTYPE html>"), "{html}");
        assert!(html.contains("<meta charset=\"utf-8\">"), "{html}");
        assert!(
            html.contains("<title>A &lt;B&gt; &amp; &quot;C&quot;</title>"),
            "{html}"
        );
        assert!(html.contains("<style>\nbody { color: red; }\n</style>"), "{html}");
        assert!(html.contains("<h1 id=\"title\">Title</h1>"), "{html}");
        assert!(html.contains("Hello"), "{html}");
        assert!(html.contains("</html>"), "{html}");
    }

    #[test]
    fn html_math_svg_and_auto_number_options() {
        // R7 review P1-2: plain-HTML math format and
        // auto-numbering are wired through HtmlExportOptions.
        let ext = Extensions { inline_math: true, ..Extensions::all_enabled() };
        let text = "inline $x^2$ here\n\n$$a+b$$\n\n$$c+d \\tag{*}$$\n\n$$e+f$$\n";
        // Default: MathML, no numbers.
        let html = render_html_body(text, &ext);
        assert!(html.contains("<math"), "{html}");
        assert!(!html.contains("math-number"), "{html}");
        // SVG + numbering: no MathML, (1) then (2) — the
        // tagged equation shows its tag and consumes no number.
        let opts = HtmlExportOptions {
            math_svg: true,
            math_auto_number: true,
            ..Default::default()
        };
        let html = render_html_body_with_options(text, &ext, &opts);
        assert!(html.contains("<svg "), "{html}");
        assert!(!html.contains("<math"), "{html}");
        let one = html.find(">(1)</span>").expect("first number");
        let two = html.find(">(2)</span>").expect("second number");
        assert!(one < two, "{html}");
        assert!(!html.contains(">(3)</span>"), "{html}");
        // MathML + numbering keeps MathML and still numbers.
        let opts = HtmlExportOptions { math_auto_number: true, ..Default::default() };
        let html = render_html_body_with_options(text, &ext, &opts);
        assert!(html.contains("<math") && html.contains(">(2)</span>"), "{html}");
    }

    #[test]
    fn links_and_images() {
        let doc = parse(
            "a [link](https://x.io) and ![alt](img.png) end\n",
            &Extensions::default(),
        );
        let spans = &doc.blocks[0].spans;
        let link = spans.iter().find(|s| s.link.is_some()).expect("link span");
        assert_eq!(link.text, "link");
        assert_eq!(link.link.as_deref(), Some("https://x.io"));
        let img = spans.iter().find(|s| s.image.is_some()).expect("image span");
        assert_eq!(img.text, "alt");
        assert_eq!(
            img.image,
            Some(ImageRef {
                alt: "alt".to_string(),
                url: "img.png".to_string(),
                width: None,
                height: None,
                width_pct: None,
                height_pct: None,
                title: None,
                zoom_pct: None,
            })
        );
    }

    #[test]
    fn empty_alt_image_survives_parse_and_html() {
        // `![](red.png)`: the span text is the (empty) alt; dropping
        // empty spans used to delete the whole image everywhere.
        let doc = parse("before\n\n![](red.png)\n\nafter\n", &Extensions::default());
        let img = doc
            .blocks
            .iter()
            .flat_map(|b| b.spans.iter())
            .find(|s| s.image.is_some())
            .expect("empty-alt image span");
        assert_eq!(img.text, "");
        assert_eq!(img.image.as_ref().unwrap().alt, "");
        assert_eq!(img.image.as_ref().unwrap().url, "red.png");
        let html = render_html_body("![](red.png)\n", &Extensions::default());
        assert!(html.contains("<img src=\"red.png\" alt=\"\">"), "{html}");
        // The `{width=N}` merge still applies after an empty alt.
        let doc = parse("![](red.png){width=80}\n", &Extensions::default());
        let img = doc.blocks[0]
            .spans
            .iter()
            .find(|s| s.image.is_some())
            .expect("empty-alt image with width");
        assert_eq!(img.image.as_ref().unwrap().width, Some(80));
        // A link wrapping an empty-alt image keeps both.
        let doc = parse("[![](red.png)](https://x.io)\n", &Extensions::default());
        let img = doc.blocks[0]
            .spans
            .iter()
            .find(|s| s.image.is_some())
            .expect("linked empty-alt image");
        assert_eq!(img.link.as_deref(), Some("https://x.io"));
        // Plain empty spans are still dropped (no phantom text runs),
        // and an empty-text link produces no visible span.
        let doc = parse("a [](https://x.io) b\n", &Extensions::default());
        let text: String = doc.blocks[0].spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, "a  b");
    }

    #[test]
    fn image_dest_angle_brackets_and_percent_encoding() {
        // The forms the inserter now generates for paths with spaces /
        // parentheses, and the percent-encoded form users paste: the
        // parser must hand the app a usable destination for both
        // (percent-decoding happens at resolve time in the app).
        let doc = parse(
            "![my pic \\] x](<my pic (1).png>)\n\n![a](my%20pic%20%281%29.png)\n\n![b](<%E4%B8%AD%E6%96%87%20%E5%9B%BE.png>)\n",
            &Extensions::default(),
        );
        let urls: Vec<&str> = doc
            .blocks
            .iter()
            .flat_map(|b| b.spans.iter())
            .filter_map(|s| s.image.as_ref().map(|i| i.url.as_str()))
            .collect();
        assert_eq!(
            urls,
            ["my pic (1).png", "my%20pic%20%281%29.png", "%E4%B8%AD%E6%96%87%20%E5%9B%BE.png"]
        );
        let alt = &doc.blocks[0].spans[0].image.as_ref().unwrap().alt;
        assert_eq!(alt, "my pic ] x");
    }

    #[test]
    fn math_section_switches() {
        // R7 D-23: LaTeX delimiters off -> \\(x\\) literal.
        let mut ext = Extensions { inline_math: true, ..Default::default() };
        let doc = parse("a \\(x+y\\) b\n", &ext);
        assert!(doc.blocks[0].spans.iter().any(|sp| sp.math), "{:?}", doc.blocks[0].spans);
        ext.latex_delimiters = false;
        let doc = parse("a \\(x+y\\) b\n", &ext);
        assert!(!doc.blocks[0].spans.iter().any(|sp| sp.math), "{:?}", doc.blocks[0].spans);
        // Code Block Math on/off. The parser-level default is
        // off (two-layer defaults, R7 review P1-1); new
        // installs get it on via `all_enabled`.
        let mut ext = Extensions::default();
        assert!(!ext.code_block_math, "legacy/parser default off");
        assert!(Extensions::all_enabled().code_block_math, "new-install on");
        ext.code_block_math = true;
        let doc = parse("```math\nx + y\n```\n", &ext);
        assert!(matches!(&doc.blocks[0].kind, BlockKind::Math { tex } if tex == "x + y"), "{:?}", doc.blocks[0].kind);
        ext.code_block_math = false;
        let doc = parse("```math\nx + y\n```\n", &ext);
        assert!(matches!(doc.blocks[0].kind, BlockKind::CodeBlock { .. }));
        // ```math inside a blockquote: the container prefix
        // must not leak into the TeX (R7 review).
        ext.code_block_math = true;
        let doc = parse("> ```math\n> x^2 + y^2\n>\n> = z^2\n> ```\n", &ext);
        let quoted = &doc.blocks[0].children[0];
        assert!(
            matches!(&quoted.kind, BlockKind::Math { tex } if tex == "x^2 + y^2\n\n= z^2"),
            "{:?}",
            quoted.kind
        );
        // Nested quote strips both levels; a top-level fence
        // keeps TeX lines that start with `>`.
        assert_eq!(fence_body("> > ```math\n> > a+b\n> > ```"), "a+b");
        assert_eq!(fence_body("```math\n> x\n```"), "> x");
        // Physics macros expand only when on.
        let mut ext = Extensions { inline_math: true, ..Default::default() };
        let doc = parse("$\\qty{3}{m}$\n", &ext);
        assert!(doc.blocks[0].spans.iter().any(|sp| sp.math && sp.text.contains("qty")));
        ext.physics = true;
        let doc = parse("$\\qty{3}{m}$ and $\\abs{x}$\n", &ext);
        let texts: Vec<&str> = doc.blocks[0].spans.iter().filter(|sp| sp.math).map(|sp| sp.text.as_str()).collect();
        assert!(texts.iter().any(|t| t.contains("mathrm{m}")), "{texts:?}");
        assert!(texts.iter().any(|t| *t == "|x|"), "{texts:?}");
        // Legacy inline parser allows `$ x $`.
        let mut ext = Extensions { inline_math: true, ..Default::default() };
        ext.legacy_inline_math = true;
        let doc = parse("a $ x + y $ b\n", &ext);
        assert!(doc.blocks[0].spans.iter().any(|sp| sp.math && sp.text.trim() == "x + y"), "{:?}", doc.blocks[0].spans);
    }

    #[test]
    fn hr_and_yaml_and_toc_case_insensitive() {
        let doc = parse("---\n\n[TOC]\n\n***\n", &Extensions::default());
        let kinds: Vec<&BlockKind> = doc.blocks.iter().map(|b| &b.kind).collect();
        assert!(kinds.iter().any(|k| matches!(k, BlockKind::Toc)), "{kinds:?}");
        assert!(kinds.iter().any(|k| matches!(k, BlockKind::Hr)), "{kinds:?}");

        let doc = parse("[tOc]\n", &Extensions::default());
        assert!(matches!(doc.blocks[0].kind, BlockKind::Toc));
        let doc = parse("---\ntitle: x\n---\n\n# Hi\n", &Extensions::default());
        assert!(matches!(doc.blocks[0].kind, BlockKind::Yaml));
        assert_eq!(doc.headings.len(), 1);
        // Typora's empty front matter (R20 D-219): one
        // Yaml block, not two thematic breaks.
        let doc = parse("---\n\n---\n\n# Hi\n", &Extensions::default());
        assert!(matches!(doc.blocks[0].kind, BlockKind::Yaml), "{:?}", doc.blocks);
        assert_eq!(doc.blocks[0].source, "---\n\n---");
        assert_eq!(doc.blocks.len(), 2);
        let doc = parse("---\n\n---\n", &Extensions::default());
        assert_eq!(doc.blocks.len(), 1);
        assert!(matches!(doc.blocks[0].kind, BlockKind::Yaml));
        // Two thematic breaks with body between stay breaks.
        let doc = parse("---\n\nbody\n\n---\n", &Extensions::default());
        assert!(matches!(doc.blocks[0].kind, BlockKind::Hr));
        // dyn9 review P2-1: the empty-front-matter shape
        // mid-document is two thematic breaks, never Yaml
        // — including when it surfaces through the
        // inert-HTML sub-parse, whose rest-of-block text
        // starts with the same shape.
        let doc = parse(
            "para\n\n---\n\n---\n\nmore\n",
            &Extensions::default(),
        );
        let hrs = doc
            .blocks
            .iter()
            .filter(|b| matches!(b.kind, BlockKind::Hr))
            .count();
        assert_eq!(hrs, 2, "{:?}", doc.blocks);
        assert!(
            !doc.blocks.iter().any(|b| matches!(b.kind, BlockKind::Yaml)),
            "{:?}",
            doc.blocks
        );
        let doc = parse(
            "<script>\n\n---\n\n---\n\nmore\n",
            &Extensions::default(),
        );
        let hrs = doc
            .blocks
            .iter()
            .filter(|b| matches!(b.kind, BlockKind::Hr))
            .count();
        assert_eq!(hrs, 2, "{:?}", doc.blocks);
        assert!(
            !doc.blocks.iter().any(|b| matches!(b.kind, BlockKind::Yaml)),
            "{:?}",
            doc.blocks
        );
        // Trailing spaces / BOM / CRLF on an empty front
        // matter at the true document start still merge
        // (dyn9 review P3), like a non-empty block.
        for text in [
            "--- \n\n--- \n\n# Hi\n",
            "\u{feff}---\n\n---\n\n# Hi\n",
            "---\r\n\r\n---\r\n\r\n# Hi\r\n",
        ] {
            let doc = parse(text, &Extensions::default());
            assert!(
                matches!(doc.blocks[0].kind, BlockKind::Yaml),
                "{text:?}: {:?}",
                doc.blocks
            );
            assert_eq!(doc.blocks.len(), 2, "{text:?}");
        }
    }

    #[test]
    fn empty_and_plain_text() {
        assert!(parse("", &Extensions::default()).blocks.is_empty());
        let doc = parse("just text\n", &Extensions::default());
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(plain_text(&doc.blocks[0].spans), "just text");
    }

    #[test]
    fn math_block_and_inline_math() {
        let mut ext = Extensions::default();
        ext.inline_math = true;
        // Whole-paragraph display math becomes a Math block.
        let doc = parse("$$E=mc^2$$\n", &ext);
        assert_eq!(doc.blocks.len(), 1);
        assert!(
            matches!(&doc.blocks[0].kind, BlockKind::Math { tex } if tex == "E=mc^2"),
            "{:?}",
            doc.blocks[0].kind
        );
        let doc = parse("$$\n\\frac{1}{2}\n$$\n", &ext);
        assert!(
            matches!(&doc.blocks[0].kind, BlockKind::Math { tex } if tex == "\\frac{1}{2}"),
            "{:?}",
            doc.blocks[0].kind
        );
        let doc = parse("\\[x + y\\]\n", &ext);
        assert!(
            matches!(&doc.blocks[0].kind, BlockKind::Math { tex } if tex == "x + y"),
            "{:?}",
            doc.blocks[0].kind
        );
        // Inline math inside a paragraph becomes a math span.
        let doc = parse("Energy $E=mc^2$ here\n", &ext);
        assert!(matches!(doc.blocks[0].kind, BlockKind::Paragraph));
        assert!(
            doc.blocks[0]
                .spans
                .iter()
                .any(|s| s.math && s.text == "E=mc^2"),
            "{:?}",
            doc.blocks[0].spans
        );


        // Math switch off: everything stays literal.
        let doc = parse("$$E=mc^2$$\n", &Extensions::default());
        assert!(matches!(doc.blocks[0].kind, BlockKind::Paragraph));
        assert_eq!(plain_text(&doc.blocks[0].spans), "$$E=mc^2$$");
    }

    #[test]
    fn math_block_survives_list_marker_continuation() {
        // multline's second line starts with `+`, which CommonMark
        // would turn into a list and split the math block.
        let mut ext = Extensions::default();
        ext.inline_math = true;
        let src = "$$\n\\begin{multline}\nf(x) = x^2 \\\\\n+ x + 1\n\\end{multline}\n$$\n\nafter\n";
        let doc = parse(src, &ext);
        assert_eq!(doc.blocks.len(), 2, "{:?}", doc.blocks.iter().map(|b| &b.kind).collect::<Vec<_>>());
        assert!(
            matches!(&doc.blocks[0].kind, BlockKind::Math { tex } if tex.contains("multline") && tex.contains("+ x + 1")),
            "{:?}",
            doc.blocks[0].kind
        );
        // Unclosed math does not swallow the rest of the document.
        let doc = parse("$$\nx + y\n\nplain paragraph\n", &ext);
        assert!(doc.blocks.iter().any(|b| matches!(b.kind, BlockKind::Paragraph)
            && plain_text(&b.spans).contains("plain paragraph")));
    }

    #[test]
    fn diagram_block_kinds() {
        let mut ext = Extensions::default();
        ext.diagrams = true;
        let doc = parse("```mermaid\ngraph TD\nA-->B\n```\n", &ext);
        assert!(
            matches!(&doc.blocks[0].kind, BlockKind::Diagram { lang } if lang == "mermaid"),
            "{:?}",
            doc.blocks[0].kind
        );
        let doc = parse("```flow\nst=>start: S\n```\n", &ext);
        assert!(
            matches!(&doc.blocks[0].kind, BlockKind::Diagram { lang } if lang == "flow"),
            "{:?}",
            doc.blocks[0].kind
        );
        let doc = parse("```sequence\nAlice->Bob: Hi\n```\n", &ext);
        assert!(
            matches!(&doc.blocks[0].kind, BlockKind::Diagram { lang } if lang == "sequence"),
            "{:?}",
            doc.blocks[0].kind
        );
        // Other languages stay code blocks; diagrams off -> code blocks.
        let doc = parse("```rust\nfn main() {}\n```\n", &ext);
        assert!(matches!(doc.blocks[0].kind, BlockKind::CodeBlock { .. }));
        let doc = parse("```mermaid\ngraph TD\nA-->B\n```\n", &Extensions::default());
        assert!(matches!(doc.blocks[0].kind, BlockKind::CodeBlock { .. }));
    }

    #[test]
    fn callout_blocks() {
        let mut ext = Extensions::default();
        ext.callouts = true;
        let doc = parse("> [!NOTE]\n> Be careful\n", &ext);
        assert_eq!(doc.blocks.len(), 1);
        assert!(
            matches!(&doc.blocks[0].kind, BlockKind::Callout { kind: CalloutKind::Note, .. }),
            "{:?}",
            doc.blocks[0].kind
        );
        let doc = parse("> [!WARNING]\n> Danger\n", &ext);
        assert!(
            matches!(&doc.blocks[0].kind, BlockKind::Callout { kind: CalloutKind::Warning, .. }),
            "{:?}",
            doc.blocks[0].kind
        );
        let doc = parse("> [!TIP]\n> Hint\n", &ext);
        assert!(
            matches!(&doc.blocks[0].kind, BlockKind::Callout { kind: CalloutKind::Tip, .. }),
            "{:?}",
            doc.blocks[0].kind
        );
        // Callouts off: plain blockquote.
        let doc = parse("> [!NOTE]\n> Be careful\n", &Extensions::default());
        assert!(matches!(doc.blocks[0].kind, BlockKind::BlockQuote));
    }

    #[test]
    fn front_matter_keys() {
        let doc = parse(
            "---\ntitle: Hi\ntypora-copy-images-to: assets\ntypora-root-url: ./docs\n---\n\n# T\n",
            &Extensions::default(),
        );
        assert!(matches!(doc.blocks[0].kind, BlockKind::Yaml));
        assert_eq!(doc.front_matter.copy_images_to.as_deref(), Some("assets"));
        assert_eq!(doc.front_matter.root_url.as_deref(), Some("./docs"));
        let doc = parse("# No front matter\n", &Extensions::default());
        assert_eq!(doc.front_matter, FrontMatter::default());
    }

    #[test]
    fn image_size_attr_clamped_for_export() {
        let html = render_html_body(
            "![a](x.png){width=99999999999} ![b](y.png){width=1e9} ![c](z.png){width=500%} ![d](w.png){height=99999}\n",
            &Extensions::default(),
        );
        assert!(!html.contains("4294967295"), "{html}");
        assert!(html.contains("width=\"1200\""), "{html}");
        assert!(!html.contains("500%"), "{html}");
        assert!(html.contains("width: 100%;"), "{html}");
    }

    #[test]
    fn image_width_attribute() {
        let doc = parse("![alt](img.png){width=300} after\n", &Extensions::default());
        let img = doc.blocks[0]
            .spans
            .iter()
            .find(|s| s.image.is_some())
            .expect("image span");
        assert_eq!(img.image.as_ref().unwrap().width, Some(300));
        // The attribute text is not rendered as a span.
        let joined = plain_text(&doc.blocks[0].spans);
        assert!(!joined.contains("{width="), "{joined}");
        assert!(joined.contains("after"), "{joined}");
        let doc = parse("![alt](img.png) plain\n", &Extensions::default());
        let img = doc.blocks[0]
            .spans
            .iter()
            .find(|s| s.image.is_some())
            .expect("image span");
        assert_eq!(img.image.as_ref().unwrap().width, None);
    }

    #[test]
    fn image_size_attr_variants_and_title_export() {
        // {width=50%}, {width height}, title, linked badge: none may
        // leak literally into HTML, all must land as attributes.
        let md = "![a](x.png \"My Title\"){width=50%} ![b](y.png){width=300 height=200} [![r](red.png)](https://example.com) ![c](z.png){height=40%}\n";
        let doc = parse(md, &Extensions::default());
        let imgs: Vec<&ImageRef> = doc.blocks[0].spans.iter().filter_map(|s| s.image.as_ref()).collect();
        assert_eq!(imgs.len(), 4);
        assert_eq!(imgs[0].width_pct, Some(50));
        assert_eq!(imgs[0].title.as_deref(), Some("My Title"));
        assert_eq!((imgs[1].width, imgs[1].height), (Some(300), Some(200)));
        assert_eq!(imgs[3].height_pct, Some(40));
        let html = render_html_body(md, &Extensions::default());
        assert!(html.contains("title=\"My Title\""), "{html}");
        assert!(html.contains("style=\"width: 50%;\""), "{html}");
        assert!(html.contains("width=\"300\" height=\"200\""), "{html}");
        assert!(html.contains("<a href=\"https://example.com\"><img src=\"red.png\""), "{html}");
        assert!(!html.contains("{width"), "{html}");
        assert!(!html.contains("{height"), "{html}");
        // Non-size braces stay literal text.
        let doc = parse("![a](x.png){.class} and {width=abc}\n", &Extensions::default());
        let joined = plain_text(&doc.blocks[0].spans);
        assert!(joined.contains("{.class}"), "{joined}");
        assert!(joined.contains("{width=abc}"), "{joined}");
    }

    #[test]
    fn split_extension_scanner() {
        let mut ext = Extensions::default();
        ext.subscript = true;
        ext.superscript = true;
        ext.highlight = true;
        ext.inline_math = true;
        let segs = split_extension_text("H~2~O and X^2^ and ==hi== and $x$", &ext);
        let texts: Vec<(&str, SegKind)> = segs
            .iter()
            .map(|(r, k)| (&"H~2~O and X^2^ and ==hi== and $x$"[r.clone()], *k))
            .collect();
        assert_eq!(
            texts,
            vec![
                ("H", SegKind::Plain),
                ("2", SegKind::Sub),
                ("O and X", SegKind::Plain),
                ("2", SegKind::Sup),
                (" and ", SegKind::Plain),
                ("hi", SegKind::Hl),
                (" and ", SegKind::Plain),
                ("x", SegKind::Math),
            ]
        );
        // Unmatched delimiters stay plain.
        let segs = split_extension_text("a ~ b ^ c == d $ e", &ext);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].1, SegKind::Plain);
        // Prices are not math (closing `$` followed by a digit).
        let segs = split_extension_text("$5 and $10", &ext);
        assert!(segs.iter().all(|(_, k)| *k == SegKind::Plain));
        // `=` inside highlight content is fine.
        let segs = split_extension_text("==a=b==", &ext);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].1, SegKind::Hl);
        // Switches off: no scanning at all.
        let segs = split_extension_text("H~2~O", &Extensions::default());
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].1, SegKind::Plain);
    }

    #[test]
    fn footnote_refs_structured_numbered_by_reference_order() {
        let doc = parse(
            "B first[^b] then A[^a] and B again[^b].\n\n[^a]: note A\n[^b]: note B\n",
            &Extensions::default(),
        );
        let refs: Vec<&InlineSpan> = doc.blocks[0]
            .spans
            .iter()
            .filter(|s| s.link.as_deref().is_some_and(|l| l.starts_with("#fn-")))
            .collect();
        assert_eq!(refs.len(), 3);
        // Numbered by first-reference order, not label/definition order.
        assert_eq!(refs[0].text, "1");
        assert_eq!(refs[0].link.as_deref(), Some("#fn-b"));
        assert!(refs[0].sup);
        assert_eq!(refs[1].text, "2");
        assert_eq!(refs[1].link.as_deref(), Some("#fn-a"));
        assert_eq!(refs[2].text, "1");
        // Definition list follows reference order.
        let labels: Vec<&str> = doc.footnotes.iter().map(|f| f.label.as_str()).collect();
        assert_eq!(labels, vec!["b", "a"]);
        // HTML: superscript links + one definition each.
        let html = render_html_body(
            "B[^b] A[^a]\n\n[^a]: note A\n[^b]: note B\n",
            &Extensions::default(),
        );
        assert!(html.contains("<sup><a class=\"footnote-reference\" href=\"#fn-b\">1</a></sup>"), "{html}");
        assert_eq!(html.matches("note A").count(), 1, "{html}");
        assert_eq!(html.matches("note B").count(), 1, "{html}");
    }

    #[test]
    fn undefined_footnote_stays_literal_no_dead_link() {
        let doc = parse("Missing[^nope] here.\n", &Extensions::default());
        assert!(doc.footnotes.is_empty());
        assert!(
            doc.blocks[0]
                .spans
                .iter()
                .all(|s| s.link.is_none()),
            "{:?}",
            doc.blocks[0].spans
        );
        let text: String = doc.blocks[0].spans.iter().map(|s| s.text.as_str()).collect();
        assert!(text.contains("[^nope]"), "{text}");
        let html = render_html_body("Missing[^nope] here.\n", &Extensions::default());
        assert!(!html.contains("#fn-"), "{html}");
        assert!(html.contains("[^nope]"), "{html}");
    }

    #[test]
    fn inline_html_safe_subset_renders() {
        let doc = parse(
            "a <span style=\"color: #ff0000; font-size: 150%\">red big</span> \
             <b>bold</b> <i>ital</i> H<sub>2</sub>O x<sup>2</sup> <u>under</u> \
             <a href=\"https://example.com\">link</a><br>next line\n",
            &Extensions::default(),
        );
        let spans = &doc.blocks[0].spans;
        let red = spans.iter().find(|s| s.text.contains("red big")).expect("red span");
        assert_eq!(red.color.as_deref(), Some("#ff0000"));
        assert_eq!(red.size_pct, Some(150));
        assert!(spans.iter().any(|s| s.text == "bold" && s.bold));
        assert!(spans.iter().any(|s| s.text == "ital" && s.italic));
        assert!(spans.iter().any(|s| s.text == "2" && s.sub));
        assert!(spans.iter().any(|s| s.text == "2" && s.sup));
        assert!(spans.iter().any(|s| s.text == "under" && s.underline));
        assert!(
            spans
                .iter()
                .any(|s| s.text == "link" && s.link.as_deref() == Some("https://example.com"))
        );
        // <br> is a structured hard-break span (exports as <br>),
        // followed by the next line's text.
        assert!(spans.iter().any(|s| s.hard_break && s.text == "\n"));
        assert!(spans.iter().any(|s| s.text.contains("next line")));
        // No raw markup leaks into span text.
        assert!(
            spans.iter().all(|s| !s.text.contains('<')),
            "{spans:?}"
        );
    }

    #[test]
    fn inline_html_dangerous_is_inert() {
        let doc = parse(
            "safe <script>alert(1)</script> mid \
             <a href=\"javascript:alert(2)\" onclick=\"x()\">click</a> \
             <img src=\"x.png\" onerror=\"alert(3)\"> \
             <style>.a{color:red}</style> end\n",
            &Extensions::default(),
        );
        let spans = &doc.blocks[0].spans;
        let text: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert!(!text.contains("alert"), "{text}");
        assert!(!text.contains("color:red"), "{text}");
        assert!(text.contains("safe"), "{text}");
        assert!(text.contains("click"), "{text}");
        assert!(text.contains("end"), "{text}");
        // javascript: link neutralised, image kept without handler.
        assert!(spans.iter().all(|s| s.link.is_none()), "{spans:?}");
        assert!(
            spans
                .iter()
                .any(|s| s.image.as_ref().is_some_and(|i| i.url == "x.png"))
        );
    }

    #[test]
    fn html_img_zoom_and_width() {
        let doc = parse(
            "pic <img src=\"a.png\" alt=\"A\" style=\"zoom: 50%;\"> and \
             <img src=\"b.png\" width=\"120\">\n",
            &Extensions::default(),
        );
        let imgs: Vec<&ImageRef> = doc.blocks[0]
            .spans
            .iter()
            .filter_map(|s| s.image.as_ref())
            .collect();
        assert_eq!(imgs.len(), 2);
        assert_eq!(imgs[0].zoom_pct, Some(50));
        assert_eq!(imgs[0].alt, "A");
        assert_eq!(imgs[1].width, Some(120));
    }

    #[test]
    fn html_block_renders_children() {
        let doc = parse(
            "<div align=\"center\">\n<p>Hello <span style=\"color: blue\">world</span></p>\n</div>\n\n\
             <table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table>\n\n\
             <ul><li>one</li><li>two</li></ul>\n\n\
             <script>alert(1)</script>\n",
            &Extensions::default(),
        );
        let html_blocks: Vec<&Block> = doc
            .blocks
            .iter()
            .filter(|b| matches!(b.kind, BlockKind::Html))
            .collect();
        assert_eq!(html_blocks.len(), 4, "{:?}", doc.blocks.iter().map(|b| &b.kind).collect::<Vec<_>>());
        // div>p: one centred paragraph, blue span.
        let para = &html_blocks[0].children[0];
        assert!(matches!(para.kind, BlockKind::Paragraph));
        assert_eq!(para.align, Some(Align::Center));
        assert!(
            para.spans
                .iter()
                .any(|s| s.text.contains("world") && s.color.as_deref() == Some("blue")),
            "{:?}",
            para.spans
        );
        // table: header + body rows.
        let table = &html_blocks[1].children[0];
        assert!(matches!(table.kind, BlockKind::Table));
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0][0][0].text, "A");
        assert!(table.rows[0][0][0].bold, "th is bold");
        assert_eq!(table.rows[1][1][0].text, "2");
        // list items.
        let list = &html_blocks[2].children[0];
        assert!(matches!(list.kind, BlockKind::List { ordered: false, .. }));
        assert_eq!(list.items.len(), 2);
        assert_eq!(list.items[1].spans[0].text, "two");
        // script block: inert, no children, nothing rendered.
        assert!(html_blocks[3].children.is_empty());
    }

    #[test]
    fn html_block_headings_quote_pre_entities() {
        let doc = parse(
            "<h2>Title &amp; more</h2>\n\n<blockquote><p>quoted</p></blockquote>\n\n<pre>line1\nline2</pre>\n",
            &Extensions::default(),
        );
        let kinds: Vec<&BlockKind> = doc
            .blocks
            .iter()
            .flat_map(|b| b.children.iter().map(|c| &c.kind))
            .collect();
        assert!(kinds.contains(&&BlockKind::Heading(2)), "{kinds:?}");
        assert!(kinds.contains(&&BlockKind::BlockQuote), "{kinds:?}");
        assert!(
            kinds.iter().any(|k| matches!(k, BlockKind::CodeBlock { .. })),
            "{kinds:?}"
        );
        let heading_text: String = doc.blocks[0].children[0]
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(heading_text, "Title & more");
    }

    #[test]
    fn paren_math_delimiters_and_document_tex() {
        let mut ext = Extensions::default();
        ext.inline_math = true;
        // \(...\) renders as a math span, source keeps the author's
        // delimiters (no swallowed backslash in the edit source).
        let doc = parse("Energy \\(E=mc^2\\) here\n", &ext);
        assert!(
            doc.blocks[0].spans.iter().any(|s| s.math && s.text == "E=mc^2"),
            "{:?}",
            doc.blocks[0].spans
        );
        assert!(doc.blocks[0].source.contains("\\(E=mc^2\\)"), "{}", doc.blocks[0].source);
        // Mid-paragraph \[...\] is math too.
        let doc = parse("before \\[x+y\\] after\n", &ext);
        assert!(
            doc.blocks[0].spans.iter().any(|s| s.math && s.text == "x+y"),
            "{:?}",
            doc.blocks[0].spans
        );
        // Currency and escapes are not math.
        let doc = parse("It costs $5 and $10 total, not \\(5\\) dollars\n", &ext);
        // $5/$10 stay literal; the explicit \(5\) is math.
        assert!(plain_text(&doc.blocks[0].spans).contains("$5 and $10"), "{:?}", doc.blocks[0].spans);
        let doc = parse("literal \\\\(x\\\\) and code `\\(y\\)`\n", &ext);
        assert!(!doc.blocks[0].spans.iter().any(|s| s.math), "{:?}", doc.blocks[0].spans);
        assert!(plain_text(&doc.blocks[0].spans).contains("\\(x\\)"), "{:?}", doc.blocks[0].spans);
        // Fenced code is untouched.
        let doc = parse("```\n\\(x\\)\n```\n\n\\(y\\)\n", &ext);
        assert!(doc.blocks[0].source.contains("\\(x\\)"));
        assert!(doc.blocks[1].spans.iter().any(|s| s.math && s.text == "y"));
        // Math switch off: \( stays literal text.
        let doc = parse("\\(x^2\\)\n", &Extensions::default());
        assert!(!doc.blocks[0].spans.iter().any(|s| s.math));
        // Cross-block macros + numbering + forward ref.
        let src = "See \\eqref{eq:b}.\n\n$$\\newcommand{\\R}{\\mathbb{R}}$$\n\n$$x \\in \\R$$\n\n$$\\begin{align} a &= 1 \\\\ b &= 2 \\label{eq:b} \\end{align}$$\n\n$$\\begin{align} c &= 3 \\end{align}$$\n";
        let doc = parse(src, &ext);
        let maths: Vec<String> = doc
            .blocks
            .iter()
            .filter_map(|b| match &b.kind {
                BlockKind::Math { tex } => Some(tex.clone()),
                _ => None,
            })
            .collect();
        assert!(maths.iter().any(|t| t.contains("\\mathbb{R}")), "{maths:?}");
        assert!(
            maths.iter().any(|t| t.contains("\\setcounter{equation}{2}")),
            "{maths:?}"
        );
        assert!(
            plain_text(&doc.blocks[0].spans).contains("(2)"),
            "{:?}",
            doc.blocks[0].spans
        );
        // HTML export resolves the same way.
        let html = render_html_body(src, &ext);
        assert!(html.contains("<mtext>(3)</mtext>"), "{html}");
        assert!(html.contains("double-struck"), "{html}");
    }

    #[test]
    fn front_matter_title_author_consumed_by_html_export() {
        let text = "---\ntitle: 我的标题\nauthor: 张三\n---\n\n# 正文\n";
        let doc = parse(text, &Extensions::default());
        assert_eq!(doc.front_matter.title.as_deref(), Some("我的标题"));
        assert_eq!(doc.front_matter.author.as_deref(), Some("张三"));
        let html = export_html("filename", text, &Extensions::default(), "");
        assert!(html.contains("<title>我的标题</title>"), "{html}");
        assert!(html.contains("<meta name=\"author\" content=\"张三\">"), "{html}");
        assert!(!html.contains("title: 我的标题"), "YAML leaked: {html}");
        // Inline-list and block-list authors.
        let doc = parse("---\nauthor: [甲, 乙]\n---\n\nx\n", &Extensions::default());
        assert_eq!(doc.front_matter.author.as_deref(), Some("甲, 乙"));
        let doc = parse("---\nauthors:\n  - 甲\n  - 乙\ntitle: T\n---\n\nx\n", &Extensions::default());
        assert_eq!(doc.front_matter.author.as_deref(), Some("甲, 乙"));
        assert_eq!(doc.front_matter.title.as_deref(), Some("T"));
    }

    #[test]
    fn toc_anchors_match_heading_ids_and_dedupe() {
        let text = "[toc]\n\n# 介绍\n\n## 介绍\n\n# 介绍\n\n## Hello World!\n";
        let html = render_html_body(text, &Extensions::default());
        for anchor in ["介绍", "介绍-1", "介绍-2", "hello-world"] {
            assert!(html.contains(&format!("href=\"#{anchor}\"")), "toc link {anchor}: {html}");
            assert!(html.contains(&format!("id=\"{anchor}\"")), "heading id {anchor}: {html}");
        }
    }

    #[test]
    fn task_list_adjacent_to_plain_list_keeps_checkboxes() {
        for text in [
            "- plain\n- item\n\n- [ ] todo\n- [x] done\n",
            "- [ ] todo\n- [x] done\n\n- plain\n- item\n",
            "- plain\n\n- [x] done\n",
        ] {
            let doc = parse(text, &Extensions::default());
            let checked: Vec<Option<bool>> = doc
                .blocks
                .iter()
                .flat_map(|b| b.items.iter().map(|i| i.checked))
                .collect();
            assert!(
                checked.contains(&Some(true)) || checked.contains(&Some(false)),
                "checkbox lost in {text:?}: {checked:?}"
            );
            let html = render_html_body(text, &Extensions::default());
            assert!(html.contains("type=\"checkbox\""), "html checkbox lost {text:?}: {html}");
        }
        // Exact states, plain-first order.
        let doc = parse("- plain\n\n- [ ] todo\n- [x] done\n", &Extensions::default());
        let checked: Vec<Option<bool>> = doc.blocks.iter().flat_map(|b| b.items.iter().map(|i| i.checked)).collect();
        assert_eq!(checked, vec![None, Some(false), Some(true)]);
    }

    #[test]
    fn nested_code_and_diagram_html_not_garbled() {
        let mut ext = Extensions::default();
        ext.diagrams = true;
        ext.callouts = true;
        let text = "> quote\n>\n> ```rust\n> let x = 1;\n> ```\n\n> [!NOTE]\n> ```\n> callout code\n> ```\n\n- item\n\n  ```\n  list code\n  ```\n\n> ```mermaid\n> graph TD\n>     A[开始] --> B[结束]\n> ```\n";
        let html = render_html_body(text, &ext);
        assert!(html.contains("let x = 1;"), "{html}");
        assert!(html.contains("callout code"), "{html}");
        assert!(html.contains("list code"), "{html}");
        assert!(!html.contains("&gt;"), "quote markers leaked: {html}");
        assert!(!html.contains("```"), "fence leaked: {html}");
        assert!(html.contains("<svg"), "quoted mermaid not rendered: {html}");
        assert!(html.contains("开始"), "{html}");
    }

    #[test]
    fn paren_math_in_links_images_and_multiline() {
        let mut ext = Extensions::default();
        ext.inline_math = true;
        // Math in link text keeps the link; escaped parens in the
        // destination are not converted.
        let doc = parse(r"[\(x\)](https://example.com/a\(b\)) and \(y\)" , &ext);
        let spans = &doc.blocks[0].spans;
        assert!(
            spans.iter().any(|s| s.math && s.text == "x"
                && s.link.as_deref() == Some("https://example.com/a(b)")),
            "{spans:?}"
        );
        assert!(spans.iter().any(|s| s.math && s.text == "y"), "{spans:?}");
        assert!(!plain_text(spans).contains('$'), "{spans:?}");
        // Destination-only escaped parens: link intact, no math leak.
        let doc = parse(r"[text](https://example.com/\(x\)) and \(y\)", &ext);
        let spans = &doc.blocks[0].spans;
        assert!(
            spans.iter().any(|s| s.link.as_deref() == Some("https://example.com/(x)")),
            "{spans:?}"
        );
        assert!(!plain_text(spans).contains('$'), "{spans:?}");
        // Image alt stays literal (no $ leak), image intact.
        let doc = parse(r"![alt \(x\)](img.png) and \(y\)", &ext);
        let spans = &doc.blocks[0].spans;
        assert!(
            spans.iter().any(|s| s.image.as_ref().is_some_and(|im| {
                im.url == "img.png" && im.alt.contains("(x)") && !im.alt.contains('$')
            })),
            "{spans:?}"
        );
        // Multi-line \(...\) is a math span, no leaked $.
        let doc = parse("a \\(x +\ny\\) b\n", &ext);
        let spans = &doc.blocks[0].spans;
        assert!(
            spans.iter().any(|s| s.math && s.text.contains('x') && s.text.contains('y')),
            "{spans:?}"
        );
        assert!(!plain_text(spans).contains('$'), "{spans:?}");
        let html = render_html_body("a \\(x +\ny\\) b\n", &ext);
        assert!(html.contains("<math"), "{html}");
        assert!(!html.contains('$'), "{html}");
    }

    #[test]
    fn footnote_macro_scope_matches_definition_position() {
        let mut ext = Extensions::default();
        ext.inline_math = true;
        // Definition sits between the two macro definitions: both
        // the definition block and the footnote list must use `x`,
        // not the final table's `y`.
        let src = "$$\\newcommand{\\a}{x}$$\n\ntext[^1]\n\n[^1]: note $\\a$\n\n$$\\renewcommand{\\a}{y}$$\n\n$\\a$\n";
        let doc = parse(src, &ext);
        assert_eq!(doc.footnotes.len(), 1);
        assert!(
            doc.footnotes[0].spans.iter().any(|s| s.math && s.text == "x"),
            "{:?}",
            doc.footnotes[0].spans
        );
        let def = doc
            .blocks
            .iter()
            .find(|b| matches!(b.kind, BlockKind::FootnoteDef { .. }))
            .expect("footnote def block");
        assert_eq!(def.spans, doc.footnotes[0].spans);
    }

    #[test]
    fn front_matter_nested_and_block_scalar_not_misread() {
        // Nested mapping values are not top-level metadata.
        let doc = parse(
            "---\nmetadata:\n  title: Nested\n  author: Nested Author\ntitle: Real\n---\n\nx\n",
            &Extensions::default(),
        );
        assert_eq!(doc.front_matter.title.as_deref(), Some("Real"));
        assert_eq!(doc.front_matter.author, None);
        // Block scalars: literal and folded, not the "|" marker.
        let doc = parse(
            "---\ntitle: |\n  Line One\n  Line Two\nauthor: >\n  Jane\n  Doe\n---\n\nx\n",
            &Extensions::default(),
        );
        assert_eq!(doc.front_matter.title.as_deref(), Some("Line One\nLine Two"));
        assert_eq!(doc.front_matter.author.as_deref(), Some("Jane Doe"));
        // Quoted escapes decode; duplicate keys keep the first.
        let doc = parse(
            "---\ntitle: \"A \\\"quoted\\\" title\"\ntitle: Second\nauthor: 'It''s me'\n---\n\nx\n",
            &Extensions::default(),
        );
        assert_eq!(doc.front_matter.title.as_deref(), Some("A \"quoted\" title"));
        assert_eq!(doc.front_matter.author.as_deref(), Some("It's me"));
    }

    #[test]
    fn heading_anchors_slug_collision_with_suffixed_heading() {
        let text = "[toc]\n\n# Intro\n\n# Intro\n\n# Intro 1\n\n# Intro\n";
        let doc = parse(text, &Extensions::default());
        let anchors = heading_anchors(&doc.headings);
        assert_eq!(anchors, vec!["intro", "intro-1", "intro-1-1", "intro-2"]);
        let html = render_html_body(text, &Extensions::default());
        for anchor in &anchors {
            assert!(html.contains(&format!("id=\"{anchor}\"")), "id {anchor}: {html}");
            assert!(html.contains(&format!("href=\"#{anchor}\"")), "toc {anchor}: {html}");
        }
    }

    #[test]
    fn deep_html_nesting_flattens_without_stack_overflow() {
        // 5000 nested divs (block HTML) and spans (inline HTML)
        // used to abort with a stack overflow; both must flatten
        // to their text, and content after the nest survives.
        let n = 5000;
        let src = format!(
            "<div>\n{}\nhello\n{}\n\nafter\n",
            "<div>".repeat(n),
            "</div>".repeat(n)
        );
        let doc = parse(&src, &Extensions::default());
        let text: String = doc
            .blocks
            .iter()
            .flat_map(|b| b.spans.iter().map(|s| s.text.as_str()))
            .collect();
        assert!(text.contains("hello"), "deep text lost: {text:.80}");
        assert!(text.contains("after"), "sibling after nest lost");

        let styled = format!(
            "<div>\n{}\ndeep\n{}\n",
            "<div style=\"color:red\">".repeat(n),
            "</div>".repeat(n)
        );
        let doc = parse(&styled, &Extensions::default());
        assert!(
            doc.blocks
                .iter()
                .flat_map(|b| b.spans.iter())
                .any(|s| s.text.contains("deep")),
            "styled deep text lost"
        );

        let spans_src = format!("{}hello{}\n", "<span>".repeat(n), "</span>".repeat(n));
        let doc = parse(&spans_src, &Extensions::default());
        assert!(
            doc.blocks[0].spans.iter().any(|s| s.text.contains("hello")),
            "inline span nest lost text: {:?}",
            doc.blocks[0].spans
        );
        // Export of the deep nest also completes (sanitiser is
        // iterative) and keeps the text.
        let html = render_html_body(&src, &Extensions::default());
        assert!(html.contains("hello"));
    }

    #[test]
    fn deep_blockquote_no_blowup_and_content_kept() {
        // Regression: flatten_spans added a container's already
        // flattened spans on top of its children, doubling the
        // span count per level — 20-deep quote took seconds and
        // ~600 MB, and >=100-deep quotes silently lost the text
        // at the nesting cap. Any depth must now be fast, bounded
        // and keep the text (degraded past the cap).
        for depth in [20usize, 100, 500] {
            let src = format!("{}MARK_Q{depth}\n", "> ".repeat(depth));
            let doc = parse(&src, &Extensions::default());
            // Top quote's flattened spans: the text exactly once,
            // not 2^depth copies.
            let spans = &doc.blocks[0].spans;
            assert!(
                spans.len() <= 2,
                "depth {depth}: {} flattened spans",
                spans.len()
            );
            let text: String = spans.iter().map(|s| s.text.as_str()).collect();
            assert!(text.contains(&format!("MARK_Q{depth}")), "depth {depth}: {text:.80}");
            let html = render_html_body(&src, &Extensions::default());
            assert!(html.contains(&format!("MARK_Q{depth}")), "depth {depth} html lost text");
            assert!(
                html.matches("<blockquote>").count() <= MAX_NESTING,
                "depth {depth}: unbounded quote nesting in html"
            );
        }
        // Staircase quote: text at every level survives.
        let mut src = String::new();
        for i in 0..150 {
            src.push_str(&"> ".repeat(i + 1));
            src.push_str(&format!("MARK_S{i}\n"));
        }
        let html = render_html_body(&src, &Extensions::default());
        for i in [0, 50, 99, 100, 149] {
            assert!(html.contains(&format!("MARK_S{i}")), "stair level {i} lost");
        }
        // Callouts on (the path that amplified the blowup) too.
        let ext = Extensions { callouts: true, ..Default::default() };
        let src = format!("{}MARK_C\n", "> ".repeat(200));
        assert!(render_html_body(&src, &ext).contains("MARK_C"));
    }

    #[test]
    fn blockquote_flattened_spans_not_duplicated() {
        let doc = parse("> > > hello world\n", &Extensions::default());
        let text: String = doc.blocks[0]
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(text, "hello world");
        // Mixed content: paragraph + list + table inside a quote
        // flatten each piece once.
        let src = "> intro\n>\n> - item one\n> - item two\n";
        let doc = parse(src, &Extensions::default());
        let text: String = doc.blocks[0]
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(text.matches("intro").count(), 1, "{text}");
        assert_eq!(text.matches("item one").count(), 1, "{text}");
        assert_eq!(text.matches("item two").count(), 1, "{text}");
    }

    #[test]
    fn deep_list_content_not_silently_truncated() {
        // Regression: lists nested past MAX_NESTING exported with
        // everything beyond level 99 missing, rc=0, no warning.
        for depth in [101usize, 200, 500] {
            let mut src = String::new();
            for i in 0..depth {
                src.push_str(&"  ".repeat(i));
                src.push_str(&format!("- MARK_L{i}\n"));
            }
            let html = render_html_body(&src, &Extensions::default());
            for i in [0, 99, 100, depth - 1] {
                assert!(
                    html.contains(&format!("MARK_L{i}")),
                    "depth {depth}: level {i} lost"
                );
            }
            // Every level present, not just the endpoints.
            let missing: Vec<usize> = (0..depth)
                .filter(|i| !html.contains(&format!("MARK_L{i}\n")) && !html.contains(&format!("MARK_L{i}<")) && !html.contains(&format!("MARK_L{i} ")))
                .collect();
            assert!(missing.is_empty(), "depth {depth}: missing levels {missing:?}");
        }
    }

    #[test]
    fn deep_footnote_definition_reference_not_dangling() {
        // Regression: a footnote definition nested past MAX_NESTING
        // degrades to raw text and is not registered, but pulldown
        // still emitted a structured reference for it. When it was
        // the only definition, finalize was skipped (footnotes
        // empty), leaving a superscript label linking to a
        // nonexistent #fn- anchor. The reference must downgrade to
        // literal `[^label]` (the definition text itself stays
        // visible in the degraded paragraph).
        // 120-deep list form.
        let mut src = String::from("ref here [^deep] end\n\n");
        for i in 0..120 {
            src.push_str(&"  ".repeat(i));
            src.push_str(&format!("- L{i}\n"));
        }
        src.push_str(&"  ".repeat(120));
        src.push_str("- [^deep]: DEEPDEF\n");
        let doc = parse(&src, &Extensions::default());
        assert!(doc.footnotes.is_empty(), "{:?}", doc.footnotes);
        let first_text: String = doc.blocks[0]
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(first_text, "ref here [^deep] end");
        assert!(
            doc.blocks[0].spans.iter().all(|s| !s.sup && s.link.is_none()),
            "{:?}",
            doc.blocks[0].spans
        );
        let html = render_html_body(&src, &Extensions::default());
        assert!(html.contains("[^deep]"), "literal reference lost");
        assert!(html.contains("DEEPDEF"), "definition text lost");
        assert!(!html.contains("href=\"#fn-deep\""), "dangling anchor: {html:.200}");

        // 120-deep blockquote form.
        let src = format!("ref here [^q] end\n\n{}[^q]: QDEF\n", "> ".repeat(120));
        let doc = parse(&src, &Extensions::default());
        assert!(doc.footnotes.is_empty(), "{:?}", doc.footnotes);
        let first_text: String = doc.blocks[0]
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(first_text, "ref here [^q] end");
        let html = render_html_body(&src, &Extensions::default());
        assert!(html.contains("[^q]"), "literal reference lost");
        assert!(html.contains("QDEF"), "definition text lost");
        assert!(!html.contains("href=\"#fn-q\""), "dangling anchor: {html:.200}");

        // Mixed: a normal definition still numbers/links, the
        // degraded one still downgrades to literal.
        let src = format!(
            "a [^ok] b [^q] c\n\n[^ok]: OKDEF\n\n{}[^q]: QDEF\n",
            "> ".repeat(120)
        );
        let doc = parse(&src, &Extensions::default());
        assert_eq!(doc.footnotes.len(), 1, "{:?}", doc.footnotes);
        assert_eq!(doc.footnotes[0].label, "ok");
        let html = render_html_body(&src, &Extensions::default());
        assert!(html.contains("href=\"#fn-ok\""), "{html:.300}");
        assert!(html.contains("[^q]"), "literal reference lost");
        assert!(!html.contains("href=\"#fn-q\""), "dangling anchor: {html:.200}");

        // Same label defined normally and in the degraded subtree:
        // the reference links to the normal definition, and the
        // degraded raw text `[^deep]: DEEPDEF` stays verbatim
        // instead of being reinterpreted as another reference.
        let mut src = String::from("ref [^deep] end\n\n[^deep]: NORMALDEF\n\n");
        for i in 0..120 {
            src.push_str(&"  ".repeat(i));
            src.push_str(&format!("- L{i}\n"));
        }
        src.push_str(&"  ".repeat(120));
        src.push_str("- [^deep]: DEEPDEF\n");
        let html = render_html_body(&src, &Extensions::default());
        assert_eq!(html.matches("href=\"#fn-deep\"").count(), 1, "{html:.300}");
        assert!(html.contains("[^deep]: DEEPDEF"), "degraded text mangled");
        assert!(html.contains("NORMALDEF"), "normal definition lost");
    }

    #[test]
    fn deep_degraded_paragraph_span_keeps_math_delimiters() {
        // Regression: the degraded paragraph's span took the
        // preprocessed text, so `\(` showed as `$ ` in preview /
        // export even though `source` was restored.
        let mut ext = Extensions::default();
        ext.inline_math = true;
        let mut src = String::new();
        for i in 0..130 {
            src.push_str(&"  ".repeat(i));
            src.push_str(&format!("- L{i} \\(x_i\\) price $5\n"));
        }
        let html = render_html_body(&src, &ext);
        assert!(html.contains("\\(x_i\\)"), "delimiters not restored in html");
        assert!(!html.contains("$ x_i $"), "preprocessed delimiters leaked");
        assert!(html.contains("price $5"), "currency lost");
        // The degraded block's own span agrees with its source.
        fn find_degraded(blocks: &[Block]) -> Option<&Block> {
            for b in blocks {
                if matches!(b.kind, BlockKind::Paragraph)
                    && b.spans.len() == 1
                    && b.spans[0].text.contains("L129")
                {
                    return Some(b);
                }
                if let Some(found) = find_degraded(&b.children) {
                    return Some(found);
                }
                for item in &b.items {
                    if let Some(found) = find_degraded(&item.children) {
                        return Some(found);
                    }
                }
            }
            None
        }
        let doc = parse(&src, &ext);
        let degraded = find_degraded(&doc.blocks).expect("degraded paragraph");
        assert_eq!(degraded.spans[0].text, degraded.source);
        assert!(degraded.spans[0].text.contains("\\(x_i\\)"));
    }

    #[test]
    fn raw_html_block_export_is_sanitised_legit_markup_kept() {
        let src = "<div class=\"note\" onclick=\"evil()\" style=\"color:red; background:url(javascript:evil)\">\n<script>alert(1)</script>\n<p>hi <a href=\"javascript:alert(2)\">bad</a> <a href=\"https://example.com\">good</a></p>\n<iframe srcdoc=\"<script>alert(3)</script>\"></iframe>\n<img src=\"pic.png\" onerror=\"evil()\" alt=\"pic\">\n</div>\n";
        let html = render_html_body(src, &Extensions::default());
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("alert(1)"), "{html}");
        assert!(!html.contains("onclick"), "{html}");
        assert!(!html.contains("onerror"), "{html}");
        assert!(!html.contains("iframe"), "{html}");
        assert!(!html.contains("srcdoc"), "{html}");
        assert!(!html.contains("javascript:"), "{html}");
        // Legitimate markup survives.
        assert!(html.contains("class=\"note\""), "{html}");
        assert!(html.contains("color: red"), "{html}");
        assert!(html.contains("<p>hi"), "{html}");
        assert!(html.contains("href=\"https://example.com\""), "{html}");
        assert!(html.contains("src=\"pic.png\""), "{html}");
        assert!(html.contains("alt=\"pic\""), "{html}");

        // Tables / details / styled spans in raw HTML keep working.
        let src = "<details open><summary>more</summary><table><tr><td colspan=\"2\" style=\"text-align:center\">cell</td></tr></table></details>\n";
        let html = render_html_body(src, &Extensions::default());
        assert!(html.contains("<details open>"), "{html}");
        assert!(html.contains("colspan=\"2\""), "{html}");
        assert!(html.contains("text-align: center"), "{html}");
        assert!(html.contains("cell"), "{html}");
    }

    #[test]
    fn c0_control_and_markdown_scheme_links_neutralised_in_export() {
        // `&#1;javascript:` — browsers strip leading C0 controls
        // before scheme parsing, so the sanitiser must reject it.
        let html = render_html_body(
            "x <a href=\"&#1;javascript:alert(9)\">ctl</a> <a href=\"&#14;javascript:alert(10)\">ctl2</a>\n",
            &Extensions::default(),
        );
        assert!(!html.contains("javascript:"), "{html}");
        assert!(html.contains("ctl"), "{html}");
        // Markdown destinations get the same treatment.
        let html = render_html_body(
            "[bad](javascript:alert(1)) and [good](https://example.com) and ![x](data:text/html;base64,PHNjcmlwdD4=)\n",
            &Extensions::default(),
        );
        assert!(!html.contains("javascript:"), "{html}");
        assert!(!html.contains("data:text/html"), "{html}");
        assert!(html.contains("href=\"https://example.com\""), "{html}");
        assert!(html.contains("bad"), "{html}");
    }

    #[test]
    fn footnote_definition_deleted_incrementally_downgrades_reference() {
        // Large document, definition far from the reference: the
        // incremental splice keeps the old structured reference,
        // which must downgrade to literal text once its definition
        // is gone (and the surviving footnote renumbers to 1).
        let ext = Extensions::default();
        let mut old = String::from("ref[^x] and [^missing] then [^y]\n\n");
        for i in 0..3000 {
            old.push_str(&format!("para {i} filler text here\n\n"));
        }
        old.push_str("[^x]: X\n\n[^y]: Y\n");
        let new = old.replace("[^x]: X\n\n", "");
        let doc0 = parse(&old, &ext);
        let inc = parse_incremental(doc0, &old, &new, &ext).expect("incremental parse");
        let first: String = inc.doc.blocks[0]
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert!(
            first.contains("ref[^x] and [^missing] then"),
            "dead reference not downgraded: {first}"
        );
        assert!(
            inc.doc.blocks[0]
                .spans
                .iter()
                .all(|s| s.link.as_deref() != Some("#fn-x")),
            "dead #fn-x link survived"
        );
        assert!(
            inc.doc.blocks[0]
                .spans
                .iter()
                .any(|s| s.link.as_deref() == Some("#fn-y") && s.text == "1"),
            "surviving footnote not renumbered to 1: {:?}",
            inc.doc.blocks[0].spans
        );
        // Deleting the last definition too: no dead links remain.
        let new2 = new.replace("[^y]: Y\n", "");
        let inc2 = parse_incremental(inc.doc, &new, &new2, &ext).expect("incremental 2");
        let first2: String = inc2.doc.blocks[0]
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert!(first2.contains("[^y]"), "last ref not downgraded: {first2}");
        assert!(
            inc2.doc.blocks[0].spans.iter().all(|s| s.link.is_none()),
            "dead links remain: {:?}",
            inc2.doc.blocks[0].spans
        );
    }

    #[test]
    fn probe_obsidian_callouts_title_and_fold() {
        let mut ext = Extensions::default();
        ext.callouts = true;
        for (name, kind) in [
            ("ABSTRACT", CalloutKind::Abstract),
            ("INFO", CalloutKind::Info),
            ("TODO", CalloutKind::Todo),
            ("SUCCESS", CalloutKind::Success),
            ("QUESTION", CalloutKind::Question),
            ("FAILURE", CalloutKind::Failure),
            ("DANGER", CalloutKind::Danger),
            ("BUG", CalloutKind::Bug),
            ("EXAMPLE", CalloutKind::Example),
            ("QUOTE", CalloutKind::Quote),
            ("summary", CalloutKind::Abstract),
            ("hint", CalloutKind::Tip),
            ("check", CalloutKind::Success),
            ("faq", CalloutKind::Question),
            ("error", CalloutKind::Danger),
            ("cite", CalloutKind::Quote),
        ] {
            let doc = parse(&format!("> [!{name}]\n> body\n"), &ext);
            assert!(
                matches!(&doc.blocks[0].kind, BlockKind::Callout { kind: k, .. } if *k == kind),
                "{name}: {:?}",
                doc.blocks[0].kind
            );
        }
        // Custom title + body on following lines.
        let doc = parse("> [!WARNING] Watch out\n> body text\n", &ext);
        match &doc.blocks[0].kind {
            BlockKind::Callout { kind, title, fold } => {
                assert_eq!(*kind, CalloutKind::Warning);
                assert_eq!(title.as_deref(), Some("Watch out"));
                assert_eq!(*fold, None);
            }
            other => panic!("{other:?}"),
        }
        // Fold markers: `-` collapsed, `+` expanded.
        let doc = parse("> [!TIP]- Folded\n> hidden\n", &ext);
        assert!(matches!(
            &doc.blocks[0].kind,
            BlockKind::Callout { fold: Some(true), title: Some(t), .. } if t == "Folded"
        ));
        let doc = parse("> [!TIP]+ Open\n> shown\n", &ext);
        assert!(matches!(
            &doc.blocks[0].kind,
            BlockKind::Callout { fold: Some(false), .. }
        ));
        // HTML: foldable -> <details>, collapsed has no `open`.
        let html = render_html_body("> [!TIP]- Folded\n> hidden body\n", &ext);
        assert!(html.contains("<details"), "{html}");
        assert!(html.contains("Folded"), "{html}");
        assert!(html.contains("hidden body"), "{html}");
        assert!(!html.contains("<details class=\"callout callout-tip\" style=\"border-left-color: #1a7f37\" open>"), "{html}");
        let html = render_html_body("> [!TIP]+ Open\n> shown body\n", &ext);
        assert!(html.contains("open>"), "{html}");
        // Custom title in HTML, body preserved.
        let html = render_html_body("> [!ABSTRACT] My Summary\n> the body\n", &ext);
        assert!(html.contains("callout-abstract"), "{html}");
        assert!(html.contains("My Summary"), "{html}");
        assert!(html.contains("the body"), "{html}");
        assert!(!html.contains("[!ABSTRACT]"), "marker stripped: {html}");
    }

    #[test]
    fn tilde_and_long_fences_export_without_fence_lines() {
        let text = "~~~python\nprint(1)\n~~~\n\n````\n```\ninner\n```\n````\n";
        let html = render_html_body(text, &Extensions::default());
        assert!(html.contains("print(1)"), "{html}");
        assert!(!html.contains("~~~"), "tilde fence leaked: {html}");
        assert!(html.contains("```\ninner\n```"), "inner fence lost: {html}");
        let doc = parse(text, &Extensions::default());
        let json = crate::pandoc::to_pandoc_json(&doc, "t").to_string();
        assert!(json.contains("print(1)"), "{json}");
        assert!(!json.contains("~~~"), "pandoc tilde fence leaked: {json}");
        assert!(json.contains("```\\ninner\\n```"), "pandoc inner fence lost: {json}");
    }

    #[test]
    fn raw_html_inline_and_block_sanitised_by_default_passthrough_opt_in() {
        let text = "a <span style=\"color:red\">red</span> <b>bold</b> <sub>2</sub><br>next <img src=\"p.png\" alt=\"p\"> <script>alert(1)</script> [x](javascript:alert(2))\n\n<div onclick=\"evil()\">block</div>\n\n<!-- secret comment -->\n";
        let safe = render_html_body(text, &Extensions::default());
        assert!(safe.contains("red") && safe.contains("<strong>bold</strong>"), "{safe}");
        assert!(safe.contains("<sub>2</sub>"), "{safe}");
        assert!(safe.contains("<img src=\"p.png\""), "{safe}");
        assert!(!safe.contains("<script"), "{safe}");
        assert!(!safe.contains("onclick"), "{safe}");
        assert!(!safe.contains("javascript:"), "{safe}");
        assert!(!safe.contains("secret comment"), "{safe}");
        let raw = render_html_body_with_options(
            text,
            &Extensions::default(),
            &HtmlExportOptions { sanitize_html: false, ..Default::default() },
        );
        assert!(raw.contains("<script>alert(1)</script>"), "{raw}");
        assert!(raw.contains("onclick=\"evil()\""), "{raw}");
        assert!(raw.contains("javascript:alert(2)"), "{raw}");
    }

    #[test]
    fn html_export_lang_viewport_and_no_styles() {
        let text = "---\nlang: zh-CN\ntitle: 标题\n---\n\n# Hi\n";
        let html = export_html("file", text, &Extensions::default(), "");
        assert!(html.contains("<html lang=\"zh-CN\">"), "{html}");
        assert!(html.contains("name=\"viewport\""), "{html}");
        assert!(!html.contains("<style>"), "no-styles export kept style: {html}");
        let styled = export_html_with_options(
            "file",
            "# Hi\n",
            &Extensions::default(),
            "body{}",
            &HtmlExportOptions { lang: "ja".into(), ..Default::default() },
        );
        assert!(styled.contains("<html lang=\"ja\">"), "{styled}");
        assert!(styled.contains("<style>"), "{styled}");
    }
}

#[cfg(test)]
mod v13f_definition_list_tests {
    use super::*;

    #[test]
    fn definition_list_parses_and_renders_html() {
        let text = "Apple\n:   A fruit.\n:   A company.\n\nOrange\n:   Another fruit.\n";
        let doc = parse(text, &Extensions::default());
        assert_eq!(doc.blocks.len(), 1, "{:?}", doc.blocks.iter().map(|b| &b.kind).collect::<Vec<_>>());
        let block = &doc.blocks[0];
        assert!(matches!(block.kind, BlockKind::DefinitionList));
        assert_eq!(block.items.len(), 2);
        assert_eq!(block.items[0].spans[0].text, "Apple");
        assert_eq!(block.items[0].children.len(), 2, "two definitions");
        let html = render_html_body(text, &Extensions::default());
        assert!(html.contains("<dl>"), "{html}");
        assert!(html.contains("<dt>Apple</dt>"), "{html}");
        assert!(html.contains("<dd>A fruit.</dd>"), "{html}");
        assert!(html.contains("<dd>A company.</dd>"), "{html}");
        assert!(html.contains("<dt>Orange</dt>"), "{html}");
        assert!(!html.contains(":   A fruit"), "no literal colon: {html}");
    }

    #[test]
    fn definition_list_single_space_colon() {
        // Typora/PHP Markdown Extra form: ": definition".
        let doc = parse("Apple\n: A fruit.\n", &Extensions::default());
        assert_eq!(doc.blocks.len(), 1, "{:?}", doc.blocks);
        assert_eq!(doc.blocks[0].kind, BlockKind::DefinitionList);
        let html = render_html_body("Apple\n: A fruit.\n", &Extensions::default());
        assert!(html.contains("<dd>A fruit.</dd>"), "{html}");
    }

    #[test]
    fn definition_list_multiple_terms_share_definition() {
        let text = "Term One\nTerm Two\n:   Shared definition.\n";
        let doc = parse(text, &Extensions::default());
        let block = doc
            .blocks
            .iter()
            .find(|b| matches!(b.kind, BlockKind::DefinitionList))
            .expect("definition list block");
        assert_eq!(block.items.len(), 2, "{:?}", block.items);
        for item in &block.items {
            assert_eq!(item.children.len(), 1);
        }
        let html = render_html_body(text, &Extensions::default());
        assert!(html.contains("<dt>Term One</dt>"), "{html}");
        assert!(html.contains("<dt>Term Two</dt>"), "{html}");
        // v17: shared definition renders once (dt/dt/dd), not
        // repeated per term.
        assert_eq!(html.matches("Shared definition").count(), 1, "{html}");
    }

    #[test]
    fn definition_starting_with_any_inline_kind_is_kept() {
        // Regression: bare-inline detection enumerated only
        // Text/Code/Emphasis/Strong/Link/Image, so a definition
        // starting with strikethrough, inline HTML, math or
        // superscript fell into the block parser and vanished.
        let ext = Extensions { inline_math: true, superscript: true, subscript: true, ..Default::default() };
        for (src, needle) in [
            ("Term\n:   ~~gone~~ def\n", "<dd><del>gone</del> def</dd>"),
            ("Term\n:   <b>bold</b> def\n", "bold"),
            ("Term\n:   $x^2$ def\n", "def</dd>"),
            ("Term\n:   ^sup^ def\n", "<sup>sup</sup> def"),
            ("Term\n:   ~sub~ def\n", "<sub>sub</sub> def"),
        ] {
            let html = render_html_body(src, &ext);
            assert!(html.contains(needle), "{src:?} -> {html}");
            assert!(!html.contains("<dd></dd>"), "{src:?} -> {html}");
        }
    }
}

#[cfg(test)]
mod v15_syntax_tests {
    use super::*;

    fn html(src: &str) -> String {
        render_html_body(src, &Extensions::default())
    }
    fn html_math(src: &str) -> String {
        let ext = Extensions { inline_math: true, ..Default::default() };
        render_html_body(src, &ext)
    }

    #[test]
    fn strict_mode_off_allows_glued_heading_only() {
        // D-09, Typora measured in R5: strict on, `#tag` is
        // plain text and `-item` is not a list; strict off,
        // `#tag` becomes a heading but `-item` is STILL not
        // a list. Ordered markers behave like bullets.
        let strict = Extensions::default();
        assert!(strict.strict);
        let doc = parse("#Title

-item

1.item
", &strict);
        assert!(
            doc.blocks
                .iter()
                .all(|b| matches!(b.kind, BlockKind::Paragraph)),
            "strict: glued markers are paragraphs: {:?}",
            doc.blocks.iter().map(|b| &b.kind).collect::<Vec<_>>()
        );
        let loose = Extensions { strict: false, ..Default::default() };
        let src = "#Title

-item one
-two

1.first
2.second

+plus

> #Quoted

**bold** start

---

```
#not a heading
-item
```
";
        let doc = parse(src, &loose);
        let kinds: Vec<String> = doc
            .blocks
            .iter()
            .map(|b| format!("{:?}", b.kind))
            .collect();
        assert!(matches!(doc.blocks[0].kind, BlockKind::Heading(1)), "{kinds:?}");
        assert_eq!(doc.blocks[0].source, "#Title", "source stays original");
        assert_eq!(doc.blocks[0].spans[0].text, "Title");
        // Glued bullet / ordered / plus markers stay paragraphs
        // even with strict off (the R5 narrowing).
        for i in 1..=3 {
            assert!(
                matches!(doc.blocks[i].kind, BlockKind::Paragraph),
                "block {i} must not be a list: {kinds:?}"
            );
        }
        assert!(
            matches!(doc.blocks[4].kind, BlockKind::BlockQuote),
            "{kinds:?}"
        );
        // Bold paragraph and thematic break are not list items.
        assert!(
            matches!(doc.blocks[5].kind, BlockKind::Paragraph),
            "{kinds:?}"
        );
        assert!(matches!(doc.blocks[6].kind, BlockKind::Hr), "{kinds:?}");
        // Fenced code is untouched.
        let code = doc.blocks.last().unwrap();
        assert!(
            matches!(code.kind, BlockKind::CodeBlock { .. }),
            "{kinds:?}"
        );
        assert!(code.source.contains("#not a heading"), "{}", code.source);
        // Span offsets are original coordinates.
        let title = &doc.blocks[0].spans[0];
        assert_eq!(&src[title.source_start..title.source_end], "Title");
        // Spaced markers still parse as lists with strict off.
        let doc = parse("- one
- two

1. first
", &loose);
        assert!(matches!(doc.blocks[0].kind, BlockKind::List { .. }));
        assert!(matches!(doc.blocks[1].kind, BlockKind::List { .. }));
    }

    #[test]
    fn unicode_punctuation_keeps_fullwidth_literal() {
        // D-09, Typora measured in R5: with Unicode
        // punctuation ON, fullwidth syntax is still literal
        // text (heading/bold/quote/list/link all unparsed),
        // exactly as with it off.
        let src = "＃ Fullwidth Heading

－ one
－ two

＞ quoted

A ＊＊boldfw＊＊ and ［linkfw］（https://example.com）。

＃tag

＊ item

＋ item

１． one
";
        for on in [false, true] {
            let ext = Extensions { unicode_punct: on, ..Default::default() };
            let doc = parse(src, &ext);
            let kinds: Vec<String> = doc
                .blocks
                .iter()
                .map(|b| format!("{:?}", b.kind))
                .collect();
            assert!(
                doc.blocks
                    .iter()
                    .all(|b| matches!(b.kind, BlockKind::Paragraph)),
                "unicode_punct={on}: fullwidth stays literal: {kinds:?}"
            );
            assert!(
                // (The bare ASCII URL inside the fullwidth
                // parens may still autolink; the fullwidth
                // link syntax itself must not.)
                doc.blocks.iter().all(|b| b.spans.iter().all(|sp| !sp.bold
                    && !(sp.text.contains("linkfw") && sp.link.is_some()))),
                "unicode_punct={on}: no bold/link spans"
            );
            // Source text is preserved verbatim.
            assert_eq!(doc.blocks[0].source, "＃ Fullwidth Heading");
        }
        // Combined with strict off, a glued fullwidth heading
        // marker is still not a heading.
        let ext = Extensions { strict: false, unicode_punct: true, ..Default::default() };
        let doc = parse("＃Title

#Title
", &ext);
        assert!(matches!(doc.blocks[0].kind, BlockKind::Paragraph));
        assert!(matches!(doc.blocks[1].kind, BlockKind::Heading(1)));
    }

    #[test]
    fn definition_list_requires_space_after_colon_and_adjacent_term() {
        // `:smile:` after a paragraph line is an emoji line, not a
        // definition (Pandoc/PHP-Markdown-Extra require `: `).
        let out = html("Para\n:smile: emoji line after para no blank\n");
        assert!(!out.contains("<dl>"), "{out}");
        assert!(out.contains("😊 emoji"), "{out}");
        // No space after the colon: not a definition.
        let out = html("Term\n:Definition\n");
        assert!(!out.contains("<dl>"), "{out}");
        assert!(out.contains(":Definition"), "{out}");
        // A colon line separated from the previous definition list
        // by a blank line is an orphan paragraph, not another <dd>.
        let out = html("Apple\n:   A fruit.\n\n: orphan definition line\n");
        assert_eq!(out.matches("<dd>").count(), 1, "{out}");
        assert!(out.contains("<p>: orphan definition line</p>"), "{out}");
        // Block ranges must not overlap: the DL block ends at its
        // last definition, before the orphan paragraph.
        let doc = parse(
            "Apple\n:   A fruit.\n\n: orphan definition line\n",
            &Extensions::default(),
        );
        assert_eq!(doc.blocks.len(), 2, "{:?}", doc.blocks);
        assert!(doc.blocks[0].source_end <= doc.blocks[1].source_start, "{:?}", doc.blocks);
        assert!(!doc.blocks[0].source.contains("orphan"), "{}", doc.blocks[0].source);
        // Term separated from its definition by a blank line: no DL.
        let out = html("Term\n\n: def after blank\n");
        assert!(!out.contains("<dl>"), "{out}");
        // Valid forms still work: one space, three spaces, tab,
        // several definitions, several terms, next term after blank.
        for src in [
            "Term\n: Definition\n",
            "Term\n:   Definition\n",
            "Term\n:\tDefinition\n",
            "Term1\nTerm2\n: shared def\n",
            "Apple\n:   A fruit.\n:   A company.\n\nOrange\n:   Another fruit.\n",
        ] {
            let out = html(src);
            assert!(out.contains("<dl>"), "{src:?} -> {out}");
        }
        // Inside a blockquote the same rules apply.
        let out = html("> Para\n> :smile: emoji\n");
        assert!(!out.contains("<dl>"), "{out}");
        let out = html("> Term\n> : Definition\n");
        assert!(out.contains("<dl>"), "{out}");
        // A colon line inside fenced code stays code, verbatim.
        let out = html("```\n:smile: not a definition\n```\n");
        assert!(out.contains(":smile: not a definition"), "{out}");
    }

    #[test]
    fn escapes_survive_math_extension() {
        // `\\` is one literal backslash, extension on or off.
        assert_eq!(html("a \\\\ b\n"), "<p>a \\ b</p>\n");
        assert_eq!(html_math("a \\\\ b\n"), "<p>a \\ b</p>\n");
        // Escaped brackets holding prose are not display math.
        let out = html_math("Esc: \\[not link\\] and \\*star\\*\n");
        assert!(out.contains("[not link]"), "{out}");
        assert!(!out.contains("<math"), "{out}");
        // Real TeX in \[...\] mid-paragraph still renders as math,
        // and a whole-paragraph \[...\] is a display-math block.
        let out = html_math("before \\[x+y\\] after\n");
        assert!(out.contains("<math"), "{out}");
        let ext = Extensions { inline_math: true, ..Default::default() };
        let doc = parse("\\[x + y\\]\n", &ext);
        assert!(matches!(&doc.blocks[0].kind, BlockKind::Math { tex } if tex == "x + y"));
    }

    #[test]
    fn bracket_prose_heuristic_spares_bare_tex_names() {
        // Escaped brackets holding prose stay literal: every word
        // is >= 3 letters, none is a Greek-letter name, internal
        // apostrophes are prose (`don't`).
        for src in [
            "Esc: \\[not link\\] end\n",
            "Esc: \\[don't stop\\] end\n",
            "Esc: \\[well known fact\\] end\n",
            "Esc: \\[你好 世界\\] end\n",
        ] {
            let out = html_math(src);
            assert!(!out.contains("<math"), "{src:?} -> {out}");
            assert!(out.contains('[') && out.contains(']'), "{src:?} -> {out}");
        }
        assert!(html_math("Esc: \\[not link\\] end\n").contains("[not link]"));
        // Legit TeX with bare names / short variables is math, not
        // literal brackets: single-letter words, Greek-letter
        // names (any case, incl. two-letter mu/nu/xi/pi), and the
        // same inside a list item.
        for src in [
            "before \\[x y\\] after\n",
            "before \\[alpha beta\\] after\n",
            "before \\[Alpha Beta\\] after\n",
            "before \\[mu nu xi\\] after\n",
            "before \\[gamma delta epsilon\\] after\n",
            "before \\[a cat\\] after\n",
            "- \\[alpha beta\\]\n",
            "- \\[x y\\]\n",
        ] {
            let out = html_math(src);
            assert!(out.contains("<math"), "{src:?} -> {out}");
        }
        // Whole-paragraph display position is math even for words
        // that would read as prose inline.
        let out = html_math("\\[alpha beta\\]\n");
        assert!(out.contains("<math"), "{out}");
    }

    #[test]
    fn definition_list_loose_pandoc_marker() {
        // Blank line + `:   ` (colon + three spaces) is Pandoc's
        // loose definition form.
        let out = html("Term\n\n:   Definition\n");
        assert!(out.contains("<dl>"), "{out}");
        assert!(out.contains("<dt>Term</dt>"), "{out}");
        assert!(out.contains("Definition"), "{out}");
        assert!(!out.contains(":   Definition"), "{out}");
        // A second loose definition joins the same list.
        let out = html("Apple\n:   A fruit.\n\n:   A company.\n");
        assert_eq!(out.matches("<dd>").count(), 2, "{out}");
        assert!(out.contains("A company."), "{out}");
        // Loose form nested in a list item and in a blockquote.
        let out = html("- Term\n\n  :   Definition\n");
        assert!(out.contains("<dl>"), "{out}");
        assert!(out.contains("<dt>Term</dt>"), "{out}");
        let out = html("- Apple\n  :   fruit\n\n  :   company\n");
        assert_eq!(out.matches("<dd>").count(), 2, "{out}");
        // Tight definition list nested in a list item, too.
        let out = html("- Term\n  :   Definition\n");
        assert!(out.contains("<dl>"), "{out}");
        assert!(out.contains("<dt>Term</dt>"), "{out}");
        let out = html("> Term\n>\n> :   Definition\n");
        assert!(out.contains("<dl>"), "{out}");
        // One-space orphan after a blank line is still not a
        // definition, with or without a preceding term/list.
        let out = html("Term\n\n: orphan one space\n");
        assert!(!out.contains("<dl>"), "{out}");
        assert!(out.contains(": orphan one space"), "{out}");
        // Loose marker with no term above stays a paragraph.
        for src in [":   Definition\n", "# Head\n\n:   Definition\n"] {
            let out = html(src);
            assert!(!out.contains("<dl>"), "{src:?} -> {out}");
            assert!(out.contains("Definition"), "{src:?} -> {out}");
        }
    }

    #[test]
    fn definition_guard_unclosed_front_matter_stays_active() {
        // `---` / `+++` with no closing delimiter is not front
        // matter: the guard still parks `:smile:` instead of
        // letting it become a definition for `Para`.
        for src in ["---\nPara\n:smile: x\n", "+++\nPara\n:smile: x\n"] {
            let out = html(src);
            assert!(!out.contains("<dl>"), "{src:?} -> {out}");
            assert!(out.contains("😊 x"), "{src:?} -> {out}");
        }
        // A mismatched delimiter does not close front matter.
        let out = html("+++\nPara\n:smile: x\n---\n");
        assert!(!out.contains("<dl>"), "{out}");
        let out = html("---\nPara\n:smile: x\n+++\n");
        assert!(!out.contains("<dl>"), "{out}");
        // Properly closed front matter (incl. YAML `...`) is still
        // skipped, and the guard resumes in the body after it.
        for src in [
            "---\ntitle: T\n---\nPara\n:smile: x\n",
            "---\ntitle: T\n...\nPara\n:smile: x\n",
        ] {
            let doc = parse(src, &Extensions::default());
            assert_eq!(doc.front_matter.title.as_deref(), Some("T"), "{src:?}");
            let out = html(src);
            assert!(!out.contains("<dl>"), "{src:?} -> {out}");
            assert!(out.contains("😊 x"), "{src:?} -> {out}");
        }
    }

    #[test]
    fn email_autolink_gets_mailto() {
        let out = html("Mail <user@mail.com> or [text](user@mail.com)\n");
        assert!(out.contains("<a href=\"mailto:user@mail.com\">user@mail.com</a>"), "{out}");
        // An explicit relative destination stays relative.
        assert!(out.contains("<a href=\"user@mail.com\">text</a>"), "{out}");
    }

    #[test]
    fn indented_code_block_dedents_every_line() {
        let out = html("    indented code block line1\n    line2\n");
        assert_eq!(out, "<pre><code>indented code block line1\nline2</code></pre>\n");
        // Indented fence-looking text is code content, not a fence.
        let out = html("    ``` not fence indented\n");
        assert_eq!(out, "<pre><code>``` not fence indented</code></pre>\n");
        let out = html("para\n\n    ```rust\n    code\n    ```\n");
        assert!(out.contains("<pre><code>```rust\ncode\n```</code></pre>"), "{out}");
        // Extra indentation past the 4-space marker is content.
        let out = html("      six spaces\n        eight\n");
        assert_eq!(out, "<pre><code>  six spaces\n    eight</code></pre>\n");
        // Blank line inside, list-nested and quote-nested forms.
        let out = html("    line1\n\n    line2\n");
        assert_eq!(out, "<pre><code>line1\n\nline2</code></pre>\n");
        let out = html("- item\n\n        code in list\n        line2\n");
        assert!(out.contains("<pre><code>  code in list\n  line2</code></pre>"), "{out}");
        let out = html(">     code in quote\n>     line2\n");
        assert!(out.contains("<pre><code>code in quote\nline2</code></pre>"), "{out}");
    }

    #[test]
    fn empty_link_loose_list_br_and_kbd_render() {
        // CommonMark: [empty]() is <a href="">empty</a>.
        let out = html("[empty]()\n");
        assert_eq!(out, "<p><a href=\"\">empty</a></p>\n");
        // CommonMark loose list: item content is wrapped in <p>;
        // tight list items are not.
        let out = html("- loose item1\n\n- loose item2\n");
        assert!(out.contains("<li><p>loose item1</p>"), "{out}");
        assert!(out.contains("<li><p>loose item2</p>"), "{out}");
        let out = html("- tight1\n- tight2\n");
        assert!(out.contains("<li>tight1</li>"), "{out}");
        assert!(!out.contains("<p>"), "{out}");
        // Inline <br> and hard breaks become <br>, <kbd> stays <kbd>.
        let out = html("before <br> after <kbd>Ctrl</kbd> end\n");
        assert!(out.contains("before <br> after <kbd>Ctrl</kbd> end"), "{out}");
        assert!(!out.contains("<code>Ctrl</code>"), "{out}");
        let out = html("line one  \nline two\n");
        assert!(out.contains("line one<br>line two"), "{out}");
        let out = html("back\\\nnext\n");
        assert!(out.contains("back<br>next"), "{out}");
        // Soft breaks stay plain newlines.
        let out = html("soft\nbreak\n");
        assert_eq!(out, "<p>soft\nbreak</p>\n");
    }

    #[test]
    fn emoji_date_and_common_gaps() {
        assert_eq!(emoji_replace(":date:"), "📅");
        assert_eq!(
            emoji_replace(":bell: :file_folder: :pencil2: :test_tube: :info: :no_entry: :o: :tm:"),
            "🔔 📁 ✏️ 🧪 ℹ️ ⛔ ⭕ ™️"
        );
        assert_eq!(emoji_replace(":clock1: :hourglass_flowing_sand: :spiral_calendar:"), "🕐 ⏳ 🗓️");
    }

    #[test]
    fn heading_slug_styles_contrast() {
        // One parameterized implementation, two styles: the GitHub
        // style used for HTML ids / [toc] / outline jumps, and the
        // Pandoc auto_identifiers style used for Pandoc export ids.
        for (text, github, pandoc) in [
            ("Hello, World!", "hello-world", "hello-world"),
            ("1. Intro", "1-intro", "intro"),
            ("a_b.c", "a-b-c", "a_b.c"),
            ("a & b", "a-b", "a--b"),
            ("!!!", "heading", "section"),
            ("标题 一", "标题-一", "标题-一"),
            ("Café Über", "café-über", "café-über"),
        ] {
            assert_eq!(heading_slug(text), github, "github {text:?}");
            assert_eq!(heading_slug_with_style(text, SlugStyle::Github), github);
            assert_eq!(heading_slug_with_style(text, SlugStyle::Pandoc), pandoc, "pandoc {text:?}");
        }
        // HTML heading ids are exactly heading_anchors (what the
        // app outline/TOC jump resolves against).
        let src = "# My_Heading!\n\n# My_Heading!\n";
        let doc = parse(src, &Extensions::default());
        let anchors = heading_anchors(&doc.headings);
        let out = html(src);
        for anchor in &anchors {
            assert!(out.contains(&format!("id=\"{anchor}\"")), "{anchor} in {out}");
        }
    }

    #[test]
    fn escape_helpers_are_shared_and_public() {
        assert_eq!(escape_html("a<&>\"'"), "a&lt;&amp;&gt;&quot;&#39;");
        assert_eq!(escape_xml("a<&>\"'"), "a&lt;&amp;&gt;&quot;&apos;");
        // Run-based scan: CJK runs and specials interleaved.
        assert_eq!(
            escape_html("中文<&> English \"x\" 'y' 尾"),
            "中文&lt;&amp;&gt; English &quot;x&quot; &#39;y&#39; 尾"
        );
        assert_eq!(escape_html(""), "");
        assert_eq!(escape_html("纯中文没有特殊字符"), "纯中文没有特殊字符");
    }

    #[test]
    fn has_document_tex_single_pass_matches_marker_set() {
        for marker in [
            "\\newcommand", "\\renewcommand", "\\providecommand",
            "\\DeclareRobustCommand", "\\def", "\\gdef", "\\edef",
            "\\xdef", "\\let", "\\label{", "\\ref{", "\\eqref",
            "\\cref{", "\\Cref{", "\\autoref{", "\\pageref{",
            "\\setcounter", "\\addtocounter", "\\begin{align",
            "\\begin{gather}", "\\begin{equation}", "\\begin{multline}",
            "\\begin{flalign}", "\\begin{eqnarray}", "\\begin{alignat",
            "\\begin{xalignat}",
        ] {
            assert!(has_document_tex(&format!("text {marker} more")), "{marker}");
            assert!(has_document_tex(marker), "{marker} at start");
        }
        for plain in [
            "", "no backslash", "\\alpha + \\beta", "C:\\path\\file",
            "\\begin{itemize}", "\\label", "\\reference", "\\letter",
        ] {
            // Note: \\letter contains \\let as a prefix, matching the
            // old substring scan's false-positive behaviour.
            if plain == "\\letter" {
                assert!(has_document_tex(plain));
            } else if plain == "\\reference" {
                // Contains no \\ref{ (no brace) — not a marker.
                assert!(!has_document_tex(plain), "{plain}");
            } else {
                assert!(!has_document_tex(plain), "{plain}");
            }
        }
    }
}

#[cfg(test)]
mod v17b_tests {
    use super::*;

    fn ext_all() -> Extensions {
        Extensions {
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
        }
    }

    #[test]
    fn link_title_kept_all_paths() {
        let text = "[a](https://e.com \"T1\") [b][r] <a href=\"https://e3.com\" title=\"T3\">c</a>\n\n[r]: https://e2.com 'T2'\n";
        let doc = parse(text, &ext_all());
        let titles: Vec<Option<&str>> = doc.blocks[0]
            .spans
            .iter()
            .filter(|s| s.link.is_some())
            .map(|s| s.link_title.as_deref())
            .collect();
        assert_eq!(titles, vec![Some("T1"), Some("T2"), Some("T3")]);
        let html = export_html("t", text, &ext_all(), "");
        assert!(html.contains("title=\"T1\""), "{html}");
        assert!(html.contains("title=\"T2\""), "{html}");
        assert!(html.contains("title=\"T3\""), "{html}");
        let json = crate::pandoc::to_pandoc_json(&doc, "t").to_string();
        assert!(json.contains("\"T1\"") && json.contains("\"T2\""), "{json}");
    }

    #[test]
    fn footnote_multi_paragraph_separated() {
        let text = "A[^1].\n\n[^1]: first para\n\n    second para\n";
        let html = render_html_body(text, &ext_all());
        assert!(html.contains("<p>first para</p><p>second para</p>"), "{html}");
        let doc = parse(text, &ext_all());
        let json = crate::pandoc::to_pandoc_json(&doc, "t");
        let s = json.to_string();
        assert!(!s.contains("first parasecond"), "{s}");
    }

    #[test]
    fn yaml_date_tags_in_html_meta() {
        let text = "---\ntitle: Hi\ndate: 2026-01-02\ntags: [rust, md]\n---\n\nBody\n";
        let doc = parse(text, &ext_all());
        assert_eq!(doc.front_matter.date.as_deref(), Some("2026-01-02"));
        assert_eq!(doc.front_matter.tags, vec!["rust", "md"]);
        let html = export_html("t", text, &ext_all(), "");
        assert!(html.contains("<meta name=\"date\" content=\"2026-01-02\">"), "{html}");
        assert!(html.contains("<meta name=\"keywords\" content=\"rust, md\">"), "{html}");
        // Block-list and scalar forms.
        let doc2 = parse("---\ntags:\n  - a\n  - b\n---\n\nx\n", &ext_all());
        assert_eq!(doc2.front_matter.tags, vec!["a", "b"]);
        let doc3 = parse("---\nkeywords: a, b\n---\n\nx\n", &ext_all());
        assert_eq!(doc3.front_matter.tags, vec!["a", "b"]);
    }

    #[test]
    fn control_chars_stripped_and_literal_u0002_kept() {
        let html = render_html_body("a\u{1}b\u{2}c\u{1b}[31mred\u{0}d\n", &ext_all());
        assert!(!html.contains('\u{1}'), "{html:?}");
        assert!(!html.contains('\u{1b}'), "{html:?}");
        assert!(!html.contains('\u{0}'), "{html:?}");
        // Literal U+0002 is the author's, not a currency placeholder:
        // it must not become `$` (it is stripped only at export).
        let doc = parse("a\u{2}b \\(x\\) $5\n", &ext_all());
        let texts: String = doc.blocks[0].spans.iter().map(|s| s.text.as_str()).collect();
        assert!(texts.contains('\u{2}'), "{texts:?}");
        assert!(texts.contains("$5"), "{texts:?}");
    }

    #[test]
    fn sanitize_drops_overlay_position() {
        let html = render_html_body(
            "<div style=\"position:fixed;inset:0;top:0;color:red\">x</div>\n",
            &ext_all(),
        );
        assert!(!html.contains("position"), "{html}");
        assert!(!html.contains("top:"), "{html}");
        assert!(html.contains("color: red") || html.contains("color:red"), "{html}");
    }

    #[test]
    fn unclosed_script_recovers_following_paragraph() {
        let html = render_html_body("before\n\n<script>alert(1)\n\nafter para\n", &ext_all());
        assert!(html.contains("before"), "{html}");
        assert!(html.contains("after para"), "{html}");
        assert!(!html.contains("alert"), "{html}");
        // Closed script still swallows only itself.
        let html2 = render_html_body("<script>\n\nalert(1)\n</script>\n\nafter\n", &ext_all());
        assert!(html2.contains("after"), "{html2}");
        assert!(!html2.contains("alert"), "{html2}");
    }

    #[test]
    fn unclosed_script_headings_stay_in_document_order() {
        // Headings recovered from the re-parsed tail must merge
        // into document order (the sort the split walk performs
        // once at the top level), and a heading-dense document
        // without any inert HTML must parse with headings intact
        // (regression: the walk used to re-sort all headings for
        // every block — quadratic on large heading-dense files).
        let mut text = String::from("# First\n\n<script>alert(1)\n\n# Recovered\n\nbody\n");
        for i in 0..2000 {
            text.push_str(&format!("\n# Section {i}\n\npara {i}\n"));
        }
        let doc = parse(&text, &ext_all());
        assert_eq!(doc.headings.len(), 2002);
        assert_eq!(doc.headings[0].text, "First");
        assert_eq!(doc.headings[1].text, "Recovered");
        assert!(
            doc.headings
                .windows(2)
                .all(|w| w[0].source_start < w[1].source_start),
            "headings out of order"
        );
    }

    #[test]
    fn callout_title_inline_markdown() {
        let html = render_html_body("> [!NOTE] **Bold** [link](https://e.com)\n> body\n", &ext_all());
        assert!(html.contains("<strong>Bold</strong>"), "{html}");
        assert!(html.contains("<a href=\"https://e.com\">link</a>"), "{html}");
    }

    #[test]
    fn price_glued_to_display_math() {
        let doc = parse("$10$$x$$\n", &ext_all());
        let spans = &doc.blocks[0].spans;
        assert!(spans.iter().any(|s| s.text.contains("$10") && !s.math), "{spans:?}");
        assert!(spans.iter().any(|s| s.math && s.text == "x"), "{spans:?}");
        // Ordinary inline math starting with a digit still works.
        let doc2 = parse("$10 + 20$ and $$y$$\n", &ext_all());
        assert!(doc2.blocks[0].spans.iter().any(|s| s.math && s.text.contains("10")), "{:?}", doc2.blocks[0].spans);
    }

    #[test]
    fn callout_title_fragment_restores_currency_placeholder() {
        // B7 (v17 fix2): parse_inline_fragment dropped the
        // currency placeholder, leaking a literal control byte
        // into callout titles like `$10$$x$$`.
        let spans = parse_inline_fragment("$10$$x$$", &ext_all());
        assert!(
            spans.iter().any(|s| s.text.contains("$10") && !s.math),
            "{spans:?}"
        );
        assert!(
            spans.iter().all(|s| !s.text.contains('\u{2}')),
            "no placeholder leak: {spans:?}"
        );
        assert!(spans.iter().any(|s| s.math && s.text == "x"), "{spans:?}");
    }
}
