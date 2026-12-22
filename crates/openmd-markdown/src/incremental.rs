//! Incremental and parallel parsing (v8).
//!
//! Two strategies share the same splice machinery:
//!
//! * [`parse_incremental`]: after a small edit to a large document,
//!   reparse only the blocks around the edit and splice them into the
//!   previous block list (shifting the source offsets of everything
//!   after the splice). Returns `None` whenever correctness cannot be
//!   guaranteed cheaply; the caller then falls back to a full parse.
//! * [`parse_parallel`]: for a large document, split at top-level ATX
//!   heading lines (preceded by a blank line, outside fenced code),
//!   parse the chunks on scoped threads, and merge. A heading at
//!   column 0 after a blank line ends every container construct
//!   (list, blockquote, footnote definition, table, HTML block), so
//!   the chunk boundary is a true block boundary. Also returns
//!   `None` when no safe split exists.
//!
//! The one document-global construct is the link reference
//! definition (`[label]: /url`): it is consumed by the parser
//! without producing a block, yet it changes how link spans resolve
//! anywhere in the document. The incremental path handles it:
//! definitions are extracted exactly (pulldown-cmark's first pass,
//! so lookalikes in code blocks do not count), the slice is reparsed
//! with the new definitions attached so references inside it
//! resolve, and when a definition is added/removed/changed the
//! slice expands to cover every block that references the changed
//! label. If that expansion exceeds the slice-size cap (usages
//! scattered across a huge document) it falls back to a full parse.
//! The parallel path extracts the definitions once and attaches them
//! to every chunk parse (v13), so it no longer refuses such documents.

use crate::{parse_single_impl, Block, Extensions, Footnote, HeadingInfo, ParsedDoc};
use std::collections::HashMap;

/// Result of a successful incremental reparse, including where the
/// block list was spliced so callers can splice parallel per-block
/// caches (measured heights) the same way.
pub struct IncrementalParse {
    pub doc: ParsedDoc,
    /// Index of the first replaced block in the old block list.
    pub first: usize,
    /// Number of old blocks replaced.
    pub removed: usize,
    /// Number of new blocks inserted at `first`.
    pub inserted: usize,
}

/// Strip container markers (blockquote `>`, list bullets / ordered
/// markers, each with up to 3 spaces of indent) from the start of a
/// line, returning what a block inside those containers would see.
/// `None` when the indent is 4+ spaces (indented code, not a
/// container).
fn strip_containers(line: &str) -> Option<&str> {
    let mut s = line;
    loop {
        let indent = s.len() - s.trim_start_matches(' ').len();
        if indent > 3 {
            return None;
        }
        s = &s[indent..];
        if let Some(rest) = s.strip_prefix('>') {
            s = rest.strip_prefix(' ').unwrap_or(rest);
            continue;
        }
        // List marker: `-`/`*`/`+` or up to 9 digits + `.`/`)`,
        // followed by a space (or end of line).
        let bytes = s.as_bytes();
        let marker_len = if matches!(bytes.first(), Some(b'-' | b'*' | b'+')) {
            Some(1)
        } else {
            let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
            if (1..=9).contains(&digits)
                && matches!(bytes.get(digits), Some(b'.' | b')'))
            {
                Some(digits + 1)
            } else {
                None
            }
        };
        if let Some(n) = marker_len {
            let rest = &s[n..];
            if rest.is_empty() || rest.starts_with([' ', '\t']) {
                s = rest.trim_start_matches([' ', '\t']);
                continue;
            }
        }
        return Some(s);
    }
}

/// Does `text` contain anything that looks like a link reference
/// definition? Conservative line scan: up to 3 leading spaces,
/// optional blockquote/list markers, then `[label]:` where the
/// label does not start with `^` (footnote definitions are real
/// blocks and are handled by the splice). Multi-line labels
/// (`[a\nb]: /url`) are caught by looking back a few lines for an
/// unclosed `[`. False positives (a definition lookalike inside a
/// fenced code block) only cost the exact extraction; false
/// negatives would be unsound, so the scan stays generous.
pub fn has_reference_definitions(text: &str) -> bool {
    // Search for "]:" occurrences (std's substring search is
    // memchr-accelerated) and check the line context of each;
    // documents without any reference-style syntax scan in well
    // under a millisecond even at 5 MB.
    let mut from = 0;
    while let Some(rel) = text[from..].find("]:") {
        let at = from + rel;
        // Start of the line containing this "]:".
        let line_start = text[..at].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line = &text[line_start..at];
        if let Some(s) = strip_containers(line) {
            if s.starts_with('[') && !s.starts_with("[^") && s.len() > 1 {
                return true;
            }
        }
        // Multi-line label: the `]:` line is a continuation, so
        // look back over the preceding non-blank lines for one that
        // opens a `[` without closing it (and is not a footnote
        // definition). The bound is in bytes, not lines: a legal
        // label is at most 999 chars, but spread one char per line
        // (plus container markers) that is thousands of lines/bytes
        // — a 32-line cap missed 40-line labels, which poisoned the
        // incremental ref-def cache (v13 review 4). 8 KiB of
        // lookback covers any legal label with room to spare and
        // still bounds the scan on pathological `]:` spam.
        if !line.contains('[') {
            let mut end = line_start;
            while line_start - end <= 8 * 1024 {
                if end == 0 {
                    break;
                }
                let prev_end = end - 1; // the '\n'
                let prev_start = text[..prev_end]
                    .rfind('\n')
                    .map(|i| i + 1)
                    .unwrap_or(0);
                let prev = &text[prev_start..prev_end];
                if prev.trim().is_empty() {
                    break;
                }
                if let Some(s) = strip_containers(prev) {
                    if s.starts_with('[') && !s.starts_with("[^") && !s.contains(']') {
                        return true;
                    }
                }
                end = prev_start;
            }
        }
        from = at + 2;
    }
    false
}

/// One link reference definition: destination and optional title
/// (the label is the map key's companion, kept in original form for
/// re-emitting the definition into a slice parse).
#[derive(Clone, PartialEq, Eq, Debug)]
struct RefDefInfo {
    dest: String,
    title: Option<String>,
}

/// Normalised label -> (original label, definition). Normalisation
/// matches CommonMark label matching closely enough for change
/// detection: whitespace runs collapse, case folds.
type RefDefs = HashMap<String, (String, RefDefInfo)>;

fn normalize_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Extract the document's real reference definitions via
/// pulldown-cmark's first pass (the same parser the full parse
/// uses, so definitions in blockquotes/lists count and lookalikes
/// in code blocks / inline code do not). First definition of a
/// label wins, as in CommonMark. This is O(document) but only runs
/// when the text contains `]:` at all; documents without reference
/// syntax keep the fast path untouched.
fn extract_ref_defs(text: &str, ext: &Extensions) -> RefDefs {
    let parser = pulldown_cmark::Parser::new_ext(text, crate::parser_options(ext));
    parser
        .reference_definitions()
        .iter()
        .map(|(label, def)| {
            (
                normalize_label(label),
                (
                    label.to_string(),
                    RefDefInfo {
                        dest: def.dest.to_string(),
                        title: def.title.as_ref().map(|t| t.to_string()),
                    },
                ),
            )
        })
        .collect()
}

/// The definitions cached on a [`ParsedDoc`] as the working map.
fn ref_defs_from_doc(doc: &ParsedDoc) -> RefDefs {
    doc.ref_defs
        .iter()
        .map(|d| {
            (
                normalize_label(&d.label),
                (
                    d.label.clone(),
                    RefDefInfo {
                        dest: d.dest.clone(),
                        title: d.title.clone(),
                    },
                ),
            )
        })
        .collect()
}

/// The working map back to the sorted cache form stored on a doc.
fn ref_defs_to_doc(defs: &RefDefs) -> Vec<crate::RefDef> {
    let mut out: Vec<crate::RefDef> = defs
        .values()
        .map(|(label, info)| crate::RefDef {
            label: label.clone(),
            dest: info.dest.clone(),
            title: info.title.clone(),
        })
        .collect();
    out.sort_by(|a, b| a.label.cmp(&b.label));
    out
}

/// Could the edit between the diff ranges have changed the
/// document's reference definitions without touching a definition
/// line itself? The touched lines (expanded to whole lines in both
/// texts) are checked for definition syntax and for constructs
/// that change what counts as a definition further down: fences,
/// HTML comments/blocks, YAML metadata fences and display-math
/// fences. When none are present, the old definitions are still
/// the new definitions and the O(document) extraction is skipped
/// entirely — the common typing case, even in a document full of
/// reference links. Anything suspicious falls back to one exact
/// extraction of the new text (the old side always comes from the
/// cache on the old doc).
fn edit_may_change_ref_defs(
    old_text: &str,
    new_text: &str,
    edit_start: usize,
    edit_end_old: usize,
    edit_end_new: usize,
) -> bool {
    fn touched_lines(text: &str, start: usize, end: usize) -> &str {
        // Whole lines touched by the edit, plus two lines each
        // side: a definition's destination/title may sit on the
        // line after `[label]:`, and a multi-line label's `]:`
        // may sit on the line after the edited label text.
        let mut line_start = text[..start.min(text.len())]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        for _ in 0..2 {
            if line_start > 0 {
                line_start = text[..line_start - 1]
                    .rfind('\n')
                    .map(|i| i + 1)
                    .unwrap_or(0);
            }
        }
        let mut line_end = text[end.min(text.len())..]
            .find('\n')
            .map(|i| end + i)
            .unwrap_or(text.len());
        for _ in 0..2 {
            if line_end < text.len() {
                line_end = text[line_end + 1..]
                    .find('\n')
                    .map(|i| line_end + 1 + i)
                    .unwrap_or(text.len());
            }
        }
        &text[line_start..line_end]
    }
    // A definition's destination/title may sit many lines below
    // `[label]:` (a title can span arbitrarily many lines), and a
    // multi-line label's `]:` may sit many lines below the edited
    // label text — the ±2-line window below cannot reach either
    // (v13 review 4: editing line 4 of a 4-line title left the
    // cached title stale). Neither a label nor a title may cross a
    // blank line, so scan the whole blank-line-delimited block
    // around the edit for `]:`. The scan is capped; a block larger
    // than the cap is treated as suspicious rather than scanned
    // forever (correctness over the extraction saving).
    fn same_block_has_ref_marker(text: &str, start: usize, end: usize) -> bool {
        fn is_separator(line: &str) -> bool {
            // Blank, or a blank blockquote line (`>`, `> >`, …).
            line.trim().trim_start_matches(['>', ' ', '\t']).is_empty()
        }
        const MAX_LINES: usize = 256;
        const MAX_BYTES: usize = 64 * 1024;
        let start = start.min(text.len());
        let end = end.min(text.len());
        // Backwards from the edit's first line.
        let mut line_start = text[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let mut scanned = 0usize;
        loop {
            let line_end = text[line_start..]
                .find('\n')
                .map(|i| line_start + i)
                .unwrap_or(text.len());
            let line = &text[line_start..line_end];
            if line.contains("]:") {
                return true;
            }
            if line_start == 0 {
                break;
            }
            let prev_end = line_start - 1;
            let prev_start = text[..prev_end].rfind('\n').map(|i| i + 1).unwrap_or(0);
            if is_separator(&text[prev_start..prev_end]) {
                break;
            }
            scanned += 1;
            if scanned > MAX_LINES || start - prev_start > MAX_BYTES {
                return true;
            }
            line_start = prev_start;
        }
        // Forwards from the edit's last line.
        let mut line_end = text[end..].find('\n').map(|i| end + i).unwrap_or(text.len());
        let mut scanned = 0usize;
        loop {
            let line_start = text[..line_end].rfind('\n').map(|i| i + 1).unwrap_or(0);
            if text[line_start..line_end].contains("]:") {
                return true;
            }
            if line_end >= text.len() {
                break;
            }
            let next_start = line_end + 1;
            let next_end = text[next_start..]
                .find('\n')
                .map(|i| next_start + i)
                .unwrap_or(text.len());
            if is_separator(&text[next_start..next_end]) {
                break;
            }
            scanned += 1;
            if scanned > MAX_LINES || next_end - end > MAX_BYTES {
                return true;
            }
            line_end = next_end;
        }
        false
    }
    if same_block_has_ref_marker(old_text, edit_start, edit_end_old)
        || same_block_has_ref_marker(new_text, edit_start, edit_end_new)
    {
        return true;
    }
    for region in [
        touched_lines(old_text, edit_start, edit_end_old),
        touched_lines(new_text, edit_start, edit_end_new),
    ] {
        if region.contains("]:")
            || region.contains("```")
            || region.contains("~~~")
            || region.contains("<!--")
            || region.contains("-->")
            || region.contains("$$")
        {
            return true;
        }
        for line in region.lines() {
            let t = line.trim();
            if t == "---" || t == "+++" || t == "..." || t.starts_with('<') {
                return true;
            }
            // A container/indent change on a neighbouring line can
            // move a definition into or out of a list/quote/code
            // block without touching the definition line itself.
            let indent = line.len() - line.trim_start_matches(' ').len();
            if indent >= 4 {
                return true;
            }
            if let Some(stripped) = strip_containers(line) {
                if stripped.len() != line.trim_start_matches(' ').len() {
                    return true;
                }
                if stripped.starts_with('[') {
                    return true;
                }
            }
        }
    }
    false
}

/// Labels whose definition was added, removed, or changed
/// (destination or title) between the two maps.
fn changed_labels(old: &RefDefs, new: &RefDefs) -> Vec<String> {
    let mut changed: Vec<String> = Vec::new();
    for (label, (_, info)) in new {
        if old.get(label).map(|(_, i)| i) != Some(info) {
            changed.push(label.clone());
        }
    }
    for label in old.keys() {
        if !new.contains_key(label) {
            changed.push(label.clone());
        }
    }
    changed
}

/// Re-emit definitions as Markdown, one per line, for attaching to
/// a slice parse. Angle-bracket destinations and quoted titles keep
/// spaces intact; brackets/backslashes are escaped.
fn ref_defs_text(defs: &RefDefs) -> String {
    let mut entries: Vec<&(String, RefDefInfo)> = defs.values().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = String::new();
    for (label, info) in entries {
        let label: String = label
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace('\\', "\\\\")
            .replace('[', "\\[")
            .replace(']', "\\]");
        let dest = info
            .dest
            .replace('\\', "\\\\")
            .replace('<', "\\<")
            .replace('>', "\\>")
            .replace('\n', "%0A");
        out.push_str(&format!("[{label}]: <{dest}>"));
        if let Some(title) = &info.title {
            let title = title.replace('\\', "\\\\").replace('"', "\\\"");
            out.push_str(&format!(" \"{title}\""));
        }
        out.push('\n');
    }
    out
}

/// Does this block's source reference any of `labels`? Bracket
/// contents are compared normalised (whitespace collapsed, escapes
/// resolved), which covers full `[text][label]`, collapsed
/// `[label][]`, shortcut `[label]`, and image forms. Labels that
/// themselves contain brackets fall back to a substring search.
/// False positives only widen the slice; false negatives would be
/// unsound, so the scan is deliberately generous (it also matches
/// definition lines and inline-link text).
fn block_references_labels(block: &Block, labels: &[String]) -> bool {
    let source = &block.source;
    for label in labels {
        if label.contains('[') && source.to_lowercase().contains(label.as_str()) {
            return true;
        }
    }
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] != b'[' {
            i += 1;
            continue;
        }
        // Find the matching unescaped ']'.
        let mut j = i + 1;
        while j < bytes.len() {
            if bytes[j] == b'\\' {
                j += 2;
                continue;
            }
            if bytes[j] == b']' {
                break;
            }
            j += 1;
        }
        if j >= bytes.len() {
            break;
        }
        let content = &source[i + 1..j];
        let unescaped: String = {
            let mut s = String::with_capacity(content.len());
            let mut chars = content.chars();
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    if let Some(next) = chars.next() {
                        s.push(next);
                    }
                } else {
                    s.push(ch);
                }
            }
            s
        };
        if labels.contains(&normalize_label(&unescaped)) {
            return true;
        }
        i = j + 1;
    }
    false
}

/// Parse a slice with the document's (new) reference definitions
/// attached, returning a doc whose offsets are relative to the
/// slice start. Definitions normally go after the slice (forward
/// references resolve, and a leading YAML metadata block stays
/// first); they go before it only when the slice contains a
/// shadowed duplicate definition that would otherwise win over the
/// document's first definition. `None` when the attached
/// definitions would contaminate the slice (an unclosed fence /
/// comment / metadata block swallowing them, a slice-local
/// definition the document does not have, …): the caller expands
/// the slice or falls back to a full parse. `at_doc_start` says
/// the slice begins at the true document start (offset 0), the
/// only place empty front matter may merge (dyn9 review P2-1);
/// a mid-document slice opening with `---\n\n---` is two
/// thematic breaks.
fn parse_slice_with_defs(
    slice: &str,
    defs: &RefDefs,
    ext: &Extensions,
    at_doc_start: bool,
) -> Option<ParsedDoc> {
    if defs.is_empty() {
        return Some(parse_single_impl(slice, ext, false, at_doc_start));
    }
    let slice_defs = extract_ref_defs(slice, ext);
    if slice_defs.keys().any(|label| !defs.contains_key(label)) {
        // A definition that only exists in slice context: its
        // resolution cannot be reproduced soundly here.
        return None;
    }
    let shadowed_duplicate = slice_defs
        .iter()
        .any(|(label, (_, info))| defs.get(label).map(|(_, g)| g) != Some(info));
    let defs_text = ref_defs_text(defs);
    if shadowed_duplicate {
        // Prefix the winning definitions so they beat the duplicate
        // inside the slice. Unsafe when the slice opens with a
        // metadata block, which must stay at the very start.
        if slice.starts_with("---\n")
            || slice.starts_with("---\r\n")
            || slice.starts_with("+++\n")
            || slice.starts_with("+++\r\n")
        {
            return None;
        }
        let prefix = format!("{defs_text}\n");
        let text = format!("{prefix}{slice}");
        let mut doc = parse_single_impl(&text, ext, false, false);
        let base = prefix.len();
        if doc.blocks.iter().any(|b| b.source_start < base)
            || doc.headings.iter().any(|h| h.source_start < base)
            || doc.footnotes.iter().any(|f| f.source_start < base)
        {
            return None;
        }
        for b in &mut doc.blocks {
            shift_block(b, -(base as i64));
        }
        for h in &mut doc.headings {
            shift_heading(h, -(base as i64));
        }
        for f in &mut doc.footnotes {
            shift_footnote(f, -(base as i64));
        }
        Some(doc)
    } else {
        let text = format!("{slice}\n\n{defs_text}");
        let doc = parse_single_impl(&text, ext, false, at_doc_start);
        // Contamination: a block reaching into the appended
        // definitions (unclosed fence/comment/metadata/math), or a
        // block born inside them (a definition that failed to be
        // consumed), means the slice parse diverged from the full
        // parse.
        if doc
            .blocks
            .iter()
            .any(|b| b.source_start >= slice.len() || b.source_end > slice.len())
            || doc.headings.iter().any(|h| h.source_start >= slice.len())
            || doc.footnotes.iter().any(|f| f.source_start >= slice.len())
        {
            return None;
        }
        Some(doc)
    }
}

/// Shift every source offset inside a block by `delta` bytes.
fn shift_block(block: &mut Block, delta: i64) {
    fn sh(v: &mut usize, delta: i64) {
        *v = (*v as i64 + delta).max(0) as usize;
    }
    sh(&mut block.source_start, delta);
    sh(&mut block.source_end, delta);
    for span in &mut block.spans {
        sh(&mut span.source_start, delta);
        sh(&mut span.source_end, delta);
    }
    for child in &mut block.children {
        shift_block(child, delta);
    }
    for item in &mut block.items {
        sh(&mut item.source_start, delta);
        sh(&mut item.source_end, delta);
        for span in &mut item.spans {
            sh(&mut span.source_start, delta);
            sh(&mut span.source_end, delta);
        }
        for child in &mut item.children {
            shift_block(child, delta);
        }
    }
    for row in &mut block.rows {
        for cell in row {
            for span in cell {
                sh(&mut span.source_start, delta);
                sh(&mut span.source_end, delta);
            }
        }
    }
}

fn shift_heading(h: &mut HeadingInfo, delta: i64) {
    h.source_start = (h.source_start as i64 + delta).max(0) as usize;
}

fn shift_footnote(f: &mut Footnote, delta: i64) {
    f.source_start = (f.source_start as i64 + delta).max(0) as usize;
    for span in &mut f.spans {
        span.source_start = (span.source_start as i64 + delta).max(0) as usize;
        span.source_end = (span.source_end as i64 + delta).max(0) as usize;
    }
}

/// Common prefix/suffix diff: returns `(edit_start, edit_end_old,
/// edit_end_new)` byte ranges, adjusted to char boundaries.
fn diff_range(old: &str, new: &str) -> (usize, usize, usize) {
    let ob = old.as_bytes();
    let nb = new.as_bytes();
    // Common prefix, compared in chunks (memcmp) then bytewise.
    let max_prefix = ob.len().min(nb.len());
    let mut start = 0;
    while start + 8192 <= max_prefix && ob[start..start + 8192] == nb[start..start + 8192] {
        start += 8192;
    }
    while start < max_prefix && ob[start] == nb[start] {
        start += 1;
    }
    while start > 0 && (!old.is_char_boundary(start) || !new.is_char_boundary(start)) {
        start -= 1;
    }
    // Common suffix, same approach from the end.
    let mut end_old = ob.len();
    let mut end_new = nb.len();
    while end_old >= start + 8192
        && end_new >= start + 8192
        && ob[end_old - 8192..end_old] == nb[end_new - 8192..end_new]
    {
        end_old -= 8192;
        end_new -= 8192;
    }
    while end_old > start && end_new > start && ob[end_old - 1] == nb[end_new - 1] {
        end_old -= 1;
        end_new -= 1;
    }
    while end_old < ob.len()
        && (!old.is_char_boundary(end_old) || !new.is_char_boundary(end_new))
    {
        end_old += 1;
        end_new += 1;
    }
    (start, end_old, end_new)
}

/// Is the gap between two consecutive blocks "clean" — i.e. does it
/// contain a blank line, so no construct can span across it (other
/// than the container kinds handled by expansion in
/// [`parse_incremental`])?
fn gap_is_clean(text: &str, from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    let gap = &text[from..to];
    // Two newlines with only spaces/tabs/CR between them.
    let bytes = gap.as_bytes();
    let mut seen_newline = false;
    for &b in bytes {
        match b {
            b'\n' => {
                if seen_newline {
                    return true;
                }
                seen_newline = true;
            }
            b' ' | b'\t' | b'\r' => {}
            _ => return false,
        }
    }
    false
}

/// Block kinds that can absorb following content across a blank line
/// (loose lists, blockquotes, footnote definitions). When such a
/// block neighbours the reparse slice, the slice must include it, or
/// an edit that adds `>`/indentation could merge the slice into it
/// in a full parse but not in the slice parse.
fn absorbs_following(block: &Block) -> bool {
    use crate::BlockKind::*;
    matches!(
        block.kind,
        List { .. } | BlockQuote | Callout { .. } | FootnoteDef { .. }
    )
}

/// Front matter as the full parser derives it: the keys of the
/// last YAML metadata block in the document (pulldown recognises
/// metadata blocks after any blank line, not only at the start).
fn front_matter_of(blocks: &[Block]) -> crate::FrontMatter {
    blocks
        .iter()
        .rev()
        .find(|b| matches!(b.kind, crate::BlockKind::Yaml))
        .map(|b| crate::parse_front_matter(&b.source))
        .unwrap_or_default()
}

/// Is a YAML metadata block properly closed (ends with a fence line)?
fn yaml_closed(block: &Block) -> bool {
    block.source.lines().count() >= 2
        && block.source.lines().last().is_some_and(|l| {
            let l = l.trim();
            l == "---" || l == "..."
        })
}

/// Is this code block's fence unclosed (the block runs to the end of
/// the text it was parsed from)? Indented code blocks return false.
fn fence_unclosed(block: &Block) -> bool {
    let mut lines = block.source.lines();
    let Some(first) = lines.next() else {
        return false;
    };
    let trimmed = first.trim_start_matches(' ');
    if first.len() - trimmed.len() > 3 {
        return false;
    }
    if !(trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
        return false;
    }
    let ch = trimmed.as_bytes()[0];
    let open_run = trimmed.bytes().take_while(|&b| b == ch).count();
    for line in lines {
        let t = line.trim();
        if t.len() >= open_run && t.bytes().all(|b| b == ch) {
            return false; // closing fence found
        }
    }
    true
}

/// Could the slice's last block merge with (or swallow) the block
/// after the slice in a full parse? See the expand-and-reparse loop
/// in [`parse_incremental`].
fn slice_tail_merges(slice_doc: &ParsedDoc, next: &Block) -> bool {
    use crate::BlockKind::*;
    let Some(tail) = slice_doc.blocks.last() else {
        return false;
    };
    match &tail.kind {
        CodeBlock { .. } | Diagram { .. } => {
            fence_unclosed(tail)
                // Indented code blocks merge across blank lines.
                || (matches!(tail.kind, CodeBlock { lang: None })
                    && matches!(next.kind, CodeBlock { lang: None }))
        }
        Html => {
            // Unclosed comment swallows what follows.
            match tail.source.rfind("<!--") {
                Some(at) => !tail.source[at..].contains("-->"),
                None => false,
            }
        }
        Paragraph => {
            // Unclosed display-math fence.
            let t = tail.source.trim();
            (t.starts_with("$$") && !(t.len() > 2 && t.ends_with("$$")))
                || (t.starts_with("\\[") && !t.ends_with("\\]"))
        }
        BlockQuote | Callout { .. } => {
            matches!(next.kind, BlockQuote | Callout { .. })
        }
        List { .. } => matches!(next.kind, List { .. }),
        FootnoteDef { .. } => true,
        Yaml => !yaml_closed(tail),
        _ => false,
    }
}

/// Reparse only the neighbourhood of the edit between `old_text` and
/// `new_text`, splicing into `old` (the parse of `old_text`).
///
/// Link reference definitions are handled (see the module docs):
/// the slice reparses with the new definitions attached, and a
/// changed definition expands the slice over every referencing
/// block.
///
/// Returns `None` (caller falls back to a full parse) when:
/// - the edit is large (slice would exceed 256 KiB or a quarter of
///   the document) — including a definition change whose usages
///   are scattered wider than that,
/// - the document is small enough that a full parse is already fast
///   (the caller decides; this function still works).
pub fn parse_incremental(
    mut old: ParsedDoc,
    old_text: &str,
    new_text: &str,
    ext: &Extensions,
) -> Option<IncrementalParse> {
    if old_text == new_text {
        let first = old.blocks.len();
        return Some(IncrementalParse {
            doc: old,
            first,
            removed: 0,
            inserted: 0,
        });
    }
    // Document-level TeX (macros / labels / equation numbering) is
    // transformed in place by the full parse: the old blocks already
    // carry expanded macros, injected \setcounter pins and resolved
    // \refs, and a slice reparse cannot know the macro table /
    // counter state at its position. Splicing would leave stale
    // expansions and numbering outside the slice, so decline and
    // let the caller do a full parse. Cost: documents using these
    // markers reparse fully per edit commit (the same path `parse`
    // already forces single-threaded); documents without them keep
    // the incremental fast path. The marker scan is a substring
    // search over both texts, well under a millisecond at 5 MB.
    if ext.inline_math
        && (crate::has_document_tex(old_text) || crate::has_document_tex(new_text))
    {
        return None;
    }
    // Non-strict parsing rewrites the source before parsing
    // (D-09); slice offsets would not line up with the
    // rewritten text. Full parse instead.
    if !ext.strict {
        return None;
    }
    if old.blocks.is_empty() {
        return None;
    }
    // Structured footnote references can only exist in `old` if it
    // had definitions (a finalized parse downgrades references
    // whose definition is gone), so with no definitions on either
    // side the whole-document finalize walk is a no-op and skipped.
    let old_had_footnotes = !old.footnotes.is_empty();
    let (edit_start, edit_end_old, edit_end_new) = diff_range(old_text, new_text);
    // Reference definitions. The old side comes from the cache the
    // parse stored on the old doc — never re-extracted. The new
    // side is the same cache when the edit cannot have changed any
    // definition (see `edit_may_change_ref_defs`), empty when the
    // new text has no definition-shaped line at all (footnote
    // definitions and code-block lookalikes no longer trigger the
    // extraction — the old `contains("]:")` trigger fired on every
    // footnote), and one exact extraction otherwise.
    let old_defs = ref_defs_from_doc(&old);
    let new_defs = if !has_reference_definitions(new_text) {
        RefDefs::new()
    } else if !edit_may_change_ref_defs(
        old_text,
        new_text,
        edit_start,
        edit_end_old,
        edit_end_new,
    ) {
        old_defs.clone()
    } else {
        extract_ref_defs(new_text, ext)
    };
    let changed = changed_labels(&old_defs, &new_defs);
    let blocks = &old.blocks;

    // Blocks touching the edit (including neighbours when the edit
    // sits in the gap between two blocks).
    let mut first = blocks
        .iter()
        .position(|b| b.source_end >= edit_start)
        .unwrap_or(blocks.len() - 1);
    let mut last = blocks
        .iter()
        .rposition(|b| b.source_start <= edit_end_old)
        .unwrap_or(0);
    if last < first {
        // Edit entirely inside a gap: include both neighbours.
        std::mem::swap(&mut first, &mut last);
    }
    // Margin: two blocks on each side, so boundary merges (setext
    // headings, indented code, list continuation) are re-evaluated
    // inside the slice.
    first = first.saturating_sub(2);
    last = (last + 2).min(blocks.len() - 1);
    // A changed definition invalidates every block that references
    // its label, however far from the edit: expand the slice to
    // cover them all (the size cap below refuses when they are
    // scattered across a huge document, and the caller then does a
    // full parse — still correct, just not incremental).
    if !changed.is_empty() {
        for (idx, block) in blocks.iter().enumerate() {
            if block_references_labels(block, &changed) {
                first = first.min(idx);
                last = last.max(idx);
            }
        }
    }

    let delta = new_text.len() as i64 - old_text.len() as i64;
    // Expand-and-reparse loop: boundaries must be clean, and the
    // slice's last block must not be an open-ended construct (an
    // unclosed fence the edit created would swallow following blocks
    // in a full parse but end at the slice end here) or a kind that
    // merges with the following block across the blank-line gap
    // (quote+quote, list+list, indented code+indented code).
    let (slice_start_old, slice_end_old, mut slice_doc) = loop {
        // Expand until both slice boundaries are clean: document
        // start/end, or a blank-line gap whose outside neighbour
        // cannot absorb the slice.
        loop {
            let mut grew = false;
            if first > 0 {
                let prev = &blocks[first - 1];
                let clean =
                    gap_is_clean(old_text, prev.source_end, blocks[first].source_start)
                        && !absorbs_following(prev);
                if !clean {
                    first -= 1;
                    grew = true;
                }
            }
            if last + 1 < blocks.len() {
                let next = &blocks[last + 1];
                let clean =
                    gap_is_clean(old_text, blocks[last].source_end, next.source_start)
                        && !absorbs_following(&blocks[last]);
                if !clean {
                    last += 1;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }

        // Slice from the start of the first block's line: an
        // indented code block's source_start points past its indent,
        // and slicing there would turn it into a paragraph.
        let slice_start_old = if first == 0 {
            0
        } else {
            let s = blocks[first].source_start;
            old_text[..s].rfind('\n').map(|i| i + 1).unwrap_or(0)
        };
        let slice_end_old = if last + 1 == blocks.len() {
            old_text.len()
        } else {
            blocks[last].source_end
        };
        // The edit must lie inside the slice (it does by
        // construction, unless it sits in the leading/trailing gap
        // of the document).
        if edit_start < slice_start_old || edit_end_old > slice_end_old {
            return None;
        }
        let slice_end_new = (slice_end_old as i64 + delta) as usize;
        if slice_end_new > new_text.len() || slice_start_old > slice_end_new {
            return None;
        }
        let slice_len = slice_end_new - slice_start_old;
        if slice_len > 256 * 1024
            || (slice_len * 4 > new_text.len().max(1) && new_text.len() > 64 * 1024)
        {
            return None;
        }
        let slice = &new_text[slice_start_old..slice_end_new];
        let Some(doc) =
            parse_slice_with_defs(slice, &new_defs, ext, slice_start_old == 0)
        else {
            // Attached definitions contaminated the slice (e.g. an
            // unclosed fence swallowing them): swallow more blocks
            // and retry, or refuse at the document end.
            if last + 1 < blocks.len() {
                last = (last + 4).min(blocks.len() - 1);
                continue;
            }
            return None;
        };
        if last + 1 < blocks.len() {
            let next = &blocks[last + 1];
            if slice_tail_merges(&doc, next) {
                // Swallow more blocks and retry; the slice-size cap
                // above eventually refuses pathological cases.
                last = (last + 4).min(blocks.len() - 1);
                continue;
            }
            // A YAML metadata block whose closing fence the edit
            // removed (or moved) extends to the next `---` in a
            // full parse, however far away that is. If the slice
            // starts with a `---` line, its first block must be a
            // properly closed YAML block; otherwise expand.
            if slice.starts_with("---\n") || slice.starts_with("---\r\n") {
                let closed = doc.blocks.first().is_some_and(|b| {
                    matches!(b.kind, crate::BlockKind::Yaml) && yaml_closed(b)
                });
                if !closed {
                    last = (last + 4).min(blocks.len() - 1);
                    continue;
                }
            }
        }
        break (slice_start_old, slice_end_old, doc);
    };
    for b in &mut slice_doc.blocks {
        shift_block(b, slice_start_old as i64);
    }
    for h in &mut slice_doc.headings {
        shift_heading(h, slice_start_old as i64);
    }
    for f in &mut slice_doc.footnotes {
        shift_footnote(f, slice_start_old as i64);
    }
    // A structured reference in the slice whose definition was
    // nested past the depth cap (degraded to raw text, never
    // registered) must still finalize so it downgrades to
    // literal `[^label]`; neither footnote list shows it. Only
    // the slice is scanned: structured references carried over
    // from the old document imply `old_had_footnotes`.
    let slice_has_footnote_ref =
        crate::has_structured_footnote_ref(&slice_doc.blocks);

    // Splice blocks in place: drain the replaced range, shift the
    // tail's offsets, insert the slice's blocks. No cloning of the
    // untouched majority of the document.
    let removed = last + 1 - first;
    let inserted = slice_doc.blocks.len();
    let mut new_blocks = std::mem::take(&mut old.blocks);
    if delta != 0 {
        for b in &mut new_blocks[first + removed..] {
            shift_block(b, delta);
        }
    }
    // One memmove of the tail instead of drain + split_off into a
    // fresh Vec + two extends (which moved every tail block twice
    // and allocated per edit).
    new_blocks.splice(first..first + removed, slice_doc.blocks);

    // Splice heading/footnote indexes by source position: entries
    // before the slice stay, entries inside are replaced by the
    // slice's, entries after shift by delta.
    let mut headings: Vec<HeadingInfo> =
        Vec::with_capacity(old.headings.len() + slice_doc.headings.len());
    for h in old.headings.drain(..) {
        if h.source_start < slice_start_old {
            headings.push(h);
        } else if h.source_start >= slice_end_old {
            let mut h = h;
            shift_heading(&mut h, delta);
            // Inserted after the slice's headings below via a
            // two-pass merge: collect tail entries separately.
            headings.push(h);
        }
    }
    // The drain above kept before+after in order; splice the
    // slice's headings in at the boundary position.
    let boundary = headings
        .iter()
        .position(|h| h.source_start >= slice_start_old)
        .unwrap_or(headings.len());
    let tail_h: Vec<HeadingInfo> = headings.split_off(boundary);
    headings.extend(slice_doc.headings);
    headings.extend(tail_h);

    let mut footnotes: Vec<Footnote> =
        Vec::with_capacity(old.footnotes.len() + slice_doc.footnotes.len());
    for f in old.footnotes.drain(..) {
        if f.source_start < slice_start_old {
            footnotes.push(f);
        } else if f.source_start >= slice_end_old {
            let mut f = f;
            shift_footnote(&mut f, delta);
            footnotes.push(f);
        }
    }
    let boundary = footnotes
        .iter()
        .position(|f| f.source_start >= slice_start_old)
        .unwrap_or(footnotes.len());
    let tail_f: Vec<Footnote> = footnotes.split_off(boundary);
    footnotes.extend(slice_doc.footnotes);
    footnotes.extend(tail_f);

    let front_matter = front_matter_of(&new_blocks);

    let mut doc = ParsedDoc {
        blocks: new_blocks,
        headings,
        footnotes,
        front_matter,
        ref_defs: ref_defs_to_doc(&new_defs),
    };
    if old_had_footnotes || !doc.footnotes.is_empty() || slice_has_footnote_ref {
        crate::finalize_footnotes(&mut doc);
    }
    Some(IncrementalParse {
        doc,
        first,
        removed,
        inserted,
    })
}

/// HTML block kinds that do NOT end at a blank line (CommonMark
/// types 1/3/4/5) and the terminator that ends each. Type 2
/// (comment) is tracked separately; types 6/7 end at a blank line.
#[derive(Clone, Copy, PartialEq)]
enum HtmlRaw {
    /// `<pre>`/`<script>`/`<style>`/`<textarea>`: ends at the
    /// matching lowercase `</tag` (pulldown-cmark's terminator is
    /// case-sensitive: `<PRE>…</PRE>` runs to EOF).
    Tag(&'static str),
    /// `<? … ?>`
    ProcessingInstruction,
    /// `<!DOCTYPE … >` (any `<!` + ASCII letter)
    Declaration,
    /// `<![CDATA[ … ]]>`
    Cdata,
}

impl HtmlRaw {
    /// Does `line` contain this block's terminator?
    fn terminated_by(&self, line: &str) -> bool {
        match self {
            HtmlRaw::Tag(tag) => line.contains(&format!("</{tag}")),
            HtmlRaw::ProcessingInstruction => line.contains("?>"),
            HtmlRaw::Declaration => line.contains('>'),
            HtmlRaw::Cdata => line.contains("]]>"),
        }
    }
}

/// If `trimmed` (≤3 spaces indent already checked by the caller)
/// opens a blank-line-proof HTML block, which kind? Container
/// markers are stripped first: a `<pre>` inside a list/quote still
/// swallows following heading-looking lines, and treating it as a
/// raw block when it is not one only costs parallelism.
fn html_raw_opener(trimmed: &str) -> Option<HtmlRaw> {
    let s = strip_containers(trimmed).unwrap_or(trimmed);
    if s.starts_with("<?") {
        return Some(HtmlRaw::ProcessingInstruction);
    }
    if s.starts_with("<![CDATA[") {
        return Some(HtmlRaw::Cdata);
    }
    if s.len() > 2 && s.starts_with("<!") && s.as_bytes()[2].is_ascii_alphabetic() {
        return Some(HtmlRaw::Declaration);
    }
    let lower = s.to_ascii_lowercase();
    for tag in ["pre", "script", "style", "textarea"] {
        if let Some(rest) = lower.strip_prefix('<').and_then(|r| r.strip_prefix(tag)) {
            // Tag name must be followed by whitespace, `>`, or EOL
            // (`<prefix>` is a type-7 tag, blank-terminated).
            if rest.is_empty() || rest.starts_with([' ', '\t', '>']) {
                return Some(HtmlRaw::Tag(tag));
            }
        }
    }
    None
}

/// Find safe chunk split points: byte offsets of ATX heading lines
/// at column 0. A column-0 ATX heading ends every container
/// construct (paragraph — ATX interrupts it — list, blockquote,
/// footnote definition, table, indented code), so no preceding
/// blank line is required (v13: headings packed against the
/// previous paragraph used to leave the whole document
/// single-threaded). The constructs a heading does *not* end are
/// tracked and excluded: fenced code, HTML comments and
/// blank-line-proof HTML blocks (types 1/3/4/5, which run to
/// their terminator, not to a blank line), other HTML blocks
/// (until a blank line), YAML/TOML metadata (at the document
/// start and — conservatively — any `---`/`+++` after a blank
/// line mid-document), and display-math fences. Tracking is
/// conservative throughout: when a construct's extent cannot be
/// known locally (an indented fence/math opener followed by a
/// dedented line, which may have ended a list container or may
/// be code content), the whole parallel parse is refused by
/// returning no points. Correctness over parallelism, always.
fn heading_split_points(text: &str) -> Vec<usize> {
    #[derive(Clone, Copy, PartialEq)]
    enum Metadata {
        Yaml,
        Toml,
    }
    impl Metadata {
        fn closes(&self, t: &str) -> bool {
            match self {
                Metadata::Yaml => t == "---" || t == "...",
                Metadata::Toml => t == "+++",
            }
        }
    }
    let mut points = Vec::new();
    // (char, run length, opener indent)
    let mut fence: Option<(u8, usize, usize)> = None;
    let mut in_comment = false;
    let mut html_raw: Option<HtmlRaw> = None;
    let mut in_html_block = false;
    // Opener indent of the display-math fence, when inside one.
    let mut math_indent: Option<usize> = None;
    // Metadata at the very start of the document (column 0 only:
    // pulldown requires the fence at the start of the block).
    let mut metadata: Option<Metadata> =
        if text.starts_with("---\n") || text.starts_with("---\r\n") {
            Some(Metadata::Yaml)
        } else if text.starts_with("+++\n") || text.starts_with("+++\r\n") {
            Some(Metadata::Toml)
        } else {
            None
        };
    let mut prev_blank = true;
    let mut first_line = true;
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let trimmed = content.trim_start_matches(' ');
        let indent = content.len() - trimmed.len();
        let blank = content.trim().is_empty();
        let t = content.trim();

        // --- inside a construct a heading cannot end: only its
        // own terminator is recognised, nothing else toggles
        // state (a ``` inside metadata/HTML/math is literal, and
        // letting it toggle the fence tracker would pair it with
        // a real fence later and split inside real code).
        if let Some((fch, flen, findent)) = fence {
            // A closing fence is the same char, at least as long,
            // ≤3 indent, and followed by spaces/tabs ONLY —
            // "``` <!--" does not close anything (CommonMark).
            let run = trimmed.bytes().take_while(|&b| b == fch).count();
            let closes = indent <= 3
                && run >= flen
                && trimmed[run..].trim_matches([' ', '\t']).is_empty();
            if closes {
                fence = None;
            } else if !blank && indent < findent {
                // Dedent below an indented opener: inside a list
                // this ends the container and the fence (the line
                // may be a real heading); at top level it is code
                // content. Indistinguishable locally — refuse the
                // parallel parse entirely.
                return Vec::new();
            }
        } else if let Some(kind) = metadata {
            if !first_line && indent == 0 && kind.closes(t) {
                metadata = None;
            }
        } else if let Some(raw) = html_raw {
            if raw.terminated_by(content) {
                html_raw = None;
            }
        } else if in_comment {
            // Comment may close (and another open) on this line;
            // the line itself started inside the comment, so it
            // is never a split point.
            let mut rest = content;
            loop {
                if in_comment {
                    match rest.find("-->") {
                        Some(at) => {
                            in_comment = false;
                            rest = &rest[at + 3..];
                        }
                        None => break,
                    }
                } else {
                    match rest.find("<!--") {
                        Some(at) => {
                            in_comment = true;
                            rest = &rest[at + 4..];
                        }
                        None => break,
                    }
                }
            }
        } else if let Some(mindent) = math_indent {
            if t.contains("$$") {
                math_indent = None;
            } else if !blank && indent < mindent {
                // Same dedent ambiguity as an indented fence.
                return Vec::new();
            }
        } else if blank {
            // Blank line ends a type-6/7 HTML block (and only
            // that; raw blocks/comments/metadata handled above).
            in_html_block = false;
        } else if in_html_block {
            // Inside a blank-terminated HTML block: heading-
            // looking lines are raw HTML, and fence/comment/math
            // markers are literal (see above). The blank line
            // that ends it is handled by the branch above.
        } else {
            // --- normal state: this line may be a split point,
            // and may open a tracked construct.
            let is_fence_line = indent <= 3
                && (trimmed.starts_with("```") || trimmed.starts_with("~~~"));
            // A backtick fence whose info string contains a
            // backtick is not a fence at all (it is a paragraph);
            // tracking it would pair with a real fence later.
            let fence_opens = is_fence_line && {
                let ch = trimmed.as_bytes()[0];
                let run = trimmed.bytes().take_while(|&b| b == ch).count();
                ch == b'~' || !trimmed[run..].contains('`')
            };
            if fence_opens {
                let ch = trimmed.as_bytes()[0];
                let run = trimmed.bytes().take_while(|&b| b == ch).count();
                fence = Some((ch, run, indent));
            } else if prev_blank && !first_line && indent == 0 && (t == "---" || t == "+++") {
                // Mid-document metadata: pulldown recognises a
                // metadata block after any blank line and runs it
                // to its closing fence regardless of content
                // shape, so track EVERY such fence to its close.
                // Guessing from yamlish-looking content missed
                // comment-first / scalar-first / non-yamlish
                // metadata and split inside it (v13 review 4).
                // Misreading a thematic break only suppresses
                // splits until the next `---`/`+++`.
                metadata = Some(if t == "---" {
                    Metadata::Yaml
                } else {
                    Metadata::Toml
                });
            } else {
                if offset > 0 && content.starts_with('#') {
                    let hashes = content.bytes().take_while(|&b| b == b'#').count();
                    if hashes <= 6
                        && (content.len() == hashes
                            || content.as_bytes()[hashes] == b' '
                            || content.as_bytes()[hashes] == b'\t')
                    {
                        points.push(offset);
                    }
                }
                // HTML block start: a line opening with `<` (tag,
                // comment, declaration) after at most 3 spaces.
                // Types 1/3/4/5 run to their terminator; the rest
                // run to a blank line. A lone inline tag in a
                // paragraph also trips this — conservative, splits
                // resume after the blank line / terminator.
                if indent <= 3 && trimmed.starts_with('<') {
                    match html_raw_opener(trimmed) {
                        Some(raw) if !raw.terminated_by(content) => html_raw = Some(raw),
                        Some(_) => {}
                        None => in_html_block = true,
                    }
                }
                // Comment state, possibly several opens/closes on
                // one line. (A `<!--` inside inline code also
                // trips this — conservative.)
                let mut rest = content;
                loop {
                    if in_comment {
                        match rest.find("-->") {
                            Some(at) => {
                                in_comment = false;
                                rest = &rest[at + 3..];
                            }
                            None => break,
                        }
                    } else {
                        match rest.find("<!--") {
                            Some(at) => {
                                in_comment = true;
                                rest = &rest[at + 4..];
                            }
                            None => break,
                        }
                    }
                }
                // Display-math fence: a line whose trimmed form
                // starts with `$$` and does not also end with it.
                if t.starts_with("$$") && !(t.len() > 4 && t.ends_with("$$")) {
                    math_indent = Some(indent);
                }
            }
        }
        prev_blank = blank;
        first_line = false;
        offset += line.len();
    }
    points
}

/// Parse a large document in parallel chunks split at heading lines.
/// Returns `None` when parallel parsing is not applicable or not
/// provably identical to a single parse.
///
/// Link reference definitions no longer refuse the parallel path
/// (v13): they are extracted once up front and attached to every
/// chunk parse (the same machinery the incremental slice parse
/// uses), so references resolve identically in every chunk. A
/// chunk whose attached definitions would be contaminated (an
/// unclosed fence/comment swallowing them) refuses the whole
/// parallel parse and the caller falls back to a single parse.
pub fn parse_parallel(text: &str, ext: &Extensions) -> Option<ParsedDoc> {
    const MIN_BYTES: usize = 128 * 1024;
    const MIN_CHUNK: usize = 32 * 1024;
    if text.len() < MIN_BYTES {
        return None;
    }
    // Document-level TeX state does not survive chunking (see
    // `crate::has_document_tex`); `parse` already gates this, but
    // refuse here too so no caller can split such a document.
    if ext.inline_math && crate::has_document_tex(text) {
        return None;
    }
    let points = heading_split_points(text);
    if points.is_empty() {
        return None;
    }
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(8);
    if threads < 2 {
        return None;
    }
    // Choose up to threads-1 split points, each as close as
    // possible to its ideal evenly-spaced position (the old greedy
    // "first point past the target" left a long tail chunk when
    // headings clustered), each chunk at least MIN_CHUNK.
    let mut splits: Vec<usize> = Vec::new();
    for i in 1..threads {
        let ideal = text.len() * i / threads;
        let lo = splits.last().copied().unwrap_or(0) + MIN_CHUNK;
        let hi = text.len().saturating_sub(MIN_CHUNK);
        if lo > hi {
            break;
        }
        let best = points
            .iter()
            .copied()
            .filter(|&p| p >= lo && p <= hi)
            .min_by_key(|&p| p.abs_diff(ideal));
        match best {
            Some(p) => splits.push(p),
            None => break,
        }
    }
    if splits.is_empty() {
        return None;
    }
    // Reference definitions, extracted once (only when the
    // conservative scan sees a definition-shaped line).
    let defs = if has_reference_definitions(text) {
        extract_ref_defs(text, ext)
    } else {
        RefDefs::new()
    };
    let mut bounds: Vec<usize> = vec![0];
    bounds.extend(&splits);
    bounds.push(text.len());
    let chunks: Vec<&str> = bounds
        .windows(2)
        .map(|w| &text[w[0]..w[1]])
        .collect();
    let docs: Vec<Option<ParsedDoc>> = std::thread::scope(|scope| {
        // Parse the first chunk on this thread instead of spawning
        // a worker for every chunk and idling in join: one fewer
        // thread competing for cores/allocator arenas.
        let handles: Vec<_> = chunks[1..]
            .iter()
            .map(|chunk| {
                scope.spawn(|| parse_slice_with_defs(chunk, &defs, ext, false))
            })
            .collect();
        let first = parse_slice_with_defs(chunks[0], &defs, ext, true);
        let mut docs = vec![first];
        // A panicking chunk worker degrades to re-parsing that
        // chunk on this thread (exact same result) instead of
        // unwinding through the caller; if that also fails the
        // `None` below declines the parallel path entirely.
        docs.extend(handles.into_iter().zip(chunks[1..].iter()).map(
            |(h, chunk)| match h.join() {
                Ok(doc) => doc,
                Err(_) => parse_slice_with_defs(chunk, &defs, ext, false),
            },
        ));
        docs
    });
    let mut merged = ParsedDoc::default();
    // Reserve once: extending chunk by chunk grow-copied the
    // merged block list (large Block structs) per chunk.
    merged.blocks.reserve(
        docs.iter()
            .map(|d| d.as_ref().map(|d| d.blocks.len()).unwrap_or(0))
            .sum(),
    );
    merged.headings.reserve(
        docs.iter()
            .map(|d| d.as_ref().map(|d| d.headings.len()).unwrap_or(0))
            .sum(),
    );
    merged.footnotes.reserve(
        docs.iter()
            .map(|d| d.as_ref().map(|d| d.footnotes.len()).unwrap_or(0))
            .sum(),
    );
    for (i, doc) in docs.into_iter().enumerate() {
        let mut doc = doc?;
        let base = bounds[i] as i64;
        for b in &mut doc.blocks {
            shift_block(b, base);
        }
        for h in &mut doc.headings {
            shift_heading(h, base);
        }
        for f in &mut doc.footnotes {
            shift_footnote(f, base);
        }
        merged.blocks.extend(doc.blocks);
        merged.headings.extend(doc.headings);
        merged.footnotes.extend(doc.footnotes);
    }
    merged.ref_defs = ref_defs_to_doc(&defs);
    merged.front_matter = front_matter_of(&merged.blocks);
    crate::finalize_fresh(&mut merged, text.contains("[^"));
    Some(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse_single, Extensions};

    fn assert_same(a: &ParsedDoc, b: &ParsedDoc, ctx: &str) {
        if a.blocks != b.blocks {
            for (i, (x, y)) in a.blocks.iter().zip(b.blocks.iter()).enumerate() {
                if x != y {
                    panic!(
                        "blocks differ ({ctx}) at {i}: inc {:?} {}..{} {:?} vs full {:?} {}..{} {:?}",
                        x.kind, x.source_start, x.source_end, x.source,
                        y.kind, y.source_start, y.source_end, y.source
                    );
                }
            }
            panic!(
                "block count differs ({ctx}): inc {} vs full {}",
                a.blocks.len(),
                b.blocks.len()
            );
        }
        assert_eq!(a.headings, b.headings, "headings differ: {ctx}");
        assert_eq!(a.ref_defs, b.ref_defs, "ref_defs differ: {ctx}");
        assert_eq!(a.footnotes, b.footnotes, "footnotes differ: {ctx}");
        if a.front_matter != b.front_matter {
            panic!(
                "front matter differs ({ctx}): inc {:?} first={:?} vs full {:?} first={:?}",
                a.front_matter,
                a.blocks.first().map(|x| (&x.kind, x.source_start, x.source_end)),
                b.front_matter,
                b.blocks.first().map(|x| (&x.kind, x.source_start, x.source_end)),
            );
        }
    }

    /// Deterministic PRNG (xorshift64) for reproducible edit fuzzing.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n.max(1) as u64) as usize
        }
    }

    const FIXTURE: &str = "\
---
typora-root-url: /tmp/img
---

# Title One

First paragraph with **bold**, a [link](https://example.com) and `code`.
Second line of the same paragraph.

- item one
- item two
  - nested item
- [x] done task

> A blockquote
> with two lines.
>
> Second quoted paragraph.

```rust
fn main() {
    println!(\"hello\");
}
```

| A | B |
|---|---|
| 1 | 2 |
| 3 | 4 |

## Section Two

1. first
2. second

A paragraph with a footnote.[^1]

[^1]: The footnote text.

---

Setext heading
==============

    indented code block
    second line

Final paragraph.
";

    #[test]
    fn incremental_matches_full_on_random_edits() {
        let ext = Extensions::default();
        // Repeat the fixture so most edits are far from the edges.
        let base = FIXTURE.repeat(6);
        let inserts = [
            "x", " hello", "\n\nNew paragraph.\n", "\n", "## New heading\n\n",
            "- new item\n", "> quote\n", "```\ncode\n```\n\n", "**bold**",
            "[^2]", "\n[^2]: another note\n", "| x | y |\n", "    ",
            "===", "---\n", "<div>html</div>\n\n", "1. numbered\n",
            "```", "<!-- comment", "$$x^2", "~~~\n", "[toc]\n\n",
        ];
        let mut rng = Rng(0x9e3779b97f4a7c15);
        let mut total_steps = 0;
        let mut text = base.clone();
        let mut doc = crate::parse(&text, &ext);
        let mut incremental_used = 0;
        for step in 0..900 {
            total_steps += 1;
            let mut new_text = text.clone();
            match rng.below(3) {
                0 => {
                    // Insert at a random char boundary.
                    let mut at = rng.below(new_text.len());
                    while !new_text.is_char_boundary(at) {
                        at += 1;
                    }
                    new_text.insert_str(at, inserts[rng.below(inserts.len())]);
                }
                1 => {
                    // Delete a random span.
                    let mut at = rng.below(new_text.len());
                    while !new_text.is_char_boundary(at) {
                        at += 1;
                    }
                    let mut end = (at + rng.below(120)).min(new_text.len());
                    while end < new_text.len() && !new_text.is_char_boundary(end) {
                        end += 1;
                    }
                    new_text.replace_range(at..end, "");
                }
                _ => {
                    // Replace a random span with an insert.
                    let mut at = rng.below(new_text.len());
                    while !new_text.is_char_boundary(at) {
                        at += 1;
                    }
                    let mut end = (at + rng.below(60)).min(new_text.len());
                    while end < new_text.len() && !new_text.is_char_boundary(end) {
                        end += 1;
                    }
                    new_text.replace_range(at..end, inserts[rng.below(inserts.len())]);
                }
            }
            let full = crate::parse(&new_text, &ext);
            if let Some(inc) = parse_incremental(doc.clone(), &text, &new_text, &ext) {
                incremental_used += 1;
                assert_same(&inc.doc, &full, &format!("step {step}"));
                doc = inc.doc;
            } else {
                doc = full;
            }
            text = new_text;
        }
        assert!(
            incremental_used > 300,
            "incremental path rarely taken: {incremental_used}/{total_steps}"
        );
    }

    #[test]
    fn incremental_reference_definition_url_change() {
        let ext = Extensions::default();
        let old = "Intro [a][x] and [x] and ![img][x].\n\nMiddle paragraph.\n\nAnother paragraph.\n\n[x]: https://old.example\n";
        let new = old.replace("old.example", "new.example");
        let doc = crate::parse(old, &ext);
        let inc = parse_incremental(doc, old, &new, &ext).expect("incremental");
        assert_same(&inc.doc, &crate::parse(&new, &ext), "def url change");
        let links: Vec<&str> = inc.doc.blocks[0]
            .spans
            .iter()
            .filter_map(|s| s.link.as_deref())
            .collect();
        assert_eq!(links, ["https://new.example", "https://new.example"]);
    }

    #[test]
    fn incremental_reference_definition_add_and_remove() {
        let ext = Extensions::default();
        let without = "Para [a][x] here.\n\nMiddle.\n\nMore text.\n";
        let with = "Para [a][x] here.\n\nMiddle.\n\nMore text.\n\n[x]: https://example.com\n";
        // Adding a definition turns the literal text into a link.
        let doc = crate::parse(without, &ext);
        let inc = parse_incremental(doc, without, with, &ext).expect("incremental add");
        assert_same(&inc.doc, &crate::parse(with, &ext), "def added");
        assert!(inc.doc.blocks[0]
            .spans
            .iter()
            .any(|s| s.link.as_deref() == Some("https://example.com")));
        // Removing it turns the link back into literal text.
        let doc = crate::parse(with, &ext);
        let inc = parse_incremental(doc, with, without, &ext).expect("incremental remove");
        assert_same(&inc.doc, &crate::parse(without, &ext), "def removed");
        assert!(inc.doc.blocks[0].spans.iter().all(|s| s.link.is_none()));
    }

    #[test]
    fn incremental_reference_usage_edit_far_from_definition() {
        let ext = Extensions::default();
        let old = "[x]: https://example.com\n\nFiller one.\n\nFiller two.\n\nFiller three.\n\nUse [a][x] here.\n";
        let new = old.replace("Use [a][x] here.", "Use [b][x] and [x] there.");
        let doc = crate::parse(old, &ext);
        let inc = parse_incremental(doc, old, &new, &ext).expect("incremental");
        assert_same(&inc.doc, &crate::parse(&new, &ext), "usage edit");
        // The splice stayed local (definition block untouched).
        assert!(inc.first > 0, "splice should not start at the definition");
    }

    #[test]
    fn incremental_duplicate_definition_first_wins() {
        let ext = Extensions::default();
        let old = "[x]: https://first.example\n\nFiller.\n\nUse [a][x].\n\n[x]: https://second.example\n";
        // Editing the shadowed duplicate changes nothing globally;
        // the slice (which contains the duplicate) must still
        // resolve through the first definition.
        let new = old.replace("second.example", "changed.example");
        let doc = crate::parse(old, &ext);
        let inc = parse_incremental(doc, old, &new, &ext).expect("incremental dup");
        assert_same(&inc.doc, &crate::parse(&new, &ext), "dup edit");
        // Editing the winning definition updates the usage.
        let new2 = old.replace("first.example", "winner.example");
        let doc = crate::parse(old, &ext);
        let inc = parse_incremental(doc, old, &new2, &ext).expect("incremental winner");
        assert_same(&inc.doc, &crate::parse(&new2, &ext), "winner edit");
    }

    #[test]
    fn incremental_definition_lookalike_in_code_block() {
        let ext = Extensions::default();
        let old = "Use [a][x] here.\n\n```\n[x]: https://fake.example\n```\n\nTail.\n";
        let new = old.replace("Use [a][x] here.", "Use [a][x] there.");
        let doc = crate::parse(old, &ext);
        let inc = parse_incremental(doc, old, &new, &ext).expect("incremental");
        assert_same(&inc.doc, &crate::parse(&new, &ext), "code lookalike");
        assert!(inc.doc.blocks[0].spans.iter().all(|s| s.link.is_none()));
    }

    #[test]
    fn incremental_matches_full_on_random_edits_with_references() {
        let ext = Extensions::default();
        let base = "\
# Doc

See [the site][r1] and [r2] and ![pic][r1].

- item with [link][r2]
- plain item

> Quote referencing [r1].

Filler paragraph with **bold** text.

[r1]: https://one.example \"Title\"
[r2]: https://two.example

## Next

More text [a][r1] here.
"
        .repeat(4);
        let inserts = [
            "x", " [new][r1]", "\n\n[r1]: https://changed.example\n",
            "\n\n[r3]: https://three.example\n", " [r3]", "\n", "**bold**",
            "[a][r2] ", "\n\nNew paragraph [r2].\n", "https://edited.example",
        ];
        let mut rng = Rng(0x2545f4914f6cdd1d);
        let mut text = base.clone();
        let mut doc = crate::parse(&text, &ext);
        let mut incremental_used = 0;
        for step in 0..500 {
            let mut new_text = text.clone();
            match rng.below(3) {
                0 => {
                    let mut at = rng.below(new_text.len());
                    while !new_text.is_char_boundary(at) {
                        at += 1;
                    }
                    new_text.insert_str(at, inserts[rng.below(inserts.len())]);
                }
                1 => {
                    let mut at = rng.below(new_text.len());
                    while !new_text.is_char_boundary(at) {
                        at += 1;
                    }
                    let mut end = (at + rng.below(80)).min(new_text.len());
                    while end < new_text.len() && !new_text.is_char_boundary(end) {
                        end += 1;
                    }
                    new_text.replace_range(at..end, "");
                }
                _ => {
                    let mut at = rng.below(new_text.len());
                    while !new_text.is_char_boundary(at) {
                        at += 1;
                    }
                    let mut end = (at + rng.below(40)).min(new_text.len());
                    while end < new_text.len() && !new_text.is_char_boundary(end) {
                        end += 1;
                    }
                    new_text.replace_range(at..end, inserts[rng.below(inserts.len())]);
                }
            }
            let full = crate::parse(&new_text, &ext);
            if let Some(inc) = parse_incremental(doc.clone(), &text, &new_text, &ext) {
                incremental_used += 1;
                assert_same(&inc.doc, &full, &format!("ref step {step}"));
                doc = inc.doc;
            } else {
                doc = full;
            }
            text = new_text;
        }
        assert!(
            incremental_used > 150,
            "incremental path rarely taken with references: {incremental_used}/500"
        );
    }

    #[test]
    fn dyn9r_empty_front_matter_only_at_doc_start() {
        // P2-1: a mid-document slice that happens to
        // start at `---\n\n---` must keep two thematic
        // breaks; a slice starting at offset 0 keeps the
        // empty front matter merged as Yaml.
        let ext = Extensions::default();
        let old = "# T\n\npara one\n\n---\n\n---\n\npara two\n\npara three\n";
        let new = old.replace("para two", "para 2 changed");
        let inc = parse_incremental(crate::parse(old, &ext), old, &new, &ext)
            .expect("incremental taken");
        assert_same(&inc.doc, &crate::parse(&new, &ext), "mid double hr");
        assert_eq!(
            inc.doc
                .blocks
                .iter()
                .filter(|b| matches!(b.kind, crate::BlockKind::Hr))
                .count(),
            2,
            "{:?}",
            inc.doc.blocks
        );
        assert!(
            !inc.doc
                .blocks
                .iter()
                .any(|b| matches!(b.kind, crate::BlockKind::Yaml)),
            "{:?}",
            inc.doc.blocks
        );
        let old = "---\n\n---\n\n# Hi\n\npara\n\nmore\n";
        let new = old.replace("para", "para changed");
        let inc = parse_incremental(crate::parse(old, &ext), old, &new, &ext)
            .expect("incremental taken");
        assert_same(&inc.doc, &crate::parse(&new, &ext), "doc-start empty yaml");
        assert!(
            matches!(inc.doc.blocks[0].kind, crate::BlockKind::Yaml),
            "{:?}",
            inc.doc.blocks
        );
    }

    #[test]
    fn parallel_matches_single_on_large_doc() {
        let ext = Extensions::default();
        let text = FIXTURE.repeat(600); // ~400 KiB, many headings
        assert!(text.len() > 256 * 1024);
        let single = parse_single(&text, &ext);
        let parallel = parse_parallel(&text, &ext).expect("parallel applicable");
        assert_same(&parallel, &single, "parallel vs single");
        // parse() routes large docs through the parallel path.
        assert_same(&crate::parse(&text, &ext), &single, "parse() vs single");
    }

    #[test]
    fn parallel_refuses_small() {
        let ext = Extensions::default();
        assert!(parse_parallel("# Hi\n\ntext\n", &ext).is_none());
    }

    /// A large document built from `section` repeated, for the
    /// parallel-vs-single equivalence tests below.
    fn large_doc(section: &str, repeats: usize) -> String {
        let text = section.repeat(repeats);
        assert!(text.len() > 128 * 1024, "doc too small: {}", text.len());
        text
    }

    #[test]
    fn parallel_with_reference_definitions() {
        let ext = Extensions::default();
        // References in every chunk, definitions only at the end
        // (and a shadowed duplicate in the middle).
        let section = "# Section\n\nSee [the site][r1] and [r2] and ![pic][r1].\n\nFiller paragraph with **bold** text and a [plain](https://example.com) link.\n\n";
        let mut text = large_doc(section, 1200);
        text.push_str("\n[r1]: https://shadowed.example\n");
        text.push_str(&section.repeat(100));
        // First definition wins, so put the real ones first in a
        // second variant too.
        let single = parse_single(&text, &ext);
        let parallel = parse_parallel(&text, &ext).expect("parallel with defs");
        assert_same(&parallel, &single, "parallel refdefs (shadowed only)");
        let mut text2 = String::from("[r1]: https://one.example \"Title\"\n[r2]: https://two.example\n\n");
        text2.push_str(&text);
        let single = parse_single(&text2, &ext);
        let parallel = parse_parallel(&text2, &ext).expect("parallel with defs 2");
        assert_same(&parallel, &single, "parallel refdefs");
        assert!(parallel.blocks.iter().any(|b| b
            .spans
            .iter()
            .any(|sp| sp.link.as_deref() == Some("https://one.example"))));
    }

    #[test]
    fn parallel_with_html_comments_and_tight_headings() {
        let ext = Extensions::default();
        // Comments spanning blank lines with heading-looking lines
        // inside, headings with no blank line before them, an HTML
        // block containing a heading-looking line, and a display
        // math block likewise. None of the fake headings may split.
        let section = "Intro paragraph.\n# Tight Heading\n\n<!-- comment\n\n# Not A Heading\n\nstill comment -->\n\n<div>\n# Also Not A Heading\n</div>\n\n$$\n# Not Math Heading\n$$\n\n- list item\n# After List\n\n> a quote\n# After Quote\n\n| A |\n|---|\n| 1 |\n# After Table\n\n---\nkey: value\n# Not Metadata Heading\n---\n\nBody text with **bold** and enough words to bulk this section out for size.\n\n";
        let text = large_doc(section, 1200);
        let single = parse_single(&text, &ext);
        let parallel = parse_parallel(&text, &ext).expect("parallel comments");
        assert_same(&parallel, &single, "parallel comments/tight");
    }

    #[test]
    fn parallel_headings_clustered_at_one_end() {
        let ext = Extensions::default();
        // All headings in the first tenth: the balanced split
        // choice must still find usable chunks (or refuse cleanly).
        let mut text = String::new();
        for i in 0..200 {
            text.push_str(&format!("# H{i}\n\nShort.\n\n"));
        }
        for i in 0..4000 {
            text.push_str(&format!("Paragraph {i} with enough plain words to make the tail of this document large and heading-free for a long stretch.\n\n"));
        }
        assert!(text.len() > 128 * 1024);
        if let Some(parallel) = parse_parallel(&text, &ext) {
            assert_same(&parallel, &parse_single(&text, &ext), "clustered");
        }
    }

    #[test]
    fn has_reference_definitions_shapes() {
        assert!(has_reference_definitions("[x]: https://e.example\n"));
        assert!(has_reference_definitions("> [x]: https://e.example\n"));
        assert!(has_reference_definitions("- [x]: https://e.example\n"));
        assert!(has_reference_definitions("1. [x]: https://e.example\n"));
        assert!(has_reference_definitions("[multi\nline]: https://e.example\n"));
        assert!(!has_reference_definitions("[^1]: footnote\n"));
        assert!(!has_reference_definitions("text [x]: not a def\n"));
        assert!(!has_reference_definitions("    [x]: indented code\n"));
        assert!(!has_reference_definitions("plain text\n"));
    }

    #[test]
    fn incremental_footnote_doc_no_ref_extraction_needed() {
        // Footnote definitions contain `]:` but are not link
        // reference definitions: edits stay incremental and exact.
        let ext = Extensions::default();
        let old = "Claim one.[^1] More text here.\n\nFiller paragraph.\n\n[^1]: The note.\n";
        let new = old.replace("More text", "More edited text");
        let doc = crate::parse(old, &ext);
        let inc = parse_incremental(doc, old, &new, &ext).expect("incremental");
        assert_same(&inc.doc, &crate::parse(&new, &ext), "footnote edit");
    }

    #[test]
    fn incremental_declines_document_tex() {
        let mut ext = Extensions::default();
        ext.inline_math = true;
        // Macro use edited far from the definition: a slice reparse
        // would leave the use unexpanded, so decline (full parse).
        let old = "$$\\newcommand{\\R}{\\mathbb{R}}$$\n\npara\n\n$\\R^2$\n";
        let new = "$$\\newcommand{\\R}{\\mathbb{R}}$$\n\npara\n\n$\\R^3$\n";
        let doc = crate::parse(old, &ext);
        assert!(parse_incremental(doc, old, new, &ext).is_none());
        // Numbered environments / labels / refs / counters.
        for marker in [
            "$$\\begin{align}a&=1\\end{align}$$\n\nx\n",
            "$$\\begin{xalignat}{2}a&=1\\end{xalignat}$$\n\nx\n",
            "$$\\let\\old\\alpha$$\n\nx\n",
            "$$\\DeclareRobustCommand{\\R}{R}$$\n\nx\n",
            "see \\ref{e}\n\nx\n",
        ] {
            let edited = marker.replace("\nx\n", "\ny\n");
            let doc = crate::parse(marker, &ext);
            assert!(
                parse_incremental(doc, marker, &edited, &ext).is_none(),
                "should decline: {marker:?}"
            );
        }
        // Marker introduced by the edit also declines.
        let old = "plain\n\nmore\n";
        let new = "plain\n\n$$\\newcommand{\\R}{R}$$\n";
        let doc = crate::parse(old, &ext);
        assert!(parse_incremental(doc, old, new, &ext).is_none());
        // Without document TeX the fast path still applies.
        let old = "alpha\n\nbeta\n\ngamma\n";
        let new = "alpha\n\nbeta!\n\ngamma\n";
        let doc = crate::parse(old, &ext);
        assert!(parse_incremental(doc, old, new, &ext).is_some());
    }

    /// Large doc with `construct` at the midpoint (the ideal split
    /// point), real headings/filler on both sides: the v13 review-4
    /// probe shape. Parallel must equal single, and must still
    /// engage (suppression is local to the construct).
    fn midpoint_doc(construct: &str) -> String {
        let section = "# Section\n\nFiller paragraph with enough plain words to bulk this section out for size and more words here.\n\n";
        let half = section.repeat(700);
        format!("{half}{construct}\n{half}")
    }

    #[test]
    fn parallel_html_raw_blocks_not_ended_by_blank_lines() {
        // CommonMark HTML block types 1/3/4/5 run to their
        // terminator, not to a blank line: the `# Fake` inside
        // each must not become a split point (v13 review 4 P1).
        let ext = Extensions::default();
        for construct in [
            "<pre>\nlog line\n\n# Fake\n\nmore log\n</pre>\n",
            "<script>\nvar x = 1;\n\n# Fake\n\n</script>\n",
            "<style>\n.a { color: red; }\n\n# Fake\n\n</style>\n",
            "<textarea>\ntext\n\n# Fake\n\n</textarea>\n",
            "<PRE>\nlog\n\n# Fake\n\n</PRE>\n",
            "<?php\necho 1;\n\n# Fake\n\n?>\n",
            "<!DOCTYPE html\n\n# Fake\n\n>\n",
            "<![CDATA[\ndata\n\n# Fake\n\n]]>\n",
            "  <pre>\nlog\n\n# Fake\n\n</pre>\n",
        ] {
            let text = midpoint_doc(construct);
            assert!(text.len() > 128 * 1024);
            let single = parse_single(&text, &ext);
            let parallel = parse_parallel(&text, &ext)
                .unwrap_or_else(|| panic!("parallel refused for {construct:?}"));
            assert_same(&parallel, &single, construct);
            assert!(
                !parallel.headings.iter().any(|h| h.text.contains("Fake")),
                "fake heading split out of {construct:?}"
            );
        }
    }

    #[test]
    fn parallel_mid_document_metadata_is_conservative() {
        // Metadata content shape must not matter: comment-first,
        // scalar-first and non-yamlish-middle metadata all run to
        // the closing fence (v13 review 4 P1/P2).
        let ext = Extensions::default();
        for construct in [
            "---\n# a comment\nkey: value\n# Fake\n---\n",
            "---\njust a string\n# Fake\n---\n",
            "---\nkey: value\nplain scalar line\n# Fake\n---\n",
            "---\nkey: value\n# Fake\n...\n",
        ] {
            let text = midpoint_doc(construct);
            let single = parse_single(&text, &ext);
            let parallel = parse_parallel(&text, &ext)
                .unwrap_or_else(|| panic!("parallel refused for {construct:?}"));
            assert_same(&parallel, &single, construct);
            assert!(
                !parallel.headings.iter().any(|h| h.text.contains("Fake")),
                "fake heading split out of {construct:?}"
            );
        }
    }

    #[test]
    fn parallel_container_constructs_match_single() {
        // Equivalence-only probes: whatever pulldown does with
        // these container/indented shapes, parallel must match it
        // (or refuse). Mid-document +++ is not metadata in
        // pulldown, so its `# Fake` is a real heading in both.
        let ext = Extensions::default();
        for construct in [
            "+++\n# a comment\nkey = 1\n# Fake\n+++\n",
            "  ---\nkey: value\n# Fake\n---\n",
            "- item\n\n  ---\n  key: value\n# Fake\n  ---\n",
            "> ---\n> key: value\n# Fake\n> ---\n",
            "- item\n\n  <pre>\n  log\n\n# Fake\n\n  </pre>\n",
            "> <pre>\n> log\n\n# Fake\n\n> </pre>\n",
            "> ```\n> code\n# Fake\n> ```\n",
            "<pre>\nlog\n\n# Fake\n\n</PRE>\n",
        ] {
            let text = midpoint_doc(construct);
            if let Some(parallel) = parse_parallel(&text, &ext) {
                assert_same(&parallel, &parse_single(&text, &ext), construct);
            }
        }
        // Document-start metadata (YAML and TOML) hides its
        // heading-looking lines from the splitter.
        assert_eq!(heading_split_points("---\n# Fake\n---\n\n# Real\n").len(), 1);
        assert_eq!(heading_split_points("+++\n# Fake\n+++\n\n# Real\n").len(), 1);
    }

    #[test]
    fn parallel_fence_close_with_trailing_info_does_not_close() {
        // A closing fence may only be followed by spaces: the
        // `# Fake` after "``` <!--" / "~~~ info" is code content.
        let ext = Extensions::default();
        for construct in [
            "```\ncode\n``` <!--\n\n# Fake\n\n```\n",
            "~~~\ncode\n~~~ info\n\n# Fake\n\n~~~\n",
            // Backtick in the info string: not a fence at all, so
            // `# Real` is a heading and the later fence is real.
            "```a`b\n\n# Real\n\n```\ncode\n# Fake\n```\n",
        ] {
            let text = midpoint_doc(construct);
            let single = parse_single(&text, &ext);
            let parallel = parse_parallel(&text, &ext)
                .unwrap_or_else(|| panic!("parallel refused for {construct:?}"));
            assert_same(&parallel, &single, construct);
            assert!(
                !parallel.headings.iter().any(|h| h.text.contains("Fake")),
                "fake heading split out of {construct:?}"
            );
        }
    }

    #[test]
    fn parallel_indented_fence_dedent_refuses() {
        // List-indented fence + column-0 line: the fence may have
        // ended with its container or the line may be code
        // content — indistinguishable, so no split points at all.
        assert!(heading_split_points(
            "# Real\n\n- item\n\n  ```\n# Fake\n  ```\n\n# After\n"
        )
        .is_empty());
        assert!(heading_split_points("  ```\n# Fake\n  ```\n\n# After\n").is_empty());
        // Indented fence with indented content closes normally and
        // later headings still split.
        let points = heading_split_points("  ```\n  # Fake\n  ```\n\n# After\n");
        assert_eq!(points.len(), 1);
        // And the full parallel path refuses the list shape.
        let ext = Extensions::default();
        let text = midpoint_doc("- item\n\n  ```\n# Fake\n  ```\n");
        if let Some(parallel) = parse_parallel(&text, &ext) {
            assert_same(&parallel, &parse_single(&text, &ext), "list fence dedent");
        }
    }

    #[test]
    fn long_multiline_label_reference_definition() {
        // 40-line label: legal (≤999 chars), previously missed by
        // the 32-line lookback — parallel dropped the definition
        // and the incremental cache was poisoned (v13 review 4 P2).
        let ext = Extensions::default();
        let label_lines: Vec<&str> = std::iter::once("a").chain(std::iter::repeat_n("b", 39)).collect();
        let label = label_lines.join("\n");
        let usage_label = label_lines.join(" ");
        let def = format!("[{label}]: /url\n");
        assert!(has_reference_definitions(&def));
        // Parallel: usage in the first chunk, definition at the end.
        let section = "# Section\n\nFiller paragraph with enough plain words to bulk this section out for size and more words here.\n\n";
        let mut text = format!("See [x][{usage_label}].\n\n{}", section.repeat(1400));
        text.push_str(&def);
        let single = parse_single(&text, &ext);
        assert_eq!(single.ref_defs.len(), 1, "single must see the def");
        let parallel = parse_parallel(&text, &ext).expect("parallel long label");
        assert_same(&parallel, &single, "parallel long label");
        // Incremental chain: an unrelated edit must not poison the
        // cache, and a later usage edit keeps the link resolved.
        let old = format!("See [x][{usage_label}] here.\n\nFiller paragraph.\n\n{def}");
        let step1 = old.replace("Filler paragraph.", "Filler paragraph edited.");
        let doc = crate::parse(&old, &ext);
        let inc = parse_incremental(doc, &old, &step1, &ext).expect("inc step1");
        assert_same(&inc.doc, &crate::parse(&step1, &ext), "long label step1");
        assert_eq!(inc.doc.ref_defs.len(), 1, "cache poisoned by step1");
        let step2 = step1.replace("See [x]", "See [y]");
        let inc2 = parse_incremental(inc.doc, &step1, &step2, &ext).expect("inc step2");
        assert_same(&inc2.doc, &crate::parse(&step2, &ext), "long label step2");
        assert!(
            inc2.doc.blocks[0]
                .spans
                .iter()
                .any(|s| s.link.as_deref() == Some("/url")),
            "link lost after chained edits: {:?}",
            inc2.doc.blocks[0].spans
        );
    }

    #[test]
    fn incremental_multiline_title_edit_invalidates_cache() {
        // Title spanning 4+ lines: editing its last or middle line
        // is beyond the old ±2-line window and left the cached
        // title stale (v13 review 4 P2/P3).
        let ext = Extensions::default();
        for (old, new) in [
            (
                "Use [x].\n\nFiller.\n\n[x]: /url \"aaa\nbbb\nccc\nddd\"\n",
                "Use [x].\n\nFiller.\n\n[x]: /url \"aaa\nbbb\nccc\neee\"\n",
            ),
            (
                "Use [x].\n\nFiller.\n\n[x]: /url \"aaa\nbbb\nccc\nddd\"\n",
                "Use [x].\n\nFiller.\n\n[x]: /url \"aaa\nbbb\nccc2\nddd\"\n",
            ),
            (
                "Use [x].\n\nFiller.\n\n[x]: /url (aaa\nbbb\nccc\nddd)\n",
                "Use [x].\n\nFiller.\n\n[x]: /url (aaa\nbbb\nccc\neee)\n",
            ),
            (
                "Use [x].\n\nFiller.\n\n[x]: /url 'aaa\nbbb\nccc\nddd\neee\nfff'\n",
                "Use [x].\n\nFiller.\n\n[x]: /url 'aaa\nbbb\nccc\nddd\neee\nggg'\n",
            ),
        ] {
            let doc = crate::parse(old, &ext);
            let inc = parse_incremental(doc, old, new, &ext).expect("incremental title");
            assert_same(&inc.doc, &crate::parse(new, &ext), "multiline title edit");
        }
    }

}
