//! Convert an HTML fragment to Markdown — the smart-paste converter
//! (Typora §5). Browsers put rich HTML on the clipboard (`text/html`);
//! pasting it should keep the structure (a `<h1>` stays a heading, a
//! list stays a list) instead of flattening to plain text.
//!
//! A small hand-written parser (no HTML dependency): clipboard fragments
//! are usually well-formed, and the converter is forgiving about stray
//! tags, unclosed elements and entities. Unknown tags are dropped but
//! their text is kept; `<script>`/`<style>` content is skipped.
//!
//! `<sub>`/`<sup>` become `~...~` / `^...^` (the app's subscript /
//! superscript extensions, off by default in Typora, render them).
//! Table column alignment (`align` attr / `text-align` style), link
//! and image titles, underline, KaTeX/MathJax math, Mermaid blocks,
//! GitHub alert callouts and footnote references/definitions are
//! converted; HTML comments are dropped.

/// Convert an HTML fragment to Markdown. The result is trimmed and has
/// at most one blank line between blocks.
pub fn html_to_markdown(html: &str) -> String {
    let root = parse_fragment(html);
    let mut out = String::new();
    render_blocks(&root, &mut out, 0);
    collapse_blank_lines(&out)
}

// ---------------------------------------------------------------------------
// Tiny DOM
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct Node {
    /// Lowercase tag name, or `"#text"` for text nodes.
    tag: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
    /// Decoded text (only for `#text` nodes).
    text: String,
}

impl Node {
    fn new(tag: &str) -> Self {
        Self {
            tag: tag.to_string(),
            attrs: Vec::new(),
            children: Vec::new(),
            text: String::new(),
        }
    }

    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// Raw text of all descendants (whitespace preserved — used for
    /// `<pre>`). Entity decoding already happened while parsing.
    fn text_content(&self) -> String {
        if self.tag == "#text" {
            return self.text.clone();
        }
        let mut s = String::new();
        for c in &self.children {
            s.push_str(&c.text_content());
        }
        s
    }
}

/// Void elements: never have children or a close tag.
fn is_void(tag: &str) -> bool {
    matches!(
        tag,
        "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta"
            | "param" | "source" | "track" | "wbr"
    )
}

/// Tags that start a block in the output.
fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "blockquote" | "pre" | "ul" | "ol"
            | "li" | "dl" | "dt" | "dd" | "hr" | "table" | "div" | "section" | "article"
            | "main" | "body" | "html"
            | "figure" | "figcaption" | "fieldset" | "details" | "summary" | "thead" | "tbody"
            | "tfoot" | "tr" | "form" | "header" | "footer" | "nav" | "aside"
    )
}

fn tag_name(s: &str) -> String {
    s.split(|c: char| c.is_whitespace() || c == '/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Parse `name="value"` / `name='value'` / `name=value` / bare `name`.
fn parse_attrs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    // Skip the tag name itself.
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
        i += 1;
    }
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
            && bytes[i] != b'>'
        {
            i += 1;
        }
        if start == i {
            break;
        }
        let name = s[start..i].to_ascii_lowercase();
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
                let q = bytes[i];
                i += 1;
                let vstart = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                value = decode_entities(&s[vstart..i]);
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let vstart = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                value = decode_entities(&s[vstart..i]);
            }
        }
        out.push((name, value));
    }
    out
}

/// Decode `&amp;` `&lt;` `&gt;` `&quot;` `&#39;` `&nbsp;`, numeric
/// character references, and a table of common named entities.
/// Unknown entities are left as-is.
fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        let semi = rest.find(';');
        let (ent, consumed) = match semi {
            Some(semi) if semi <= 10 => (&rest[1..semi], semi + 1),
            _ => {
                out.push('&');
                rest = &rest[1..];
                continue;
            }
        };
        let decoded: Option<String> = if let Some(num) = ent.strip_prefix("#x").or(ent.strip_prefix("#X")) {
            u32::from_str_radix(num, 16)
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string())
        } else if let Some(num) = ent.strip_prefix('#') {
            num.parse::<u32>()
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string())
        } else {
            Some(
                match ent {
                    "amp" => "&",
                    "lt" => "<",
                    "gt" => ">",
                    "quot" => "\"",
                    "apos" => "'",
                    "nbsp" => " ",
                    "copy" => "©",
                    "reg" => "®",
                    "trade" => "™",
                    "hellip" => "…",
                    "mdash" => "—",
                    "ndash" => "–",
                    "lsquo" => "‘",
                    "rsquo" => "’",
                    "ldquo" => "“",
                    "rdquo" => "”",
                    "laquo" => "«",
                    "raquo" => "»",
                    "lsaquo" => "‹",
                    "rsaquo" => "›",
                    "sbquo" => "‚",
                    "bdquo" => "„",
                    "times" => "×",
                    "divide" => "÷",
                    "plusmn" => "±",
                    "deg" => "°",
                    "micro" => "µ",
                    "para" => "¶",
                    "sect" => "§",
                    "middot" => "·",
                    "bull" => "•",
                    "dagger" => "†",
                    "Dagger" => "‡",
                    "permil" => "‰",
                    "euro" => "€",
                    "pound" => "£",
                    "yen" => "¥",
                    "cent" => "¢",
                    "curren" => "¤",
                    "brvbar" => "¦",
                    "uml" => "¨",
                    "ordf" => "ª",
                    "ordm" => "º",
                    "iexcl" => "¡",
                    "iquest" => "¿",
                    "szlig" => "ß",
                    "lowast" => "∗",
                    _ => {
                        out.push('&');
                        rest = &rest[1..];
                        continue;
                    },
                }
                .to_string(),
            )
        };
        match decoded {
            Some(d) => out.push_str(&d),
            None => out.push_str(&rest[..consumed]),
        }
        rest = &rest[consumed..];
    }
    out.push_str(rest);
    out
}

/// Parse an HTML fragment into a tiny tree. Forgiving: unclosed tags
/// are closed at the end, stray close tags are ignored.
/// DOM depth cap: past it elements flatten (children attach to
/// the capped ancestor), so a pathological paste nest cannot
/// overflow the stack in rendering or in `Node`'s recursive drop.
const MAX_DOM_DEPTH: usize = 128;

fn parse_fragment(html: &str) -> Node {
    let mut root = Node::new("root");
    let mut stack: Vec<Node> = Vec::new();
    // Names of elements opened past the depth cap (flattened);
    // their close tags pop from here instead of the real stack.
    let mut overflow: Vec<String> = Vec::new();
    // Attach `node` to the current parent (stack top, else root).
    fn attach(node: Node, stack: &mut Vec<Node>, root: &mut Node) {
        if let Some(parent) = stack.last_mut() {
            parent.children.push(node);
        } else {
            root.children.push(node);
        }
    }
    let mut i = 0;
    while i < html.len() {
        if html[i..].starts_with("<!--") {
            match html[i..].find("-->") {
                Some(end) => i += end + 3,
                None => break,
            }
            continue;
        }
        if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
            match html[i..].find('>') {
                Some(end) => i += end + 1,
                None => break,
            }
            continue;
        }
        if html.as_bytes()[i] == b'<' {
            match html[i..].find('>') {
                Some(end) => {
                    let inner = &html[i + 1..i + end];
                    if let Some(close) = inner.strip_prefix('/') {
                        let name = tag_name(close);
                        if overflow.last() == Some(&name) {
                            overflow.pop();
                            i += end + 1;
                            continue;
                        }
                        // Pop until the matching open tag; the popped
                        // nodes (and any unclosed inner ones) attach
                        // to their parent, forgivingly.
                        let mut found = false;
                        while let Some(node) = stack.pop() {
                            let matches = node.tag == name;
                            attach(node, &mut stack, &mut root);
                            if matches {
                                found = true;
                                break;
                            }
                        }
                        let _ = found;
                    } else {
                        let name = tag_name(inner);
                        if name == "script"
                            && parse_attrs(inner).iter().any(|(k, v)| {
                                k == "type" && v.starts_with("math/tex")
                            })
                        {
                            // MathJax source: keep the TeX as a node.
                            let close_tag = "</script>";
                            let tail = &html[i + end + 1..];
                            let found = tail.as_bytes().windows(close_tag.len()).position(
                                |w| w.eq_ignore_ascii_case(close_tag.as_bytes()),
                            );
                            let body = match found {
                                Some(pos) => &tail[..pos],
                                None => tail,
                            };
                            let mut node = Node::new("math-tex");
                            node.attrs = parse_attrs(inner);
                            let mut text = Node::new("#text");
                            text.text = decode_entities(body.trim());
                            node.children.push(text);
                            attach(node, &mut stack, &mut root);
                            i = match found {
                                Some(pos) => i + end + 1 + pos + close_tag.len(),
                                None => html.len(),
                            };
                            continue;
                        }
                        if name == "script" || name == "style" {
                            // Skip the whole element body.
                            let close_tag = format!("</{}>", name);
                            let tail = &html[i + end + 1..];
                            let found = tail.as_bytes().windows(close_tag.len()).position(
                                |w| w.eq_ignore_ascii_case(close_tag.as_bytes()),
                            );
                            match found {
                                Some(pos) => i = i + end + 1 + pos + close_tag.len(),
                                None => break,
                            }
                            continue;
                        }
                        if name.is_empty() {
                            i += end + 1;
                            continue;
                        }
                        let mut node = Node::new(&name);
                        node.attrs = parse_attrs(inner);
                        let self_closing =
                            inner.trim_end().ends_with('/') || is_void(&name);
                        if self_closing {
                            attach(node, &mut stack, &mut root);
                        } else if stack.len() >= MAX_DOM_DEPTH {
                            overflow.push(name);
                        } else {
                            stack.push(node);
                        }
                    }
                    i += end + 1;
                    continue;
                }
                None => break,
            }
        }
        // Text run until the next tag.
        let next = html[i..]
            .find('<')
            .map(|p| i + p)
            .unwrap_or(html.len());
        let decoded = decode_entities(&html[i..next]);
        if !decoded.is_empty() {
            let mut node = Node::new("#text");
            node.text = decoded;
            attach(node, &mut stack, &mut root);
        }
        i = next;
    }
    // Unwind unclosed tags into the tree.
    while let Some(node) = stack.pop() {
        attach(node, &mut stack, &mut root);
    }
    root
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Collapse runs of whitespace in inline text to a single space.
fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !last_ws {
                out.push(' ');
            }
            last_ws = true;
        } else {
            out.push(ch);
            last_ws = false;
        }
    }
    out
}

/// Render the block-level children of `node`. Consecutive inline-level
/// children are grouped into one paragraph.
fn render_blocks(node: &Node, out: &mut String, depth: usize) {
    let mut i = 0;
    while i < node.children.len() {
        let child = &node.children[i];
        if !is_block_tag(&child.tag) {
            // Group a run of inline-level children into one paragraph.
            let mut para = String::new();
            while i < node.children.len() {
                let c = &node.children[i];
                if is_block_tag(&c.tag) {
                    break;
                }
                render_inline(c, &mut para);
                i += 1;
            }
            let para = para.trim();
            if !para.is_empty() {
                out.push_str(para);
                out.push_str("\n\n");
            }
            continue;
        }
        render_block(child, out, depth);
        i += 1;
    }
}

/// GitHub alert / Obsidian callout kind from class or data attr.
/// The kind is whitelist-validated (v17 fix2): a hostile or
/// arbitrary `data-callout="x]\n> injected"` used to be copied
/// verbatim into the `[!…]` marker, breaking out of the callout.
fn callout_kind(node: &Node) -> Option<String> {
    if let Some(k) = node.attr("data-callout") {
        return crate::CalloutKind::from_name(k)
            .map(|kind| kind.label().to_ascii_uppercase());
    }
    let class = node.attr("class")?;
    for w in class.split_whitespace() {
        if let Some(k) = w.strip_prefix("markdown-alert-") {
            if k != "title" {
                return crate::CalloutKind::from_name(k)
                    .map(|kind| kind.label().to_ascii_uppercase());
            }
        }
    }
    None
}

/// A footnote label safe to emit as `[^label]`: non-empty,
/// no whitespace or brackets (v17 fix2 — an id like
/// `fn-a]\n\n# injected` must not break out of the marker).
fn valid_footnote_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 64
        && label
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Does this subtree contain a rendered `<svg>` (a Mermaid
/// diagram already rendered by the source page, whose source
/// text is no longer present)?
fn contains_svg(node: &Node) -> bool {
    node.tag == "svg" || node.children.iter().any(contains_svg)
}

/// Text content with `<svg>` subtrees excluded.
fn text_content_no_svg(node: &Node) -> String {
    if node.tag == "svg" {
        return String::new();
    }
    if node.tag == "#text" {
        return node.text.clone();
    }
    node.children.iter().map(text_content_no_svg).collect()
}

/// Sanitised one-line callout title from a `callout-title`
/// element: whitespace collapsed, marker-breaking leading
/// `[!…]` stripped, length capped.
fn callout_title(node: &Node) -> Option<String> {
    fn find<'a>(node: &'a Node) -> Option<&'a Node> {
        if node
            .attr("class")
            .is_some_and(|c| c.split_whitespace().any(|w| w == "callout-title"))
        {
            return Some(node);
        }
        node.children.iter().find_map(find)
    }
    let title = find(node)?;
    // Prefer the inner label element when present (the title
    // bar also carries an icon svg).
    let inner = title
        .children
        .iter()
        .find(|c| {
            c.attr("class")
                .is_some_and(|cl| cl.split_whitespace().any(|w| w == "callout-title-inner"))
        })
        .unwrap_or(title);
    let text = collapse_ws(&text_content_no_svg(inner));
    let text = text.trim().trim_start_matches("[!").trim();
    let text: String = text.chars().take(120).collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn render_block(node: &Node, out: &mut String, depth: usize) {
    match node.tag.as_str() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = node.tag.as_bytes()[1] - b'0';
            let mut inner = String::new();
            render_inline(node, &mut inner);
            let inner = inner.trim();
            if !inner.is_empty() {
                out.push_str(&"#".repeat(level as usize));
                out.push(' ');
                out.push_str(inner);
                out.push_str("\n\n");
            }
        }
        "p" => {
            let mut inner = String::new();
            render_inline(node, &mut inner);
            let inner = inner.trim();
            if !inner.is_empty() {
                out.push_str(inner);
                out.push_str("\n\n");
            }
        }
        "blockquote" => {
            let mut inner = String::new();
            render_blocks(node, &mut inner, depth);
            for line in inner.trim_end().lines() {
                if line.trim().is_empty() {
                    out.push_str(">\n");
                } else {
                    out.push_str("> ");
                    out.push_str(line);
                    out.push('\n');
                }
            }
            out.push('\n');
        }
        "pre" => {
            let lang = node
                .attr("class")
                .and_then(|c| {
                    c.split_whitespace()
                        .find(|w| w.starts_with("language-") || *w == "mermaid")
                        .map(|w| w.trim_start_matches("language-").to_string())
                })
                .or_else(|| node.attr("data-lang").map(|s| s.to_string()))
                .or_else(|| {
                    node.children
                        .iter()
                        .find(|c| c.tag == "code")
                        .and_then(|c| c.attr("class"))
                        .and_then(|c| {
                            c.split_whitespace()
                                .find(|w| w.starts_with("language-"))
                                .map(|w| w.trim_start_matches("language-").to_string())
                        })
                })
                .unwrap_or_default();
            let code = node
                .children
                .iter()
                .find(|c| c.tag == "code")
                .map(|c| c.text_content())
                .unwrap_or_else(|| {
                    // Rendered-diagram svg inside a mermaid pre:
                    // its labels are not source (see div case).
                    if contains_svg(node) {
                        text_content_no_svg(node)
                    } else {
                        node.text_content()
                    }
                });
            let code = code.trim_matches('\n');
            out.push_str("```");
            out.push_str(&lang);
            out.push('\n');
            out.push_str(code);
            out.push_str("\n```\n\n");
        }
        "ul" | "ol" => render_list(node, out, depth),
        "div" if node
            .attr("class")
            .is_some_and(|c| c.split_whitespace().any(|w| w == "mermaid")) =>
        {
            // A rendered diagram (`<div class="mermaid"><svg>…`)
            // has no source left: fencing its text content
            // produced a tag-soup fence of axis labels (v17
            // fix2). Only fence genuine source text outside
            // any svg; a pure-svg diagram emits nothing.
            let src = text_content_no_svg(node);
            let src = src.trim();
            if !src.is_empty() {
                out.push_str("```mermaid\n");
                out.push_str(src);
                out.push_str("\n```\n\n");
            }
        }
        "div" if callout_kind(node).is_some() => {
            let kind = callout_kind(node).unwrap();
            let fold = match node.attr("data-callout-fold") {
                Some("-") => "-",
                Some("+") => "+",
                _ => "",
            };
            match callout_title(node) {
                Some(title) => {
                    out.push_str(&format!("> [!{}]{} {}\n", kind, fold, title))
                }
                None => out.push_str(&format!("> [!{}]{}\n", kind, fold)),
            }
            let mut inner = String::new();
            for child in &node.children {
                // Skip the rendered alert/callout title (it is
                // carried on the marker line above).
                if child.attr("class").is_some_and(|c| {
                    c.contains("markdown-alert-title")
                        || c.split_whitespace().any(|w| w == "callout-title")
                }) {
                    continue;
                }
                if is_block_tag(&child.tag) {
                    render_block(child, &mut inner, depth);
                } else {
                    render_inline(child, &mut inner);
                }
            }
            for line in inner.trim().lines() {
                if line.trim().is_empty() {
                    out.push_str(">\n");
                } else {
                    out.push_str("> ");
                    out.push_str(line);
                    out.push('\n');
                }
            }
            out.push('\n');
        }
        "dl" => render_definition_list(node, out, depth),
        // A stray dt/dd outside a <dl> (malformed paste): keep the
        // term/definition separation instead of concatenating them.
        "dt" | "dd" => {
            let mut inner = String::new();
            render_blocks(node, &mut inner, depth);
            let inner = inner.trim();
            if !inner.is_empty() {
                if node.tag == "dd" {
                    out.push_str(": ");
                }
                out.push_str(inner);
                out.push_str("\n\n");
            }
        }
        "hr" => out.push_str("---\n\n"),
        "table" => render_table(node, out),
        "img" => {
            if let Some(src) = node.attr("src") {
                if !src.is_empty() {
                    out.push_str(&crate::image_markdown(
                        node.attr("alt").unwrap_or(""),
                        src,
                    ));
                    out.push_str("\n\n");
                }
            }
        }
        _ => {
            // Container tags (div/section/…) and unknown block tags:
            // render their children as blocks.
            render_blocks(node, out, depth);
        }
    }
}

/// Checked state of an `<input type="checkbox">`, or `None` when the
/// node is not a checkbox. `checked` is a boolean attribute (present
/// = checked, whatever its value); `aria-checked="true"` counts too
/// (some rich-text editors emit ARIA checkboxes on real inputs).
fn checkbox_state(node: &Node) -> Option<bool> {
    if node.tag != "input" {
        return None;
    }
    let ty = node.attr("type").unwrap_or("");
    if !ty.eq_ignore_ascii_case("checkbox") {
        return None;
    }
    Some(
        node.attr("checked").is_some()
            || node
                .attr("aria-checked")
                .is_some_and(|v| v.eq_ignore_ascii_case("true")),
    )
}

/// Find a task-list checkbox belonging to this `<li>`: a direct child
/// or wrapped in a `<label>`/`<p>` (GitHub wraps the text, some
/// editors wrap both). Nested lists are not searched — their
/// checkboxes belong to the nested items.
fn find_task_checkbox(node: &Node) -> Option<bool> {
    for child in &node.children {
        if let Some(state) = checkbox_state(child) {
            return Some(state);
        }
        // One wrapper level (label/p): a checkbox buried deeper
        // (inside a blockquote or div in the item) is content, not
        // the item's task marker — claiming it used to turn plain
        // items into tasks and swallow the inner checkbox.
        if matches!(child.tag.as_str(), "label" | "p") {
            for grand in &child.children {
                if let Some(state) = checkbox_state(grand) {
                    return Some(state);
                }
            }
        }
    }
    None
}

/// Render `<dl>` as a Markdown definition list:
///
/// ```text
/// Term
/// : Definition
/// ```
///
/// Consecutive `<dt>`s share the following `<dd>`(s); each `<dd>` gets
/// its own `: ` line. HTML5 allows `<div>` wrappers around dt/dd
/// groups, so those are flattened. Multi-paragraph definitions keep
/// their extra paragraphs indented under the `: ` marker.
fn render_definition_list(node: &Node, out: &mut String, depth: usize) {
    fn collect<'a>(node: &'a Node, entries: &mut Vec<&'a Node>) {
        for child in &node.children {
            match child.tag.as_str() {
                "dt" | "dd" => entries.push(child),
                // Grouping wrappers (div) and anything else: look
                // inside for dt/dd rather than dropping them.
                _ => collect(child, entries),
            }
        }
    }
    let mut entries = Vec::new();
    collect(node, &mut entries);
    let mut wrote = false;
    let mut after_definition = false;
    for entry in entries {
        let mut inner = String::new();
        render_blocks(entry, &mut inner, depth);
        let inner = inner.trim().to_string();
        if inner.is_empty() {
            continue;
        }
        if entry.tag == "dt" {
            // A new term after definitions starts a new group.
            if after_definition {
                out.push('\n');
            }
            for line in inner.lines() {
                out.push_str(line);
                out.push('\n');
            }
            after_definition = false;
        } else {
            let mut lines = inner.lines();
            if let Some(first) = lines.next() {
                out.push_str(": ");
                out.push_str(first);
                out.push('\n');
            }
            for line in lines {
                if line.trim().is_empty() {
                    out.push('\n');
                } else {
                    out.push_str("  ");
                    out.push_str(line);
                    out.push('\n');
                }
            }
            after_definition = true;
        }
        wrote = true;
    }
    if wrote {
        out.push('\n');
    }
}

fn render_list(node: &Node, out: &mut String, depth: usize) {
    let ordered = node.tag == "ol";
    let mut n: u64 = node
        .attr("start")
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    for item in &node.children {
        if item.tag != "li" {
            // Loose content directly under the list: render as blocks.
            render_block(item, out, depth);
            continue;
        }
        // Task list item: keep the checkbox state as `- [x]` /
        // `- [ ]` instead of dropping the <input> and with it the
        // done/todo semantics (pasting a GitHub task list used to
        // flatten every item to a plain bullet).
        let task = find_task_checkbox(item);
        let marker = match (ordered, task) {
            (true, Some(true)) => format!("{}. [x] ", n),
            (true, Some(false)) => format!("{}. [ ] ", n),
            (true, None) => format!("{}. ", n),
            (false, Some(true)) => "- [x] ".to_string(),
            (false, Some(false)) => "- [ ] ".to_string(),
            (false, None) => "- ".to_string(),
        };
        n += 1;
        // Nested content under a task item indents to just past
        // the list marker (`- ` -> 2, `1. ` -> 3, `10. ` -> 4),
        // not to the text column after `[x] `, which parsers read
        // as a code block / loose paragraph and break the list
        // (ordered tasks used the full `1. [x] ` width, v19 fix).
        let indent = " ".repeat(if task.is_some() {
            marker.find('[').unwrap_or(marker.len())
        } else {
            marker.len()
        });
        // Footnote definition item (`<li id="fn-1">` in the
        // footnotes section): emit a Markdown footnote definition.
        if let Some(label) = item
            .attr("id")
            .and_then(|id| id.strip_prefix("fn-").or(id.strip_prefix("fn:")))
            .filter(|label| valid_footnote_label(label))
        {
            let mut body = String::new();
            render_blocks(item, &mut body, depth);
            let body = body.trim().replace("↩", "");
            let body = body.trim();
            if !body.is_empty() {
                let mut lines = body.lines();
                out.push_str(&format!("[^{}]: {}", label, lines.next().unwrap_or("")));
                out.push('\n');
                for line in lines {
                    if line.trim().is_empty() {
                        out.push('\n');
                    } else {
                        out.push_str("    ");
                        out.push_str(line);
                        out.push('\n');
                    }
                }
                out.push('\n');
            }
            continue;
        }
        let mut body = String::new();
        let mut nested = String::new();
        for child in &item.children {
            match child.tag.as_str() {
                "ul" | "ol" => render_list(child, &mut nested, depth + 1),
                // A definition list inside an item used to flatten
                // into concatenated term+definition text.
                "dl" => render_definition_list(child, &mut nested, depth + 1),
                _ => {
                    if is_block_tag(&child.tag) && !body.is_empty() {
                        body.push('\n');
                    }
                    render_inline_inner(child, &mut body, task.is_some());
                }
            }
        }
        let body = body.trim().to_string();
        let mut lines = body.lines();
        match lines.next() {
            Some(first) => {
                out.push_str(&marker);
                out.push_str(first);
                out.push('\n');
            }
            None => {
                out.push_str(marker.trim_end());
                out.push('\n');
            }
        }
        for line in lines {
            if line.trim().is_empty() {
                out.push('\n');
            } else {
                out.push_str(&indent);
                out.push_str(line);
                out.push('\n');
            }
        }
        for line in nested.lines() {
            if line.trim().is_empty() {
                out.push('\n');
            } else {
                out.push_str(&indent);
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    // Blank line after a top-level list (a nested list must not split
    // its parent list with a blank line).
    if depth == 0 {
        out.push('\n');
    }
}

fn cell_align(cell: &Node) -> Option<&'static str> {
    let v = cell
        .attr("align")
        .map(|s| s.to_ascii_lowercase())
        .or_else(|| {
            cell.attr("style").and_then(|st| {
                st.split(';').find_map(|decl| {
                    let (k, v) = decl.split_once(':')?;
                    (k.trim().eq_ignore_ascii_case("text-align"))
                        .then(|| v.trim().trim_end_matches("!important").trim().to_ascii_lowercase())
                })
            })
        })?;
    match v.as_str() {
        "center" => Some(":---:"),
        "right" => Some("---:"),
        "left" => Some(":---"),
        _ => None,
    }
}

fn render_table(node: &Node, out: &mut String) {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut aligns: Vec<Option<&'static str>> = Vec::new();
    let mut first_is_header = false;
    fn collect(
        node: &Node,
        rows: &mut Vec<Vec<String>>,
        aligns: &mut Vec<Option<&'static str>>,
        first_is_header: &mut bool,
    ) {
        match node.tag.as_str() {
            "tr" => {
                let mut cells = Vec::new();
                let mut header_row = false;
                for cell in &node.children {
                    if cell.tag == "th" || cell.tag == "td" {
                        if cell.tag == "th" {
                            header_row = true;
                        }
                        let mut s = String::new();
                        render_inline(cell, &mut s);
                        cells.push(s.trim().replace('|', "\\|").replace('\n', " "));
                        // Column alignment from the first row that
                        // declares one (header usually carries it).
                        let col = cells.len() - 1;
                        if aligns.len() <= col {
                            aligns.resize(col + 1, None);
                        }
                        if aligns[col].is_none() {
                            aligns[col] = cell_align(cell);
                        }
                    }
                }
                if !cells.is_empty() {
                    if rows.is_empty() {
                        *first_is_header = header_row;
                    }
                    rows.push(cells);
                }
            }
            "thead" | "tbody" | "tfoot" | "table" => {
                for child in &node.children {
                    collect(child, rows, aligns, first_is_header);
                }
            }
            _ => {}
        }
    }
    collect(node, &mut rows, &mut aligns, &mut first_is_header);
    if rows.is_empty() {
        return;
    }
    let ncols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let (header, body) = if first_is_header {
        (rows[0].clone(), &rows[1..])
    } else {
        (vec!["".to_string(); ncols], &rows[..])
    };
    let row_str = |cells: &[String]| -> String {
        let mut cells: Vec<String> = cells.to_vec();
        cells.resize(ncols, String::new());
        format!("| {} |", cells.join(" | "))
    };
    out.push_str(&row_str(&header));
    out.push('\n');
    let seps: Vec<&str> = (0..ncols)
        .map(|i| aligns.get(i).copied().flatten().unwrap_or("---"))
        .collect();
    out.push_str(&format!("| {} |", seps.join(" | ")));
    out.push('\n');
    for row in body {
        out.push_str(&row_str(row));
        out.push('\n');
    }
    out.push('\n');
}

/// Render a node as inline content (no trailing newline). Block tags
/// met here render their inline content (a `<p>` inside an `<li>`,
/// for example).
fn render_inline(node: &Node, out: &mut String) {
    render_inline_inner(node, out, false);
}

/// `suppress_checkbox`: inside a task-list item the `- [x]` marker
/// already carries the state, so the <input> itself renders nothing.
fn render_inline_inner(node: &Node, out: &mut String, suppress_checkbox: bool) {
    match node.tag.as_str() {
        "#text" => {
            let text = collapse_ws(&node.text);
            // A standalone checkbox renders "[x] " and the following
            // text usually starts with its own space: keep one.
            let text = if (out.ends_with("[x] ") || out.ends_with("[ ] "))
                && text.starts_with(' ')
            {
                &text[1..]
            } else {
                &text
            };
            out.push_str(text);
        }
        "a" => {
            let mut inner = String::new();
            for c in &node.children {
                render_inline_inner(c, &mut inner, suppress_checkbox);
            }
            let inner = inner.trim();
            match node.attr("href") {
                Some(href) if !href.is_empty() => {
                    // Footnote reference (`<a href="#fn-1">1</a>`,
                    // usually inside <sup>).
                    if let Some(label) = href
                        .strip_prefix("#fn-")
                        .or(href.strip_prefix("#fn:"))
                        .filter(|label| valid_footnote_label(label))
                    {
                        out.push_str(&format!("[^{}]", label));
                        return;
                    }
                    let title = node
                        .attr("title")
                        .filter(|t| !t.is_empty())
                        .map(|t| format!(" \"{}\"", t.replace('"', "\\\"")))
                        .unwrap_or_default();
                    if inner.is_empty() {
                        out.push_str(&format!("<{}>", href));
                    } else {
                        out.push_str(&format!("[{}]({}{})", inner, href, title));
                    }
                }
                _ => out.push_str(inner),
            }
        }
        "img" => {
            if let Some(src) = node.attr("src") {
                if !src.is_empty() {
                    let mut md = crate::image_markdown(node.attr("alt").unwrap_or(""), src);
                    if let Some(title) = node.attr("title").filter(|t| !t.is_empty()) {
                        // image_markdown ends with `)`; insert title.
                        md.pop();
                        md.push_str(&format!(" \"{}\")", title.replace('"', "\\\"")));
                    }
                    out.push_str(&md);
                }
            }
        }
        "u" | "ins" => {
            let mut inner = String::new();
            for c in &node.children {
                render_inline_inner(c, &mut inner, suppress_checkbox);
            }
            let inner = inner.trim();
            if !inner.is_empty() {
                out.push_str(&format!("<u>{}</u>", inner));
            }
        }
        "math-tex" => {
            let tex = node.text_content();
            let tex = tex.trim();
            if !tex.is_empty() {
                if node
                    .attr("type")
                    .is_some_and(|t| t.contains("mode=display"))
                {
                    out.push_str(&format!("$${}$$", tex));
                } else {
                    out.push_str(&format!("${}$", tex));
                }
            }
        }
        "strong" | "b" => {
            let mut inner = String::new();
            for c in &node.children {
                render_inline_inner(c, &mut inner, suppress_checkbox);
            }
            let inner = inner.trim();
            if !inner.is_empty() {
                out.push_str(&format!("**{}**", inner));
            }
        }
        "em" | "i" => {
            let mut inner = String::new();
            for c in &node.children {
                render_inline_inner(c, &mut inner, suppress_checkbox);
            }
            let inner = inner.trim();
            if !inner.is_empty() {
                out.push_str(&format!("*{}*", inner));
            }
        }
        "code" => {
            let text = node.text_content();
            let text = text.trim();
            if !text.is_empty() {
                if text.contains('`') {
                    out.push_str(&format!("`` {} ``", text));
                } else {
                    out.push_str(&format!("`{}`", text));
                }
            }
        }
        "s" | "strike" | "del" => {
            let mut inner = String::new();
            for c in &node.children {
                render_inline_inner(c, &mut inner, suppress_checkbox);
            }
            let inner = inner.trim();
            if !inner.is_empty() {
                out.push_str(&format!("~~{}~~", inner));
            }
        }
        "sub" => {
            let mut inner = String::new();
            for c in &node.children {
                render_inline_inner(c, &mut inner, suppress_checkbox);
            }
            let inner = inner.trim();
            if !inner.is_empty() {
                out.push_str(&format!("~{}~", inner));
            }
        }
        "sup" => {
            let mut inner = String::new();
            for c in &node.children {
                render_inline_inner(c, &mut inner, suppress_checkbox);
            }
            let inner = inner.trim();
            if inner.starts_with("[^") {
                // Footnote reference: no superscript wrapper.
                out.push_str(inner);
            } else if !inner.is_empty() {
                out.push_str(&format!("^{}^", inner));
            }
        }
        "mark" => {
            let mut inner = String::new();
            for c in &node.children {
                render_inline_inner(c, &mut inner, suppress_checkbox);
            }
            let inner = inner.trim();
            if !inner.is_empty() {
                out.push_str(&format!("=={}==", inner));
            }
        }
        "kbd" => {
            let mut inner = String::new();
            for c in &node.children {
                render_inline_inner(c, &mut inner, suppress_checkbox);
            }
            let inner = inner.trim();
            if !inner.is_empty() {
                out.push_str(&format!("<kbd>{}</kbd>", inner));
            }
        }
        "br" => out.push_str("  \n"),
        // A checkbox outside a list item (or one the list renderer
        // did not claim): keep its state visible as `[x]` / `[ ]`.
        // Inside a task <li> the marker already carries the state,
        // so there it must not render twice.
        "input" => {
            if !suppress_checkbox {
                if let Some(checked) = checkbox_state(node) {
                    out.push_str(if checked { "[x] " } else { "[ ] " });
                }
            }
        }
        // Block tags and unknown tags: drop the tag, keep the content.
        _ => {
            // KaTeX / MathJax rendered math: the TeX source hides in
            // an <annotation encoding="application/x-tex">; without
            // this the paste flattened to the glyph soup.
            if node.attr("class").is_some_and(|c| {
                c.split_whitespace()
                    .any(|w| matches!(w, "katex" | "math" | "MathJax" | "math-inline" | "math-display"))
            }) {
                if let Some(tex) = find_tex_annotation(node) {
                    let display = node.attr("class").is_some_and(|c| {
                        c.contains("display") || c.contains("katex-display")
                    });
                    if display {
                        out.push_str(&format!("$${}$$", tex.trim()));
                    } else {
                        out.push_str(&format!("${}$", tex.trim()));
                    }
                    return;
                }
            }
            for c in &node.children {
                render_inline_inner(c, out, suppress_checkbox);
            }
        }
    }
}

fn find_tex_annotation(node: &Node) -> Option<String> {
    for child in &node.children {
        if child.tag == "annotation"
            && child
                .attr("encoding")
                .is_some_and(|e| e.contains("x-tex"))
        {
            return Some(child.text_content());
        }
        if let Some(t) = find_tex_annotation(child) {
            return Some(t);
        }
    }
    None
}

/// Collapse 3+ newlines to 2 and trim the result.
fn collapse_blank_lines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blanks = 0;
    for line in s.lines() {
        if line.trim().is_empty() {
            blanks += 1;
            if blanks <= 1 {
                out.push('\n');
            }
        } else {
            blanks = 0;
            out.push_str(line);
            out.push('\n');
        }
    }
    // Trim leading/trailing blank lines.
    let trimmed = out.trim_matches('\n');
    let mut result = trimmed.to_string();
    if !result.is_empty() {
        result.push('\n');
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_paragraph_and_inline() {
        let md = html_to_markdown(
            "<h1>Title</h1><p>Hello <b>world</b> and <i>you</i>, see <a href=\"https://example.com\">link</a>.</p>",
        );
        assert_eq!(
            md,
            "# Title\n\nHello **world** and *you*, see [link](https://example.com).\n"
        );
    }

    #[test]
    fn nested_lists() {
        let md = html_to_markdown(
            "<ul><li>one<ul><li>inner</li></ul></li><li>two</li></ul>",
        );
        assert_eq!(md, "- one\n  - inner\n- two\n");
    }

    #[test]
    fn ordered_list_with_start() {
        let md = html_to_markdown("<ol start=\"3\"><li>a</li><li>b</li></ol>");
        assert_eq!(md, "3. a\n4. b\n");
    }

    #[test]
    fn table_with_header() {
        let md = html_to_markdown(
            "<table><thead><tr><th>A</th><th>B</th></tr></thead><tbody><tr><td>1</td><td>2</td></tr></tbody></table>",
        );
        assert_eq!(md, "| A | B |\n| --- | --- |\n| 1 | 2 |\n");
    }

    #[test]
    fn code_block_and_quote() {
        let md = html_to_markdown(
            "<blockquote><p>quoted</p></blockquote><pre><code class=\"language-rust\">let x = 1;\n</code></pre>",
        );
        assert_eq!(md, "> quoted\n\n```rust\nlet x = 1;\n```\n");
    }

    #[test]
    fn entities_and_unknown_tags() {
        let md = html_to_markdown(
            "<p>Fish &amp; Chips &lt;tag&gt; &mdash; <span>kept</span></p><script>alert(1)</script>",
        );
        assert_eq!(md, "Fish & Chips <tag> — kept\n");
    }

    #[test]
    fn image_and_strike_and_br() {
        let md = html_to_markdown(
            "<p>![alt](x.png) no — <img src=\"y.png\" alt=\"pic\"> and <s>gone</s><br>next</p>",
        );
        assert!(md.contains("![pic](y.png)"));
        assert!(md.contains("~~gone~~"));
        assert!(md.contains("  \nnext"));
    }

    #[test]
    fn plain_text_passthrough() {
        assert_eq!(html_to_markdown("just text"), "just text\n");
        assert_eq!(html_to_markdown(""), "");
        assert_eq!(html_to_markdown("<p></p>"), "");
    }
    #[test]
    fn task_list_checkbox_state_kept() {
        // Regression (v14 F4): checked state used to be dropped,
        // flattening done/todo to plain bullets.
        let md = html_to_markdown(
            "<ul><li><input type=\"checkbox\" checked> doneTask</li>\
             <li><input type=\"checkbox\"> todoTask</li>\
             <li>plain</li></ul>",
        );
        assert_eq!(md, "- [x] doneTask\n- [ ] todoTask\n- plain\n");
        // GitHub shape: checked+disabled, label-wrapped, nested task.
        let md = html_to_markdown(
            "<ul><li class=\"task-list-item\"><input type=\"checkbox\" checked disabled> done\
             <ul><li><input type=\"checkbox\"> sub</li></ul></li>\
             <li><label><input type=\"checkbox\" checked=\"\"> wrapped</label></li></ul>",
        );
        assert_eq!(md, "- [x] done\n  - [ ] sub\n- [x] wrapped\n", "{md}");
        // The result re-parses as task items with the same states.
        let doc = crate::parse(&md, &crate::Extensions::default());
        let states: Vec<Option<bool>> = doc.blocks[0]
            .items
            .iter()
            .map(|i| i.checked)
            .collect();
        assert_eq!(states, vec![Some(true), Some(true)]);
        // Ordered task with a nested list: indent is the marker
        // width (`1. ` = 3), not the full `1. [x] ` width, which
        // broke the list on re-parse (v19).
        let md = html_to_markdown(
            "<ol><li><input type=\"checkbox\" checked> done\
             <ul><li>sub</li></ul></li><li>next</li></ol>",
        );
        assert_eq!(md, "1. [x] done\n   - sub\n2. next\n", "{md}");
        let doc = crate::parse(&md, &crate::Extensions::default());
        assert_eq!(doc.blocks.len(), 1, "one list block: {md}");
        // Standalone checkbox keeps its state inline.
        assert_eq!(
            html_to_markdown("<p><input type=\"checkbox\" checked> agreed</p>"),
            "[x] agreed\n"
        );
    }

    #[test]
    fn definition_list_kept() {
        // Regression (v14 F4): dt/dd used to concatenate with no
        // separator (`TermXDefX`).
        let md = html_to_markdown("<dl><dt>TermX</dt><dd>DefX</dd></dl>");
        assert_eq!(md, "TermX\n: DefX\n");
        // Two groups, shared terms, multiple definitions, div wrap.
        let md = html_to_markdown(
            "<dl><div><dt>T1</dt><dt>T2</dt><dd>D1</dd><dd>D2</dd></div>\
             <dt>T3</dt><dd><b>bold</b> def</dd></dl>",
        );
        assert_eq!(md, "T1\nT2\n: D1\n: D2\n\nT3\n: **bold** def\n", "{md}");
        // Re-parses as a definition list, not a paragraph.
        let doc = crate::parse(&md, &crate::Extensions::default());
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b.kind, crate::BlockKind::DefinitionList)),
            "{:?}",
            doc.blocks.iter().map(|b| &b.kind).collect::<Vec<_>>()
        );
    }

    #[test]
    fn titles_underline_and_table_align_kept() {
        let md = html_to_markdown(
            "<p><a href=\"https://e.com\" title=\"Tip\">x</a> <u>under</u>              <img src=\"a.png\" alt=\"A\" title=\"Cap\"></p>             <table><tr><th align=\"left\">L</th><th style=\"text-align:center\">C</th>             <th align=\"right\">R</th></tr><tr><td>1</td><td>2</td><td>3</td></tr></table>",
        );
        assert!(md.contains("[x](https://e.com \"Tip\")"), "{md}");
        assert!(md.contains("<u>under</u>"), "{md}");
        assert!(md.contains("![A](a.png \"Cap\")"), "{md}");
        assert!(md.contains("| :--- | :---: | ---: |"), "{md}");
    }

    #[test]
    fn math_mermaid_callout_footnote_kept() {
        let md = html_to_markdown(
            "<p>e <span class=\"katex\"><span class=\"katex-mathml\"><math><semantics>             <annotation encoding=\"application/x-tex\">x^2</annotation></semantics></math></span></span> f</p>             <script type=\"math/tex; mode=display\">\\frac{a}{b}</script>             <pre class=\"mermaid\">graph TD; A--&gt;B</pre>             <div class=\"markdown-alert markdown-alert-warning\">             <p class=\"markdown-alert-title\">Warning</p><p>careful</p></div>             <p>text<sup><a href=\"#fn-1\">1</a></sup></p>             <section class=\"footnotes\"><ol><li id=\"fn-1\"><p>note body</p></li></ol></section>",
        );
        assert!(md.contains("$x^2$"), "{md}");
        assert!(md.contains("$$\\frac{a}{b}$$"), "{md}");
        assert!(md.contains("```mermaid\ngraph TD; A-->B\n```"), "{md}");
        assert!(md.contains("> [!WARNING]\n> careful"), "{md}");
        assert!(md.contains("text[^1]"), "{md}");
        assert!(md.contains("[^1]: note body"), "{md}");
    }

    #[test]
    fn checkbox_scope_and_dl_in_li() {
        // Deep checkbox is content, not the item marker.
        let md = html_to_markdown(
            "<ul><li>item<blockquote><input type=\"checkbox\" checked> inner</blockquote></li></ul>",
        );
        assert!(!md.contains("- [x] item"), "{md}");
        // dl inside li keeps term/definition separation.
        let md = html_to_markdown(
            "<ul><li>head<dl><dt>Term</dt><dd>Def</dd></dl></li></ul>",
        );
        assert!(md.contains("Term"), "{md}");
        assert!(md.contains(": Def"), "{md}");
        assert!(!md.contains("TermDef"), "{md}");
    }

    #[test]
    fn mermaid_svg_callout_and_footnote_validation() {
        // Rendered mermaid svg: no tag-soup fence.
        let md = html_to_markdown(
            "<div class=\"mermaid\"><svg><text>graph</text><text>A</text></svg></div><p>after</p>",
        );
        assert!(!md.contains("```mermaid"), "{md}");
        assert!(md.contains("after"), "{md}");
        // Invalid callout kind is not copied into the marker.
        let md = html_to_markdown(
            "<div data-callout=\"evil]\n> injected\"><p>body</p></div>",
        );
        assert!(!md.contains("[!"), "{md}");
        assert!(md.contains("body"), "{md}");
        // Obsidian callout: title + fold carried on the marker.
        let md = html_to_markdown(
            "<div data-callout=\"note\" data-callout-fold=\"-\" class=\"callout\">\
             <div class=\"callout-title\"><div class=\"callout-title-inner\">My Title</div></div>\
             <div class=\"callout-content\"><p>body</p></div></div>",
        );
        assert!(md.contains("> [!NOTE]- My Title"), "{md}");
        assert!(md.contains("> body"), "{md}");
        // Footnote labels with marker-breaking chars are not
        // emitted as footnote markers.
        let md = html_to_markdown(
            "<p>x<sup><a href=\"#fn-a]b\">1</a></sup></p>\
             <section class=\"footnotes\"><ol><li id=\"fn-a b\"><p>note</p></li></ol></section>",
        );
        assert!(!md.contains("[^a"), "{md}");
    }

    #[test]
    fn deep_nesting_flattens_without_stack_overflow() {
        let n = 5000;
        let html = format!("{}hello{}", "<div>".repeat(n), "</div>".repeat(n));
        let md = html_to_markdown(&html);
        assert!(md.contains("hello"), "{md:.80}");
        let html = format!("{}hello{}", "<span>".repeat(n), "</span>".repeat(n));
        assert!(html_to_markdown(&html).contains("hello"));
    }
}
