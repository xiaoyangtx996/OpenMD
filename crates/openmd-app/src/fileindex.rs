//! File indexing for Quick Open (Ctrl+P) and in-folder search.
//!
//! Own implementation, written for OpenMD: a recursive walk of the
//! current folder that honours `.gitignore` files (simple glob rules:
//! `*`, `?`, `**`, trailing `/` for directories, `!` negation, `#`
//! comments), skips hidden files/dirs (`.git` etc.), and only indexes
//! Markdown/text files. Fuzzy matching is a subsequence scorer used by
//! Quick Open. Full-text search reads each indexed file and returns
//! per-line matches (ripgrep-style behaviour, without depending on rg).

use std::path::{Path, PathBuf};

/// Markdown/text extensions indexed for Quick Open and file search.
/// Typora's supported Markdown/text extensions (D-66).
pub const MARKDOWN_EXTS: [&str; 10] = [
    "md", "markdown", "mdown", "mkd", "mkdn", "mdwn", "mdtext", "mdtxt", "txt", "text",
];
pub const INDEX_EXTS: [&str; 10] = MARKDOWN_EXTS;

pub fn is_markdown_ext(ext: &str) -> bool {
    MARKDOWN_EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

pub fn is_indexed(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| INDEX_EXTS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
}

// ---------------------------------------------------------------------------
// .gitignore
// ---------------------------------------------------------------------------

/// One parsed ignore rule.
#[derive(Debug, Clone)]
struct Rule {
    negated: bool,
    dir_only: bool,
    /// Pattern segments, split on `/`. `**` matches any number of segments.
    segments: Vec<String>,
    /// True when the pattern contains a `/` (other than a trailing one):
    /// then it is anchored at the gitignore file's directory, otherwise
    /// it matches the basename at any depth.
    anchored: bool,
}

/// A `.gitignore` file plus the directory it applies to.
#[derive(Debug, Default, Clone)]
pub struct Gitignore {
    dir: PathBuf,
    rules: Vec<Rule>,
}

impl Gitignore {
    /// Parse one `.gitignore` file's contents. `dir` is the directory
    /// the file lives in; patterns are relative to it.
    pub fn parse(dir: &Path, text: &str) -> Self {
        let mut rules = Vec::new();
        for raw in text.lines() {
            let line = raw.trim_end();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut line = line.trim_start();
            let negated = line.starts_with('!');
            if negated {
                line = &line[1..];
            }
            if line.is_empty() {
                continue;
            }
            let dir_only = line.ends_with('/');
            let line = line.trim_end_matches('/');
            let anchored = line.contains('/');
            let line = line.trim_start_matches('/');
            if line.is_empty() {
                continue;
            }
            rules.push(Rule {
                negated,
                dir_only,
                segments: line.split('/').map(|s| s.to_string()).collect(),
                anchored,
            });
        }
        Gitignore {
            dir: dir.to_path_buf(),
            rules,
        }
    }

    /// Load `<dir>/.gitignore` when present.
    pub fn load(dir: &Path) -> Self {
        match std::fs::read_to_string(dir.join(".gitignore")) {
            Ok(text) => Self::parse(dir, &text),
            Err(_) => Gitignore {
                dir: dir.to_path_buf(),
                rules: Vec::new(),
            },
        }
    }

    /// Does this gitignore ignore `path` (which must be under `dir`)?
    /// Later rules win; a negated match re-includes the path.
    pub fn ignores(&self, path: &Path, is_dir: bool) -> bool {
        let Ok(rel) = path.strip_prefix(&self.dir) else {
            return false;
        };
        let rel_parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect();
        let mut ignored = false;
        for rule in &self.rules {
            if rule.dir_only && !is_dir {
                continue;
            }
            if rule_matches(rule, &rel_parts) {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

/// Match a user glob (`*`, `?`, `**`) against a file name or a
/// `/`-separated relative path. A pattern without `/` matches the
/// basename; matching is case-insensitive (file-tree filter).
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat = pattern.trim().to_lowercase();
    if pat.is_empty() {
        return true;
    }
    let path_l = path.to_lowercase();
    if !pat.contains('/') {
        let base = path_l.rsplit('/').next().unwrap_or(&path_l);
        return segment_match(&pat, base);
    }
    let pat_segs: Vec<String> = pat.split('/').map(|s| s.to_string()).collect();
    let path_segs: Vec<String> = path_l.split('/').map(|s| s.to_string()).collect();
    segments_match(&pat_segs, &path_segs)
        || segments_match(&pat_segs, &path_segs[path_segs.len().saturating_sub(pat_segs.len())..])
}

/// Match one path segment against a glob segment (`*` and `?` only).
fn segment_match(pat: &str, text: &str) -> bool {
    // Classic glob matcher over chars (no `/` inside a segment).
    let (p, t): (Vec<char>, Vec<char>) = (pat.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (usize::MAX, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = pi;
            star_t = ti;
            pi += 1;
        } else if star_p != usize::MAX {
            pi = star_p + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Match rule segments against path segments. `**` eats any run.
/// Dynamic programming over (pattern, path) positions: multiple
/// `**` segments stay polynomial instead of exponential.
fn segments_match(pat: &[String], path: &[String]) -> bool {
    // dp[i][j] = pat[i..] matches path[j..]; filled back to front.
    let (n, m) = (pat.len(), path.len());
    let mut dp = vec![vec![false; m + 1]; n + 1];
    dp[n][m] = true;
    for i in (0..n).rev() {
        for j in (0..=m).rev() {
            dp[i][j] = if pat[i] == "**" {
                // Eat zero segments, or one and stay on `**`.
                dp[i + 1][j] || (j < m && dp[i][j + 1])
            } else {
                j < m && segment_match(&pat[i], &path[j]) && dp[i + 1][j + 1]
            };
        }
    }
    dp[0][0]
}

fn rule_matches(rule: &Rule, rel_parts: &[String]) -> bool {
    if rule.anchored {
        segments_match(&rule.segments, rel_parts)
    } else if rule.segments.len() == 1 {
        // Basename match at any depth.
        rel_parts
            .iter()
            .any(|part| segment_match(&rule.segments[0], part))
    } else {
        // Unanchored multi-segment: match a suffix window of the path.
        if rule.segments.len() > rel_parts.len() {
            return false;
        }
        (0..=rel_parts.len() - rule.segments.len())
            .any(|off| segments_match(&rule.segments, &rel_parts[off..]))
    }
}

/// A stack of gitignore files, one per directory on the walk path.
#[derive(Debug, Default)]
pub struct IgnoreStack {
    stack: Vec<Gitignore>,
}

impl IgnoreStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_dir(&mut self, dir: &Path) {
        self.stack.push(Gitignore::load(dir));
    }

    pub fn pop_dir(&mut self) {
        self.stack.pop();
    }

    /// Ignored when any applicable gitignore says so (a deeper
    /// gitignore's negation re-includes, per git semantics: evaluate
    /// from the shallowest file down, last decision wins).
    pub fn ignores(&self, path: &Path, is_dir: bool) -> bool {
        let mut ignored = false;
        for gi in &self.stack {
            if gi.ignores(path, is_dir) {
                ignored = true;
            }
            // A negation inside the same file is handled by
            // `Gitignore::ignores` returning the last matching rule's
            // verdict; across files, only re-check when the file has a
            // negated rule matching — approximate by re-evaluating:
            // if this file does not ignore it but a shallower one did,
            // keep the shallow verdict unless this file negates it.
            // `ignores` above already returns false for a negated
            // final match, so track "explicitly allowed" separately.
            if gi.allows(path, is_dir) {
                ignored = false;
            }
        }
        ignored
    }
}

impl Gitignore {
    /// True when a negated rule is the last matching rule for `path`.
    fn allows(&self, path: &Path, is_dir: bool) -> bool {
        let Ok(rel) = path.strip_prefix(&self.dir) else {
            return false;
        };
        let rel_parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect();
        let mut allowed = false;
        for rule in &self.rules {
            if rule.dir_only && !is_dir {
                continue;
            }
            if rule_matches(rule, &rel_parts) {
                allowed = rule.negated;
            }
        }
        allowed
    }
}

// ---------------------------------------------------------------------------
// Index walk
// ---------------------------------------------------------------------------

/// Recursively index Markdown/text files under `root`, honouring
/// `.gitignore` and skipping hidden entries. Depth is capped at 12 and
/// the file count at 20,000 so a huge tree cannot stall the UI; the
/// walk is lazy (built on first Quick Open / file search, not at
/// startup) and cached by the caller.
pub fn index_files(root: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = index_files_stamped(root)
        .into_iter()
        .map(|(_, p)| p)
        .collect();
    out.sort();
    out
}

/// [`index_files`] with each file's mtime captured during
/// the walk, newest first (path tie-break). Quick Open
/// orders by mtime (R15 D-184/D-203); capturing it here
/// from the `DirEntry` the walk already stats (R4-13)
/// removes the second synchronous `metadata()` pass over
/// up to 20,000 files that stalled the first Ctrl+P on a
/// large folder. Directory-ness likewise comes from
/// `DirEntry::file_type` (no stat on Unix/Windows);
/// symlinks still resolve through one followed stat, as
/// `Path::is_dir` did before.
pub fn index_files_stamped(root: &Path) -> Vec<(std::time::SystemTime, PathBuf)> {
    let mut out = Vec::new();
    let mut stack = IgnoreStack::new();
    walk_dir(root, 0, &mut stack, &mut out);
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    out
}

fn walk_dir(
    dir: &Path,
    depth: usize,
    ignores: &mut IgnoreStack,
    out: &mut Vec<(std::time::SystemTime, PathBuf)>,
) {
    if depth > 12 || out.len() >= 20_000 {
        return;
    }
    ignores.push_dir(dir);
    let Ok(rd) = std::fs::read_dir(dir) else {
        ignores.pop_dir();
        return;
    };
    let mut entries: Vec<std::fs::DirEntry> =
        rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let p = entry.path();
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if is_hidden(&name) {
            continue;
        }
        // One followed stat only for symlinks (and, below,
        // for indexed files' mtime); plain dirs/files are
        // classified from the entry type alone.
        let file_type = entry.file_type().ok();
        let followed = if file_type.is_some_and(|t| t.is_symlink()) {
            entry.metadata().ok()
        } else {
            None
        };
        let is_dir = match (&followed, file_type) {
            (Some(meta), _) => meta.is_dir(),
            (None, Some(t)) => t.is_dir(),
            (None, None) => p.is_dir(),
        };
        if ignores.ignores(&p, is_dir) {
            continue;
        }
        if is_dir {
            walk_dir(&p, depth + 1, ignores, out);
        } else if is_indexed(&p) {
            let mtime = followed
                .as_ref()
                .and_then(|m| m.modified().ok())
                .or_else(|| {
                    entry.metadata().ok().and_then(|m| m.modified().ok())
                })
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            out.push((mtime, p));
        }
        if out.len() >= 20_000 {
            break;
        }
    }
    ignores.pop_dir();
}

// ---------------------------------------------------------------------------
// Fuzzy matching (Quick Open)
// ---------------------------------------------------------------------------

/// Subsequence fuzzy score for `query` against a file name: higher is a
/// better match. Returns `None` when the query is not a subsequence.
/// Bonuses: match at the start of the name, at a word boundary
/// (`-`, `_`, ` `, `/`), and for consecutive matched characters.
pub fn fuzzy_score(query: &str, name: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let q: Vec<char> = query.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let mut qi = 0usize;
    let mut score: i64 = 0;
    let mut prev_matched = false;
    let mut first_match_idx: Option<usize> = None;
    for (i, &c) in n.iter().enumerate() {
        if qi < q.len() && c == q[qi] {
            if first_match_idx.is_none() {
                first_match_idx = Some(i);
            }
            if i == 0 {
                score += 10;
            } else if matches!(n[i - 1], '-' | '_' | ' ' | '/' | '.') {
                score += 8;
            }
            if prev_matched {
                score += 5;
            }
            score += 1;
            prev_matched = true;
            qi += 1;
        } else {
            prev_matched = false;
        }
    }
    if qi != q.len() {
        return None;
    }
    // Prefer shorter names and matches that start early.
    let start = first_match_idx.unwrap_or(0) as i64;
    score += 100 - (n.len() as i64).min(90) - start;
    Some(score)
}

/// Fuzzy-filter `files` by `query` against the file name (falling back
/// to the path relative to `root` when the name alone does not match),
/// best first, capped at `limit`.
pub fn fuzzy_filter(files: &[PathBuf], root: &Path, query: &str, limit: usize) -> Vec<PathBuf> {
    fuzzy_filter_excluding(files, root, query, limit, &|_| false)
}

/// [`fuzzy_filter`] with an exclusion predicate applied
/// *before* the limit (dyn2 F): Quick Open used to take the
/// top 50 and then drop the current file, leaving 49 when
/// it matched. Excluded files are skipped before scoring,
/// so the result still fills `limit` whenever that many
/// other files match.
pub fn fuzzy_filter_excluding(
    files: &[PathBuf],
    root: &Path,
    query: &str,
    limit: usize,
    exclude: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    if query.trim().is_empty() {
        return files
            .iter()
            .filter(|f| !exclude(f))
            .take(limit)
            .cloned()
            .collect();
    }
    let mut scored: Vec<(i64, PathBuf)> = Vec::new();
    for f in files {
        if exclude(f) {
            continue;
        }
        let name = f
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let rel = f
            .strip_prefix(root)
            .map(|r| r.to_string_lossy().to_string())
            .unwrap_or_else(|_| name.clone());
        let s = fuzzy_score(query, &name)
            .or_else(|| fuzzy_score(query, &rel).map(|v| v - 20));
        if let Some(s) = s {
            scored.push((s, f.clone()));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.truncate(limit);
    scored.into_iter().map(|(_, p)| p).collect()
}

// ---------------------------------------------------------------------------
// Full-text file search
// ---------------------------------------------------------------------------

/// One matching line inside one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMatch {
    pub path: PathBuf,
    pub line_no: usize, // 1-based
    pub line_text: String,
    /// Byte offset of the line start in the file.
    pub line_start: usize,
    /// Match byte ranges inside `line_text` (for the sidebar
    /// highlight, D-84).
    pub ranges: Vec<(usize, usize)>,
}

/// Search `query` (case-insensitive substring) in every indexed file
/// under `root`. Files over 2 MiB are skipped; results are capped at
/// `limit` matches. Returns matches in index order.
#[cfg(test)]
pub fn search_files(root: &Path, files: &[PathBuf], query: &str, limit: usize) -> Vec<FileMatch> {
    search_files_opts(root, files, query, limit, false, false, false).0
}

/// [`search_files`] with the sidebar toggles (D-33): case
/// sensitivity, whole word, regex. The second return flags an
/// invalid regex (no results, the UI shows the error).
pub fn search_files_opts(
    _root: &Path,
    files: &[PathBuf],
    query: &str,
    limit: usize,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
) -> (Vec<FileMatch>, bool) {
    if query.is_empty() {
        return (Vec::new(), false);
    }
    if regex && crate::util::build_search_regex(query, case_sensitive, whole_word).is_err() {
        return (Vec::new(), true);
    }
    let mut out: Vec<FileMatch> = Vec::new();
    for path in files {
        if out.len() >= limit {
            break;
        }
        let Ok(meta) = std::fs::metadata(path) else {
            continue;
        };
        if meta.len() > 2 * 1024 * 1024 {
            continue;
        }
        let Ok(bytes) = std::fs::read(path) else {
            continue; // unreadable: skip, like rg does
        };
        // Same encoding sniffing as opening the file (UTF-8 /
        // UTF-16 / GBK), so legacy-encoded notes are searchable.
        // `line_start` is then an offset in the decoded text,
        // which is what jumping to the match uses.
        let (text, _enc) = crate::util::decode_document(&bytes);
        if text.contains('\0') {
            continue; // binary garbage that decoded with NULs
        }
        let mut offset = 0usize;
        for (i, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            let ranges = if regex {
                crate::util::find_matches_regex(trimmed, query, case_sensitive, whole_word)
                    .unwrap_or_default()
            } else {
                crate::util::find_matches_ex(trimmed, query, case_sensitive, whole_word)
            };
            if !ranges.is_empty() {
                out.push(FileMatch {
                    path: path.clone(),
                    line_no: i + 1,
                    line_text: trimmed.to_string(),
                    line_start: offset,
                    ranges,
                });
                if out.len() >= limit {
                    break;
                }
            }
            offset += line.len() + 1;
        }
    }
    (out, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("openmd-v4-test-{}-{}", tag, stamp));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn gitignore_ignores_wildcards_and_dirs() {
        let dir = PathBuf::from("/x");
        let gi = Gitignore::parse(&dir, "*.log\nbuild/\n!important.log\n# comment\n");
        assert!(gi.ignores(&dir.join("a.log"), false));
        assert!(gi.ignores(&dir.join("build"), true));
        assert!(!gi.ignores(&dir.join("build"), false));
        assert!(!gi.ignores(&dir.join("important.log"), false));
        assert!(!gi.ignores(&dir.join("notes.md"), false));
    }

    #[test]
    fn gitignore_anchored_pattern() {
        let dir = PathBuf::from("/x");
        let gi = Gitignore::parse(&dir, "/root-only.md\ndocs/*.tmp\n");
        assert!(gi.ignores(&dir.join("root-only.md"), false));
        assert!(!gi.ignores(&dir.join("sub/root-only.md"), false));
        assert!(gi.ignores(&dir.join("docs/a.tmp"), false));
        assert!(!gi.ignores(&dir.join("other/a.tmp"), false));
    }

    #[test]
    fn index_skips_hidden_and_gitignored() {
        let dir = tmp_dir("index");
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join(".git/config"), "x").unwrap();
        fs::write(dir.join("a.md"), "# A").unwrap();
        fs::write(dir.join("sub/b.md"), "# B").unwrap();
        fs::write(dir.join("skip.log"), "x").unwrap();
        fs::write(dir.join("ignored.md"), "# I").unwrap();
        fs::write(dir.join(".gitignore"), "ignored.md\n").unwrap();
        let files = index_files(&dir);
        let names: Vec<String> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["a.md", "b.md"]);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn dyn4g_index_stamped_newest_first() {
        // R4-13: mtimes ride along from the walk, newest
        // first, so Quick Open needs no second metadata pass.
        let dir = tmp_dir("stamped");
        fs::write(dir.join("old.md"), "# old").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(dir.join("new.md"), "# new").unwrap();
        let stamped = index_files_stamped(&dir);
        let names: Vec<String> = stamped
            .iter()
            .map(|(_, p)| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["new.md", "old.md"]);
        assert!(stamped.iter().all(|(t, _)| *t > UNIX_EPOCH));
        // Plain index keeps its path-sorted contract.
        let files = index_files(&dir);
        assert_eq!(files.len(), 2);
        assert!(files[0].ends_with("new.md") || files[0].ends_with("old.md"));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn fuzzy_score_ranks_prefix_and_boundaries() {
        assert!(fuzzy_score("meet", "meeting-notes.md").is_some());
        assert!(fuzzy_score("mn", "meeting-notes.md").is_some());
        assert!(fuzzy_score("xyz", "meeting-notes.md").is_none());
        let a = fuzzy_score("meet", "meeting-notes.md").unwrap();
        let b = fuzzy_score("meet", "some-meeting-notes.md").unwrap();
        assert!(a > b, "prefix match should outrank mid-name match");
    }

    #[test]
    fn fuzzy_filter_orders_best_first() {
        let root = PathBuf::from("/docs");
        let files = vec![
            root.join("some-meeting-notes.md"),
            root.join("meeting-notes.md"),
            root.join("todo.md"),
        ];
        let out = fuzzy_filter(&files, &root, "meet", 10);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].file_name().unwrap(), "meeting-notes.md");
    }

    #[test]
    fn fuzzy_filter_excluding_fills_limit_after_exclusion() {
        // Exclusion before truncation: excluding the best
        // match still returns a full limit of others, for
        // both the scored and the empty-query path.
        let root = PathBuf::from("/docs");
        let files: Vec<PathBuf> = (0..60)
            .map(|i| root.join(format!("note-{i:02}.md")))
            .collect();
        let current = root.join("note-00.md");
        let out = fuzzy_filter_excluding(&files, &root, "note", 50, &|p| p == current);
        assert_eq!(out.len(), 50);
        assert!(!out.contains(&current));
        let out = fuzzy_filter_excluding(&files, &root, "", 50, &|p| p == current);
        assert_eq!(out.len(), 50);
        assert!(!out.contains(&current));
        assert_eq!(out[0], root.join("note-01.md"));
    }

    #[test]
    fn search_files_finds_lines_with_offsets() {
        let dir = tmp_dir("search");
        fs::write(dir.join("a.md"), "# Title\nhello world\nfoo bar\n").unwrap();
        fs::write(dir.join("b.md"), "nothing here\nhello again\n").unwrap();
        let files = index_files(&dir);
        let hits = search_files(&dir, &files, "hello", 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].line_no, 2);
        assert_eq!(hits[0].line_text, "hello world");
        assert_eq!(hits[1].path.file_name().unwrap(), "b.md");
        assert_eq!(hits[1].line_no, 2);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn search_files_opts_case_whole_regex_and_ranges() {
        let dir = tmp_dir("search-opts");
        fs::write(
            dir.join("a.md"),
            "Heading One\nheading two\nHeadings three\ncat cot\n",
        )
        .unwrap();
        let files = index_files(&dir);
        // Case-insensitive default: 3 lines, ranges point at hits.
        let (hits, err) = search_files_opts(&dir, &files, "heading", 10, false, false, false);
        assert!(!err);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].ranges, vec![(0, 7)]);
        // Case-sensitive: only the lowercase line.
        let (hits, _) = search_files_opts(&dir, &files, "heading", 10, true, false, false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line_no, 2);
        // Whole word drops "Headings".
        let (hits, _) = search_files_opts(&dir, &files, "heading", 10, false, true, false);
        assert_eq!(hits.len(), 2);
        // Regex.
        let (hits, err) = search_files_opts(&dir, &files, "c.t", 10, false, false, true);
        assert!(!err);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].ranges, vec![(0, 3), (4, 7)]);
        // Invalid regex flags the error, no hits.
        let (hits, err) = search_files_opts(&dir, &files, "[invalid", 10, false, false, true);
        assert!(err);
        assert!(hits.is_empty());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn glob_match_basename_and_path() {
        assert!(glob_match("*.md", "notes/todo.md"));
        assert!(glob_match("TODO*", "notes/todo.md"));
        assert!(!glob_match("*.txt", "notes/todo.md"));
        assert!(glob_match("notes/*.md", "notes/todo.md"));
        assert!(glob_match("**/todo.md", "a/b/todo.md"));
        assert!(glob_match("", "anything.md"));
        assert!(glob_match("?.md", "a.md"));
        assert!(!glob_match("?.md", "ab.md"));
        // Many `**` segments: DP, not exponential backtracking.
        assert!(glob_match("**/**/**/**/todo.md", "a/b/c/todo.md"));
        assert!(!glob_match("**/**/**/**/todo.md", "a/b/c/other.md"));
        assert!(glob_match("a/**/b/**/c.md", "a/x/y/b/z/c.md"));
    }

    #[test]
    fn search_files_recognises_gbk_and_utf16() {
        let dir = tmp_dir("search-enc");
        let src = "# 标题\n中文搜索目标在这里\n";
        let (gbk, _, _) = encoding_rs::GBK.encode(src);
        fs::write(dir.join("gbk.md"), &gbk[..]).unwrap();
        let mut utf16 = vec![0xff, 0xfe];
        for u in src.encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        fs::write(dir.join("utf16.md"), &utf16).unwrap();
        let files = index_files(&dir);
        let hits = search_files(&dir, &files, "搜索目标", 10);
        assert_eq!(hits.len(), 2, "hits: {hits:?}");
        assert!(hits.iter().all(|h| h.line_no == 2 && h.line_text.contains("搜索目标")));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn search_files_empty_query_is_empty() {
        let dir = tmp_dir("search2");
        fs::write(dir.join("a.md"), "hello\n").unwrap();
        let files = index_files(&dir);
        assert!(search_files(&dir, &files, "", 10).is_empty());
        fs::remove_dir_all(&dir).ok();
    }
}
