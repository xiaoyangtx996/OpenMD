//! Pandoc JSON AST generation from the block model.
//!
//! Typora exports extended formats through its internal AST → Pandoc's
//! internal format → the target format, so the exported file matches what
//! the user sees (a plain `pandoc file.md -t docx` run would re-parse the
//! Markdown in Pandoc's own dialect instead). We do the same: this module
//! turns a `ParsedDoc` into Pandoc's JSON AST (`pandoc-api-version`
//! 1.23), and the app hands that JSON to `pandoc -f json -t <format>`.
//! Import is the reverse direction at the app layer (`pandoc -f <fmt>
//! -t gfm`). Pandoc itself is an external dependency (≥ 2.0, user
//! installs it); when it is missing the app says so instead of failing
//! silently.
//!
//! Notes and honest limits (also in the README):
//! - Task lists use Pandoc's own representation (a `Plain` item
//!   starting with Str "☐"/"☒" + Space, exactly what Pandoc's
//!   readers produce): HTML writers turn that into real checkbox
//!   inputs, docx keeps the ☐/☒ glyphs.
//! - Highlight (`==...==`) has no Pandoc node. It becomes a Span with
//!   class "mark" and a `background-color` style: HTML/EPUB writers
//!   emit `<mark style="background-color: #ffff00;">` (verified with
//!   Pandoc 3.1.3). The docx writer ignores the style and a
//!   `custom-style` span only references a character style the
//!   default reference doc does not define (also verified), so for
//!   the docx target ([`to_pandoc_json_for`]) a highlight is a raw
//!   OpenXML run carrying `<w:highlight w:val="yellow"/>` — real
//!   Word highlighting. ODT/RTF/LaTeX keep the plain text (their
//!   writers drop the span; no shading without a reference doc).
//! - Diagrams export as an embedded SVG image (`data:` URI), the
//!   same rendering as the HTML/PDF exporters. The app layer
//!   rasterises that SVG to PNG for targets whose readers handle
//!   SVG poorly (docx/rtf/latex), so old Word versions still show
//!   the diagram. Unparseable diagrams fall back to a code block.
//! - YAML front matter becomes Pandoc metadata (title/author/date/
//!   tags/…), parsed by the small YAML subset parser below; a
//!   front-matter `title` wins over the caller-supplied title.
//!   Typora-specific `typora-*` keys stay local and are not
//!   exported. Unparseable entries are skipped, never fatal.
//! - `[toc]` becomes a `Div` of class "toc" holding a nested
//!   BulletList of links to the headings. Headings carry explicit
//!   ids (Pandoc-style slugs, de-duplicated), so the links jump in
//!   HTML and become bookmarks/hyperlinks in docx.

use crate::{
    escape_xml, heading_slug_with_style, Align, Block, BlockKind, InlineSpan, ParsedDoc,
    SlugStyle,
};
use serde_json::{json, Value};
use std::collections::HashMap;

/// Conversion context: the document, the target writer ("" when
/// unknown — a few encodings are target-specific, see highlight),
/// and the explicit id assigned to each heading block, keyed by the
/// heading's source offset.
struct Ctx<'a> {
    parsed: &'a ParsedDoc,
    writer: &'a str,
    sanitize_html: bool,
    heading_ids: HashMap<usize, String>,
}

/// Build the Pandoc JSON document for `parsed`.
/// `title` becomes the `title` metadata unless the YAML front
/// matter provides one (empty titles are omitted).
pub fn to_pandoc_json(parsed: &ParsedDoc, title: &str) -> Value {
    to_pandoc_json_for(parsed, title, "")
}

/// Like [`to_pandoc_json`], but encoding target-specific constructs
/// for the named Pandoc writer (e.g. "docx" gets raw OpenXML
/// highlight runs). Unknown/empty writers get the generic encoding.
pub fn to_pandoc_json_for(parsed: &ParsedDoc, title: &str, writer: &str) -> Value {
    to_pandoc_json_for_with_warnings(parsed, title, writer).0
}

/// Like [`to_pandoc_json_for`], but also returns the YAML front-matter
/// warnings (skipped / unparseable entries) so the app can surface
/// them in the UI instead of silently dropping metadata.
pub fn to_pandoc_json_for_with_warnings(
    parsed: &ParsedDoc,
    title: &str,
    writer: &str,
) -> (Value, Vec<String>) {
    to_pandoc_json_with_options_warnings(parsed, title, writer, true)
}

/// [`to_pandoc_json_for`] with the raw-HTML sanitisation switch
/// (default on). Off = verbatim RawBlock/RawInline passthrough and
/// dangerous link/image URLs kept, matching unsanitised HTML export.
pub fn to_pandoc_json_with_options(
    parsed: &ParsedDoc,
    title: &str,
    writer: &str,
    sanitize_html: bool,
) -> Value {
    to_pandoc_json_with_options_warnings(parsed, title, writer, sanitize_html).0
}

/// [`to_pandoc_json_with_options`] plus the YAML front-matter
/// warnings (see [`to_pandoc_json_for_with_warnings`]).
pub fn to_pandoc_json_with_options_warnings(
    parsed: &ParsedDoc,
    title: &str,
    writer: &str,
    sanitize_html: bool,
) -> (Value, Vec<String>) {
    let mut meta = serde_json::Map::new();
    let mut warnings = Vec::new();
    // YAML front matter (all Yaml blocks merged in order, later
    // keys win — the same blocks the app reads front matter from).
    for block in &parsed.blocks {
        if matches!(block.kind, BlockKind::Yaml) {
            let (entries, block_warnings) = yaml_metadata(&block.source);
            warnings.extend(block_warnings);
            for (key, value) in entries {
                meta.insert(key, value);
            }
        }
    }
    if !meta.contains_key("title") && !title.trim().is_empty() {
        meta.insert(
            "title".to_string(),
            json!({"t": "MetaInlines", "c": plain_inlines(title)}),
        );
    }
    let ctx = Ctx {
        parsed,
        writer,
        sanitize_html,
        heading_ids: assign_heading_ids(&parsed.blocks),
    };
    let mut blocks = Vec::new();
    for block in &parsed.blocks {
        blocks.extend(block_to_pandoc(block, &ctx));
    }
    (
        json!({
            "pandoc-api-version": [1, 23, 1],
            "meta": meta,
            "blocks": blocks,
        }),
        warnings,
    )
}

/// Assign a unique explicit id to every heading block (any depth),
/// keyed by source offset. Duplicates get `-1`, `-2`, … like Pandoc.
fn assign_heading_ids(blocks: &[Block]) -> HashMap<usize, String> {
    fn walk(
        blocks: &[Block],
        counts: &mut HashMap<String, usize>,
        used: &mut std::collections::HashSet<String>,
        ids: &mut HashMap<usize, String>,
    ) {
        for block in blocks {
            if matches!(block.kind, BlockKind::Heading(_)) {
                let text: String = block
                    .spans
                    .iter()
                    .map(|s| {
                        s.image
                            .as_ref()
                            .map(|i| i.alt.as_str())
                            .unwrap_or(&s.text)
                    })
                    .collect();
                let base = heading_slug_with_style(&text, SlugStyle::Pandoc);
                let n = counts.entry(base.clone()).or_insert(0);
                let mut id = if *n == 0 {
                    base.clone()
                } else {
                    format!("{base}-{n}")
                };
                // A suffixed candidate may collide with a literal
                // heading slug (Intro/Intro/"Intro 1"): bump until
                // unique, same as heading_anchors.
                while used.contains(&id) {
                    *n += 1;
                    id = format!("{base}-{n}");
                }
                *n += 1;
                used.insert(id.clone());
                ids.insert(block.source_start, id);
            }
            walk(&block.children, counts, used, ids);
            for item in &block.items {
                walk(&item.children, counts, used, ids);
            }
        }
    }
    let mut counts = HashMap::new();
    let mut used = std::collections::HashSet::new();
    let mut ids = HashMap::new();
    walk(blocks, &mut counts, &mut used, &mut ids);
    ids
}

/// An empty attribute triple: `["", [], []]`.
fn attr() -> Value {
    json!(["", [], []])
}

fn str_inline(text: &str) -> Value {
    json!({"t": "Str", "c": text})
}

fn space_inline() -> Value {
    json!({"t": "Space"})
}

fn soft_break() -> Value {
    json!({"t": "SoftBreak"})
}

/// Split plain text into Pandoc `Str` / `Space` / `SoftBreak` inlines
/// (a single space is a Space, a newline is a SoftBreak, runs of text
/// are Str). Used for meta strings and for spans with no styling.
fn plain_inlines(text: &str) -> Vec<Value> {
    // Run-based byte scan (separators are ASCII, never inside a
    // multi-byte UTF-8 sequence): the old char loop built each
    // word in a scratch String that `str_inline` then copied
    // again — two allocations per word on top of the JSON node.
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(b, b' ' | b'\t' | b'\n') {
            if start < i {
                out.push(str_inline(&text[start..i]));
            }
            out.push(if b == b'\n' {
                soft_break()
            } else {
                space_inline()
            });
            start = i + 1;
        }
    }
    if start < text.len() {
        out.push(str_inline(&text[start..]));
    }
    out
}

/// Convert one inline span to Pandoc inlines. Footnote references
/// (`[^label]` in otherwise plain text) become `Note` elements whose
/// content is the matching footnote definition.
fn spans_to_inlines(spans: &[InlineSpan], ctx: &Ctx) -> Vec<Value> {
    let mut out = Vec::new();
    for span in spans {
        span_to_inlines(span, ctx, &mut out);
    }
    out
}

/// Append one span's inlines to `out` (no per-span Vec allocation).
fn span_to_inlines(span: &InlineSpan, ctx: &Ctx, out: &mut Vec<Value>) {
    if let Some(raw) = &span.raw_html {
        if !ctx.sanitize_html {
            out.push(json!({"t": "RawInline", "c": ["html", raw.clone()]}));
        }
        return;
    }
    // Images and math are leaf nodes; they never carry other styling.
    if let Some(img) = &span.image {
        // Document-controlled destinations are sanitised like the
        // HTML export: a rejected image degrades to its alt text.
        let src_opt = if ctx.sanitize_html {
            crate::sanitize_html_url(&img.url, true)
        } else {
            Some(img.url.clone())
        };
        let Some(src) = src_opt else {
            out.extend(plain_inlines(&img.alt));
            return;
        };
        // `{width=300}` / `{width=50%}` / `{width=300 height=200}`
        // become Pandoc image attributes, so docx/EPUB/LaTeX keep
        // the display size (LaTeX: width=0.5\linewidth etc.) instead
        // of printing the attribute block literally.
        let mut kvs: Vec<Value> = Vec::new();
        if let Some(w) = img.width {
            kvs.push(json!(["width", format!("{w}px")]));
        } else if let Some(p) = img.width_pct {
            kvs.push(json!(["width", format!("{p}%")]));
        } else if let Some(z) = img.zoom_pct {
            kvs.push(json!(["width", format!("{z}%")]));
        }
        if let Some(h) = img.height {
            kvs.push(json!(["height", format!("{h}px")]));
        } else if let Some(p) = img.height_pct {
            kvs.push(json!(["height", format!("{p}%")]));
        }
        let img_attr = json!(["", [], kvs]);
        let title = img.title.clone().unwrap_or_default();
        let image = json!({
            "t": "Image",
            "c": [img_attr, plain_inlines(&img.alt), [src, title]]
        });
        // Linked image (badge): keep the wrapping Link node.
        if let Some(url) = span
            .link
            .as_deref()
            .and_then(|u| crate::sanitize_link_url(u, ctx.sanitize_html))
        {
            out.push(json!({
                "t": "Link",
                "c": [attr(), [image], [url, span.link_title.clone().unwrap_or_default()]]
            }));
        return;
        }
        out.push(image);
        return;
    }
    if span.math {
        out.push(json!({
            "t": "Math",
            "c": [{"t": "InlineMath"}, span.text.clone()]
        }));
        return;
    }
    if span.hard_break {
        out.push(json!({"t": "LineBreak"}));
        return;
    }
    // Structured footnote reference (sup + #fn-<label> link) → Note.
    if span.sup {
        if let Some(label) = span.link.as_deref().and_then(|l| l.strip_prefix("#fn-")) {
            let note_blocks = ctx
                .parsed
                .footnotes
                .iter()
                .find(|f| f.label == label)
                .map(|f| {
                    footnote_note_blocks(&f.spans, ctx)
                })
                .unwrap_or_else(|| {
                    vec![json!({"t": "Para", "c": plain_inlines(label)})]
                });
            out.push(json!({"t": "Note", "c": note_blocks}));
            return;
        }
    }
    // Footnote references in plain text: `[^label]` → Note.
    if span.link.is_none()
        && !span.bold
        && !span.italic
        && !span.code
        && !span.strike
        && !span.underline
        && !span.sub
        && !span.sup
        && !span.hl
        && span.text.contains("[^")
    {
        out.extend(footnote_ref_inlines(&span.text, ctx));
        return;
    }
    // Highlight for docx: a raw OpenXML run (the writer ignores
    // span styles, and no defined character style carries shading
    // in the default reference doc). The run carries the span's
    // other character formatting too, since the wrappers below
    // cannot reach inside raw XML. A surrounding Link still works:
    // Pandoc writes the hyperlink element around the raw run.
    if span.hl && ctx.writer == "docx" && !span.code {
        let mut inner = vec![docx_highlight_run(span)];
        if let Some(url) = span
            .link
            .as_deref()
            .and_then(|u| crate::sanitize_link_url(u, ctx.sanitize_html))
        {
            inner = vec![json!({
                "t": "Link",
                "c": [attr(), inner, [url, span.link_title.clone().unwrap_or_default()]]
            })];
        }
        out.extend(inner);
        return;
    }
    // Highlight for ODT/RTF/LaTeX: raw runs carrying real shading
    // (the generic mark Span below is dropped by those writers).
    // ODT references the `OpenMDHighlight` automatic style, which
    // the app injects into content.xml after Pandoc runs; RTF uses
    // a `\highlightOPENMDHL` placeholder the app rewrites to the
    // colour-table index of yellow it ensures exists; LaTeX uses
    // soul's \hl (the app adds the package via header-includes).
    // Bold/italic/link wrappers below still apply around the raw run.
    let raw_highlight = if span.hl && !span.code {
        match ctx.writer {
            "odt" => Some(json!({
                "t": "RawInline",
                "c": ["opendocument", format!(
                    "<text:span text:style-name=\"OpenMDHighlight\">{}</text:span>",
                    escape_xml(&span.text)
                )]
            })),
            "rtf" => Some(json!({
                "t": "RawInline",
                "c": ["rtf", format!("{{\\highlightOPENMDHL {}}}", escape_rtf(&span.text))]
            })),
            "latex" => Some(json!({
                "t": "RawInline",
                "c": ["latex", format!("\\hl{{{}}}", escape_latex(&span.text))]
            })),
            _ => None,
        }
    } else {
        None
    };
    let mut inner = plain_inlines(&span.text);
    if let Some(raw) = raw_highlight {
        inner = vec![raw];
        if span.sub {
            inner = vec![json!({"t": "Subscript", "c": inner})];
        }
        if span.sup {
            inner = vec![json!({"t": "Superscript", "c": inner})];
        }
        if span.strike {
            inner = vec![json!({"t": "Strikeout", "c": inner})];
        }
        if span.underline {
            inner = vec![json!({"t": "Underline", "c": inner})];
        }
    } else if span.kbd && matches!(ctx.writer, "html" | "html5" | "epub" | "epub3" | "") {
        // Pandoc has no kbd inline; HTML-family writers get the
        // real element via raw HTML, others fall through to Code.
        inner = vec![json!({
            "t": "RawInline",
            "c": ["html", format!("<kbd>{}</kbd>", escape_xml(&span.text))]
        })];
    } else if span.code {
        // Code spans are leaves in Pandoc too.
        inner = vec![json!({
            "t": "Code",
            "c": [attr(), span.text.clone()]
        })];
    } else {
        if span.sub {
            inner = vec![json!({"t": "Subscript", "c": inner})];
        }
        if span.sup {
            inner = vec![json!({"t": "Superscript", "c": inner})];
        }
        if span.strike {
            inner = vec![json!({"t": "Strikeout", "c": inner})];
        }
        if span.underline {
            inner = vec![json!({"t": "Underline", "c": inner})];
        }
    }
    if span.hl && !matches!(ctx.writer, "odt" | "rtf" | "latex") {
        // HTML/EPUB writers turn class "mark" into a <mark>
        // element; the style gives it the app's highlight colour
        // (#ffff00, the light-theme token) even without a stylesheet.
        inner = vec![json!({
            "t": "Span",
            "c": [["", ["mark"], [["style", "background-color: #ffff00;"]]], inner]
        })];
    }
    let safe_color = span.color.as_deref().and_then(crate::valid_css_color);
    let safe_bg = span.bg.as_deref().and_then(crate::valid_css_color);
    if safe_color.is_some() || safe_bg.is_some() || span.size_pct.is_some() {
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
        inner = vec![json!({
            "t": "Span",
            "c": [["", [], [["style", style]]], inner]
        })];
    }
    if span.italic {
        inner = vec![json!({"t": "Emph", "c": inner})];
    }
    if span.bold {
        inner = vec![json!({"t": "Strong", "c": inner})];
    }
    if let Some(url) = span
        .link
        .as_deref()
        .and_then(|u| crate::sanitize_link_url(u, ctx.sanitize_html))
    {
        inner = vec![json!({
            "t": "Link",
            "c": [attr(), inner, [url, span.link_title.clone().unwrap_or_default()]]
        })];
    }
    out.extend(inner);
}

/// A raw OpenXML run with Word highlighting (`w:highlight`), plus
/// the span's bold/italic/underline/strike/sub/sup formatting.
fn docx_highlight_run(span: &InlineSpan) -> Value {
    let mut rpr = String::from("<w:rPr>");
    if span.bold {
        rpr.push_str("<w:b/>");
    }
    if span.italic {
        rpr.push_str("<w:i/>");
    }
    if span.strike {
        rpr.push_str("<w:strike/>");
    }
    if span.underline {
        rpr.push_str("<w:u w:val=\"single\"/>");
    }
    if span.sub {
        rpr.push_str("<w:vertAlign w:val=\"subscript\"/>");
    }
    if span.sup {
        rpr.push_str("<w:vertAlign w:val=\"superscript\"/>");
    }
    rpr.push_str("<w:highlight w:val=\"yellow\"/></w:rPr>");
    // Newlines become line breaks; text is XML-escaped.
    let mut body = String::new();
    for (i, part) in span.text.split('\n').enumerate() {
        if i > 0 {
            body.push_str("<w:br/>");
        }
        if !part.is_empty() {
            body.push_str(&format!(
                "<w:t xml:space=\"preserve\">{}</w:t>",
                escape_xml(part)
            ));
        }
    }
    json!({
        "t": "RawInline",
        "c": ["openxml", format!("<w:r>{rpr}{body}</w:r>")]
    })
}

/// Escape text for a raw RTF run: `\\`, `{`, `}` are quoted,
/// non-ASCII becomes `\\uN?` (signed 16-bit, surrogate pairs for
/// astral characters), newlines become `\\line`.
fn escape_rtf(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '\n' => out.push_str("\\line "),
            c if (c as u32) < 0x80 => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{}?", *unit as i16));
                }
            }
        }
    }
    out
}

/// Escape text for a raw LaTeX run (`\hl{...}` argument).
fn escape_latex(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\textbackslash{}"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '$' => out.push_str("\\$"),
            '&' => out.push_str("\\&"),
            '#' => out.push_str("\\#"),
            '%' => out.push_str("\\%"),
            '_' => out.push_str("\\_"),
            '^' => out.push_str("\\textasciicircum{}"),
            '~' => out.push_str("\\textasciitilde{}"),
            '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Split text on `[^label]` references: plain runs stay Str/Space,
/// each reference becomes a `Note` with the footnote's blocks.
/// Footnote definition spans → Note blocks, splitting on the
/// paragraph separator spans multi-paragraph definitions carry.
fn footnote_note_blocks(spans: &[InlineSpan], ctx: &Ctx) -> Vec<Value> {
    let mut paras: Vec<Vec<InlineSpan>> = vec![Vec::new()];
    for span in spans {
        if span.text == "\n\n" && span.link.is_none() && span.image.is_none() {
            paras.push(Vec::new());
        } else {
            paras.last_mut().unwrap().push(span.clone());
        }
    }
    paras
        .iter()
        .map(|p| json!({"t": "Para", "c": spans_to_inlines(p, ctx)}))
        .collect()
}

fn footnote_ref_inlines(text: &str, ctx: &Ctx) -> Vec<Value> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("[^") {
        let before = &rest[..start];
        out.extend(plain_inlines(before));
        let after = &rest[start + 2..];
        match after.find(']') {
            Some(end) => {
                let label = &after[..end];
                let note_blocks = ctx.parsed
                    .footnotes
                    .iter()
                    .find(|f| f.label == label)
                    .map(|f| {
                        footnote_note_blocks(&f.spans, ctx)
                    })
                    .unwrap_or_else(|| {
                        vec![json!({"t": "Para", "c": plain_inlines(label)})]
                    });
                out.push(json!({"t": "Note", "c": note_blocks}));
                rest = &after[end + 1..];
            }
            None => {
                out.extend(plain_inlines(&rest[start..]));
                rest = "";
                break;
            }
        }
    }
    if !rest.is_empty() {
        out.extend(plain_inlines(rest));
    }
    out
}

fn para_block(spans: &[InlineSpan], ctx: &Ctx) -> Value {
    json!({"t": "Para", "c": spans_to_inlines(spans, ctx)})
}

/// Convert one top-level block to zero or more Pandoc blocks
/// (YAML becomes metadata, footnote definitions are rendered
/// through their `Note` references instead).
fn block_to_pandoc(block: &Block, ctx: &Ctx) -> Vec<Value> {
    match &block.kind {
        BlockKind::Paragraph => vec![para_block(&block.spans, ctx)],
        BlockKind::Heading(level) => {
            // Explicit id so [toc] links (and any in-document
            // links to the slug) resolve in every writer: HTML
            // anchors, docx bookmarks, LaTeX labels.
            let id = ctx
                .heading_ids
                .get(&block.source_start)
                .cloned()
                .unwrap_or_default();
            vec![json!({
                "t": "Header",
                "c": [*level, [id, [], []], spans_to_inlines(&block.spans, ctx)]
            })]
        }
        BlockKind::BlockQuote => {
            let mut inner: Vec<Value> = block
                .children
                .iter()
                .flat_map(|c| block_to_pandoc(c, ctx))
                .collect();
            if inner.is_empty() {
                inner.push(para_block(&block.spans, ctx));
            }
            vec![json!({"t": "BlockQuote", "c": inner})]
        }
        BlockKind::List { ordered, start } => vec![list_to_pandoc(block, *ordered, *start, ctx)],
        BlockKind::DefinitionList => vec![definition_list_to_pandoc(block, ctx)],
        BlockKind::CodeBlock { lang } => {
            let code = crate::code_block_content(block);
            let classes = match lang {
                Some(l) => vec![l.clone()],
                None => Vec::new(),
            };
            vec![json!({
                "t": "CodeBlock",
                "c": [["", classes, []], code]
            })]
        }
        BlockKind::Table => vec![table_to_pandoc(block, ctx)],
        BlockKind::Hr => vec![json!({"t": "HorizontalRule"})],
        BlockKind::Yaml | BlockKind::FootnoteDef { .. } => Vec::new(),
        BlockKind::Toc => vec![toc_to_pandoc(ctx)],
        BlockKind::Html => {
            if matches!(ctx.writer, "" | "html" | "epub" | "epub3" | "mediawiki") {
                let raw = if ctx.sanitize_html {
                    crate::sanitize_raw_html(&block.source)
                } else {
                    block.source.clone()
                };
                vec![json!({"t": "RawBlock", "c": ["html", raw]})]
            } else if !block.children.is_empty() {
                // docx/odt/rtf/latex writers drop RawBlock html:
                // export the parsed safe-subset children instead, so
                // the text/images survive like Preview/PDF/HTML.
                block
                    .children
                    .iter()
                    .flat_map(|c| block_to_pandoc(c, ctx))
                    .collect()
            } else {
                Vec::new()
            }
        }
        BlockKind::Math { tex } => vec![json!({
            // Pandoc has no Math block: display math is a Para holding
            // one Math inline of type DisplayMath.
            "t": "Para",
            "c": [json!({
                "t": "Math",
                "c": [{"t": "DisplayMath"}, tex.clone()]
            })]
        })],
        BlockKind::Diagram { lang } => {
            // Export the rendered diagram as an embedded SVG image
            // (data: URI), not just its source. Unparseable diagrams
            // keep the fenced source as a code block.
            match crate::diagram::diagram_to_svg(lang, &crate::code_block_content(block)) {
                Some(svg) => {
                    let uri = format!(
                        "data:image/svg+xml;base64,{}",
                        base64_encode(svg.as_bytes())
                    );
                    let alt = format!("{} diagram", lang);
                    vec![json!({
                        "t": "Para",
                        "c": [json!({
                            "t": "Image",
                            "c": [attr(), plain_inlines(&alt), [uri, ""]]
                        })]
                    })]
                }
                None => {
                    let code = crate::code_block_content(block);
                    vec![json!({
                        "t": "CodeBlock",
                        "c": [["", vec![lang.clone()], []], code]
                    })]
                }
            }
        }
        BlockKind::Callout { kind, title, fold } => {
            let class = kind.label().to_lowercase();
            let _ = fold;
            let mut inner: Vec<Value> = block
                .children
                .iter()
                .flat_map(|c| block_to_pandoc(c, ctx))
                .collect();
            if inner.is_empty() {
                inner.push(para_block(&block.spans, ctx));
            }
            // A labelled first paragraph, like the app's callout
            // bar. Custom titles are inline Markdown.
            let title_spans = crate::parse_inline_fragment(
                title.as_deref().unwrap_or_else(|| kind.label()),
                &crate::Extensions {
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
            );
            inner.insert(
                0,
                json!({"t": "Para", "c": [json!({"t": "Strong", "c": spans_to_inlines(&title_spans, ctx)})]}),
            );
            vec![json!({
                "t": "Div",
                "c": [["", vec!["callout".to_string(), class], []], inner]
            })]
        }
    }
}

/// Definition list → Pandoc `DefinitionList`:
/// `[[term-inlines, [[definition-blocks], …]], …]`. Writers render
/// real `<dl>` / Word definition lists / LaTeX description lists.
fn definition_list_to_pandoc(block: &Block, ctx: &Ctx) -> Value {
    let items: Vec<Value> = block
        .items
        .iter()
        .map(|item| {
            let definitions: Vec<Value> = if item.children.is_empty() {
                vec![json!([json!({"t": "Plain", "c": []})])]
            } else {
                item.children
                    .iter()
                    .map(|child| {
                        // Tight definitions are Plain, matching what
                        // Pandoc's own readers emit.
                        if matches!(child.kind, BlockKind::Paragraph) {
                            json!([json!({
                                "t": "Plain",
                                "c": spans_to_inlines(&child.spans, ctx)
                            })])
                        } else {
                            json!(block_to_pandoc(child, ctx))
                        }
                    })
                    .collect()
            };
            json!([spans_to_inlines(&item.spans, ctx), definitions])
        })
        .collect();
    json!({"t": "DefinitionList", "c": items})
}

/// `[toc]` for docx: a real Word TOC field (`TOC \\o "1-3" \\h
/// \\z \\u`) whose cached result is the static entry list with
/// PAGEREF page-number fields, so Word can update it (right-click →
/// Update Field, or automatically on open when the app sets
/// `w:updateFields`) and page numbers are live even before that.
fn docx_toc_field(ctx: &Ctx) -> Value {
    let mut xml = String::from(
        "<w:p><w:pPr><w:pStyle w:val=\"TOCHeading\"/></w:pPr>         <w:r><w:t>Contents</w:t></w:r></w:p>",
    );
    xml.push_str(
        "<w:p><w:r><w:fldChar w:fldCharType=\"begin\"/></w:r>         <w:r><w:instrText xml:space=\"preserve\"> TOC \\o \"1-6\" \\h \\z \\u </w:instrText></w:r>         <w:r><w:fldChar w:fldCharType=\"separate\"/></w:r></w:p>",
    );
    for h in &ctx.parsed.headings {
        let id = ctx
            .heading_ids
            .get(&h.source_start)
            .cloned()
            .unwrap_or_else(|| heading_slug_with_style(&h.text, SlugStyle::Pandoc));
        let level = h.level.clamp(1, 3);
        xml.push_str(&format!(
            "<w:p><w:pPr><w:pStyle w:val=\"TOC{level}\"/>\
             <w:tabs><w:tab w:val=\"right\" w:leader=\"dot\" w:pos=\"9350\"/></w:tabs></w:pPr>\
             <w:hyperlink w:anchor=\"{id}\" w:history=\"1\">\
             <w:r><w:rPr><w:rStyle w:val=\"Hyperlink\"/></w:rPr>\
             <w:t xml:space=\"preserve\">{}</w:t></w:r>\
             <w:r><w:tab/></w:r>\
             <w:r><w:fldChar w:fldCharType=\"begin\"/></w:r>\
             <w:r><w:instrText xml:space=\"preserve\"> PAGEREF {id} \\h </w:instrText></w:r>\
             <w:r><w:fldChar w:fldCharType=\"separate\"/></w:r>\
             <w:r><w:t>1</w:t></w:r>\
             <w:r><w:fldChar w:fldCharType=\"end\"/></w:r>\
             </w:hyperlink></w:p>",
            escape_xml(&h.text),
            id = escape_xml(&id),
        ));
    }
    xml.push_str("<w:p><w:r><w:fldChar w:fldCharType=\"end\"/></w:r></w:p>");
    json!({"t": "RawBlock", "c": ["openxml", xml]})
}

/// `[toc]` for RTF: a real TOC field with the static entries as its
/// cached result (Word/LibreOffice update it like the docx field).
fn rtf_toc_field(ctx: &Ctx) -> Value {
    let mut rtf = String::from(
        "{\\field{\\*\\fldinst TOC \\o \"1-6\" \\h \\z \\u}{\\fldrslt ",
    );
    for h in &ctx.parsed.headings {
        let indent = (h.level.saturating_sub(1) as usize) * 360;
        rtf.push_str(&format!(
            "{{\\pard\\li{indent} {}\\par}}",
            escape_rtf(&h.text)
        ));
    }
    rtf.push_str("}}");
    json!({"t": "RawBlock", "c": ["rtf", rtf]})
}

/// `[toc]` → for docx/RTF a real TOC field, for LaTeX
/// `\\tableofcontents`, otherwise a Div of class "toc" holding a
/// nested BulletList of links to every heading (the same heading
/// index the app's TOC block renders), nested by heading level.
fn toc_to_pandoc(ctx: &Ctx) -> Value {
    match ctx.writer {
        "docx" => return docx_toc_field(ctx),
        "rtf" => return rtf_toc_field(ctx),
        "latex" => {
            return json!({
                "t": "RawBlock",
                "c": ["latex", "\\tableofcontents"]
            });
        }
        _ => {}
    }
    let headings = &ctx.parsed.headings;
    fn build(
        headings: &[crate::HeadingInfo],
        ctx: &Ctx,
        pos: &mut usize,
        min_level: u8,
    ) -> Value {
        let mut items: Vec<Value> = Vec::new();
        while *pos < headings.len() {
            let h = &headings[*pos];
            if h.level < min_level {
                break;
            }
            let level = h.level;
            let id = ctx
                .heading_ids
                .get(&h.source_start)
                .cloned()
                .unwrap_or_else(|| heading_slug_with_style(&h.text, SlugStyle::Pandoc));
            let link = json!({
                "t": "Link",
                "c": [attr(), plain_inlines(&h.text), [format!("#{id}"), ""]]
            });
            *pos += 1;
            let mut item = vec![json!({"t": "Plain", "c": [link]})];
            if *pos < headings.len() && headings[*pos].level > level {
                item.push(build(headings, ctx, pos, level + 1));
            }
            items.push(json!(item));
        }
        json!({"t": "BulletList", "c": items})
    }
    let mut pos = 0;
    let list = if headings.is_empty() {
        json!({"t": "BulletList", "c": []})
    } else {
        let min_level = headings.iter().map(|h| h.level).min().unwrap_or(1);
        build(headings, ctx, &mut pos, min_level)
    };
    json!({
        "t": "Div",
        "c": [["", ["toc"], []], [list]]
    })
}

// ---------------------------------------------------------------------------
// YAML front matter → Pandoc metadata
// ---------------------------------------------------------------------------
//
// A deliberately small YAML subset: `key: value` pairs whose values
// are scalars (quoted or plain, booleans typed, numbers kept as
// their literal text — exactly how Pandoc's own YAML reader maps
// them to MetaInlines), flow lists/maps (`[a, b]`, `{a: 1}`), block
// lists (`- item`, including `- key: value` map items), one-or-more
// levels of indented nested maps, and `|`/`>` block scalars.
// Anchors/aliases (incl. `<<` merge keys) and tags are supported;
// genuinely unparseable entries are skipped with a warning (which
// the app surfaces), the rest of the front matter still exports. `+++` (TOML-style)
// metadata blocks get the same treatment for `key = value` pairs
// and `[section]` tables.

/// One parsed YAML value.
#[derive(Debug, Clone, PartialEq)]
enum YamlVal {
    Scalar(String),
    Bool(bool),
    Null,
    List(Vec<YamlVal>),
    Map(Vec<(String, YamlVal)>),
}

/// Parse a YAML (or TOML `+++`) metadata block's source into
/// Pandoc metadata entries plus warnings for skipped entries.
/// `typora-*` keys are app-local and omitted.
pub fn yaml_metadata(source: &str) -> (Vec<(String, Value)>, Vec<String>) {
    let mut warnings = Vec::new();
    let first = source.lines().next().map(|l| l.trim()).unwrap_or("");
    let parsed = if first == "+++" {
        parse_toml_block(source, &mut warnings)
    } else {
        parse_yaml_block(source, &mut warnings)
    };
    let mut out = Vec::new();
    if let YamlVal::Map(entries) = parsed {
        for (key, value) in entries {
            if key.starts_with("typora-") {
                continue;
            }
            if let Some(meta) = yaml_to_meta(&value) {
                out.push((key, meta));
            }
        }
    }
    (out, warnings)
}

/// Map a YAML value onto Pandoc's Meta* shapes, mirroring what
/// `pandoc -f markdown -t json` produces for the same front matter:
/// strings and numbers are MetaInlines, booleans MetaBool.
fn yaml_to_meta(value: &YamlVal) -> Option<Value> {
    match value {
        YamlVal::Scalar(s) => Some(json!({"t": "MetaInlines", "c": plain_inlines(s)})),
        YamlVal::Bool(b) => Some(json!({"t": "MetaBool", "c": b})),
        YamlVal::Null => None,
        YamlVal::List(items) => Some(json!({
            "t": "MetaList",
            "c": items.iter().filter_map(yaml_to_meta).collect::<Vec<_>>()
        })),
        YamlVal::Map(entries) => {
            let mut map = serde_json::Map::new();
            for (k, v) in entries {
                if let Some(meta) = yaml_to_meta(v) {
                    map.insert(k.clone(), meta);
                }
            }
            Some(json!({"t": "MetaMap", "c": map}))
        }
    }
}

/// A significant source line: (indent in spaces, content).
type YLine = (usize, String);

fn yaml_lines(source: &str) -> Vec<YLine> {
    let mut out = Vec::new();
    for raw in source.lines() {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with("%YAML") || trimmed.starts_with("%TAG") {
            continue; // directives: nothing we need from them
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        out.push((indent, line[indent..].trim_end().to_string()));
    }
    out
}

/// Anchor registry for one front-matter block (`&name` → value),
/// with the expansion budget that keeps alias bombs ("billion
/// laughs": each level aliases the previous ten times) and deeply
/// nested block/flow values from hanging or overflowing the stack.
/// Every alias expansion and anchor registration is charged the
/// node cost of the value it clones *before* cloning; exceeding
/// the budget is an error the caller turns into a warning and a
/// skipped entry, never a hang.
struct YamlAnchors {
    map: HashMap<String, YamlVal>,
    budget: usize,
    block_depth: usize,
}

/// Total cloned nodes (plus scalar bytes/64) one front-matter
/// block may expand through anchors/aliases.
const YAML_EXPANSION_BUDGET: usize = 20_000;
/// Max nesting depth for block and flow YAML values.
const YAML_MAX_DEPTH: usize = 128;

impl YamlAnchors {
    fn new() -> Self {
        YamlAnchors { map: HashMap::new(), budget: YAML_EXPANSION_BUDGET, block_depth: 0 }
    }

    /// Node cost of `value`, capped at `cap + 1` (iterative, so
    /// measuring a deep value cannot overflow the stack either).
    fn cost(value: &YamlVal, cap: usize) -> usize {
        let mut total = 0usize;
        let mut stack: Vec<&YamlVal> = vec![value];
        while let Some(v) = stack.pop() {
            total += 1;
            if total > cap {
                return total;
            }
            match v {
                YamlVal::Scalar(text) => {
                    total += text.len() / 64;
                    if total > cap {
                        return total;
                    }
                }
                YamlVal::List(items) => stack.extend(items.iter()),
                YamlVal::Map(entries) => {
                    for (k, v) in entries {
                        total += k.len() / 64;
                        stack.push(v);
                    }
                }
                YamlVal::Bool(_) | YamlVal::Null => {}
            }
        }
        total
    }

    fn charge(&mut self, value: &YamlVal) -> bool {
        let cost = Self::cost(value, self.budget);
        if cost > self.budget {
            return false;
        }
        self.budget -= cost;
        true
    }

    /// Register `&name`; silently not registered when the clone
    /// would exceed the budget (a later alias then warns as
    /// unknown instead of expanding without bound). The value
    /// itself still exports.
    fn register(&mut self, name: String, value: &YamlVal) {
        if self.charge(value) {
            self.map.insert(name, value.clone());
        }
    }

    /// Expand `*name`, charging the clone against the budget
    /// before making it.
    fn expand(&mut self, name: &str) -> Result<YamlVal, String> {
        let Some(value) = self.map.get(name) else {
            return Err(format!("unknown alias '*{name}'"));
        };
        let cost = Self::cost(value, self.budget);
        if cost > self.budget {
            return Err(format!(
                "alias '*{name}' expansion exceeds the front-matter budget ({YAML_EXPANSION_BUDGET} nodes); skipped"
            ));
        }
        self.budget -= cost;
        Ok(self.map.get(name).expect("checked above").clone())
    }
}

/// Strip leading anchor (`&name`) / tag (`!!str`, `!custom`,
/// `!<verbatim>`) tokens from an inline value, in any order.
/// Returns (anchor, tag, rest). A token only counts when followed
/// by whitespace or end-of-value, so a plain scalar starting with
/// `&`/`!` glued to text (`&foo` as a word) stays a scalar unless
/// it is the whole value — matching YAML node-property rules.
fn strip_yaml_properties(text: &str) -> (Option<String>, Option<String>, &str) {
    let mut anchor = None;
    let mut tag = None;
    let mut rest = text.trim_start();
    loop {
        let Some(first) = rest.chars().next() else { break };
        if first != '&' && first != '!' {
            break;
        }
        // Verbatim tag `!<...>`.
        let token_end = if rest.starts_with("!<") {
            match rest.find('>') {
                Some(at) => at + 1,
                None => break,
            }
        } else {
            rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len())
        };
        let token = &rest[..token_end];
        if token.len() < 2 {
            break;
        }
        if first == '&' {
            anchor = Some(token[1..].to_string());
        } else {
            tag = Some(token.to_string());
        }
        rest = rest[token_end..].trim_start();
        if rest.is_empty() {
            break;
        }
    }
    (anchor, tag, rest)
}

/// Apply a YAML tag to a parsed value: core-schema tags coerce
/// (`!!str` forces a string, `!!bool`/`!!null` type the scalar);
/// unknown/custom tags are ignored (the value still exports,
/// which is what Pandoc does with `!custom` in metadata).
fn apply_yaml_tag(tag: Option<&str>, value: YamlVal) -> YamlVal {
    match tag {
        Some("!!str") => match value {
            YamlVal::Scalar(s) => YamlVal::Scalar(s),
            YamlVal::Bool(b) => YamlVal::Scalar(b.to_string()),
            YamlVal::Null => YamlVal::Scalar("null".to_string()),
            other => other,
        },
        Some("!!bool") => match &value {
            YamlVal::Scalar(s) => match s.as_str() {
                "true" | "True" | "TRUE" => YamlVal::Bool(true),
                "false" | "False" | "FALSE" => YamlVal::Bool(false),
                _ => value,
            },
            _ => value,
        },
        Some("!!null") => YamlVal::Null,
        _ => value,
    }
}

fn parse_yaml_block(source: &str, warnings: &mut Vec<String>) -> YamlVal {
    let lines = yaml_lines(source);
    if lines.is_empty() {
        return YamlVal::Map(Vec::new());
    }
    match parse_yaml_node(&lines, warnings, &mut YamlAnchors::new()) {
        Ok(v @ YamlVal::Map(_)) => v,
        Ok(_) => {
            warnings.push("front matter is not a mapping; skipped".to_string());
            YamlVal::Map(Vec::new())
        }
        Err(e) => {
            warnings.push(format!("front matter skipped: {e}"));
            YamlVal::Map(Vec::new())
        }
    }
}

/// Parse a block of lines (all belonging to one node) into a value:
/// a mapping, a block sequence, or a plain scalar.
fn parse_yaml_node(
    lines: &[YLine],
    warnings: &mut Vec<String>,
    anchors: &mut YamlAnchors,
) -> Result<YamlVal, String> {
    if anchors.block_depth >= YAML_MAX_DEPTH {
        return Err(format!(
            "front-matter nesting exceeds {YAML_MAX_DEPTH} levels; skipped"
        ));
    }
    anchors.block_depth += 1;
    let result = parse_yaml_node_inner(lines, warnings, anchors);
    anchors.block_depth -= 1;
    result
}

fn parse_yaml_node_inner(
    lines: &[YLine],
    warnings: &mut Vec<String>,
    anchors: &mut YamlAnchors,
) -> Result<YamlVal, String> {
    let Some((base_indent, first)) = lines.first() else {
        return Ok(YamlVal::Null);
    };
    let base = *base_indent;
    // Anchored/tagged block node: `- &a` / `key: &a` handled by the
    // callers; here a properties-only first line above a nested
    // map/list (list item `- &a` + indented entries).
    {
        let (anchor, tag, rest) = strip_yaml_properties(first);
        if (anchor.is_some() || tag.is_some()) && rest.is_empty() && lines.len() > 1 {
            let value = parse_yaml_node(&lines[1..], warnings, anchors)?;
            let value = apply_yaml_tag(tag.as_deref(), value);
            if let Some(name) = anchor {
                anchors.register(name, &value);
            }
            return Ok(value);
        }
    }
    if first == "-" || first.starts_with("- ") {
        return parse_yaml_list(lines, base, warnings, anchors);
    }
    if split_yaml_key(first).is_some() {
        return parse_yaml_map(lines, base, warnings, anchors);
    }
    // Plain multi-line scalar: join with spaces (YAML folding).
    let text = lines
        .iter()
        .map(|(_, l)| l.trim())
        .collect::<Vec<_>>()
        .join(" ");
    parse_yaml_scalar(&text, anchors)
}

fn parse_yaml_map(
    lines: &[YLine],
    base: usize,
    warnings: &mut Vec<String>,
    anchors: &mut YamlAnchors,
) -> Result<YamlVal, String> {
    let mut entries: Vec<(String, YamlVal)> = Vec::new();
    // `<<: *anchor` merge sources, applied after explicit keys
    // (explicit keys win regardless of order, per YAML merge spec).
    let mut merges: Vec<Vec<(String, YamlVal)>> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let (indent, content) = &lines[i];
        if *indent < base {
            break;
        }
        if *indent > base {
            // Stray indented line not consumed by a value: skip it
            // rather than failing the whole mapping.
            warnings.push(format!("skipped unexpected indented line: {content}"));
            i += 1;
            continue;
        }
        let Some((key, rest)) = split_yaml_key(content) else {
            warnings.push(format!("skipped unparseable front-matter line: {content}"));
            i += 1;
            continue;
        };
        // Gather this entry's continuation lines: anything more
        // indented, plus block-sequence items at the same indent
        // (`key:` followed by `- item` at column 0 is legal YAML).
        let mut j = i + 1;
        while j < lines.len()
            && (lines[j].0 > base
                || (rest.is_empty()
                    && lines[j].0 == base
                    && (lines[j].1 == "-" || lines[j].1.starts_with("- "))))
        {
            j += 1;
        }
        let children = &lines[i + 1..j];
        match yaml_entry_value(&rest, children, warnings, anchors) {
            Ok(value) => {
                if key == "<<" {
                    match value {
                        YamlVal::Map(map) => merges.push(map),
                        YamlVal::List(items) => {
                            for item in items {
                                if let YamlVal::Map(map) = item {
                                    merges.push(map);
                                } else {
                                    warnings.push(
                                        "skipped non-mapping merge source in front matter"
                                            .to_string(),
                                    );
                                }
                            }
                        }
                        _ => warnings.push(
                            "skipped non-mapping merge value in front matter".to_string(),
                        ),
                    }
                } else if let Some(slot) = entries.iter_mut().find(|(k, _)| *k == key) {
                    // Later duplicates win, keeping first position.
                    slot.1 = value;
                } else {
                    entries.push((key, value));
                }
            }
            Err(e) => warnings.push(format!("skipped front-matter key '{key}': {e}")),
        }
        i = j;
    }
    // Earlier merge sources win over later ones; explicit keys win
    // over all merges.
    for map in merges {
        for (key, value) in map {
            if !entries.iter().any(|(k, _)| *k == key) {
                entries.push((key, value));
            }
        }
    }
    Ok(YamlVal::Map(entries))
}

/// The value of one `key: rest` entry, with its indented children.
fn yaml_entry_value(
    rest: &str,
    children: &[YLine],
    warnings: &mut Vec<String>,
    anchors: &mut YamlAnchors,
) -> Result<YamlVal, String> {
    let rest = rest.trim();
    if rest.is_empty() {
        if children.is_empty() {
            return Ok(YamlVal::Null);
        }
        return parse_yaml_node(children, warnings, anchors);
    }
    // Anchored/tagged block value: `key: &a` (or `key: !!map`)
    // with the mapping/sequence indented below.
    {
        let (anchor, tag, tail) = strip_yaml_properties(rest);
        if (anchor.is_some() || tag.is_some()) && tail.is_empty() && !children.is_empty() {
            let value = parse_yaml_node(children, warnings, anchors)?;
            let value = apply_yaml_tag(tag.as_deref(), value);
            if let Some(name) = anchor {
                anchors.register(name, &value);
            }
            return Ok(value);
        }
    }
    if rest == "|" || rest == ">" || rest == "|-" || rest == ">-" || rest == "|+" || rest == ">+" {
        // Block scalar: children are the literal lines (their
        // relative indentation beyond the first line is kept
        // approximately — metadata prose does not need more).
        let base = children.first().map(|(i, _)| *i).unwrap_or(0);
        let parts: Vec<String> = children
            .iter()
            .map(|(indent, l)| format!("{}{}", " ".repeat(indent.saturating_sub(base)), l))
            .collect();
        let joined = if rest.starts_with('>') {
            parts.join(" ")
        } else {
            parts.join("\n")
        };
        return Ok(YamlVal::Scalar(joined.trim().to_string()));
    }
    // Flow collections may span the children lines.
    let mut text = rest.to_string();
    if (text.starts_with('[') || text.starts_with('{')) && !flow_balanced(&text) {
        for (_, l) in children {
            text.push(' ');
            text.push_str(l.trim());
            if flow_balanced(&text) {
                break;
            }
        }
    }
    parse_yaml_scalar(&text, anchors)
}

fn parse_yaml_list(
    lines: &[YLine],
    base: usize,
    warnings: &mut Vec<String>,
    anchors: &mut YamlAnchors,
) -> Result<YamlVal, String> {
    let mut items = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let (indent, content) = &lines[i];
        if *indent != base || !(content == "-" || content.starts_with("- ")) {
            break;
        }
        // Item lines: the text after "- " (virtual indent base+2)
        // plus following lines indented past the dash.
        let mut item_lines: Vec<YLine> = Vec::new();
        let after = content[1..].trim_start().to_string();
        if !after.is_empty() {
            item_lines.push((base + 2, after));
        }
        let mut j = i + 1;
        while j < lines.len() && lines[j].0 > base {
            item_lines.push(lines[j].clone());
            j += 1;
        }
        if item_lines.is_empty() {
            items.push(YamlVal::Null);
        } else {
            match parse_yaml_node(&item_lines, warnings, anchors) {
                Ok(v) => items.push(v),
                Err(e) => warnings.push(format!("skipped front-matter list item: {e}")),
            }
        }
        i = j;
    }
    Ok(YamlVal::List(items))
}

/// Split `key: rest` (or `key:`) — the colon must be followed by a
/// space or end-of-line, so URLs and times in plain scalars are not
/// mistaken for keys. Keys may be quoted.
fn split_yaml_key(content: &str) -> Option<(String, String)> {
    let bytes = content.as_bytes();
    // Quoted key.
    if content.starts_with('"') || content.starts_with('\'') {
        let quote = bytes[0];
        let mut i = 1;
        while i < bytes.len() {
            if bytes[i] == quote {
                let after = content[i + 1..].trim_start();
                if let Some(rest) = after.strip_prefix(':') {
                    if rest.is_empty() || rest.starts_with(' ') {
                        let key = unquote_yaml(&content[..=i])?;
                        return Some((key, rest.trim().to_string()));
                    }
                }
                return None;
            }
            i += 1;
        }
        return None;
    }
    for i in 0..bytes.len() {
        if bytes[i] == b':' && (i + 1 == bytes.len() || bytes[i + 1] == b' ') {
            let key = content[..i].trim();
            // A key is a short plain token (letters/digits/-/_/. and
            // internal spaces for things like "dc.title"); reject
            // flow/anchor starts and over-long prose.
            if key.is_empty()
                || key.len() > 64
                || key.starts_with(['[', '{', '-', '&', '*', '!', '|', '>', '#'])
            {
                return None;
            }
            return Some((key.to_string(), content[i + 1..].trim().to_string()));
        }
    }
    None
}

/// Parse an inline YAML value: quoted scalar, flow list/map, plain
/// scalar (bool/null typed, comments stripped), with anchor
/// (`&name value`, registered for later aliases), alias (`*name`,
/// resolved from the registry) and tag (`!!str value`, coerced;
/// custom tags ignored) support.
fn parse_yaml_scalar(text: &str, anchors: &mut YamlAnchors) -> Result<YamlVal, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(YamlVal::Null);
    }
    let (anchor, tag, rest) = strip_yaml_properties(text);
    if anchor.is_some() || tag.is_some() {
        if rest.is_empty() {
            return Err("anchor/tag without a value".to_string());
        }
        let value = parse_yaml_scalar(rest, anchors)?;
        let value = apply_yaml_tag(tag.as_deref(), value);
        if let Some(name) = anchor {
            anchors.register(name, &value);
        }
        return Ok(value);
    }
    if let Some(name) = text.strip_prefix('*') {
        let name = strip_yaml_comment(name).trim();
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(format!("bad alias: {text}"));
        }
        return anchors.expand(name);
    }
    match text.as_bytes()[0] {
        b'[' | b'{' => {
            let mut pos = 0;
            let value = parse_flow(text, &mut pos, anchors, 0)?;
            let rest = strip_yaml_comment(text[pos..].trim());
            if !rest.is_empty() {
                return Err(format!("trailing characters after flow value: {rest}"));
            }
            return Ok(value);
        }
        b'"' | b'\'' => {
            if let Some(s) = unquote_yaml(text) {
                return Ok(YamlVal::Scalar(s));
            }
            return Err("unterminated quoted scalar".to_string());
        }
        _ => {}
    }
    let plain = strip_yaml_comment(text).trim();
    Ok(match plain {
        "true" | "True" | "TRUE" => YamlVal::Bool(true),
        "false" | "False" | "FALSE" => YamlVal::Bool(false),
        "null" | "Null" | "NULL" | "~" => YamlVal::Null,
        _ => YamlVal::Scalar(plain.to_string()),
    })
}

fn strip_yaml_comment(text: &str) -> &str {
    // A comment starts at " #" outside quotes (plain scalars only
    // reach here; flow parsing handles its own).
    let bytes = text.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    for i in 0..bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single && !in_double && i > 0 && bytes[i - 1] == b' ' => {
                return text[..i].trim_end();
            }
            _ => {}
        }
    }
    text
}

fn unquote_yaml(text: &str) -> Option<String> {
    let text = text.trim();
    if text.len() >= 2 && text.starts_with('"') && text.ends_with('"') {
        let inner = &text[1..text.len() - 1];
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(other) => out.push(other),
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        Some(out)
    } else if text.len() >= 2 && text.starts_with('\'') && text.ends_with('\'') {
        Some(text[1..text.len() - 1].replace("''", "'"))
    } else {
        None
    }
}

fn flow_balanced(text: &str) -> bool {
    let mut depth = 0i32;
    let mut in_single = false;
    let mut in_double = false;
    for ch in text.chars() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '[' | '{' if !in_single && !in_double => depth += 1,
            ']' | '}' if !in_single && !in_double => depth -= 1,
            _ => {}
        }
    }
    depth <= 0
}

/// Recursive-descent flow value parser (`[a, b]`, `{k: v}`, quoted
/// and plain scalars). `pos` is a byte offset into `text`.
fn parse_flow(
    text: &str,
    pos: &mut usize,
    anchors: &mut YamlAnchors,
    depth: usize,
) -> Result<YamlVal, String> {
    if depth > YAML_MAX_DEPTH {
        return Err(format!(
            "front-matter flow nesting exceeds {YAML_MAX_DEPTH} levels; skipped"
        ));
    }
    skip_flow_ws(text, pos);
    // Anchor/tag prefix inside flow collections: `[&a 1, *a]`,
    // `{k: !!str 5}`.
    {
        let rest = &text[*pos..];
        if rest.starts_with('&') || rest.starts_with('!') {
            let (anchor, tag, tail) = strip_yaml_properties(rest);
            if (anchor.is_some() || tag.is_some()) && !tail.is_empty() {
                *pos = text.len() - tail.len();
                let value = parse_flow(text, pos, anchors, depth + 1)?;
                let value = apply_yaml_tag(tag.as_deref(), value);
                if let Some(name) = anchor {
                    anchors.register(name, &value);
                }
                return Ok(value);
            }
        }
        if rest.starts_with('*') {
            let name_end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, ',' | ']' | '}' | ':'))
                .unwrap_or(rest.len());
            let name = &rest[1..name_end];
            if !name.is_empty() {
                *pos += name_end;
                return anchors.expand(name);
            }
        }
    }
    let bytes = text.as_bytes();
    let Some(&b) = bytes.get(*pos) else {
        return Err("unexpected end of flow value".to_string());
    };
    match b {
        b'[' => {
            *pos += 1;
            let mut items = Vec::new();
            loop {
                skip_flow_ws(text, pos);
                match bytes.get(*pos) {
                    Some(b']') => {
                        *pos += 1;
                        return Ok(YamlVal::List(items));
                    }
                    Some(b',') => *pos += 1,
                    Some(_) => items.push(parse_flow(text, pos, anchors, depth + 1)?),
                    None => return Err("unterminated flow list".to_string()),
                }
            }
        }
        b'{' => {
            *pos += 1;
            let mut entries = Vec::new();
            loop {
                skip_flow_ws(text, pos);
                match bytes.get(*pos) {
                    Some(b'}') => {
                        *pos += 1;
                        return Ok(YamlVal::Map(entries));
                    }
                    Some(b',') => *pos += 1,
                    Some(_) => {
                        // Key: quoted or plain up to ':'.
                        let key = match parse_flow(text, pos, anchors, depth + 1)? {
                            YamlVal::Scalar(s) => s,
                            _ => return Err("flow map key is not a scalar".to_string()),
                        };
                        skip_flow_ws(text, pos);
                        if bytes.get(*pos) != Some(&b':') {
                            return Err("flow map entry without ':'".to_string());
                        }
                        *pos += 1;
                        let value = parse_flow(text, pos, anchors, depth + 1)?;
                        entries.push((key, value));
                    }
                    None => return Err("unterminated flow map".to_string()),
                }
            }
        }
        b'"' | b'\'' => {
            let quote = b;
            let start = *pos;
            *pos += 1;
            while *pos < bytes.len() {
                if bytes[*pos] == quote {
                    // '' is an escaped quote in single-quoted YAML.
                    if quote == b'\'' && bytes.get(*pos + 1) == Some(&b'\'') {
                        *pos += 2;
                        continue;
                    }
                    if quote == b'"' && *pos > start && bytes[*pos - 1] == b'\\' {
                        *pos += 1;
                        continue;
                    }
                    *pos += 1;
                    let s = unquote_yaml(&text[start..*pos])
                        .ok_or("bad quoted scalar in flow value")?;
                    return Ok(YamlVal::Scalar(s));
                }
                *pos += 1;
            }
            Err("unterminated quoted scalar in flow value".to_string())
        }
        _ => {
            // Plain scalar: up to ',', ']', '}' or (in a map) ':'
            // followed by space/comma/brace.
            let start = *pos;
            while *pos < bytes.len() {
                let c = bytes[*pos];
                if c == b',' || c == b']' || c == b'}' {
                    break;
                }
                if c == b':'
                    && matches!(bytes.get(*pos + 1), Some(b' ') | Some(b',') | Some(b'}'))
                {
                    break;
                }
                *pos += 1;
            }
            let plain = text[start..*pos].trim();
            if plain.is_empty() {
                return Err("empty flow value".to_string());
            }
            parse_yaml_scalar(plain, anchors)
        }
    }
}

fn skip_flow_ws(text: &str, pos: &mut usize) {
    let bytes = text.as_bytes();
    while *pos < bytes.len() && (bytes[*pos] == b' ' || bytes[*pos] == b'\t') {
        *pos += 1;
    }
}

/// TOML-style (`+++`) metadata: `key = value` pairs and one level
/// of `[section]` tables; values reuse the YAML scalar/flow parser
/// (TOML strings/arrays/booleans/numbers overlap enough for meta).
fn parse_toml_block(source: &str, warnings: &mut Vec<String>) -> YamlVal {
    let mut entries: Vec<(String, YamlVal)> = Vec::new();
    let mut section: Option<String> = None;
    for raw in source.lines() {
        let line = raw.trim();
        if line.is_empty() || line == "+++" || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') && !line.contains('=') {
            section = Some(line[1..line.len() - 1].trim().to_string());
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            warnings.push(format!("skipped unparseable TOML line: {line}"));
            continue;
        };
        let key = key.trim().trim_matches('"').trim_matches('\'').to_string();
        match parse_yaml_scalar(value.trim(), &mut YamlAnchors::new()) {
            Ok(v) => match &section {
                None => entries.push((key, v)),
                Some(sec) => {
                    if let Some((_, YamlVal::Map(inner))) =
                        entries.iter_mut().find(|(k, _)| k == sec)
                    {
                        inner.push((key, v));
                    } else {
                        entries.push((sec.clone(), YamlVal::Map(vec![(key, v)])));
                    }
                }
            },
            Err(e) => warnings.push(format!("skipped TOML key '{key}': {e}")),
        }
    }
    YamlVal::Map(entries)
}

/// Standard base64 (with padding), for `data:` image URIs.
fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0] as u32,
            *chunk.get(1).unwrap_or(&0) as u32,
            *chunk.get(2).unwrap_or(&0) as u32,
        ];
        let n = (b[0] << 16) | (b[1] << 8) | b[2];
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn list_to_pandoc(block: &Block, ordered: bool, start: u64, ctx: &Ctx) -> Value {
    let mut items: Vec<Value> = Vec::new();
    for item in &block.items {
        let mut item_blocks: Vec<Value> = Vec::new();
        // Tight-list items are `Plain` in Pandoc's AST (what its own
        // readers emit); `Para` would make every list loose.
        let mut inlines: Vec<Value> = Vec::new();
        if let Some(checked) = item.checked {
            // Pandoc's canonical task-list form: Str "☐"/"☒" + Space.
            // Writers recognise it (HTML emits real checkboxes).
            inlines.push(str_inline(if checked { "☒" } else { "☐" }));
            inlines.push(space_inline());
        }
        inlines.extend(spans_to_inlines(&item.spans, ctx));
        if !inlines.is_empty() || item.children.is_empty() {
            // Loose lists keep `Para` item paragraphs (what
            // Pandoc's own readers emit); tight lists are `Plain`.
            let t = if block.loose { "Para" } else { "Plain" };
            item_blocks.push(json!({"t": t, "c": inlines}));
        }
        for child in &item.children {
            item_blocks.extend(block_to_pandoc(child, ctx));
        }
        items.push(json!(item_blocks));
    }
    if ordered {
        // ListAttributes is a triple (start, style, delim) in the
        // Pandoc AST; omitting the delim makes every writer reject
        // the JSON. The delim follows the source marker (`1.` vs
        // `1)`), exactly what Pandoc's own readers emit.
        json!({
            "t": "OrderedList",
            "c": [[start, {"t": "Decimal"}, {"t": ordered_delim(&block.source)}], items]
        })
    } else {
        json!({"t": "BulletList", "c": items})
    }
}

/// The ordered-list delimiter written in the block's source: the
/// first marker line decides (`3)` → OneParen, `3.` → Period).
/// Anything unrecognised (synthetic blocks, roman/letter markers
/// our parser does not produce) falls back to Period.
fn ordered_delim(source: &str) -> &'static str {
    for line in source.lines() {
        let line = line.trim_start();
        // Optional blockquote markers before the list marker.
        let line = line.trim_start_matches('>').trim_start();
        let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits == 0 {
            continue;
        }
        return match line[digits..].chars().next() {
            Some(')') => "OneParen",
            _ => "Period",
        };
    }
    "Period"
}

fn pandoc_align(align: Align) -> Value {
    match align {
        Align::Left => json!({"t": "AlignLeft"}),
        Align::Center => json!({"t": "AlignCenter"}),
        Align::Right => json!({"t": "AlignRight"}),
    }
}

/// One table cell: [attr, alignment, row_span, col_span, blocks].
/// Cell content is a `Plain` block, matching what Pandoc itself
/// writes for table cells.
fn cell_to_pandoc(
    cell: &[InlineSpan],
    align: Align,
    ctx: &Ctx,
) -> Value {
    json!([
        attr(),
        pandoc_align(align),
        1,
        1,
        [json!({"t": "Plain", "c": spans_to_inlines(cell, ctx)})]
    ])
}

/// One table row: [attr, [cells]].
fn row_to_pandoc(
    row: &[Vec<InlineSpan>],
    aligns: &[Align],
    ctx: &Ctx,
) -> Value {
    let cells: Vec<Value> = row
        .iter()
        .enumerate()
        .map(|(ci, cell)| {
            let a = aligns.get(ci).copied().unwrap_or(Align::Left);
            cell_to_pandoc(cell, a, ctx)
        })
        .collect();
    json!([attr(), cells])
}

fn table_to_pandoc(block: &Block, ctx: &Ctx) -> Value {
    let ncols = block.rows.first().map(|r| r.len()).unwrap_or(0);
    let colspecs: Vec<Value> = (0..ncols)
        .map(|ci| {
            let a = block.aligns.get(ci).copied().unwrap_or(Align::Left);
            json!([pandoc_align(a), {"t": "ColWidthDefault"}])
        })
        .collect();
    let head_rows: Vec<Value> = block
        .rows
        .first()
        .map(|row| vec![row_to_pandoc(row, &block.aligns, ctx)])
        .unwrap_or_default();
    let body_rows: Vec<Value> = block
        .rows
        .iter()
        .skip(1)
        .map(|row| row_to_pandoc(row, &block.aligns, ctx))
        .collect();
    // Pandoc 3 table shape (verified against `pandoc -t json` 3.1.3):
    // single-constructor types are bare arrays, not {"t","c"} objects:
    // TableHead = [attr, [rows]], TableBody = [attr, row_head_cols,
    // rows_head, rows_body], TableFoot = [attr, [rows]].
    json!({
        "t": "Table",
        "c": [
            attr(),
            [null, []],
            colspecs,
            [attr(), head_rows],
            [[attr(), 0, [], body_rows]],
            [attr(), []]
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Extensions;

    fn parse(text: &str) -> ParsedDoc {
        crate::parse(text, &Extensions::default())
    }

    #[test]
    fn plain_inlines_run_based_splitting() {
        let v = plain_inlines("中文 word\ttwo\nthree  four\r\nfive");
        let kinds: Vec<&str> = v.iter().map(|i| i["t"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            ["Str", "Space", "Str", "Space", "Str", "SoftBreak", "Str",
             "Space", "Space", "Str", "SoftBreak", "Str"]
        );
        assert_eq!(v[0]["c"], "中文");
        // \r stays inside the Str, as before.
        assert_eq!(v[9]["c"], "four\r");
        assert!(plain_inlines("").is_empty());
        assert_eq!(plain_inlines("  ").len(), 2);
    }

    #[test]
    fn heading_and_paragraph_to_json() {
        let doc = parse("# Title\n\nHello **world**.\n");
        let j = to_pandoc_json(&doc, "T");
        let blocks = j["blocks"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["t"], "Header");
        assert_eq!(blocks[0]["c"][0], 1);
        assert_eq!(blocks[1]["t"], "Para");
        // The bold word is a Strong inline.
        let inlines = blocks[1]["c"].as_array().unwrap();
        assert!(inlines.iter().any(|i| i["t"] == "Strong"));
        assert_eq!(j["pandoc-api-version"], json!([1, 23, 1]));
        assert_eq!(j["meta"]["title"]["t"], "MetaInlines");
    }

    #[test]
    fn table_to_pandoc_json() {
        let doc = parse("| A | B |\n| --- | ---: |\n| 1 | 2 |\n| 3 | 4 |\n");
        let j = to_pandoc_json(&doc, "");
        let blocks = j["blocks"].as_array().unwrap();
        assert_eq!(blocks.len(), 1);
        let table = &blocks[0];
        assert_eq!(table["t"], "Table");
        let colspecs = table["c"][2].as_array().unwrap();
        assert_eq!(colspecs.len(), 2);
        assert_eq!(colspecs[1][0]["t"], "AlignRight");
        // TableHead = [attr, [rows]] (bare array, Pandoc 3 shape).
        let head = &table["c"][3];
        let head_rows = head[1].as_array().unwrap();
        assert_eq!(head_rows.len(), 1);
        // TableBody = [attr, 0, [], [rows]] (bare array).
        let bodies = table["c"][4].as_array().unwrap();
        let body_rows = bodies[0][3].as_array().unwrap();
        assert_eq!(body_rows.len(), 2);
        // First body cell is "1" (Plain block inlines).
        let cell = &body_rows[0][1][0];
        assert_eq!(cell[4][0]["t"], "Plain");
        assert_eq!(cell[4][0]["c"][0]["c"], "1");
    }

    #[test]
    fn task_list_uses_pandoc_canonical_form() {
        // Exactly what `pandoc -f gfm -t json` emits for a task list,
        // so writers render real checkboxes (HTML) / ☐☒ (docx).
        let doc = parse("- [ ] todo\n- [x] done\n");
        let j = to_pandoc_json(&doc, "");
        let items = j["blocks"][0]["c"].as_array().unwrap();
        assert_eq!(items[0][0]["t"], "Plain");
        assert_eq!(items[0][0]["c"][0], json!({"t": "Str", "c": "☐"}));
        assert_eq!(items[0][0]["c"][1], json!({"t": "Space"}));
        assert_eq!(items[1][0]["c"][0], json!({"t": "Str", "c": "☒"}));
    }

    #[test]
    fn diagram_exports_as_svg_image() {
        let mut ext = Extensions::default();
        ext.diagrams = true;
        let doc = crate::parse(
            "```mermaid\ngraph TD\nA[Start] --> B[End]\n```\n",
            &ext,
        );
        let j = to_pandoc_json(&doc, "");
        let s = j.to_string();
        assert!(s.contains("\"Image\""), "{s}");
        assert!(s.contains("data:image/svg+xml;base64,"), "{s}");
        assert!(!s.contains("CodeBlock"), "not a code block: {s}");
    }

    #[test]
    fn underline_exports_as_underline_node() {
        let doc = parse("a <u>under</u> b\n");
        let j = to_pandoc_json(&doc, "");
        assert!(j.to_string().contains("\"Underline\""));
    }

    #[test]
    fn math_and_code_and_quote() {
        let mut ext = Extensions::default();
        ext.inline_math = true;
        let doc = crate::parse("$$E=mc^2$$\n\n```rust\nlet x = 1;\n```\n\n> quoted\n", &ext);
        let j = to_pandoc_json(&doc, "");
        let s = j.to_string();
        assert!(s.contains("DisplayMath"));
        assert!(s.contains("E=mc^2"));
        assert!(s.contains("\"CodeBlock\""));
        assert!(s.contains("\"BlockQuote\""));
    }

    #[test]
    fn footnote_reference_becomes_note() {
        let doc = parse("Text[^1].\n\n[^1]: the note\n");
        let j = to_pandoc_json(&doc, "");
        let s = j.to_string();
        assert!(s.contains("\"Note\""));
        // "the note" is two Str tokens with a Space between in JSON.
        assert!(s.contains("\"the\""));
        assert!(s.contains("\"note\""));
    }



    #[test]
    fn highlight_span_has_mark_class_and_style() {
        let mut ext = Extensions::default();
        ext.highlight = true;
        let doc = crate::parse("a ==hot== b\n", &ext);
        let j = to_pandoc_json(&doc, "");
        let s = j.to_string();
        assert!(s.contains("\"mark\""), "{s}");
        assert!(s.contains("background-color: #ffff00;"), "{s}");
        // docx target: raw OpenXML highlight run instead.
        let j = to_pandoc_json_for(&doc, "", "docx");
        let s = j.to_string();
        assert!(s.contains("RawInline"), "{s}");
        assert!(s.contains("w:highlight"), "{s}");
        assert!(s.contains("hot"), "{s}");
        assert!(!s.contains("\"mark\""), "{s}");
    }

    #[test]
    fn yaml_front_matter_becomes_metadata() {
        let doc = parse(
            "---\ntitle: My Doc\nauthor:\n  - Alice\n  - Bob\ndate: 2026-12-11\ntags: [rust, editor]\ndraft: true\ncount: 42\nnested:\n  a: 1\n  b: x\ntypora-root-url: ./img\n---\n\n# Hi\n",
        );
        // YAML title wins over the caller-supplied one.
        let j = to_pandoc_json(&doc, "Filename");
        let meta = &j["meta"];
        assert_eq!(meta["title"]["t"], "MetaInlines");
        assert_eq!(meta["title"]["c"][0]["c"], "My");
        assert_eq!(meta["author"]["t"], "MetaList");
        assert_eq!(meta["author"]["c"].as_array().unwrap().len(), 2);
        assert_eq!(meta["date"]["c"][0]["c"], "2026-12-11");
        assert_eq!(meta["tags"]["t"], "MetaList");
        assert_eq!(meta["draft"], json!({"t": "MetaBool", "c": true}));
        // Numbers map to MetaInlines of the literal, like Pandoc.
        assert_eq!(meta["count"]["c"][0]["c"], "42");
        assert_eq!(meta["nested"]["t"], "MetaMap");
        assert_eq!(meta["nested"]["c"]["a"]["c"][0]["c"], "1");
        // Typora-local keys are not exported.
        assert!(meta.get("typora-root-url").is_none());
        // The Yaml block itself produces no body block.
        assert_eq!(j["blocks"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn yaml_bad_entries_are_skipped_not_fatal() {
        let (entries, warnings) = yaml_metadata(
            "---\ntitle: Ok\nanchored: &a value\nalias: *a\nbroken: [unclosed\nquoted: \"a: b\"\nempty:\nlist:\n- name: first\n  role: dev\n- plain\n---\n",
        );
        let keys: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
        assert!(keys.contains(&"title"), "{keys:?}");
        assert!(keys.contains(&"quoted"), "{keys:?}");
        // Anchors/aliases resolve now (v13) instead of being dropped.
        assert!(keys.contains(&"anchored"), "{keys:?}");
        assert!(keys.contains(&"alias"), "{keys:?}");
        assert!(!keys.contains(&"broken"), "{keys:?}");
        assert!(!warnings.is_empty());
        let list = &entries.iter().find(|(k, _)| k == "list").unwrap().1;
        assert_eq!(list["c"][0]["t"], "MetaMap");
        assert_eq!(list["c"][0]["c"]["name"]["c"][0]["c"], "first");
        assert_eq!(list["c"][1]["c"][0]["c"], "plain");
    }

    #[test]
    fn toc_links_to_heading_ids_nested() {
        let doc = parse("[toc]\n\n# Alpha One\n\n## Beta\n\n# Alpha One\n\ntext\n");
        let j = to_pandoc_json(&doc, "");
        let blocks = j["blocks"].as_array().unwrap();
        // Div.toc with nested BulletList.
        assert_eq!(blocks[0]["t"], "Div");
        assert_eq!(blocks[0]["c"][0][1][0], "toc");
        let items = blocks[0]["c"][1][0]["c"].as_array().unwrap();
        assert_eq!(items.len(), 2, "two top-level entries: {items:?}");
        // First entry links to #alpha-one and nests Beta.
        let first = &items[0];
        assert_eq!(first[0]["c"][0]["t"], "Link");
        assert_eq!(first[0]["c"][0]["c"][2][0], "#alpha-one");
        assert_eq!(first[1]["t"], "BulletList");
        assert_eq!(first[1]["c"][0][0]["c"][0]["c"][2][0], "#beta");
        // Duplicate heading gets -1, and its TOC link matches.
        assert_eq!(items[1][0]["c"][0]["c"][2][0], "#alpha-one-1");
        // Headings carry the explicit ids.
        assert_eq!(blocks[1]["c"][1][0], "alpha-one");
        assert_eq!(blocks[2]["c"][1][0], "beta");
        assert_eq!(blocks[3]["c"][1][0], "alpha-one-1");
    }

    #[test]
    fn ordered_list_attributes_are_a_triple_with_delim() {
        // Regression (v11 P0): OrderedList c[0] used to be
        // [start, DefaultStyle] with no delim, and every Pandoc
        // writer rejected the JSON. The delim follows the source
        // marker, the start number is preserved, and nested ordered
        // lists carry their own triple.
        let doc = parse("3. three\n4. four\n\n5) five\n6) six\n");
        let j = to_pandoc_json(&doc, "");
        let blocks = j["blocks"].as_array().unwrap();
        assert_eq!(blocks.len(), 2, "{j}");
        assert_eq!(
            blocks[0]["c"][0],
            json!([3, {"t": "Decimal"}, {"t": "Period"}])
        );
        assert_eq!(blocks[0]["c"][1].as_array().unwrap().len(), 2);
        assert_eq!(
            blocks[1]["c"][0],
            json!([5, {"t": "Decimal"}, {"t": "OneParen"}])
        );

        // Nested ordered list inside an ordered item, next to a
        // task list: each list keeps its own start/delim and the
        // task list stays a BulletList with ☐/☒.
        let doc = parse("1. one\n   1) seven\n   2) eight\n2. two\n\n- [ ] task\n- [x] done\n");
        let j = to_pandoc_json(&doc, "");
        let s = j.to_string();
        assert!(
            s.contains(r#"[1,{"t":"Decimal"},{"t":"Period"}]"#),
            "outer triple: {s}"
        );
        assert!(
            s.contains(r#"[1,{"t":"Decimal"},{"t":"OneParen"}]"#),
            "nested triple: {s}"
        );
        assert!(s.contains("☐") && s.contains("☒"), "task list: {s}");
        // Every OrderedList node in the tree has a 3-element
        // attributes array (the shape Pandoc's JSON reader demands).
        fn check(v: &Value) {
            match v {
                Value::Object(map) => {
                    if map.get("t").and_then(|t| t.as_str()) == Some("OrderedList") {
                        let attrs = map["c"][0].as_array().expect("attrs array");
                        assert_eq!(attrs.len(), 3, "ListAttributes triple: {v}");
                    }
                    map.values().for_each(check);
                }
                Value::Array(items) => items.iter().for_each(check),
                _ => {}
            }
        }
        check(&j);
    }

    #[test]
    fn image_width_attribute_exports() {
        let doc = parse("![alt](pic.png){width=192}\n\n![plain](other.png)\n");
        let j = to_pandoc_json(&doc, "");
        let s = j.to_string();
        assert!(s.contains(r#"["width","192px"]"#), "{s}");
        // No width written -> empty attribute triple, unchanged.
        assert_eq!(j["blocks"][1]["c"][0]["c"][0], json!(["", [], []]));
    }

    #[test]
    fn image_pct_size_title_and_link_export() {
        let doc = parse("![a](x.png \"T\"){width=50%} ![b](y.png){width=300 height=200} [![r](red.png)](https://example.com)\n");
        let s = to_pandoc_json(&doc, "").to_string();
        assert!(s.contains(r#"["width","50%"]"#), "{s}");
        assert!(s.contains(r#"["width","300px"]"#), "{s}");
        assert!(s.contains(r#"["height","200px"]"#), "{s}");
        assert!(s.contains(r#"["x.png","T"]"#), "{s}");
        assert!(s.contains(r#""t":"Link""#), "{s}");
        assert!(s.contains("https://example.com"), "{s}");
        assert!(!s.contains("{width"), "{s}");
    }

    #[test]
    fn roundtrip_through_pandoc_json_is_valid() {
        // The JSON must parse as a Pandoc document: top-level keys and
        // block/inline shapes only. (Full pandoc invocation is tested
        // in the app crate, where the binary is available.)
        let doc = parse("# H\n\n- a\n- b\n\n| x |\n| --- |\n| y |\n");
        let j = to_pandoc_json(&doc, "Doc");
        assert!(j["pandoc-api-version"].is_array());
        assert!(j["meta"].is_object());
        assert!(j["blocks"].is_array());
    }
}

#[cfg(test)]
mod v13f_tests {
    use super::*;
    use crate::Extensions;

    fn parse(text: &str) -> ParsedDoc {
        crate::parse(text, &Extensions::default())
    }

    #[test]
    fn yaml_anchors_aliases_tags_and_merge() {
        let (entries, warnings) = yaml_metadata(
            "---\ntitle: &t My Title\nsubtitle: *t\ncount: !!str 42\nflag: !!bool yes\ndraft: !custom true\ndefaults: &def\n  lang: zh\n  toc: true\npage:\n  <<: *def\n  toc: false\n  author: Alice\nlist: [&a one, *a, !!str 7]\nunknown: *nope\n---\n",
        );
        let get = |k: &str| entries.iter().find(|(key, _)| key == k).map(|(_, v)| v);
        assert_eq!(get("title").unwrap()["c"][0]["c"], "My");
        // Alias resolves to the anchored value.
        assert_eq!(get("subtitle").unwrap(), get("title").unwrap());
        // !!str keeps "42" a string MetaInlines (not dropped).
        assert_eq!(get("count").unwrap()["t"], "MetaInlines");
        assert_eq!(get("count").unwrap()["c"][0]["c"], "42");
        // Custom tag ignored, value kept.
        assert_eq!(get("draft").unwrap(), &json!({"t": "MetaBool", "c": true}));
        // Merge key: explicit toc:false wins, lang inherited.
        let page = get("page").unwrap();
        assert_eq!(page["t"], "MetaMap");
        assert_eq!(page["c"]["lang"]["c"][0]["c"], "zh");
        assert_eq!(page["c"]["toc"], json!({"t": "MetaBool", "c": false}));
        assert_eq!(page["c"]["author"]["c"][0]["c"], "Alice");
        // Flow anchor/alias/tag.
        let list = get("list").unwrap();
        assert_eq!(list["c"].as_array().unwrap().len(), 3);
        assert_eq!(list["c"][1]["c"][0]["c"], "one");
        assert_eq!(list["c"][2]["c"][0]["c"], "7");
        // Unknown alias: skipped with a warning, rest survives.
        assert!(get("unknown").is_none());
        assert!(
            warnings.iter().any(|w| w.contains("unknown alias")),
            "{warnings:?}"
        );
    }

    #[test]
    fn yaml_alias_bomb_and_deep_flow_are_bounded() {
        // Billion-laughs: 9 levels x10 aliases. Must warn and
        // finish, not expand 10^9 leaves.
        let mut src = String::from("---\na0: &a0 \"xxxxxxxxxx\"\n");
        for i in 1..=9 {
            src.push_str(&format!(
                "a{i}: &a{i} [{}]\n",
                vec![format!("*a{}", i - 1); 10].join(", ")
            ));
        }
        src.push_str("title: *a9\nkeep: yes\n---\n");
        let (entries, warnings) = yaml_metadata(&src);
        assert!(
            warnings.iter().any(|w| w.contains("budget") || w.contains("unknown alias")),
            "{warnings:?}"
        );
        // Bounded output: the whole metadata stays small.
        let total: usize = entries.iter().map(|(_, v)| v.to_string().len()).sum();
        assert!(total < 2_000_000, "expanded metadata too large: {total}");
        assert!(entries.iter().any(|(k, _)| k == "keep"), "{entries:?}");
        // Deep flow nesting: warning, no stack overflow.
        let deep = format!("---\ntitle: {}x{}\nkeep: yes\n---\n", "[".repeat(5000), "]".repeat(5000));
        let (entries, warnings) = yaml_metadata(&deep);
        assert!(
            warnings.iter().any(|w| w.contains("nesting exceeds")),
            "{warnings:?}"
        );
        assert!(entries.iter().any(|(k, _)| k == "keep"));
        // Deep block nesting likewise.
        let mut block = String::from("---\n");
        for i in 0..300 {
            block.push_str(&format!("{}k{i}:\n", "  ".repeat(i)));
        }
        block.push_str(&format!("{}leaf: 1\n---\n", "  ".repeat(300)));
        let (_entries, warnings) = yaml_metadata(&block);
        assert!(
            warnings.iter().any(|w| w.contains("nesting exceeds")),
            "{warnings:?}"
        );
    }

    #[test]
    fn yaml_warnings_reach_caller() {
        let doc = parse("---\ntitle: Ok\nbad: *missing\n---\n\n# Hi\n");
        let (_json, warnings) = to_pandoc_json_for_with_warnings(&doc, "", "docx");
        assert!(
            warnings.iter().any(|w| w.contains("unknown alias")),
            "{warnings:?}"
        );
    }

    #[test]
    fn toc_is_real_field_for_docx_rtf_latex() {
        let doc = parse("[toc]\n\n# Alpha\n\n## Beta\n\ntext\n");
        let j = to_pandoc_json_for(&doc, "", "docx");
        let s = j.to_string();
        assert!(s.contains("TOC \\\\o"), "TOC field instruction: {s}");
        assert!(s.contains("fldCharType=\\\"begin\\\""), "{s}");
        assert!(s.contains("PAGEREF alpha"), "page number field: {s}");
        assert!(s.contains("w:anchor=\\\"beta\\\""), "{s}");
        assert!(!s.contains("BulletList"), "not a static list: {s}");

        let j = to_pandoc_json_for(&doc, "", "latex");
        assert!(j.to_string().contains("\\\\tableofcontents"), "{j}");

        let j = to_pandoc_json_for(&doc, "", "rtf");
        assert!(j.to_string().contains("fldinst TOC"), "{j}");

        // HTML keeps the linked static list.
        let j = to_pandoc_json_for(&doc, "", "html");
        assert!(j.to_string().contains("BulletList"), "{j}");
    }

    #[test]
    fn highlight_shading_for_odt_rtf_latex() {
        let mut ext = Extensions::default();
        ext.highlight = true;
        let doc = crate::parse("a ==hot & stuff== b\n", &ext);
        let j = to_pandoc_json_for(&doc, "", "odt");
        let s = j.to_string();
        assert!(s.contains("OpenMDHighlight"), "{s}");
        assert!(s.contains("hot &amp; stuff"), "escaped: {s}");

        let j = to_pandoc_json_for(&doc, "", "rtf");
        let s = j.to_string();
        assert!(s.contains("highlightOPENMDHL"), "{s}");
        assert!(s.contains("hot & stuff"), "{s}");

        let j = to_pandoc_json_for(&doc, "", "latex");
        let s = j.to_string();
        assert!(s.contains(r"\\hl{hot \\& stuff}"), "{s}");
    }

    #[test]
    fn definition_list_pandoc_node() {
        let doc = parse("Apple\n:   A fruit.\n\nOrange\n:   Another fruit.\n");
        let j = to_pandoc_json(&doc, "");
        assert_eq!(j["blocks"][0]["t"], "DefinitionList", "{j}");
        let items = j["blocks"][0]["c"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0][0][0]["c"], "Apple");
        assert_eq!(items[0][1][0][0]["t"], "Plain");
        let s = j.to_string();
        assert!(s.contains("fruit"), "{s}");
    }

    #[test]
    fn v15_loose_list_br_kbd_empty_link_mailto() {
        // Loose list items are Para, tight items Plain.
        let j = to_pandoc_json(&parse("- a\n\n- b\n"), "");
        assert_eq!(j["blocks"][0]["c"][0][0]["t"], "Para", "{j}");
        let j = to_pandoc_json(&parse("- a\n- b\n"), "");
        assert_eq!(j["blocks"][0]["c"][0][0]["t"], "Plain", "{j}");
        // <br> / hard break -> LineBreak; <kbd> stays <kbd> for
        // HTML writers and degrades to Code elsewhere.
        let j = to_pandoc_json(&parse("a<br>b <kbd>Ctrl</kbd>\n"), "");
        let s = j.to_string();
        assert!(s.contains("LineBreak"), "{s}");
        assert!(s.contains("<kbd>Ctrl</kbd>"), "{s}");
        let j = to_pandoc_json_for(&parse("<kbd>Ctrl</kbd>\n"), "", "docx");
        assert!(j.to_string().contains("\"Code\""), "{j}");
        // Empty link keeps its Link node with an empty target;
        // email autolink gains mailto:.
        let j = to_pandoc_json(&parse("[empty]() <user@mail.com>\n"), "");
        let s = j.to_string();
        assert!(s.contains("mailto:user@mail.com"), "{s}");
        assert!(s.contains("\"Link\""), "{s}");
    }
}
