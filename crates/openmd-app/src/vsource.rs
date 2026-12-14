//! Virtualized Source-mode editor core (v18): line index +
//! cursor/selection/edit operations for large documents, where
//! egui's `TextEdit` would lay out the whole document into one
//! galley (measured ~1.4 GiB Anon entering Source on a 5 MB
//! file, and the arena did not come back on leaving).
//!
//! The reference editor renders only the visible lines of its
//! source view; this is the same idea for OpenMD's Source/Split
//! view above [`crate::bigfile::VIRTUAL_SOURCE_BYTES`]: a line
//! index (one `u32` per line) plus O(viewport) layout/paint in
//! `app.rs`. Below the threshold the existing `TextEdit` path is
//! untouched (full IME/selection behaviour for normal files).
//!
//! Everything here is pure buffer logic (no egui), unit-tested
//! below. The buffer itself stays the app's `source_buf: String`;
//! edits are `replace_range` memmoves (a few ms at 36 MB) with
//! the line index updated incrementally from the edited line.

use std::ops::Range;

/// Byte offset of every line start. Line `i` spans
/// `starts[i]..starts[i+1]` (last line to end of text); a
/// trailing newline produces a final empty line, like every
/// text editor's caret model.
#[derive(Debug, Clone, Default)]
pub struct LineIndex {
    starts: Vec<u32>,
    /// Longest line in bytes (upper bound after deletions; only
    /// used to size the horizontal scroll area).
    pub max_line_bytes: usize,
}

impl LineIndex {
    pub fn build(text: &str) -> LineIndex {
        let mut starts = Vec::with_capacity(text.len() / 32 + 2);
        starts.push(0u32);
        let mut max_line = 0usize;
        let mut prev = 0usize;
        // match_indices('\n') uses memchr internally in std.
        for (i, _) in text.match_indices('\n') {
            max_line = max_line.max(i - prev);
            prev = i + 1;
            starts.push(prev as u32);
        }
        max_line = max_line.max(text.len() - prev);
        LineIndex {
            starts,
            max_line_bytes: max_line,
        }
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    pub fn line_start(&self, line: usize) -> usize {
        self.starts[line.min(self.starts.len() - 1)] as usize
    }

    /// Byte range of `line`'s content, excluding the trailing
    /// `\n` (and a `\r` before it, for CRLF files).
    pub fn line_range(&self, text: &str, line: usize) -> Range<usize> {
        let start = self.line_start(line);
        let end = if line + 1 < self.starts.len() {
            (self.starts[line + 1] as usize).saturating_sub(1)
        } else {
            text.len()
        };
        let end = if end > start && text.as_bytes().get(end - 1) == Some(&b'\r') {
            end - 1
        } else {
            end
        };
        start..end.max(start)
    }

    /// Line containing byte offset `pos` (clamped to the text).
    pub fn line_of(&self, pos: usize) -> usize {
        match self.starts.binary_search(&(pos.min(u32::MAX as usize) as u32)) {
            Ok(line) => line,
            Err(next) => next - 1,
        }
    }

    /// Update the index after `text` (the *new* buffer) had
    /// `removed` bytes at `start` replaced by `inserted` bytes.
    /// Rescans from the edited line until it resynchronises with
    /// an old line start shifted by the edit delta, then shifts
    /// the remaining starts — O(lines after the edit) for the
    /// shift (a u32 add each), O(edited region) for the scan.
    pub fn apply_edit(&mut self, text: &str, start: usize, removed: usize, inserted: usize) {
        let delta = inserted as i64 - removed as i64;
        let first = self.line_of(start);
        let scan_from = self.starts[first] as usize;
        let edit_end_new = start + inserted;
        let edit_end_old = start + removed;
        let mut fresh: Vec<u32> = vec![scan_from as u32];
        let mut pos = scan_from;
        let mut resync_old_line: Option<usize> = None;
        loop {
            let Some(rel) = text[pos..].find('\n') else {
                break;
            };
            let next_start = pos + rel + 1;
            if next_start > edit_end_new {
                let old_equiv = next_start as i64 - delta;
                if old_equiv >= edit_end_old as i64 && old_equiv >= 0 {
                    if let Ok(old_line) = self.starts.binary_search(&(old_equiv as u32)) {
                        resync_old_line = Some(old_line);
                        break;
                    }
                }
            }
            if next_start > text.len() {
                break;
            }
            self.max_line_bytes = self.max_line_bytes.max(next_start - 1 - pos);
            fresh.push(next_start as u32);
            pos = next_start;
            if pos >= text.len() {
                break;
            }
        }
        match resync_old_line {
            Some(old_line) => {
                // Splice: fresh starts replace starts[first..old_line],
                // the resync line and everything after shift by delta.
                let tail_len = self.starts.len() - old_line;
                self.starts.splice(first..old_line, fresh);
                let shift_from = self.starts.len() - tail_len;
                if delta != 0 {
                    for s in &mut self.starts[shift_from..] {
                        *s = (*s as i64 + delta) as u32;
                    }
                }
            }
            None => {
                self.starts.truncate(first);
                self.starts.extend(fresh);
            }
        }
        if self.starts.is_empty() {
            self.starts.push(0);
        }
    }
}

/// Cursor/selection state for the virtualized editor. Positions
/// are byte offsets into `source_buf`, always on char
/// boundaries.
#[derive(Debug, Clone, Default)]
pub struct VirtualSource {
    pub index: LineIndex,
    /// `source_version` the index was built/updated for; a
    /// mismatch means an external edit replaced the buffer and
    /// the index must be rebuilt before use.
    pub index_version: u64,
    pub cursor: usize,
    pub anchor: Option<usize>,
    /// Preferred char column for vertical movement.
    pub goal_col: Option<usize>,
    /// Set when the cursor moved by keyboard/jump: the renderer
    /// scrolls it into view next frame.
    pub scroll_to_cursor: bool,
    /// Last rendered viewport in content coordinates
    /// (top, bottom), for scroll-to-cursor decisions.
    pub last_viewport: (f32, f32),
    /// Same for the horizontal axis: long lines scroll
    /// sideways and the cursor must be followed there too.
    pub last_viewport_x: (f32, f32),
}

/// Horizontal scroll offset that brings `cursor_x` (content
/// coordinates) into the viewport, or `None` when it is
/// already comfortably visible. Centres the cursor so typing
/// onwards does not immediately push it out again.
pub fn h_scroll_to_cursor(cursor_x: f32, vp_left: f32, vp_right: f32) -> Option<f32> {
    let width = (vp_right - vp_left).max(1.0);
    let margin = 48.0_f32.min(width / 4.0);
    if cursor_x < vp_left + margin || cursor_x > vp_right - margin {
        Some((cursor_x - width / 2.0).max(0.0))
    } else {
        None
    }
}

impl VirtualSource {
    pub fn rebuild(&mut self, text: &str, version: u64) {
        self.index = LineIndex::build(text);
        self.index_version = version;
        self.cursor = clamp_boundary(text, self.cursor.min(text.len()));
        self.anchor = self
            .anchor
            .map(|a| clamp_boundary(text, a.min(text.len())));
    }

    pub fn selection(&self) -> Range<usize> {
        match self.anchor {
            Some(a) if a != self.cursor => a.min(self.cursor)..a.max(self.cursor),
            _ => self.cursor..self.cursor,
        }
    }

    pub fn set_cursor(&mut self, pos: usize, extend: bool) {
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
        self.cursor = pos;
        self.goal_col = None;
    }

    /// Replace the selection (or insert at the cursor) with
    /// `insert`. Returns (edit_start, removed_len, inserted_len)
    /// for the index update, already applied.
    pub fn insert(&mut self, buf: &mut String, insert: &str) -> (usize, usize, usize) {
        let sel = self.selection();
        buf.replace_range(sel.clone(), insert);
        let after = sel.start + insert.len();
        self.index.apply_edit(buf, sel.start, sel.end - sel.start, insert.len());
        self.cursor = after;
        self.anchor = None;
        self.goal_col = None;
        self.scroll_to_cursor = true;
        (sel.start, sel.end - sel.start, insert.len())
    }

    /// Delete the selection, or one char before (`forward=false`)
    /// / after (`forward=true`) the cursor. False when nothing
    /// was deleted (document edge).
    pub fn delete(&mut self, buf: &mut String, forward: bool) -> bool {
        let sel = self.selection();
        let range = if sel.start < sel.end {
            sel
        } else if forward {
            if self.cursor >= buf.len() {
                return false;
            }
            let next = next_boundary(buf, self.cursor);
            self.cursor..next
        } else {
            if self.cursor == 0 {
                return false;
            }
            let prev = prev_boundary(buf, self.cursor);
            prev..self.cursor
        };
        buf.replace_range(range.clone(), "");
        self.index
            .apply_edit(buf, range.start, range.end - range.start, 0);
        self.cursor = range.start;
        self.anchor = None;
        self.goal_col = None;
        self.scroll_to_cursor = true;
        true
    }

    /// Delete the word before/after the cursor (Ctrl+Backspace /
    /// Ctrl+Delete), or the selection when there is one.
    pub fn delete_word(&mut self, buf: &mut String, forward: bool) -> bool {
        if self.selection().start < self.selection().end {
            return self.delete(buf, forward);
        }
        let target = if forward {
            word_end_after(buf, self.cursor)
        } else {
            word_start_before(buf, self.cursor)
        };
        if target == self.cursor {
            return false;
        }
        let range = target.min(self.cursor)..target.max(self.cursor);
        buf.replace_range(range.clone(), "");
        self.index
            .apply_edit(buf, range.start, range.end - range.start, 0);
        self.cursor = range.start;
        self.anchor = None;
        self.goal_col = None;
        self.scroll_to_cursor = true;
        true
    }

    pub fn move_horizontal(&mut self, buf: &str, delta_chars: i32, extend: bool, word: bool) {
        // Collapsing a selection with a plain arrow: land on its
        // edge instead of moving past it (standard editor feel).
        let sel = self.selection();
        if !extend && !word && sel.start < sel.end {
            let pos = if delta_chars < 0 { sel.start } else { sel.end };
            self.set_cursor(pos, false);
            self.scroll_to_cursor = true;
            return;
        }
        let mut pos = self.cursor;
        if word {
            pos = if delta_chars < 0 {
                word_start_before(buf, pos)
            } else {
                word_end_after(buf, pos)
            };
        } else if delta_chars < 0 {
            for _ in 0..-delta_chars {
                if pos == 0 {
                    break;
                }
                pos = prev_boundary(buf, pos);
            }
        } else {
            for _ in 0..delta_chars {
                if pos >= buf.len() {
                    break;
                }
                pos = next_boundary(buf, pos);
            }
        }
        self.set_cursor(pos, extend);
        self.scroll_to_cursor = true;
    }

    pub fn move_vertical(&mut self, buf: &str, delta_lines: i32, extend: bool) {
        let line = self.index.line_of(self.cursor);
        let range = self.index.line_range(buf, line);
        let col = self
            .goal_col
            .unwrap_or_else(|| buf[range.start..self.cursor.min(range.end)].chars().count());
        let target_line = (line as i64 + delta_lines as i64)
            .clamp(0, self.index.line_count() as i64 - 1) as usize;
        let trange = self.index.line_range(buf, target_line);
        let pos = byte_at_char_col(buf, trange.clone(), col);
        // Preserve the goal column across short lines.
        let goal = col;
        self.set_cursor(pos, extend);
        self.goal_col = Some(goal);
        self.scroll_to_cursor = true;
    }

    pub fn move_line_edge(&mut self, buf: &str, end: bool, extend: bool) {
        let line = self.index.line_of(self.cursor);
        let range = self.index.line_range(buf, line);
        // Home toggles between first non-whitespace and column 0
        // (the behaviour of the reference/Typora source views).
        let pos = if end {
            range.end
        } else {
            let indent = buf[range.clone()]
                .find(|c: char| !c.is_whitespace())
                .map(|i| range.start + i)
                .unwrap_or(range.end);
            if self.cursor == indent {
                range.start
            } else {
                indent
            }
        };
        self.set_cursor(pos, extend);
        self.scroll_to_cursor = true;
    }

    pub fn select_all(&mut self, buf: &str) {
        self.anchor = Some(0);
        self.cursor = buf.len();
        self.goal_col = None;
    }

}

/// Display window for one line in the virtualized editor: at
/// most `cap` bytes of the line are laid out. A line that fits
/// is shown whole; a longer line shows a window centred on the
/// cursor when the cursor is on it (so the caret, selection
/// and click mapping stay reachable anywhere in a megabyte
/// line), otherwise its first `cap` bytes. The old behaviour
/// always showed the first 8 KiB, leaving the rest of a long
/// line invisible and unclickable (v19-a).
pub fn line_display_window(
    text: &str,
    range: Range<usize>,
    cursor: usize,
    cap: usize,
) -> Range<usize> {
    if range.end - range.start <= cap {
        return range;
    }
    let mut start = if cursor >= range.start && cursor <= range.end {
        cursor
            .saturating_sub(cap / 2)
            .max(range.start)
            .min(range.end - cap)
    } else {
        range.start
    };
    while start > range.start && !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + cap).min(range.end);
    while end < range.end && !text.is_char_boundary(end) {
        end += 1;
    }
    // The cursor must be inside the window it centred.
    if cursor > end && cursor <= range.end {
        end = cursor;
    }
    start..end
}

pub fn clamp_boundary(text: &str, mut pos: usize) -> usize {
    pos = pos.min(text.len());
    while pos > 0 && !text.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

fn prev_boundary(text: &str, pos: usize) -> usize {
    text[..pos]
        .char_indices()
        .next_back()
        .map(|(i, _)| i)
        .unwrap_or(0)
}

fn next_boundary(text: &str, pos: usize) -> usize {
    text[pos..]
        .chars()
        .next()
        .map(|c| pos + c.len_utf8())
        .unwrap_or(text.len())
}

fn byte_at_char_col(text: &str, range: Range<usize>, col_chars: usize) -> usize {
    let mut pos = range.start;
    for _ in 0..col_chars {
        if pos >= range.end {
            break;
        }
        pos = next_boundary(text, pos).min(range.end);
    }
    pos
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Start of the word before `pos` (skipping whitespace and
/// punctuation runs), for Ctrl+Left / Ctrl+Backspace.
pub fn word_start_before(text: &str, pos: usize) -> usize {
    let mut it = text[..pos].char_indices().rev().peekable();
    let mut start = pos;
    while let Some(&(_, c)) = it.peek() {
        if c.is_whitespace() {
            start = it.next().unwrap().0;
        } else {
            break;
        }
    }
    if let Some(&(_, first)) = it.peek() {
        let word = is_word_char(first);
        while let Some(&(i, c)) = it.peek() {
            if is_word_char(c) == word && !c.is_whitespace() {
                start = i;
                it.next();
            } else {
                break;
            }
        }
    }
    start
}

/// End of the word after `pos`, for Ctrl+Right / Ctrl+Delete.
pub fn word_end_after(text: &str, pos: usize) -> usize {
    let mut idx = pos;
    let mut chars = text[pos..].char_indices().peekable();
    // Skip whitespace.
    while let Some(&(_, c)) = chars.peek() {
        if c.is_whitespace() {
            idx += c.len_utf8();
            chars.next();
        } else {
            break;
        }
    }
    if let Some(&(_, first)) = chars.peek() {
        let word = is_word_char(first);
        while let Some(&(_, c)) = chars.peek() {
            if is_word_char(c) == word && !c.is_whitespace() {
                idx += c.len_utf8();
                chars.next();
            } else {
                break;
            }
        }
    }
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_index(text: &str, index: &LineIndex) {
        let rebuilt = LineIndex::build(text);
        assert_eq!(index.starts, rebuilt.starts, "text={text:?}");
        assert_eq!(index.line_count(), rebuilt.line_count());
    }

    #[test]
    fn line_index_basics() {
        let text = "one\ntwo\r\nthree\n";
        let idx = LineIndex::build(text);
        assert_eq!(idx.line_count(), 4);
        assert_eq!(idx.line_range(text, 0), 0..3);
        assert_eq!(idx.line_range(text, 1), 4..7);
        assert_eq!(idx.line_range(text, 2), 9..14);
        assert_eq!(idx.line_range(text, 3), 15..15);
        assert_eq!(idx.line_of(0), 0);
        assert_eq!(idx.line_of(3), 0);
        assert_eq!(idx.line_of(4), 1);
        assert_eq!(idx.line_of(15), 3);
        let empty = LineIndex::build("");
        assert_eq!(empty.line_count(), 1);
        assert_eq!(empty.line_range("", 0), 0..0);
    }

    #[test]
    fn line_index_incremental_edits() {
        // Deterministic pseudo-random edit sequence: after every
        // edit the incremental index must equal a fresh build.
        let mut text = (0..200)
            .map(|i| format!("line {i} 内容 abc\n"))
            .collect::<String>();
        let mut idx = LineIndex::build(&text);
        let mut state = 0x1234_5678u64;
        let mut rnd = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as usize
        };
        for step in 0..300 {
            let start = clamp_boundary(&text, rnd() % (text.len() + 1));
            let removed = {
                let max = (text.len() - start).min(40);
                let r = if max == 0 { 0 } else { rnd() % max };
                clamp_boundary(&text, start + r) - start
            };
            let insert = match rnd() % 4 {
                0 => "x",
                1 => "new\nlines\nhere\n",
                2 => "",
                _ => "中文插入\n",
            };
            text.replace_range(start..start + removed, insert);
            idx.apply_edit(&text, start, removed, insert.len());
            check_index(&text, &idx);
            let _ = step;
        }
    }

    #[test]
    fn cursor_edit_operations() {
        let mut buf = "hello world\nsecond line\n".to_string();
        let mut vs = VirtualSource::default();
        vs.rebuild(&buf, 1);
        vs.set_cursor(5, false);
        vs.insert(&mut buf, ",");
        assert_eq!(buf, "hello, world\nsecond line\n");
        assert_eq!(vs.cursor, 6);
        // Selection replace.
        vs.anchor = Some(0);
        vs.cursor = 5;
        vs.insert(&mut buf, "HELLO");
        assert_eq!(buf, "HELLO, world\nsecond line\n");
        // Backspace / delete at edges.
        vs.set_cursor(0, false);
        assert!(!vs.delete(&mut buf, false));
        assert!(vs.delete(&mut buf, true));
        assert_eq!(buf, "ELLO, world\nsecond line\n");
        // Vertical movement keeps the goal column over a short line.
        let mut buf2 = "long line here\nx\nanother long\n".to_string();
        let mut vs2 = VirtualSource::default();
        vs2.rebuild(&buf2, 1);
        vs2.set_cursor(10, false);
        vs2.move_vertical(&buf2, 1, false);
        assert_eq!(vs2.cursor, 16, "clamped to short line end");
        vs2.move_vertical(&buf2, 1, false);
        assert_eq!(vs2.cursor, 17 + 10, "goal column restored");
        // Home toggles indent.
        let buf3 = "    indented\n".to_string();
        let mut vs3 = VirtualSource::default();
        vs3.rebuild(&buf3, 1);
        vs3.set_cursor(10, false);
        vs3.move_line_edge(&buf3, false, false);
        assert_eq!(vs3.cursor, 4);
        vs3.move_line_edge(&buf3, false, false);
        assert_eq!(vs3.cursor, 0);
        // Word movement + delete word.
        let mut buf4 = "foo bar_baz qux\n".to_string();
        let mut vs4 = VirtualSource::default();
        vs4.rebuild(&buf4, 1);
        vs4.set_cursor(0, false);
        vs4.move_horizontal(&buf4, 1, false, true);
        assert_eq!(vs4.cursor, 3);
        vs4.move_horizontal(&buf4, 1, false, true);
        assert_eq!(vs4.cursor, 11);
        assert!(vs4.delete_word(&mut buf4, false));
        assert_eq!(buf4, "foo  qux\n");
        // Selection collapse on plain arrow.
        vs4.anchor = Some(0);
        vs4.cursor = 4;
        vs4.move_horizontal(&buf4, -1, false, false);
        assert_eq!(vs4.cursor, 0);
        assert_eq!(vs4.anchor, None);
        let _ = &mut buf2;
    }
    #[test]
    fn h_scroll_follows_cursor_outside_viewport() {
        // Visible: no jump.
        assert_eq!(h_scroll_to_cursor(500.0, 0.0, 1000.0), None);
        // End of a 200k line: centre it.
        assert_eq!(h_scroll_to_cursor(34000.0, 0.0, 1000.0), Some(33500.0));
        // Home again: back to the start, never negative.
        assert_eq!(h_scroll_to_cursor(4.0, 33500.0, 34500.0), Some(0.0));
    }

    #[test]
    fn long_line_display_window_follows_cursor() {
        let text = "x".repeat(100_000);
        let range = 0..text.len();
        // Short line: whole.
        assert_eq!(line_display_window("abc", 0..3, 1, 8192), 0..3);
        // Cursor deep in a long line: window contains it and
        // is capped.
        let win = line_display_window(&text, range.clone(), 50_000, 8192);
        assert!(win.start <= 50_000 && 50_000 < win.end, "{win:?}");
        assert!(win.end - win.start <= 8192, "{win:?}");
        // Cursor at the very end / start stays in window.
        let win = line_display_window(&text, range.clone(), 100_000, 8192);
        assert_eq!(win.end, 100_000);
        let win = line_display_window(&text, range.clone(), 0, 8192);
        assert_eq!(win.start, 0);
        // Cursor elsewhere: first window.
        let win = line_display_window(&text, range, 200_000, 8192);
        assert_eq!(win, 0..8192);
        // Multi-byte text: window edges are char boundaries.
        let text = "\u{4e2d}".repeat(10_000);
        let win = line_display_window(&text, 0..text.len(), 15_000, 8192);
        assert!(text.is_char_boundary(win.start));
        assert!(text.is_char_boundary(win.end));
        assert!(win.start <= 15_000 && 15_000 <= win.end, "{win:?}");
    }
}
