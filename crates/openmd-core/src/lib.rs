//! openmd-core: document model for OpenMD.
//!
//! A [`Document`] holds the full source text in a [`ropey::Rope`] and records
//! every edit in a transactional [`History`] so undo/redo is exact. The crate
//! knows nothing about UI: the app drives it with byte offsets coming from
//! the Markdown layer's `SourceMap`.
//!
//! Public API contract (do not change signatures without coordinating with
//! the app crate):
//! - `Document::new / text / len_bytes / len_chars / line_count`
//! - `Document::replace_range(byte_range, text)` — the single edit primitive
//!   used by block editing and source mode; records one history entry.
//! - `Document::replace_text(text)` — whole-document replace (source mode commit).
//! - `Document::undo / redo / can_undo / can_redo`
//! - `Document::begin_transaction(label) / end_transaction` — group several
//!   edits into one undo step. Unbalanced calls are tolerated (a stray
//!   `end_transaction` is a no-op; an open transaction is auto-closed by
//!   undo/redo/replace_text).
//! - `Document::is_modified / mark_saved` — dirty tracking vs last save.
//! - `compute_stats(text) -> Stats` — words / chars / lines / reading time.

use ropey::Rope;

/// Word/character/line statistics for a document (Typora-style counts).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Stats {
    /// Words, Typora口径: alphanumeric runs (internal `-.'’`
    /// join), plus one "word" per CJK character. See
    /// [`compute_stats`].
    pub words: usize,
    /// Unicode scalar values.
    pub chars: usize,
    /// Number of lines (a trailing newline does not create an extra line).
    pub lines: usize,
    /// Estimated reading time in minutes (words / 200).
    pub reading_minutes: f64,
}

/// Count words / chars / lines / reading time for `text`.
///
/// Word counting follows Typora's status-bar口径, sampled against
/// the reference build (v18):
/// - a word is a maximal run of Unicode alphanumeric characters
///   (`café` is one word; `hello_world` is two — `_` splits);
/// - `-`, `.`, `'` / `’` and `/` *between* word characters do not
///   split it (`Hello-world`, `don't`, `3.14`, `a/b` are each one
///   word), but other punctuation does (`7,890`, `i:j`, `mc^2`
///   are two each);
/// - every CJK ideograph / Hangul syllable / kana character counts
///   as one word (see [`is_cjk_word_char`]);
/// - fullwidth forms (U+FF00..=U+FFEF) are ordinary word
///   characters: they join alphanumeric runs instead of counting
///   per character or splitting (R8 F-41, probed against Typora
///   1.14.9: `alpha ＃ beta` is 3 words, `alpha＃beta gamma` is
///   2, `alpha，beta gamma` is 2, while `alpha 。 beta` stays 2
///   because `。` is U+3002, outside the fullwidth block);
/// - an astral-plane character (emoji, CJK extension B+) counts
///   as two words — Typora counts UTF-16 code units, so a
///   surrogate pair is two (sampled: `👋 🎉 𠀀 𠀁` is 8 words).
///
/// Characters: Unicode scalar count. Lines: number of
/// `\n`-separated lines; empty text is 0 lines.
pub fn compute_stats(text: &str) -> Stats {
    // Single pass (this runs on the first frame of a 5 MB
    // document); the joiner lookahead decodes one extra char.
    fn is_word_char(c: char) -> bool {
        (c.is_alphanumeric() && !is_cjk_word_char(c))
            || ('\u{FF00}'..='\u{FFEF}').contains(&c)
    }
    let mut words = 0usize;
    let mut chars = 0usize;
    let mut newlines = 0usize;
    let mut in_word = false;
    let mut iter = text.char_indices().peekable();
    while let Some((_, c)) = iter.next() {
        chars += 1;
        if c == '\n' {
            newlines += 1;
        }
        if (c as u32) > 0xFFFF {
            if in_word {
                words += 1;
                in_word = false;
            }
            words += 2;
        } else if is_cjk_word_char(c) {
            if in_word {
                words += 1;
                in_word = false;
            }
            words += 1;
        } else if is_word_char(c) {
            in_word = true;
        } else if in_word
            && matches!(c, '-' | '.' | '\'' | '\u{2019}' | '/')
            && iter.peek().map_or(false, |&(_, n)| is_word_char(n))
        {
            // Intra-word joiner: "don't" / "Hello-world" / "3.14"
            // stay one word.
        } else if in_word {
            words += 1;
            in_word = false;
        }
    }
    if in_word {
        words += 1;
    }
    let lines = if text.is_empty() {
        0
    } else {
        newlines + 1 - usize::from(text.ends_with('\n'))
    };
    Stats {
        words,
        chars,
        lines,
        reading_minutes: words as f64 / 200.0,
    }
}

/// Whether `c` counts as one word on its own: a CJK ideograph, a
/// Hangul syllable, or a kana character. Fullwidth forms
/// (FF00-FFEF) are not here: they are word characters that join
/// runs (see [`compute_stats`]). That still makes
/// `你好，世界。测试！` 8 words — the `，`/`！` form one-word
/// runs between ideographs, while `。` (U+3002) counts nothing.
/// R5 F-41 counted every FF00-FFEF character (probe document 29
/// vs Typora's 18); R6-R7 counted only sentence punctuation
/// (16 vs 18); the run-joining rule lands on 18 exactly.
fn is_cjk_word_char(c: char) -> bool {
    matches!(c,
        '\u{3400}'..='\u{4DBF}' // CJK Unified Ideographs Extension A
        | '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
        | '\u{F900}'..='\u{FAFF}' // CJK Compatibility Ideographs
        | '\u{20000}'..='\u{2A6DF}' // CJK Unified Ideographs Extension B
        | '\u{2A700}'..='\u{2B73F}' // CJK Unified Ideographs Extension C
        | '\u{2B740}'..='\u{2B81F}' // CJK Unified Ideographs Extension D
        | '\u{2B820}'..='\u{2CEAF}' // CJK Unified Ideographs Extension E
        | '\u{2CEB0}'..='\u{2EBEF}' // CJK Unified Ideographs Extension F
        | '\u{30000}'..='\u{3134F}' // CJK Unified Ideographs Extension G
        | '\u{31350}'..='\u{323AF}' // CJK Unified Ideographs Extension H
        | '\u{2F800}'..='\u{2FA1F}' // CJK Compatibility Ideographs Supplement
        | '\u{AC00}'..='\u{D7A3}' // Hangul Syllables
        | '\u{3040}'..='\u{309F}' // Hiragana
        | '\u{30A0}'..='\u{30FF}' // Katakana
        | '\u{31F0}'..='\u{31FF}' // Katakana Phonetic Extensions
    )
}

/// One recorded edit: replacing `old` at `byte_start` with `new`.
#[derive(Debug, Clone)]
pub struct EditOp {
    pub byte_start: usize,
    pub old: String,
    pub new: String,
}

/// A transaction groups consecutive [`EditOp`]s into a single undo step.
#[derive(Debug, Clone, Default)]
pub struct Transaction {
    pub label: String,
    pub ops: Vec<EditOp>,
}

impl Transaction {
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// Undo/redo history. Implemented as a stack of transactions with a
/// redo stack; `undo`/`redo` apply the inverse operations.
#[derive(Debug, Default)]
pub struct History {
    pub undo_stack: Vec<Transaction>,
    pub redo_stack: Vec<Transaction>,
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }
}

/// The document: rope-backed text + transactional history + dirty flag.
#[derive(Debug)]
pub struct Document {
    rope: Rope,
    history: History,
    /// Transaction currently being recorded, if any.
    open_txn: Option<Transaction>,
    /// Text at the last save point. [`Document::is_modified`] compares
    /// the current text against it, so editing back to the saved text
    /// (by typing, undo, or redo) is clean again — a net-op counter
    /// could misjudge that after undo + a different edit.
    saved_text: String,
}

impl Document {
    /// Create a document from `text`.
    pub fn new(text: &str) -> Self {
        Self {
            rope: Rope::from_str(text),
            history: History::new(),
            open_txn: None,
            saved_text: text.to_string(),
        }
    }

    /// Full source text.
    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    /// Length in bytes.
    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    /// Length in Unicode scalar values.
    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    /// Number of lines.
    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    /// Statistics for the current text.
    pub fn stats(&self) -> Stats {
        compute_stats(&self.text())
    }

    /// Replace the byte range `range` with `text`. This is the single edit
    /// primitive; it records one history entry (or appends to the open
    /// transaction). `range` must be on UTF-8 boundaries.
    ///
    /// # Panics
    /// Panics if `range` is out of bounds or not on char boundaries.
    pub fn replace_range(&mut self, range: std::ops::Range<usize>, text: &str) {
        self.replace_range_inner(range, text, true);
    }

    /// Like [`Document::replace_range`] but records no history.
    /// For callers that keep their own undo stack (the app's
    /// snapshot stack) and only mirror text into the document:
    /// recording here too pinned a second, unbounded copy of
    /// every edit (whole old+new text per whole-document sync).
    pub fn replace_range_no_history(&mut self, range: std::ops::Range<usize>, text: &str) {
        self.replace_range_inner(range, text, false);
    }

    fn replace_range_inner(&mut self, range: std::ops::Range<usize>, text: &str, record: bool) {
        // `byte_to_char` panics on an out-of-bounds byte, but it silently
        // floors a mid-character byte to the containing char, so enforce
        // char boundaries explicitly with a round-trip check.
        let start_char = self.rope.byte_to_char(range.start);
        let end_char = self.rope.byte_to_char(range.end);
        assert_eq!(
            self.rope.char_to_byte(start_char),
            range.start,
            "replace_range: byte offset {} is not on a char boundary",
            range.start
        );
        assert_eq!(
            self.rope.char_to_byte(end_char),
            range.end,
            "replace_range: byte offset {} is not on a char boundary",
            range.end
        );
        if self.rope.slice(start_char..end_char) == text {
            // No change: record nothing.
            return;
        }
        let old = if record {
            self.rope.slice(start_char..end_char).to_string()
        } else {
            String::new()
        };
        self.rope.remove(start_char..end_char);
        self.rope.insert(start_char, text);
        if record {
            let op = EditOp {
                byte_start: range.start,
                old,
                new: text.to_string(),
            };
            self.record_op(op);
        }
    }

    /// Replace the whole document text (used when committing source mode).
    /// Records a single history entry unless the text is unchanged.
    pub fn replace_text(&mut self, text: &str) {
        // Auto-close any open transaction first, so it stays a separate
        // undo step from this whole-document replace.
        self.end_transaction();
        let len = self.len_bytes();
        self.replace_range(0..len, text);
    }

    /// Whole-document replace recording no history; see
    /// [`Document::replace_range_no_history`]. Also drops any
    /// open transaction/history so mirrored edits cannot pin
    /// unbounded copies in a history nobody reads.
    pub fn replace_text_no_history(&mut self, text: &str) {
        self.open_txn = None;
        self.history.clear();
        let len = self.len_bytes();
        self.replace_range_no_history(0..len, text);
    }

    /// Start grouping edits into one undo step labelled `label`.
    pub fn begin_transaction(&mut self, label: &str) {
        // A nested call is a no-op: the outer transaction keeps recording.
        if self.open_txn.is_none() {
            self.open_txn = Some(Transaction {
                label: label.to_string(),
                ops: Vec::new(),
            });
        }
    }

    /// Close the open transaction, pushing it onto the undo stack.
    /// No-op when no transaction is open or it recorded no edits.
    pub fn end_transaction(&mut self) {
        if let Some(txn) = self.open_txn.take() {
            if !txn.ops.is_empty() {
                self.history.undo_stack.push(txn);
            }
        }
    }

    /// Undo one transaction. Returns `false` when there is nothing to undo.
    pub fn undo(&mut self) -> bool {
        self.end_transaction();
        let Some(txn) = self.history.undo_stack.pop() else {
            return false;
        };
        // Undo ops in reverse order so each op's recorded byte offset is
        // still valid when it is applied.
        for op in txn.ops.iter().rev() {
            self.apply_inverse_op(op);
        }
        self.history.redo_stack.push(txn);
        true
    }

    /// Redo one transaction. Returns `false` when there is nothing to redo.
    pub fn redo(&mut self) -> bool {
        self.end_transaction();
        let Some(txn) = self.history.redo_stack.pop() else {
            return false;
        };
        for op in txn.ops.iter() {
            self.apply_op(op);
        }
        self.history.undo_stack.push(txn);
        true
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
            || self
                .open_txn
                .as_ref()
                .map_or(false, |txn| !txn.is_empty())
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// Whether the document differs from the last saved state.
    pub fn is_modified(&self) -> bool {
        if self.rope.len_bytes() != self.saved_text.len() {
            return true;
        }
        // Chunk-wise compare without materialising the whole rope.
        let mut rest = self.saved_text.as_str();
        for chunk in self.rope.chunks() {
            match rest.strip_prefix(chunk) {
                Some(r) => rest = r,
                None => return true,
            }
        }
        !rest.is_empty()
    }

    /// Mark the current state as saved (clears the dirty flag).
    pub fn mark_saved(&mut self) {
        self.saved_text = self.text();
    }
}

impl Document {
    /// Record one applied edit: append it to the open transaction, or push
    /// it as a single-op transaction onto the undo stack. Any new edit
    /// discards the redo stack.
    fn record_op(&mut self, op: EditOp) {
        self.history.redo_stack.clear();
        if let Some(txn) = &mut self.open_txn {
            txn.ops.push(op);
        } else {
            self.history.undo_stack.push(Transaction {
                label: String::new(),
                ops: vec![op],
            });
        }
    }

    /// Apply `op` forward: replace `old` at `byte_start` with `new`.
    /// The caller guarantees the document is in the state the op was
    /// recorded against, so the byte offsets are valid.
    fn apply_op(&mut self, op: &EditOp) {
        let start = self.rope.byte_to_char(op.byte_start);
        let end = self.rope.byte_to_char(op.byte_start + op.old.len());
        self.rope.remove(start..end);
        self.rope.insert(start, &op.new);
    }

    /// Apply `op` backward: replace `new` at `byte_start` with `old`.
    fn apply_inverse_op(&mut self, op: &EditOp) {
        let start = self.rope.byte_to_char(op.byte_start);
        let end = self.rope.byte_to_char(op.byte_start + op.new.len());
        self.rope.remove(start..end);
        self.rope.insert(start, &op.old);
    }
}

impl Default for Document {
    fn default() -> Self {
        Self::new("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_and_delete_with_undo_redo() {
        let mut doc = Document::new("hello");
        doc.replace_range(5..5, " world");
        assert_eq!(doc.text(), "hello world");
        assert!(doc.can_undo());
        assert!(doc.undo());
        assert_eq!(doc.text(), "hello");
        assert!(doc.can_redo());
        assert!(doc.redo());
        assert_eq!(doc.text(), "hello world");

        // Delete " world" and undo the deletion.
        doc.replace_range(5..11, "");
        assert_eq!(doc.text(), "hello");
        assert!(doc.undo());
        assert_eq!(doc.text(), "hello world");
    }

    #[test]
    fn undo_redo_on_empty_history_returns_false() {
        let mut doc = Document::new("x");
        assert!(!doc.can_undo());
        assert!(!doc.can_redo());
        assert!(!doc.undo());
        assert!(!doc.redo());
    }

    #[test]
    fn transaction_groups_edits_into_one_undo_step() {
        let mut doc = Document::new("");
        doc.begin_transaction("type word");
        doc.replace_range(0..0, "foo");
        doc.replace_range(3..3, "bar");
        doc.replace_range(6..6, "baz");
        doc.end_transaction();
        assert_eq!(doc.text(), "foobarbaz");
        // One undo rolls back the whole group.
        assert!(doc.undo());
        assert_eq!(doc.text(), "");
        assert!(!doc.can_undo());
        assert!(doc.redo());
        assert_eq!(doc.text(), "foobarbaz");
    }

    #[test]
    fn nested_begin_is_noop_and_stray_end_is_noop() {
        let mut doc = Document::new("");
        doc.end_transaction(); // stray end: no-op, must not panic
        doc.begin_transaction("outer");
        doc.begin_transaction("inner"); // nested begin: no-op
        doc.replace_range(0..0, "a");
        doc.replace_range(1..1, "b");
        doc.end_transaction();
        doc.end_transaction(); // stray end: no-op
        assert_eq!(doc.text(), "ab");
        assert!(doc.undo());
        assert_eq!(doc.text(), "");
        // Empty transactions record nothing.
        let mut doc = Document::new("");
        doc.begin_transaction("empty");
        doc.end_transaction();
        assert!(!doc.can_undo());
    }

    #[test]
    fn replace_range_with_cjk_byte_offsets() {
        // Bytes: a=0, 你=1..4, b=4, 好=5..8, c=8
        let mut doc = Document::new("a你b好c");
        assert_eq!(doc.len_bytes(), 9);
        assert_eq!(doc.len_chars(), 5);
        doc.replace_range(1..4, "好");
        assert_eq!(doc.text(), "a好b好c");
        // Delete the trailing 'c' (bytes 8..9).
        doc.replace_range(8..9, "");
        assert_eq!(doc.text(), "a好b好");
        assert!(doc.undo());
        assert_eq!(doc.text(), "a好b好c");
        assert!(doc.undo());
        assert_eq!(doc.text(), "a你b好c");
        // Insert at a boundary right after a CJK character.
        doc.replace_range(4..4, "X");
        assert_eq!(doc.text(), "a你Xb好c");
    }

    #[test]
    #[should_panic]
    fn replace_range_panics_on_non_boundary_offset() {
        let mut doc = Document::new("a你b");
        // Byte 2 is inside 你 (bytes 1..4).
        doc.replace_range(2..3, "x");
    }

    #[test]
    #[should_panic]
    fn replace_range_panics_when_out_of_bounds() {
        let mut doc = Document::new("abc");
        doc.replace_range(0..4, "x");
    }

    #[test]
    fn stats_counts_cjk_chars_as_words() {
        let s = compute_stats("hello world");
        assert_eq!(s.words, 2);
        assert_eq!(s.chars, 11);
        assert_eq!(s.lines, 1);
        assert!((s.reading_minutes - 2.0 / 200.0).abs() < 1e-12);

        // Every CJK ideograph counts as one word.
        let s = compute_stats("你好世界");
        assert_eq!(s.words, 4);
        assert_eq!(s.chars, 4);
        assert_eq!(s.lines, 1);
        assert!((s.reading_minutes - 4.0 / 200.0).abs() < 1e-12);

        // ASCII words and CJK characters mix freely.
        let s = compute_stats("hello 你好 world");
        assert_eq!(s.words, 4);
        assert_eq!(s.chars, 14);

        // Hangul syllables and kana each count as one word.
        assert_eq!(compute_stats("안녕하세요").words, 5);
        assert_eq!(compute_stats("こんにちは").words, 5);
        assert_eq!(compute_stats("カタカナ").words, 4);

        // A CJK character next to ASCII letters breaks the ASCII run.
        assert_eq!(compute_stats("hello你好world").words, 4);
    }

    #[test]
    fn stats_fullwidth_forms_join_word_runs() {
        // R8 F-41, each probed against Typora 1.14.9's status
        // bar: a standalone fullwidth form is a one-word run,
        // a glued one joins the surrounding run, and `。`
        // (U+3002, outside FF00-FFEF) counts nothing.
        for text in [
            "alpha ＃ beta",
            "alpha ＊ beta",
            "alpha ＞ beta",
            "alpha － beta",
            "alpha ］ beta",
            "alpha ） beta",
            "alpha ， beta",
            "alpha ！ beta",
        ] {
            assert_eq!(compute_stats(text).words, 3, "{text}");
        }
        assert_eq!(compute_stats("alpha 。 beta").words, 2);
        assert_eq!(compute_stats("alpha＃beta gamma").words, 2);
        assert_eq!(compute_stats("alpha＊beta gamma").words, 2);
        assert_eq!(compute_stats("alpha，beta gamma").words, 2);
        assert_eq!(compute_stats("ａｂｃ ｄｅｆ").words, 2);
        assert_eq!(compute_stats("你好，世界。测试！").words, 8);
        // The F-41 probe document itself: 18, not R5's 29 or
        // R6-R8's 16.
        let probe = "＃ Fullwidth Heading\n\n＊＊boldfw＊＊ and ＊italfw＊ text\n\n＞ fullwidth quote\n\n－ fullwidth item\n\n［linkfw］（https://example.com）\n\nnormal **bold** here\n";
        assert_eq!(compute_stats(probe).words, 18);
    }

    #[test]
    fn stats_line_counts() {
        assert_eq!(compute_stats("").lines, 0);
        assert_eq!(compute_stats("a").lines, 1);
        assert_eq!(compute_stats("a\nb").lines, 2);
        assert_eq!(compute_stats("a\nb\n").lines, 2);
        assert_eq!(compute_stats("a\n").lines, 1);
        assert_eq!(compute_stats("a\n\nb").lines, 3);
        assert_eq!(compute_stats("\n").lines, 1);
        assert_eq!(compute_stats("\n\n").lines, 2);
    }

    #[test]
    fn stats_empty_text() {
        let s = compute_stats("");
        assert_eq!(
            s,
            Stats {
                words: 0,
                chars: 0,
                lines: 0,
                reading_minutes: 0.0,
            }
        );
    }

    #[test]
    fn stats_reading_time() {
        let text = "word ".repeat(400); // 400 words
        let s = compute_stats(&text);
        assert_eq!(s.words, 400);
        assert!((s.reading_minutes - 2.0).abs() < 1e-12);
        assert_eq!(s.lines, 1);
    }

    #[test]
    fn modified_flag_and_undo_back_to_save_point() {
        let mut doc = Document::new("a");
        assert!(!doc.is_modified());
        doc.replace_range(1..1, "b");
        assert!(doc.is_modified());
        doc.mark_saved();
        assert!(!doc.is_modified());
        doc.replace_range(2..2, "c");
        assert!(doc.is_modified());
        // Undo back to the save point: clean again.
        assert!(doc.undo());
        assert!(!doc.is_modified());
        // Redo the edit: dirty again.
        assert!(doc.redo());
        assert!(doc.is_modified());
        // Undo past the save point: dirty (text differs from saved state).
        assert!(doc.undo());
        assert!(doc.undo());
        assert_eq!(doc.text(), "a");
        assert!(doc.is_modified());
        // Redo back up to the save point: clean again.
        assert!(doc.redo());
        assert!(!doc.is_modified());
    }

    #[test]
    fn empty_edit_records_no_history() {
        let mut doc = Document::new("abc");
        doc.replace_range(1..2, "b"); // replacing text with itself
        assert!(!doc.can_undo());
        assert!(!doc.is_modified());
        doc.replace_text("abc"); // whole-text replace with the same text
        assert!(!doc.can_undo());
        assert!(!doc.is_modified());
        doc.replace_range(1..1, ""); // empty insert
        assert!(!doc.can_undo());
        // A no-op inside a transaction leaves the transaction empty.
        doc.begin_transaction("noop");
        doc.replace_range(0..1, "a");
        doc.end_transaction();
        assert!(!doc.can_undo());
    }

    #[test]
    fn replace_text_records_single_history_entry() {
        let mut doc = Document::new("one");
        doc.replace_text("two\nthree");
        assert_eq!(doc.text(), "two\nthree");
        assert!(doc.undo());
        assert_eq!(doc.text(), "one");
        assert!(doc.redo());
        assert_eq!(doc.text(), "two\nthree");
    }

    #[test]
    fn no_history_sync_does_not_grow_history() {
        let mut doc = Document::new("one");
        for i in 0..100 {
            doc.replace_text_no_history(&format!("text {i}"));
            doc.replace_range_no_history(0..0, "x");
        }
        assert!(!doc.can_undo());
        assert!(!doc.can_redo());
        assert_eq!(doc.text(), "xtext 99");
        assert!(doc.is_modified());
    }

    #[test]
    fn new_edit_clears_redo_stack() {
        let mut doc = Document::new("");
        doc.replace_range(0..0, "a");
        doc.replace_range(1..1, "b");
        assert!(doc.undo());
        assert!(doc.can_redo());
        doc.replace_range(1..1, "c");
        assert!(!doc.can_redo());
        assert_eq!(doc.text(), "ac");
    }

    #[test]
    fn replace_text_closes_open_transaction() {
        let mut doc = Document::new("");
        doc.begin_transaction("t");
        doc.replace_range(0..0, "a");
        doc.replace_text("z"); // auto-closes the transaction first
        assert_eq!(doc.text(), "z");
        // The transaction and the replace are separate undo steps.
        assert!(doc.undo());
        assert_eq!(doc.text(), "a");
        assert!(doc.undo());
        assert_eq!(doc.text(), "");
    }

    #[test]
    fn undo_closes_open_transaction() {
        let mut doc = Document::new("");
        doc.begin_transaction("t");
        doc.replace_range(0..0, "a");
        doc.replace_range(1..1, "b");
        assert!(doc.undo()); // auto-closes, undoes the whole group
        assert_eq!(doc.text(), "");
        assert!(doc.redo());
        assert_eq!(doc.text(), "ab");
    }

    #[test]
    fn stats_apostrophe_words_count_once() {
        assert_eq!(compute_stats("don't").words, 1);
        assert_eq!(compute_stats("don\u{2019}t stop").words, 2);
        assert_eq!(compute_stats("it's a 'quoted' word").words, 4);
        assert_eq!(compute_stats("rock 'n' roll").words, 3);
        assert_eq!(compute_stats("dogs' toys").words, 2);
    }

    #[test]
    fn stats_words_match_typora_sampling() {
        // Counts read off the Typora reference build's status bar
        // (v18 sampling, plain-text inputs).
        assert_eq!(compute_stats("Hello world").words, 2);
        assert_eq!(
            compute_stats("Hello, world! Hello-world don't 3.14 100%").words,
            6
        );
        assert_eq!(compute_stats("你好世界").words, 4);
        // Fullwidth ，！ count, 。 does not.
        assert_eq!(compute_stats("你好，世界。测试！").words, 8);
        assert_eq!(compute_stats("， ， ， ，").words, 4);
        assert_eq!(compute_stats("。 。 。 。").words, 0);
        assert_eq!(compute_stats("！ ！ ！ ！").words, 4);
        // F-41: fullwidth forms join word runs (R8 probed);
        // counting each of the probe's 13 marks gave 29 and
        // counting none of the syntax marks gave 16, against
        // Typora's 18.
        assert_eq!(
            compute_stats(
                "＃ Fullwidth Heading\n＊＊boldfw＊＊ and ＊italfw＊ text\n\
                 ＞ fullwidth quote\n－ fullwidth item\n\
                 ［linkfw］（https://example.com）\nnormal **bold** here\n"
            )
            .words,
            18
        );
        assert_eq!(compute_stats("你好：世界；测试？").words, 9);
        assert_eq!(compute_stats("你好 world 世界 test").words, 6);
        assert_eq!(compute_stats("café naïve résumé").words, 3);
        assert_eq!(compute_stats("αλφα βήτα привет мир").words, 4);
        // Fullwidth letters/digits form runs like ASCII ones.
        assert_eq!(compute_stats("ａｂｃ １２３").words, 2);
        assert_eq!(compute_stats("a_b c-d e.f g/h i:j k;l").words, 9);
        assert_eq!(compute_stats("a-b c'd e.f g,h i_j").words, 7);
        // `/` joins; `\`, `|`, `@`, `#` split.
        assert_eq!(compute_stats("a/b c\\d e|f g@h i#j").words, 9);
        // Comma splits even inside a number.
        assert_eq!(compute_stats("123 45.6 7,890").words, 4);
        // Astral characters count twice (UTF-16 surrogate pairs).
        assert_eq!(compute_stats("hello \u{1F44B} world \u{1F389} test").words, 7);
        assert_eq!(compute_stats("\u{1F44B} \u{1F389} \u{20000} \u{20001}").words, 8);
        assert_eq!(compute_stats("a\u{1F44B}b c").words, 5);
    }

    #[test]
    fn modified_flag_edit_back_to_saved_text() {
        // Type a change, then type it back: clean again.
        let mut doc = Document::new("hello");
        doc.replace_range(5..5, "!");
        assert!(doc.is_modified());
        doc.replace_range(5..6, "");
        assert!(!doc.is_modified());
        // Undo, then a *different* edit that lands on the saved text:
        // the old net-op counter misjudged this boundary.
        let mut doc = Document::new("ab");
        doc.replace_range(2..2, "c");
        doc.mark_saved(); // saved = "abc"
        assert!(doc.undo()); // "ab", dirty
        assert!(doc.is_modified());
        doc.replace_range(2..2, "c"); // different edit, back to "abc"
        assert_eq!(doc.text(), "abc");
        assert!(!doc.is_modified());
        // Same op count, different text: still dirty.
        assert!(doc.undo());
        doc.replace_range(2..2, "x");
        assert!(doc.is_modified());
    }

    #[test]
    fn lengths_and_line_count() {
        let doc = Document::new("a你\nb");
        assert_eq!(doc.len_bytes(), 6);
        assert_eq!(doc.len_chars(), 4);
        assert_eq!(doc.line_count(), 2);
        assert_eq!(doc.stats(), compute_stats("a你\nb"));
        // ropey counts a trailing newline as starting a final empty line.
        assert_eq!(Document::new("a\nb\n").line_count(), 3);
        assert_eq!(Document::new("").line_count(), 1);
    }
}
