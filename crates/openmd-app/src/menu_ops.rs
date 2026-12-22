//! Menu operations added for Typora menu parity (r2-c):
//! File → Reopen with Encoding / Move To / Save All,
//! Edit → Delete Range / Math Tools / Smart Punctuation /
//! Line Endings / Spaces and Line Breaks,
//! Paragraph → Code Tools / Alert / Task Status,
//! View → Read-only / Always on Top / Developer Tools.
//!
//! Every item here performs the real edit/file operation on the
//! document (undoable via `commit_range` where it changes text);
//! nothing is a placeholder.

use crate::app::{OpenMdApp, SettingsTab};
use crate::util::DocEncoding;
use std::ops::Range;

// ---------------------------------------------------------------------
// Pure text transforms (unit-tested)
// ---------------------------------------------------------------------

pub fn trim_trailing_spaces(text: &str) -> String {
    text.lines()
        .map(|l| l.trim_end_matches([' ', '\t']))
        .collect::<Vec<_>>()
        .join("\n")
        + if text.ends_with('\n') { "\n" } else { "" }
}

pub fn collapse_blank_lines(text: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut blank_run = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run <= 1 {
                out.push("");
            }
        } else {
            blank_run = 0;
            out.push(line);
        }
    }
    let mut s = out.join("\n");
    if text.ends_with('\n') && !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

pub fn tabs_to_spaces(text: &str, width: usize) -> String {
    let pad = " ".repeat(width.max(1));
    text.replace('\t', &pad)
}

pub fn leading_spaces_to_tabs(text: &str, width: usize) -> String {
    let width = width.max(1);
    text.lines()
        .map(|line| {
            let spaces = line.len() - line.trim_start_matches(' ').len();
            let tabs = spaces / width;
            let rest = spaces % width;
            format!("{}{}{}", "\t".repeat(tabs), " ".repeat(rest), &line[spaces..])
        })
        .collect::<Vec<_>>()
        .join("\n")
        + if text.ends_with('\n') { "\n" } else { "" }
}

/// Add a Markdown hard break (two trailing spaces) to every
/// non-empty line that is not already a block boundary.
pub fn add_hard_breaks(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        out.push_str(line);
        let next = lines.get(i + 1);
        if !line.trim().is_empty()
            && next.is_some_and(|n| !n.trim().is_empty())
            && !line.ends_with("  ")
            && !line.ends_with('\\')
        {
            out.push_str("  ");
        }
        if i + 1 < lines.len() {
            out.push('\n');
        }
    }
    if text.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Smart quotes + dashes + ellipsis conversion (document-wide).
pub fn smart_punctuate(text: &str, quotes: bool, dashes: bool) -> String {
    let mut s = text.to_string();
    if dashes {
        s = s.replace("---", "—").replace("--", "–").replace("...", "…");
    }
    if quotes {
        let mut out = String::with_capacity(s.len());
        let mut open_double = true;
        let mut open_single = true;
        let mut in_code = false;
        for line in s.split_inclusive('\n') {
            if line.trim_start().starts_with("```") {
                in_code = !in_code;
                out.push_str(line);
                continue;
            }
            if in_code {
                out.push_str(line);
                continue;
            }
            for c in line.chars() {
                match c {
                    '"' => {
                        out.push(if open_double { '“' } else { '”' });
                        open_double = !open_double;
                    }
                    '\'' => {
                        out.push(if open_single { '‘' } else { '’' });
                        open_single = !open_single;
                    }
                    _ => out.push(c),
                }
            }
        }
        s = out;
    }
    s
}

/// Number display-math blocks: append `\tag{n}` before the
/// closing `$$` of each `$$ … $$` block that lacks a tag.
pub fn number_equations(text: &str) -> String {
    let mut out = String::new();
    let mut n = 0usize;
    let mut rest = text;
    while let Some(start) = rest.find("$$") {
        let after = &rest[start + 2..];
        let Some(end_rel) = after.find("$$") else { break };
        let inner = &after[..end_rel];
        n += 1;
        out.push_str(&rest[..start + 2]);
        if inner.contains("\\tag{") {
            out.push_str(inner);
        } else {
            out.push_str(inner.trim_end());
            out.push_str(&format!(" \\tag{{{n}}}"));
            if inner.ends_with('\n') {
                out.push('\n');
            }
        }
        out.push_str("$$");
        rest = &after[end_rel + 2..];
    }
    out.push_str(rest);
    out
}

/// Renumber existing `\tag{n}` in order, adding tags where missing.
pub fn renumber_equations(text: &str) -> String {
    // Strip existing tags first, then number from scratch.
    let mut stripped = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("\\tag{") {
        stripped.push_str(&rest[..i]);
        let after = &rest[i + 5..];
        match after.find('}') {
            Some(j) => rest = &after[j + 1..],
            None => {
                rest = after;
                break;
            }
        }
    }
    stripped.push_str(rest);
    number_equations(&stripped)
}

pub fn convert_line_endings(text: &str, crlf: bool) -> String {
    let lf = text.replace("\r\n", "\n").replace('\r', "\n");
    if crlf {
        lf.replace('\n', "\r\n")
    } else {
        lf
    }
}

/// Toggle/set the task checkbox on `line`; None if not a task line.
pub fn set_task_state(line: &str, done: Option<bool>) -> Option<String> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    // list marker
    if i < bytes.len() && matches!(bytes[i], b'-' | b'*' | b'+') {
        i += 1;
    } else {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start || i >= bytes.len() || !matches!(bytes[i], b'.' | b')') {
            return None;
        }
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b' ' {
        return None;
    }
    i += 1;
    if line[i..].starts_with("[ ]") || line[i..].starts_with("[x]") || line[i..].starts_with("[X]") {
        let cur = !line[i..].starts_with("[ ]");
        let next = done.unwrap_or(!cur);
        let mut out = line.to_string();
        out.replace_range(i..i + 3, if next { "[x]" } else { "[ ]" });
        Some(out)
    } else {
        None
    }
}

impl OpenMdApp {
    /// Open Preferences, optionally on a specific page; with no
    /// page it reopens on the last page used (D-77).
    pub fn open_settings(&mut self, tab: Option<SettingsTab>) {
        if let Some(tab) = tab {
            self.settings_tab = tab;
        }
        self.config.last_settings_tab = self.settings_tab.code().to_string();
        // The link notice belongs to the document surface
        // Settings covers; its URL must not outlive the switch.
        self.clear_link_notice();
        self.settings_open = true;
        self.persist_config();
    }

    pub fn has_selection(&self) -> bool {
        self.doc_sel_range().is_some()
            || self.preview_select_all
            || self.edit_cursor.as_ref().is_some_and(|r| r.start < r.end)
            || self.source_sel.as_ref().is_some_and(|r| r.start < r.end)
    }

    fn guard_read_only(&mut self) -> bool {
        if self.read_only {
            self.status_msg = self.t("msg.read_only_blocked");
            true
        } else {
            false
        }
    }

    /// Whole-document transform as one undoable commit.
    fn transform_document(&mut self, f: impl FnOnce(&str) -> String) {
        if self.guard_read_only() {
            return;
        }
        self.flush_pending_edits();
        let new = f(&self.text.clone());
        if new != self.text {
            let full = 0..self.text.len();
            self.commit_range(full, &new);
        }
        self.status_msg = self.t("msg.done");
    }

    // -- File ----------------------------------------------------

    /// File → Reopen with Encoding ▸ …: re-read the file from
    /// disk decoding as `enc`; the encoding is remembered so a
    /// later save writes back in the same encoding.
    pub fn reopen_with_encoding(&mut self, enc: DocEncoding) {
        let Some(path) = self.path.clone() else { return };
        match std::fs::read(&path) {
            Ok(bytes) => {
                let text = crate::util::decode_as(&bytes, enc);
                self.doc_encoding = enc;
                self.doc_encoding_suspect = None;
                let full = 0..self.text.len();
                let was_read_only = self.read_only;
                self.read_only = false;
                // Reopen is not an edit: install without an undo
                // entry by committing then clearing the push is
                // overkill; commit_range keeps it undoable, which
                // is the safer behaviour if the guess was wrong.
                self.commit_range(full, &text);
                self.read_only = was_read_only;
                self.saved_text = self.text.clone();
                self.refresh_modified();
                self.status_msg = self.tf("msg.reopened_encoding", &[enc.label()]);
            }
            Err(e) => {
                self.status_msg = self.tf(
                    "msg.open_failed",
                    &[&path.display().to_string(), &e.to_string()],
                );
            }
        }
    }

    /// File → Move To...: save to a new location and delete the
    /// old file (a real move, not Save As).
    pub fn move_to(&mut self) {
        if self.guard_read_only() {
            return;
        }
        let old = self.path.clone();
        if self.save_as() {
            if let (Some(old), Some(new)) = (old, self.path.clone()) {
                if old != new {
                    let _ = std::fs::remove_file(&old);
                    self.status_msg =
                        self.tf("msg.moved_to", &[&new.display().to_string()]);
                }
            }
        }
    }

    /// File → Save All...: this window's document (other windows
    /// save through the same command in their own window; the
    /// root broadcasts via window_requests in main).
    pub fn save_all(&mut self) {
        self.window_requests
            .push(crate::app::WindowRequest::SaveAll);
        self.status_msg = self.t("msg.save_all_done");
    }

    // -- Edit: Delete Range --------------------------------------

    fn cursor_byte(&self) -> usize {
        if let Some(sel) = &self.edit_cursor {
            if let Some(block) = self.editing.and_then(|i| self.parsed.blocks.get(i)) {
                return (block.source_start + sel.start).min(self.text.len());
            }
        }
        if let Some(range) = self.doc_sel_range() {
            return range.start;
        }
        if let Some(block) = self.active_block().and_then(|i| self.parsed.blocks.get(i)) {
            return block.source_start;
        }
        self.text.len()
    }

    fn delete_range(&mut self, range: Range<usize>) {
        if self.guard_read_only() || range.is_empty() {
            return;
        }
        self.flush_pending_edits();
        let range = range.start.min(self.text.len())..range.end.min(self.text.len());
        if !range.is_empty() {
            self.commit_range(range, "");
        }
    }

    pub fn delete_word_at_cursor(&mut self) {
        let pos = self.cursor_byte();
        let text = &self.text;
        let mut start = pos;
        while start > 0 {
            let c = text[..start].chars().next_back().unwrap();
            if c.is_alphanumeric() || c == '_' {
                start -= c.len_utf8();
            } else {
                break;
            }
        }
        let mut end = pos;
        while end < text.len() {
            let c = text[end..].chars().next().unwrap();
            if c.is_alphanumeric() || c == '_' {
                end += c.len_utf8();
            } else {
                break;
            }
        }
        if start == end {
            // On whitespace/punctuation: delete the run of it.
            end = pos;
            while end < text.len() && !text[end..].chars().next().unwrap().is_alphanumeric() {
                end += text[end..].chars().next().unwrap().len_utf8();
                if text[..end].ends_with('\n') {
                    break;
                }
            }
        }
        self.delete_range(start..end);
    }

    pub fn delete_to_line_boundary(&mut self, to_start: bool) {
        let pos = self.cursor_byte();
        if to_start {
            let start = self.text[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
            self.delete_range(start..pos);
        } else {
            let end = self.text[pos..]
                .find('\n')
                .map(|i| pos + i)
                .unwrap_or(self.text.len());
            self.delete_range(pos..end);
        }
    }

    pub fn delete_current_line(&mut self) {
        let pos = self.cursor_byte();
        let start = self.text[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let end = self.text[pos..]
            .find('\n')
            .map(|i| pos + i + 1)
            .unwrap_or(self.text.len());
        self.delete_range(start..end);
    }

    pub fn delete_current_paragraph(&mut self) {
        self.delete_current_block();
    }

    // -- Edit: Math Tools ----------------------------------------

    pub fn math_insert_inline(&mut self) {
        if self.guard_read_only() {
            return;
        }
        self.insert_block_after_current("$x$", 1, true);
    }

    pub fn math_number_equations(&mut self, renumber: bool) {
        self.transform_document(|t| {
            if renumber {
                renumber_equations(t)
            } else {
                number_equations(t)
            }
        });
    }

    // -- Edit: Smart Punctuation / Line Endings / Spaces ---------

    pub fn convert_smart_punctuation(&mut self) {
        let (q, d) = (self.config.smart_quotes, self.config.smart_dashes);
        self.transform_document(|t| smart_punctuate(t, q || !d, d || !q));
    }

    pub fn set_line_endings(&mut self, crlf: bool) {
        self.transform_document(|t| convert_line_endings(t, crlf));
    }

    pub fn spaces_trim_trailing(&mut self) {
        self.transform_document(trim_trailing_spaces);
    }
    pub fn spaces_collapse_blank(&mut self) {
        self.transform_document(collapse_blank_lines);
    }
    pub fn spaces_tabs_to_spaces(&mut self) {
        let w = self.config.tab_width as usize;
        self.transform_document(|t| tabs_to_spaces(t, w));
    }
    pub fn spaces_to_tabs(&mut self) {
        let w = self.config.tab_width as usize;
        self.transform_document(|t| leading_spaces_to_tabs(t, w));
    }
    pub fn spaces_hard_breaks(&mut self) {
        self.transform_document(add_hard_breaks);
    }

    // -- Paragraph: Code Tools / Alert / Task Status -------------

    fn current_code_block(&self) -> Option<(usize, Range<usize>, String)> {
        let idx = self.active_block()?;
        let block = self.parsed.blocks.get(idx)?;
        if matches!(block.kind, openmd_markdown::BlockKind::CodeBlock { .. }) {
            Some((
                idx,
                block.source_start..block.source_end,
                self.text[block.source_start..block.source_end].to_string(),
            ))
        } else {
            None
        }
    }

    pub fn code_set_language(&mut self, lang: &str) {
        if self.guard_read_only() {
            return;
        }
        match self.current_code_block() {
            Some((_, range, _)) => {
                self.set_code_language_at(range.start, range.end, lang);
            }
            None => self.status_msg = self.t("msg.no_code_block"),
        }
    }

    pub fn code_copy_block(&mut self) {
        match self.current_code_block() {
            Some((_, _, src)) => {
                let body: Vec<&str> = src
                    .lines()
                    .skip(1)
                    .take_while(|l| !l.trim_start().starts_with("```"))
                    .collect();
                self.copy_text_to_clipboard(&body.join("\n"));
            }
            None => self.status_msg = self.t("msg.no_code_block"),
        }
    }

    /// Paragraph → Alert ▸ NOTE/TIP/IMPORTANT/WARNING/CAUTION:
    /// turn the current block into a GitHub-style callout (or
    /// insert one when there is no current block).
    pub fn insert_callout(&mut self, kind: &str) {
        if self.guard_read_only() {
            return;
        }
        self.flush_pending_edits();
        if let Some(block) = self
            .active_block()
            .and_then(|i| self.parsed.blocks.get(i))
            .cloned()
        {
            let src = self.text[block.source_start..block.source_end].to_string();
            if src.trim_start().starts_with('>') {
                // Already a quote/callout: retag the first line.
                let mut lines: Vec<String> =
                    src.lines().map(|l| l.to_string()).collect();
                if let Some(first) = lines.first_mut() {
                    *first = format!("> [!{kind}]");
                }
                self.commit_range(
                    block.source_start..block.source_end,
                    &lines.join("\n"),
                );
                return;
            }
            let quoted = src
                .lines()
                .map(|l| format!("> {l}"))
                .collect::<Vec<_>>()
                .join("\n");
            self.commit_range(
                block.source_start..block.source_end,
                &format!("> [!{kind}]\n{quoted}"),
            );
        } else {
            self.insert_block_after_current(&format!("> [!{kind}]\n> "), 2, true);
        }
    }

    /// Paragraph → Task Status: set/toggle the checkbox on the
    /// cursor's line (or the first task line of the block).
    pub fn set_task_status(&mut self, done: Option<bool>) {
        if self.guard_read_only() {
            return;
        }
        self.flush_pending_edits();
        let pos = self.cursor_byte();
        let line_start = self.text[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = self.text[pos..]
            .find('\n')
            .map(|i| pos + i)
            .unwrap_or(self.text.len());
        let line = self.text[line_start..line_end].to_string();
        if let Some(new_line) = set_task_state(&line, done) {
            self.commit_range(line_start..line_end, &new_line);
            return;
        }
        // Fall back to the first task line in the active block.
        if let Some(block) = self
            .active_block()
            .and_then(|i| self.parsed.blocks.get(i))
            .cloned()
        {
            let src = self.text[block.source_start..block.source_end].to_string();
            let mut offset = block.source_start;
            for l in src.lines() {
                if let Some(new_line) = set_task_state(l, done) {
                    self.commit_range(offset..offset + l.len(), &new_line);
                    return;
                }
                offset += l.len() + 1;
            }
        }
        self.status_msg = self.t("msg.no_task");
    }

    pub fn cursor_on_task(&self) -> bool {
        let pos = self.cursor_byte();
        let line_start = self.text[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = self.text[pos..]
            .find('\n')
            .map(|i| pos + i)
            .unwrap_or(self.text.len());
        set_task_state(&self.text[line_start..line_end], None).is_some()
            || self
                .active_block()
                .and_then(|i| self.parsed.blocks.get(i))
                .is_some_and(|b| {
                    self.text[b.source_start..b.source_end]
                        .lines()
                        .any(|l| set_task_state(l, None).is_some())
                })
    }

    // -- View -----------------------------------------------------

    pub fn toggle_read_only(&mut self) {
        if !self.read_only {
            self.flush_pending_edits();
            self.editing = None;
        }
        self.read_only = !self.read_only;
        self.status_msg = self.t(if self.read_only {
            "msg.read_only_on"
        } else {
            "msg.read_only_off"
        });
    }
}

// ---------------------------------------------------------------------
// Format → Image submenu (D-27) + selection web search (D-86)
// ---------------------------------------------------------------------

/// Percent-encode a search query (RFC 3986 unreserved kept).
pub fn percent_encode_query(q: &str) -> String {
    let mut out = String::new();
    for b in q.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Display name for the configured search service, shown
/// in the context menu's search row (R14 D-189 restored
/// the row R12 D-141 had removed on a mis-measurement).
pub fn search_service_name(service: &str) -> String {
    match service.trim().to_ascii_lowercase().as_str() {
        "bing" => "Bing".to_string(),
        "baidu" => "百度".to_string(),
        "duckduckgo" | "ddg" => "DuckDuckGo".to_string(),
        "yandex" => "Yandex".to_string(),
        "" | "google" => "Google".to_string(),
        other if other.starts_with("http") => "Web".to_string(),
        other => {
            let mut c = other.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => "Google".to_string(),
            }
        }
    }
}

/// Cap a web-search query at 512 chars (char-boundary
/// safe): a whole-document selection would otherwise
/// render in full and produce an unbounded URL.
pub fn truncate_search_query(query: &str) -> String {
    let trimmed = query.trim();
    match trimmed.char_indices().nth(512) {
        Some((byte, _)) => trimmed[..byte].trim_end().to_string(),
        None => trimmed.to_string(),
    }
}

/// Search URL for `query` under the configured service: a known
/// name (google/bing/baidu/duckduckgo/yandex), or a URL template
/// containing `{}` / `%s` / `{query}`. Unknown values fall back
/// to Google rather than opening something arbitrary.
pub fn search_url(service: &str, query: &str) -> String {
    let q = percent_encode_query(query.trim());
    let s = service.trim();
    if s.starts_with("http://") || s.starts_with("https://") {
        if s.contains("{}") {
            return s.replace("{}", &q);
        }
        if s.contains("{query}") {
            return s.replace("{query}", &q);
        }
        if s.contains("%s") {
            return s.replace("%s", &q);
        }
        return format!("{s}{q}");
    }
    match s.to_ascii_lowercase().as_str() {
        "bing" => format!("https://www.bing.com/search?q={q}"),
        "baidu" => format!("https://www.baidu.com/s?wd={q}"),
        "duckduckgo" | "ddg" => format!("https://duckduckgo.com/?q={q}"),
        "yandex" => format!("https://yandex.com/search/?text={q}"),
        _ => format!("https://www.google.com/search?q={q}"),
    }
}

/// YAML front matter asks for image auto-upload
/// (`typora-upload-images: true`). Only honoured when the
/// Settings → Image switch `image_yaml_upload` is on.
pub fn yaml_upload_enabled(text: &str) -> bool {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return false;
    }
    for line in lines {
        let t = line.trim();
        if t == "---" || t == "..." {
            break;
        }
        if let Some((k, v)) = t.split_once(':') {
            if k.trim() == "typora-upload-images" {
                return matches!(
                    v.trim().trim_matches(['"', '\'']).to_ascii_lowercase().as_str(),
                    "true" | "yes" | "1" | "on"
                );
            }
        }
    }
    false
}

/// Convert one image snippet between Markdown and HTML syntax,
/// preserving alt/url/title/width. `None` when unparseable.
pub fn convert_image_syntax(snippet: &str, to_html: bool) -> Option<String> {
    let s = snippet.trim();
    let (alt, url, title, width) = if s.starts_with("![") {
        let close = s.find("](")?;
        let alt = s[2..close].to_string();
        let rest = &s[close + 2..];
        let end = rest.rfind(')')?;
        let inner = rest[..end].trim();
        let (url, title) = if let Some(stripped) = inner.strip_prefix('<') {
            let gt = stripped.find('>')?;
            let after = stripped[gt + 1..].trim();
            (
                stripped[..gt].to_string(),
                after
                    .strip_prefix('"')
                    .and_then(|t| t.strip_suffix('"'))
                    .map(str::to_string),
            )
        } else {
            match inner.split_once(char::is_whitespace) {
                Some((u, t)) => (
                    u.to_string(),
                    t.trim()
                        .strip_prefix('"')
                        .and_then(|t| t.strip_suffix('"'))
                        .map(str::to_string),
                ),
                None => (inner.to_string(), None),
            }
        };
        let width = s
            .get(end + close + 4..)
            .unwrap_or("")
            .split(['{', '}', ' '])
            .find_map(|part| part.strip_prefix("width="))
            .and_then(|w| w.parse::<u32>().ok());
        (alt, url, title, width)
    } else if s.to_ascii_lowercase().starts_with("<img") {
        let attr = |name: &str| -> Option<String> {
            let lower = s.to_ascii_lowercase();
            let at = lower.find(&format!("{name}="))? + name.len() + 1;
            let rest = &s[at..];
            if let Some(q) = rest.strip_prefix('"') {
                q.find('"').map(|e| q[..e].to_string())
            } else if let Some(q) = rest.strip_prefix('\'') {
                q.find('\'').map(|e| q[..e].to_string())
            } else {
                Some(
                    rest.split(|c: char| c.is_whitespace() || c == '>' || c == '/')
                        .next()
                        .unwrap_or("")
                        .to_string(),
                )
            }
        };
        (
            attr("alt").unwrap_or_default(),
            attr("src")?,
            attr("title"),
            attr("width").and_then(|w| w.parse::<u32>().ok()),
        )
    } else {
        return None;
    };
    if url.is_empty() {
        return None;
    }
    if to_html {
        let esc = |v: &str| v.replace('&', "&amp;").replace('"', "&quot;");
        let mut out = format!("<img src=\"{}\" alt=\"{}\"", esc(&url), esc(&alt));
        if let Some(w) = width {
            out.push_str(&format!(" width=\"{w}\""));
        }
        if let Some(t) = &title {
            out.push_str(&format!(" title=\"{}\"", esc(t)));
        }
        out.push_str(" />");
        Some(out)
    } else {
        let mut out = crate::images::image_markdown(&alt, &url);
        if let Some(t) = &title {
            // image_markdown ends with ')'; title goes before it.
            out.insert_str(out.len() - 1, &format!(" \"{}\"", t.replace('"', "'")));
        }
        // R4 D-68: Markdown has no width syntax and Typora
        // ignores the old `{width=N}` extension, so the
        // conversion drops the width instead of writing a
        // non-portable attribute (zoom lives in `<img
        // width>`; converting back to HTML re-adds it only
        // from a legacy `{width=N}` source).
        let _ = width;
        Some(out)
    }
}

/// Every image in a block (paragraph-inline, quote/callout
/// children, list items, table cells), deduped by source
/// offset — a quote carries its inner spans both on itself
/// and on its children — plus whether any non-image text
/// rides along.
pub fn block_images(
    block: &openmd_markdown::Block,
) -> (Vec<(String, usize)>, bool) {
    fn walk_spans(
        spans: &[openmd_markdown::InlineSpan],
        images: &mut Vec<(String, usize)>,
        has_text: &mut bool,
    ) {
        for span in spans {
            match &span.image {
                Some(img) => {
                    if !images.iter().any(|(_, s)| *s == span.source_start) {
                        images.push((img.url.clone(), span.source_start));
                    }
                }
                None => {
                    if !span.text.trim().is_empty() {
                        *has_text = true;
                    }
                }
            }
        }
    }
    fn walk(
        block: &openmd_markdown::Block,
        images: &mut Vec<(String, usize)>,
        has_text: &mut bool,
    ) {
        walk_spans(&block.spans, images, has_text);
        for item in &block.items {
            walk_spans(&item.spans, images, has_text);
            for child in &item.children {
                walk(child, images, has_text);
            }
        }
        for row in &block.rows {
            for cell in row {
                walk_spans(cell, images, has_text);
            }
        }
        for child in &block.children {
            walk(child, images, has_text);
        }
    }
    let mut images = Vec::new();
    let mut has_text = false;
    walk(block, &mut images, &mut has_text);
    images.sort_by_key(|(_, start)| *start);
    (images, has_text)
}

/// The block's sole image when the block is nothing but
/// that image (a lone paragraph / quote / list-item image,
/// no caption text): the right-click fallback when the
/// painted rect was not hit (loading/failed placeholder,
/// stale rect). A text-bearing block returns `None` so a
/// text right-click never becomes an image menu.
pub fn sole_block_image(
    block: &openmd_markdown::Block,
) -> Option<(String, usize)> {
    let (images, has_text) = block_images(block);
    if has_text || images.len() != 1 {
        return None;
    }
    images.into_iter().next()
}

/// Default file name for Save Image As (R4-07): the local
/// file's own name, else the URL path's name when it
/// carries a known image extension, else the `data:` MIME
/// type's extension — never a blanket `image.png` for a
/// JPEG/GIF/WebP source.
pub fn image_save_as_filename(url: &str, local_name: Option<String>) -> String {
    if let Some(name) = local_name.filter(|n| !n.is_empty()) {
        return name;
    }
    const EXTS: [&str; 10] = [
        "png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "ico", "avif", "tiff",
    ];
    if let Some(rest) = url.strip_prefix("data:image/") {
        let mime = rest
            .split([';', ','])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let ext = match mime.as_str() {
            "jpeg" => "jpg",
            "svg+xml" => "svg",
            "x-icon" | "vnd.microsoft.icon" => "ico",
            other if EXTS.contains(&other) => other,
            _ => "png",
        };
        return format!("image.{ext}");
    }
    let path = url.split(['?', '#']).next().unwrap_or(url);
    if let Some(name) = path.rsplit('/').next().filter(|n| !n.is_empty()) {
        if let Some((stem, ext)) = name.rsplit_once('.') {
            if !stem.is_empty() && EXTS.contains(&ext.to_ascii_lowercase().as_str()) {
                return name.to_string();
            }
        }
    }
    "image.png".to_string()
}

/// Same file on disk (exact path, or canonical equality
/// for `./` / symlink spellings of an existing dest).
pub fn same_file_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    a == b
        || matches!(
            (a.canonicalize(), b.canonicalize()),
            (Ok(x), Ok(y)) if x == y
        )
}

/// Save Image As worker body (R4-07): read the local file
/// or download the remote/`data:` image and write the
/// chosen path. Runs on a background thread; the document
/// reference is left untouched.
pub fn write_image_save_as(
    src: Option<std::path::PathBuf>,
    url: &str,
    dest_path: &std::path::Path,
) -> Result<(), String> {
    let bytes = match &src {
        Some(src) => std::fs::read(src).ok(),
        None => crate::images::remote_image_bytes(url),
    };
    let bytes = bytes.ok_or_else(|| "image not found".to_string())?;
    if let Some(parent) = dest_path.parent() {
        if !parent.as_os_str().is_empty() {
            crate::images::ensure_real_dir(parent).map_err(|e| e.to_string())?;
        }
    }
    std::fs::write(dest_path, bytes).map_err(|e| e.to_string())
}

impl OpenMdApp {
    /// The image Format → Image acts on: the clicked/selected
    /// image, else the first image in the active (editing/focused)
    /// block. `None` greys the single-image items (Typora).
    pub fn current_image(&self) -> Option<(usize, String, usize)> {
        if let Some(sel) = self.images.selected_image() {
            return Some(sel);
        }
        let idx = self.active_block()?;
        let block = self.parsed.blocks.get(idx)?;
        block_images(block)
            .0
            .into_iter()
            .next()
            .map(|(url, start)| (idx, url, start))
    }

    /// Bind the right-click menu to the image actually
    /// clicked in block `idx` (R4-03): a painted-rect hit
    /// wins (inline / quote / list / table images alike),
    /// else a sole-image block falls back to its image.
    /// The image selection is synced to the target so
    /// every menu item — Delete File and Move included —
    /// acts on it through `current_image()`, never on a
    /// previously selected image elsewhere. Returns true
    /// when the menu is an image menu. A text right-click
    /// in an image-bearing block records the decision and
    /// returns false.
    pub fn sync_ctx_image_target(
        &mut self,
        idx: usize,
        pos: Option<egui::Pos2>,
    ) -> bool {
        let hit = pos.and_then(|p| self.images.image_at(idx, p));
        let target = hit.or_else(|| {
            self.parsed
                .blocks
                .get(idx)
                .and_then(sole_block_image)
        });
        self.ctx_image_decision_block = Some(idx);
        match target {
            Some((url, start)) => {
                self.clear_pending_image_controls();
                self.images.select(idx, &url, start);
                self.ctx_image_target = Some((idx, url, start));
                true
            }
            None => {
                self.ctx_image_target = None;
                false
            }
        }
    }

    fn image_local_path(&self, url: &str) -> Option<std::path::PathBuf> {
        crate::images::ImageCache::resolve(
            self.doc_dir().as_deref(),
            self.parsed.front_matter.root_url.as_deref(),
            url,
        )
        .filter(|p| p.is_file())
    }

    /// Path as written into Markdown for `path`: relative to the
    /// document directory when possible (with `./` per setting).
    fn image_display_path(&self, path: &std::path::Path) -> String {
        if let Some(dir) = self.doc_dir() {
            if let Some(rel) = crate::images::relative_path(&dir, path) {
                let mut display = rel.to_string_lossy().replace('\\', "/");
                if self.config.image_relative_prefix
                    && !display.starts_with("./")
                    && !display.starts_with("../")
                {
                    display = format!("./{display}");
                }
                return display;
            }
        }
        path.to_string_lossy().replace('\\', "/")
    }

    /// Rewrite every Markdown reference to `url` to `new_dest`.
    fn rewrite_image_dest(&mut self, url: &str, new_dest: &str) -> usize {
        self.flush_pending_edits();
        let refs: Vec<_> = crate::app::find_local_image_refs(&self.text)
            .into_iter()
            .filter(|(_, dest)| dest == url)
            .collect();
        if refs.is_empty() {
            // HTML <img src="url"> form.
            let needle = format!("src=\"{url}\"");
            if self.text.contains(&needle) {
                let new_text = self.text.replacen(&needle, &format!("src=\"{new_dest}\""), 1);
                let full = 0..self.text.len();
                self.commit_range(full, &new_text);
                return 1;
            }
            return 0;
        }
        let mut text = self.text.clone();
        for (range, _) in refs.iter().rev() {
            text.replace_range(range.clone(), new_dest);
        }
        let full = 0..self.text.len();
        self.commit_range(full, &text);
        refs.len()
    }

    pub fn image_open_location(&mut self, ctx: &egui::Context) {
        let Some((_, url, _)) = self.current_image() else {
            self.status_msg = self.t("msg.no_image_selected");
            return;
        };
        match self.image_local_path(&url).and_then(|p| p.parent().map(|d| d.to_path_buf())) {
            Some(dir) => ctx.open_url(egui::OpenUrl::new_tab(format!(
                "file://{}",
                dir.display()
            ))),
            None => self.status_msg = self.t("msg.no_image_selected"),
        }
    }

    /// Copy the image itself (pixels) to the clipboard.
    pub fn image_copy_pixels(&mut self) {
        let Some((_, url, _)) = self.current_image() else {
            self.status_msg = self.t("msg.no_image_selected");
            return;
        };
        let bytes = match self.image_local_path(&url) {
            Some(path) => std::fs::read(&path).ok(),
            None => crate::images::remote_image_bytes(&url),
        };
        let result = bytes
            .and_then(|b| crate::images::decode_raster_bytes(&b))
            .ok_or_else(|| "cannot decode image".to_string())
            .and_then(|img| {
                let rgba = img.to_rgba8();
                let (w, h) = (rgba.width() as usize, rgba.height() as usize);
                arboard::Clipboard::new()
                    .and_then(|mut c| {
                        c.set_image(arboard::ImageData {
                            width: w,
                            height: h,
                            bytes: std::borrow::Cow::Owned(rgba.into_raw()),
                        })
                    })
                    .map_err(|e| e.to_string())
            });
        self.status_msg = match result {
            Ok(()) => self.t("msg.image_copied"),
            Err(e) => self.tf("msg.image_copy_failed2", &[&e]),
        };
    }

    /// Zoom to `pct`% of natural width; `None` resets (drops the
    /// width attribute by converting back to Markdown syntax).
    pub fn image_zoom(&mut self, pct: Option<u32>) {
        let Some((block_idx, url, start)) = self.current_image() else {
            self.status_msg = self.t("msg.no_image_selected");
            return;
        };
        match pct {
            None => {
                // Reset: convert to Markdown, then drop any
                // {width=N} the conversion preserved.
                self.image_convert_syntax(false);
                if let Some((_, _, start)) = self.current_image() {
                    self.flush_pending_edits();
                    if let Some(range) = self.image_source_range(start) {
                        let snippet = self.text[range.clone()].to_string();
                        if let Some(at) = snippet.rfind("{width=") {
                            if snippet.ends_with('}') {
                                let stripped = snippet[..at].to_string();
                                self.commit_range(range, &stripped);
                            }
                        }
                    }
                }
            }
            Some(pct) => {
                let natural = self
                    .image_local_path(&url)
                    .and_then(|p| std::fs::read(p).ok())
                    .and_then(|b| crate::images::probe_image_dimensions(&b))
                    .map(|(w, _)| w)
                    .unwrap_or(800);
                let width = ((natural as u64 * pct as u64) / 100).max(1) as u32;
                if !self.set_image_width(block_idx, &url, start, width) {
                    self.status_msg = self.t("msg.no_image_selected");
                }
            }
        }
    }

    pub fn image_convert_syntax(&mut self, to_html: bool) {
        let Some((_, _, start)) = self.current_image() else {
            self.status_msg = self.t("msg.no_image_selected");
            return;
        };
        self.flush_pending_edits();
        let Some(range) = self.image_source_range(start) else {
            self.status_msg = self.t("msg.no_image_selected");
            return;
        };
        let snippet = self.text[range.clone()].to_string();
        match convert_image_syntax(&snippet, to_html) {
            Some(new) if new != snippet => self.commit_range(range, &new),
            Some(_) => {}
            None => self.status_msg = self.t("msg.no_image_selected"),
        }
    }

    /// Ask (modal) before deleting the image file + its syntax.
    pub fn image_delete_file_ask(&mut self) {
        let Some((_, url, _)) = self.current_image() else {
            self.status_msg = self.t("msg.no_image_selected");
            return;
        };
        match self.image_local_path(&url) {
            Some(path) => self.image_delete_confirm = Some((path, url)),
            None => self.status_msg = self.t("msg.no_image_selected"),
        }
    }

    pub fn image_delete_file_confirm(&mut self, ok: bool) {
        let Some((path, url)) = self.image_delete_confirm.take() else {
            return;
        };
        if !ok {
            return;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {
                // Remove the syntax too (undoable); a dangling
                // reference to a deleted file helps nobody.
                // Guard: only when the current image is still
                // the one whose file was deleted.
                if let Some((_, _, start)) =
                    self.current_image().filter(|(_, u, _)| *u == url)
                {
                    self.flush_pending_edits();
                    if let Some(range) = self.image_source_range(start) {
                        self.commit_range(range, "");
                    }
                }
                self.clear_image_selection();
                self.status_msg = self.t("msg.image_deleted");
            }
            Err(e) => {
                self.status_msg = self.tf("msg.delete_failed", &[&e.to_string()]);
            }
        }
    }

    pub fn image_upload_current(&mut self) {
        let Some((_, url, _)) = self.current_image() else {
            self.status_msg = self.t("msg.no_image_selected");
            return;
        };
        let Some(path) = self.image_local_path(&url) else {
            self.status_msg = self.t("msg.no_image_selected");
            return;
        };
        if !crate::images::validate_image_file(&path) {
            self.status_msg = self.tf("msg.image_copy_failed2", &["not an image file"]);
            return;
        }
        match self.upload_image(&path) {
            Ok(remote) => {
                self.rewrite_image_dest(&url, &remote);
                self.status_msg = self.tf("msg.images_uploaded", &["1"]);
            }
            Err(e) => {
                self.status_msg = self.tf("msg.images_upload_partial", &["0", &e]);
            }
        }
    }

    pub fn image_reload_all(&mut self) {
        self.images.reload();
        self.status_msg = self.t("msg.images_reloaded");
    }

    /// Copy/move one or all local images into `dir` (dialog
    /// result), rewriting references. Move deletes originals
    /// only after a successful copy to a different file.
    pub fn image_transfer_to(&mut self, dir: std::path::PathBuf, only_url: Option<&str>, mv: bool) {
        self.flush_pending_edits();
        let refs = crate::app::find_local_image_refs(&self.text);
        let mut seen: std::collections::HashSet<String> = Default::default();
        let mut rewrites: Vec<(String, String)> = Vec::new();
        let mut failures: Vec<String> = Vec::new();
        for (_, dest) in &refs {
            if only_url.is_some_and(|u| u != dest) || !seen.insert(dest.clone()) {
                continue;
            }
            let Some(src) = self.image_local_path(dest) else {
                failures.push(format!("{dest}: file not found"));
                continue;
            };
            if !crate::images::validate_image_file(&src) {
                failures.push(format!("{dest}: not an image file"));
                continue;
            }
            match crate::images::copy_image_to_folder(&src, &dir) {
                Ok(copied) => {
                    if mv && copied != src {
                        if let Err(e) = std::fs::remove_file(&src) {
                            failures.push(format!("{dest}: {e}"));
                            continue;
                        }
                    }
                    rewrites.push((dest.clone(), self.image_display_path(&copied)));
                }
                Err(e) => failures.push(format!("{dest}: {e}")),
            }
        }
        let n = rewrites.len();
        for (old, new) in &rewrites {
            if old != new {
                self.rewrite_image_dest(old, new);
            }
        }
        self.status_msg = if !failures.is_empty() {
            self.tf(
                "msg.images_upload_partial",
                &[&n.to_string(), &failures.join("; ")],
            )
        } else if mv {
            self.tf("msg.images_moved_n", &[&n.to_string()])
        } else {
            self.tf("msg.images_copied_n", &[&n.to_string()])
        };
    }

    /// Rename/move the current image to an exact path (dialog).
    pub fn image_move_to_path(&mut self, dest_path: std::path::PathBuf, url: &str) {
        let Some(src) = self.image_local_path(url) else {
            self.status_msg = self.t("msg.no_image_selected");
            return;
        };
        if src == dest_path {
            return;
        }
        if let Some(parent) = dest_path.parent() {
            if let Err(e) = crate::images::ensure_real_dir(parent) {
                self.status_msg = self.tf("msg.image_copy_failed2", &[&e.to_string()]);
                return;
            }
        }
        let moved = std::fs::rename(&src, &dest_path).or_else(|_| {
            std::fs::copy(&src, &dest_path).and_then(|_| std::fs::remove_file(&src))
        });
        match moved {
            Ok(()) => {
                let display = self.image_display_path(&dest_path);
                self.rewrite_image_dest(url, &display);
                self.status_msg = self.tf("msg.images_moved_n", &["1"]);
            }
            Err(e) => {
                self.status_msg = self.tf("msg.image_copy_failed2", &[&e.to_string()]);
            }
        }
    }

    /// Save Image As result: copy the image bytes to the
    /// chosen path (local file or remote download), without
    /// rewriting the document reference. The read /
    /// download / write runs on a background thread
    /// (R4-07): a slow remote fetch or a large local file
    /// no longer freezes the UI thread; `poll_image_save_as`
    /// reports the outcome in the status bar.
    pub fn image_save_as_to(&mut self, dest_path: std::path::PathBuf, url: &str) {
        let src = self.image_local_path(url);
        if let Some(src) = &src {
            if same_file_path(src, &dest_path) {
                // Saving onto itself: say so instead of the
                // old silent return (R4-07).
                self.status_msg = self.tf(
                    "msg.image_copy_failed2",
                    &["destination is the image itself"],
                );
                return;
            }
        }
        let url = url.to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("openmd-image-save-as".into())
            .spawn(move || {
                let _ = tx.send(write_image_save_as(src, &url, &dest_path));
            });
        match spawned {
            Ok(_) => {
                self.image_save_as_jobs.push(rx);
                self.status_msg = self.t("msg.image_saving");
            }
            Err(e) => {
                self.status_msg =
                    self.tf("msg.image_copy_failed2", &[&e.to_string()]);
            }
        }
    }

    /// Drain finished Save Image As jobs into the status
    /// bar (R4-07); keeps repainting while any run.
    pub fn poll_image_save_as(&mut self, ctx: &egui::Context) {
        if self.image_save_as_jobs.is_empty() {
            return;
        }
        let mut pending = Vec::new();
        let mut results: Vec<Result<(), String>> = Vec::new();
        for rx in self.image_save_as_jobs.drain(..) {
            match rx.try_recv() {
                Ok(result) => results.push(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => pending.push(rx),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    results.push(Err("save thread died".to_string()));
                }
            }
        }
        self.image_save_as_jobs = pending;
        for result in results {
            self.status_msg = match result {
                Ok(()) => self.tf("msg.images_copied_n", &["1"]),
                Err(e) => self.tf("msg.image_copy_failed2", &[&e]),
            };
        }
        if !self.image_save_as_jobs.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    /// Set `typora-root-url` in YAML front matter (inserting the
    /// block when missing), value relative to the doc dir.
    pub fn image_set_root_dir(&mut self, dir: std::path::PathBuf) {
        self.flush_pending_edits();
        let value = self.image_display_path(&dir);
        let first = self.parsed.blocks.first().cloned();
        if let Some(block) = first.filter(|b| matches!(b.kind, openmd_markdown::BlockKind::Yaml)) {
            let mut lines: Vec<String> = block.source.lines().map(str::to_string).collect();
            let mut found = false;
            for line in lines.iter_mut().skip(1) {
                if line.trim() == "---" {
                    break;
                }
                if line.starts_with("typora-root-url:") {
                    *line = format!("typora-root-url: {value}");
                    found = true;
                    break;
                }
            }
            if !found {
                let pos = lines.len().saturating_sub(1);
                lines.insert(pos, format!("typora-root-url: {value}"));
            }
            let new_source = lines.join("\n");
            if new_source != block.source {
                self.commit_range(block.source_start..block.source_end, &new_source);
            }
        } else {
            let yaml = format!("---\ntypora-root-url: {value}\n---\n\n");
            self.commit_range(0..0, &yaml);
        }
        self.images.reload();
        self.status_msg = self.tf("msg.image_root_set", &[&value]);
    }

    /// Selection text for the context-menu web search.
    /// `None` without a real selection (D-100): Typora only
    /// shows "Search with Google" for a selection, while the
    /// copy fallbacks (focused block / whole document) made
    /// it appear on every right-click.
    pub fn selection_plain_text(&self) -> Option<String> {
        if !self.has_selection() {
            return None;
        }
        let plain = self.selection_plain_rendered()?;
        let t = plain.trim().to_string();
        if t.is_empty() { None } else { Some(t) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dyn4g_image_save_as_filename_and_write() {
        // R4-07: preset name follows the actual extension.
        assert_eq!(
            image_save_as_filename("https://x.test/pic.jpg?w=800", None),
            "pic.jpg"
        );
        assert_eq!(
            image_save_as_filename("https://x.test/a/b/photo.WEBP#frag", None),
            "photo.WEBP"
        );
        assert_eq!(
            image_save_as_filename("data:image/jpeg;base64,AAAA", None),
            "image.jpg"
        );
        assert_eq!(
            image_save_as_filename("data:image/svg+xml,<svg/>", None),
            "image.svg"
        );
        assert_eq!(
            image_save_as_filename("https://x.test/noext", None),
            "image.png"
        );
        assert_eq!(
            image_save_as_filename("https://x.test/pic.jpg", Some("local.gif".into())),
            "local.gif"
        );
        // Worker body: local copy + same-path detection.
        let dir = std::env::temp_dir().join(format!(
            "openmd-dyn4g-saveas-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("a.png");
        std::fs::write(&src, b"png-bytes").unwrap();
        let dest = dir.join("sub/b.png");
        write_image_save_as(Some(src.clone()), "a.png", &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"png-bytes");
        assert!(same_file_path(&src, &src));
        assert!(same_file_path(&src, &dir.join("./a.png")));
        assert!(!same_file_path(&src, &dest));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transforms() {
        assert_eq!(trim_trailing_spaces("a  \nb\t\n"), "a\nb\n");
        assert_eq!(collapse_blank_lines("a\n\n\n\nb\n"), "a\n\nb\n");
        assert_eq!(tabs_to_spaces("a\tb", 2), "a  b");
        assert_eq!(leading_spaces_to_tabs("    x\n  y", 2), "\t\tx\n\ty");
        assert_eq!(add_hard_breaks("a\nb\n\nc"), "a  \nb\n\nc");
        assert_eq!(smart_punctuate("\"hi\" -- ok...", true, true), "“hi” – ok…");
        assert_eq!(
            number_equations("$$x=1$$\n\n$$y=2 \\tag{9}$$"),
            "$$x=1 \\tag{1}$$\n\n$$y=2 \\tag{9}$$"
        );
        assert_eq!(
            renumber_equations("$$x \\tag{9}$$\n$$y$$"),
            "$$x \\tag{1}$$\n$$y \\tag{2}$$"
        );
        assert_eq!(convert_line_endings("a\nb\r\nc", true), "a\r\nb\r\nc");
        assert_eq!(convert_line_endings("a\r\nb", false), "a\nb");
        assert_eq!(set_task_state("- [ ] todo", Some(true)).unwrap(), "- [x] todo");
        assert_eq!(set_task_state("  1. [x] done", None).unwrap(), "  1. [ ] done");
        assert!(set_task_state("plain", None).is_none());
    }

    #[test]
    fn search_and_image_helpers() {
        assert_eq!(search_url("google", "a b&c"), "https://www.google.com/search?q=a%20b%26c");
        assert_eq!(search_url("bing", "x"), "https://www.bing.com/search?q=x");
        assert_eq!(search_url("https://example.org/s?q={}", "你好"), "https://example.org/s?q=%E4%BD%A0%E5%A5%BD");
        assert_eq!(search_url("nonsense", "x"), "https://www.google.com/search?q=x");
        assert_eq!(search_service_name("google"), "Google");
        // Search query truncation: 512 chars, char-safe.
        assert_eq!(truncate_search_query("  hello  "), "hello");
        let long = "你".repeat(600);
        assert_eq!(truncate_search_query(&long).chars().count(), 512);
        let exact = "a".repeat(512);
        assert_eq!(truncate_search_query(&exact), exact);
        assert!(yaml_upload_enabled("---\ntypora-upload-images: true\n---\n\n![a](x.png)"));
        assert!(!yaml_upload_enabled("---\ntypora-upload-images: false\n---\n"));
        assert!(!yaml_upload_enabled("typora-upload-images: true\n"));
        assert_eq!(
            convert_image_syntax("![alt](pic.png \"T\")", true).unwrap(),
            "<img src=\"pic.png\" alt=\"alt\" title=\"T\" />"
        );
        // D-68: HTML -> Markdown drops the width (Typora
        // ignores `{width=N}`); legacy Markdown -> HTML
        // still preserves it.
        assert_eq!(
            convert_image_syntax("<img src=\"pic.png\" alt=\"alt\" width=\"300\" />", false).unwrap(),
            "![alt](pic.png)"
        );
        assert_eq!(
            convert_image_syntax("![a](p.png){width=300}", true).unwrap(),
            "<img src=\"p.png\" alt=\"a\" width=\"300\" />"
        );
        assert!(convert_image_syntax("plain", true).is_none());
    }
}

/// View → Developer Tools (Shift+F12): live state panel.
pub fn show_dev_tools(app: &mut OpenMdApp, ctx: &egui::Context) {
    if !app.dev_tools_open {
        return;
    }
    let mut open = true;
    egui::Window::new(app.t("dev.title"))
        .open(&mut open)
        .default_size([420.0, 380.0])
        .show(ctx, |ui| {
            ui.label(app.t("dev.hint"));
            ui.separator();
            egui::Grid::new("dev-tools-grid").num_columns(2).show(ui, |ui| {
                let rows: Vec<(String, String)> = vec![
                    ("path".into(), app.path.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "(untitled)".into())),
                    ("encoding".into(), app.doc_encoding.label().to_string()),
                    ("modified".into(), app.effective_modified().to_string()),
                    ("read_only".into(), app.read_only.to_string()),
                    ("view".into(), format!("{:?}", app.view)),
                    ("blocks".into(), app.parsed.blocks.len().to_string()),
                    ("text_bytes".into(), app.text.len().to_string()),
                    ("text_version".into(), app.text_version.to_string()),
                    ("undo/redo".into(), format!("{}/{}", app.undo_stack.len(), app.redo_stack.len())),
                    ("theme".into(), app.theme_name.clone()),
                    ("language".into(), app.lang.code().to_string()),
                    ("spell".into(), format!("{} ({})", app.config.spell_language, app.spell.language)),
                    ("zoom".into(), format!("{:.2}", app.zoom)),
                    ("status".into(), app.status_msg.clone()),
                ];
                for (k, v) in rows {
                    ui.monospace(k);
                    ui.monospace(v);
                    ui.end_row();
                }
            });
            ui.separator();
            if ui.button("Reparse").clicked() {
                app.reparse();
            }
            if ui.button("Reload keybindings").clicked() {
                app.bindings = crate::keybindings::load_bindings();
            }
        });
    if !open {
        app.dev_tools_open = false;
    }
}

impl OpenMdApp {
    /// Format → Image → Copy/Move (All) Images to...: pick a folder.
    pub fn image_transfer_dialog(&mut self, only_current: bool, mv: bool) {
        let url = if only_current {
            match self.current_image() {
                Some((_, url, _)) => Some(url),
                None => {
                    self.status_msg = self.t("msg.no_image_selected");
                    return;
                }
            }
        } else {
            None
        };
        let identity = self.doc_identity;
        self.run_native_dialog(
            crate::app::DialogThen::ImageTransfer { url, mv, identity },
            || crate::app::DialogReply::File(rfd::FileDialog::new().pick_folder()),
        );
    }

    /// Format → Image → Rename / Move Image to...: save dialog
    /// preset with the current file name.
    pub fn image_move_dialog(&mut self) {
        let Some((_, url, _)) = self.current_image() else {
            self.status_msg = self.t("msg.no_image_selected");
            return;
        };
        let name = image_save_as_filename(
            &url,
            self.image_local_path(&url).and_then(|p| {
                p.file_name().map(|n| n.to_string_lossy().into_owned())
            }),
        );
        let identity = self.doc_identity;
        self.run_native_dialog(
            crate::app::DialogThen::ImageMoveTo { url, identity },
            move || {
                crate::app::DialogReply::File(
                    rfd::FileDialog::new().set_file_name(name).save_file(),
                )
            },
        );
    }

    /// Image context menu → Save Image As... (R15 D-202):
    /// save dialog preset with the current file name; the
    /// document reference is left untouched.
    pub fn image_save_as_dialog(&mut self) {
        let Some((_, url, _)) = self.current_image() else {
            self.status_msg = self.t("msg.no_image_selected");
            return;
        };
        let name = image_save_as_filename(
            &url,
            self.image_local_path(&url).and_then(|p| {
                p.file_name().map(|n| n.to_string_lossy().into_owned())
            }),
        );
        let identity = self.doc_identity;
        self.run_native_dialog(
            crate::app::DialogThen::ImageSaveAs { url, identity },
            move || {
                crate::app::DialogReply::File(
                    rfd::FileDialog::new().set_file_name(name).save_file(),
                )
            },
        );
    }

    /// Format → Image → Set Image Root Directory...
    pub fn image_root_dialog(&mut self) {
        let identity = self.doc_identity;
        self.run_native_dialog(crate::app::DialogThen::ImageRootDir { identity }, || {
            crate::app::DialogReply::File(rfd::FileDialog::new().pick_folder())
        });
    }
}

impl OpenMdApp {
    /// Export with a custom profile (Settings → Export, +):
    /// runs its base format; profile args are written to the
    /// per-writer extra-args the Pandoc exporter reads.
    pub fn export_custom_profile(&mut self, id: &str) {
        let Some(profile) = self
            .config
            .export_profiles
            .iter()
            .find(|pr| pr.id == id)
            .cloned()
        else {
            return;
        };
        match profile.base.as_str() {
            "pdf" => self.do_export_pdf(),
            "html" => self.do_export_html(),
            "html-plain" => self.do_export_html_plain(),
            "image" => self.do_export_png(),
            base => {
                let (writer, ext) = match base {
                    "docx" => ("docx", "docx"),
                    "odt" => ("odt", "odt"),
                    "rtf" => ("rtf", "rtf"),
                    "epub" => ("epub", "epub"),
                    "latex" => ("latex", "tex"),
                    "mediawiki" => ("mediawiki", "wiki"),
                    "rst" => ("rst", "rst"),
                    "textile" => ("textile", "textile"),
                    "opml" => ("opml", "opml"),
                    _ => return,
                };
                if profile.args.trim().is_empty() {
                    self.config.export_extra_args.remove(writer);
                } else {
                    self.config
                        .export_extra_args
                        .insert(writer.to_string(), profile.args.clone());
                }
                self.persist_config();
                self.do_export_pandoc(writer, ext);
            }
        }
    }
}
