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
    /// Regex matches (the find bar's `(.*)` toggle, Typora).
    pub regex: bool,
    /// The regex query does not compile (find bar flags it).
    pub regex_error: bool,
    /// Cache key of the last `refresh`: (query, case, text length,
    /// text hash). Refresh is called on UI events that often do
    /// not change the document or query; rescanning a large
    /// document (and reallocating the match list) each time made
    /// find visibly lag on big files.
    cache_key: Option<(String, bool, bool, bool, usize, u64)>,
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
            self.regex,
            text.len(),
            hasher.finish(),
        );
        if self.cache_key.as_ref() == Some(&key) {
            return;
        }
        self.cache_key = Some(key);
        if self.regex {
            match crate::util::find_matches_regex(
                text,
                &self.query,
                self.case_sensitive,
                self.whole_word,
            ) {
                Ok(matches) => {
                    self.matches = matches;
                    self.regex_error = false;
                }
                Err(()) => {
                    self.matches = Vec::new();
                    self.regex_error = !self.query.is_empty();
                }
            }
        } else {
            self.regex_error = false;
            self.matches = crate::util::find_matches_ex(
                text,
                &self.query,
                self.case_sensitive,
                self.whole_word,
            );
        }
        if self.current >= self.matches.len() {
            self.current = 0;
        }
    }

    /// Occurrences of the query inside a rendered/raw text
    /// fragment, with the same matching rules (case, whole
    /// word, regex) as the document search. Highlight
    /// rendering uses this when a span's rendered text
    /// differs from its source slice.
    pub fn occurrences_in(&self, text: &str) -> Vec<(usize, usize)> {
        if self.query.is_empty() {
            return Vec::new();
        }
        if self.regex {
            crate::util::find_matches_regex(
                text,
                &self.query,
                self.case_sensitive,
                self.whole_word,
            )
            .unwrap_or_default()
        } else {
            crate::util::find_matches_ex(
                text,
                &self.query,
                self.case_sensitive,
                self.whole_word,
            )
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
    fn search_regex_toggle() {
        let mut s = SearchState::default();
        s.query = r"c.t".to_string();
        s.refresh("cat cut c.t");
        assert_eq!(s.matches, vec![(8, 11)]); // literal
        s.regex = true;
        s.refresh("cat cut c.t");
        assert_eq!(s.matches, vec![(0, 3), (4, 7), (8, 11)]);
        assert!(!s.regex_error);
        // Whole word + case compose with regex.
        s.query = r"C\w+".to_string();
        s.whole_word = true;
        s.case_sensitive = true;
        s.refresh("Cat cat Cats");
        assert_eq!(s.matches, vec![(0, 3), (8, 12)]);
        // Invalid regex: no matches, error flagged.
        s.query = "(".to_string();
        s.refresh("cat");
        assert!(s.matches.is_empty());
        assert!(s.regex_error);
        // occurrences_in uses the same rules for highlight.
        s.query = r"\d+".to_string();
        s.whole_word = false;
        s.case_sensitive = false;
        assert_eq!(s.occurrences_in("a12 b3"), vec![(1, 3), (5, 6)]);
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
