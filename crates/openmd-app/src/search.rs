//! Find / replace state. Matching runs over the full source text; jumps
//! resolve to blocks through the parsed document's `SourceMap`.

/// Find/replace panel state.
#[derive(Debug, Default)]
pub struct SearchState {
    pub open: bool,
    pub show_replace: bool,
    pub query: String,
    pub replace: String,
    pub matches: Vec<(usize, usize)>,
    pub current: usize,
    /// Match case exactly (the "Aa" toggle in the find bar).
    pub case_sensitive: bool,
    /// Whole-word matches only (the find bar's whole-word toggle).
    pub whole_word: bool,
    /// Cache key of the last `refresh`: (query, case, text length,
    /// text hash). Refresh is called on UI events that often do
    /// not change the document or query; rescanning a large
    /// document (and reallocating the match list) each time made
    /// find visibly lag on big files.
    cache_key: Option<(String, bool, bool, usize, u64)>,
}

impl SearchState {
    /// Recompute matches for the current query over `text`
    /// (cached: a no-change refresh is a hash of the text only).
    pub fn refresh(&mut self, text: &str) {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        let key = (
            self.query.clone(),
            self.case_sensitive,
            self.whole_word,
            text.len(),
            hasher.finish(),
        );
        if self.cache_key.as_ref() == Some(&key) {
            return;
        }
        self.cache_key = Some(key);
        self.matches = crate::util::find_matches_ex(
            text,
            &self.query,
            self.case_sensitive,
            self.whole_word,
        );
        if self.current >= self.matches.len() {
            self.current = 0;
        }
    }

    /// Indices of matches overlapping byte range `start..end`,
    /// by binary search (matches are sorted and non-overlapping).
    /// Highlight rendering calls this per span per frame; scanning
    /// the whole match list per span is O(spans × matches) and
    /// froze large documents with many matches.
    pub fn overlapping(&self, start: usize, end: usize) -> std::ops::Range<usize> {
        // First match ending after `start`.
        let lo = self.matches.partition_point(|&(_, me)| me <= start);
        // First match starting at/after `end`.
        let hi = self.matches.partition_point(|&(ms, _)| ms < end);
        lo..hi.max(lo)
    }

    /// Does any match overlap `start..end`?
    pub fn has_match_in(&self, start: usize, end: usize) -> bool {
        !self.overlapping(start, end).is_empty()
    }

    /// Byte range of the current match, if any.
    pub fn current_match(&self) -> Option<(usize, usize)> {
        self.matches.get(self.current).copied()
    }

    pub fn next(&mut self) {
        if !self.matches.is_empty() {
            self.current = (self.current + 1) % self.matches.len();
        }
    }

    pub fn prev(&mut self) {
        if !self.matches.is_empty() {
            self.current = if self.current == 0 {
                self.matches.len() - 1
            } else {
                self.current - 1
            };
        }
    }

    /// "3 / 12" style counter, or "" when there is no query.
    pub fn counter_text(&self) -> String {
        if self.query.is_empty() {
            String::new()
        } else if self.matches.is_empty() {
            "0 / 0".to_string()
        } else {
            format!("{} / {}", self.current + 1, self.matches.len())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_next_prev_wraps() {
        let mut s = SearchState::default();
        s.query = "a".to_string();
        s.refresh("banana");
        assert_eq!(s.matches.len(), 3);
        assert_eq!(s.counter_text(), "1 / 3");
        s.next();
        s.next();
        s.next();
        assert_eq!(s.current, 0);
        s.prev();
        assert_eq!(s.current, 2);
    }

    #[test]
    fn search_case_sensitive_toggle() {
        let mut s = SearchState::default();
        s.query = "hello".to_string();
        s.refresh("Hello hello HELLO");
        assert_eq!(s.matches.len(), 3);
        s.case_sensitive = true;
        s.refresh("Hello hello HELLO");
        assert_eq!(s.matches, vec![(6, 11)]);
    }

    #[test]
    fn search_overlapping_binary_search() {
        let mut s = SearchState::default();
        s.query = "a".to_string();
        s.refresh(&"a ".repeat(1000));
        assert_eq!(s.matches.len(), 1000);
        assert_eq!(s.overlapping(0, 1), 0..1);
        assert!(s.overlapping(1, 2).is_empty());
        assert_eq!(s.overlapping(10, 16), 5..8);
        assert_eq!(s.overlapping(1998, 2000), 999..1000);
        assert!(s.has_match_in(100, 103));
        assert!(!s.has_match_in(101, 102));
        // Cache: same text/query refresh keeps matches and current.
        s.current = 42;
        s.refresh(&"a ".repeat(1000));
        assert_eq!(s.current, 42);
        assert_eq!(s.matches.len(), 1000);
    }

    #[test]
    fn search_whole_word_toggle() {
        let mut s = SearchState::default();
        s.query = "cat".to_string();
        s.refresh("cat concatenate cat2 _cat cat.");
        assert_eq!(s.matches.len(), 5);
        s.whole_word = true;
        s.refresh("cat concatenate cat2 _cat cat.");
        assert_eq!(s.matches, vec![(0, 3), (26, 29)]);
        // Whole word composes with case sensitivity.
        s.query = "Cat".to_string();
        s.refresh("Cat cat CAT");
        assert_eq!(s.matches.len(), 3);
        s.case_sensitive = true;
        s.refresh("Cat cat CAT");
        assert_eq!(s.matches, vec![(0, 3)]);
    }

    #[test]
    fn search_empty_query_has_no_matches() {
        let mut s = SearchState::default();
        s.refresh("banana");
        assert_eq!(s.matches.len(), 0);
        assert_eq!(s.counter_text(), "");
    }
}
