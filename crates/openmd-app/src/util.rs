//! Pure app-level helpers: natural sort, text search, char/byte range
//! conversion, and table source editing. These operate on plain strings and
//! know nothing about the document model or the Markdown parser.

use std::cmp::Ordering;

// -- HTTP client with system-proxy support -------------------------------
//
// ureq does not read proxy environment variables by itself, so on
// machines where all egress goes through a proxy (corporate or
// sandboxed setups) every request — update check, remote images,
// dictionary download — failed with a bare transport error. All
// three call sites build their agent through `http_agent`, which
// honours the conventional variables per URL scheme
// (https_proxy/HTTPS_PROXY for https URLs, http_proxy/HTTP_PROXY
// for http, each pair falling back to the other when unset) and
// the NO_PROXY/no_proxy bypass list. Loopback always bypasses the
// proxy (local test servers, local preview hosts). The proxy
// value itself — which may carry credentials — is never logged.

/// Build a ureq agent for `url`, applying the proxy from the
/// environment when one is configured for the URL's scheme and
/// the host is not bypassed. Callers set their own headers and
/// timeout on the request.
pub fn http_agent(url: &str) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new();
    if let Some(proxy) = proxy_for_url(url, &|name| std::env::var(name).ok()) {
        match ureq::Proxy::new(&proxy) {
            Ok(p) => builder = builder.proxy(p),
            Err(_) => {
                // Never print the value: it may embed credentials.
                eprintln!(
                    "openmd: ignoring invalid proxy configuration from the environment"
                );
            }
        }
    }
    builder.build()
}

/// Human-readable form of a ureq error. Transport failures (DNS,
/// connect, TLS, timeout — the ones a missing proxy causes) get a
/// pointer at the network/proxy settings; HTTP status errors are
/// already self-explanatory and pass through unchanged.
pub fn http_error(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Status(_, _) => e.to_string(),
        ureq::Error::Transport(_) => format!(
            "{e} (check your network connection and proxy settings: \
             HTTPS_PROXY / HTTP_PROXY environment variables)"
        ),
    }
}

/// Proxy URL for `url` from environment lookup `get`, or `None`
/// for a direct connection. Pure (env injected) for tests.
fn proxy_for_url(url: &str, get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let (scheme, host) = url_scheme_host(url)?;
    if host_is_loopback(&host) || no_proxy_matches(&host, get) {
        return None;
    }
    // Lowercase first (curl convention); the other scheme's pair
    // is the fallback so a lone HTTP_PROXY still covers https.
    let names: &[&str] = if scheme == "https" {
        &["https_proxy", "HTTPS_PROXY", "http_proxy", "HTTP_PROXY"]
    } else {
        &["http_proxy", "HTTP_PROXY", "https_proxy", "HTTPS_PROXY"]
    };
    names
        .iter()
        .find_map(|n| get(n))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// `(scheme, host)`, both lowercased, from an absolute URL.
/// Userinfo and port are stripped; IPv6 literals keep their
/// address without brackets.
fn url_scheme_host(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next()?
    } else {
        authority.split(':').next()?
    };
    if host.is_empty() {
        return None;
    }
    Some((scheme.to_ascii_lowercase(), host.to_ascii_lowercase()))
}

fn host_is_loopback(host: &str) -> bool {
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// NO_PROXY/no_proxy matching: comma/space-separated entries,
/// `*` bypasses everything, a leading dot is optional, an entry
/// matches the host itself and its subdomains, and a `:port`
/// suffix on an entry is ignored.
fn no_proxy_matches(host: &str, get: &dyn Fn(&str) -> Option<String>) -> bool {
    let Some(list) = get("no_proxy").or_else(|| get("NO_PROXY")) else {
        return false;
    };
    list.split([',', ' '])
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .any(|entry| {
            if entry == "*" {
                return true;
            }
            let entry = entry.trim_start_matches('.').to_ascii_lowercase();
            let entry = entry.split(':').next().unwrap_or("");
            !entry.is_empty() && (host == entry || host.ends_with(&format!(".{entry}")))
        })
}

/// Serializes tests that mutate process environment variables
/// (locale, image cache dir): the environment is process-global,
/// so two such tests on parallel threads would observe each
/// other's values. Every env-mutating test in this crate holds
/// this lock for its whole body. (openmd-markdown keeps its own
/// copy for its TZ test — a separate test binary.)
#[cfg(test)]
pub(crate) static ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Compare strings with numeric runs ordered by value ("file2" < "file10").
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0usize, 0usize);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let (mut ie, mut je) = (i, j);
            while ie < ab.len() && ab[ie].is_ascii_digit() {
                ie += 1;
            }
            while je < bb.len() && bb[je].is_ascii_digit() {
                je += 1;
            }
            let (na, nb) = (&a[i..ie], &b[j..je]);
            let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if ord != Ordering::Equal {
                return ord;
            }
            i = ie;
            j = je;
        } else {
            let ord = ab[i].cmp(&bb[j]);
            if ord != Ordering::Equal {
                return ord;
            }
            i += 1;
            j += 1;
        }
    }
    (ab.len() - i).cmp(&(bb.len() - j))
}

// -- open a file/folder with the system handler ---------------------------
//
// Settings' "Open" buttons (keybindings file / themes folder /
// config file). v11 hard-coded `xdg-open` and swallowed failures, so
// on Windows/macOS the buttons silently did nothing.

/// Command that opens `path` with the system default handler on
/// `platform`: `explorer.exe` (Windows), `open` (macOS),
/// `xdg-open` (Linux and other Unix). Pure, so all three are
/// unit-tested on any host.
pub fn open_command_for(
    platform: crate::config::Platform,
    path: &std::path::Path,
) -> (String, Vec<std::ffi::OsString>) {
    let program = match platform {
        crate::config::Platform::Windows => "explorer.exe",
        crate::config::Platform::MacOs => "open",
        crate::config::Platform::Linux => "xdg-open",
    };
    (program.to_string(), vec![path.as_os_str().to_os_string()])
}

/// Open `path` (file or folder) with the system default handler.
/// Spawn-only: `explorer.exe` exits 1 even on success, so the exit
/// status is not meaningful cross-platform. A missing path or a
/// failed spawn is an `Err` the caller shows in the status bar —
/// never a silent no-op.
pub fn open_in_system(path: &std::path::Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("{} does not exist", path.display()));
    }
    let (program, args) = open_command_for(crate::config::Platform::current(), path);
    std::process::Command::new(&program)
        .args(&args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot run {}: {}", program, e))
}


/// Unpredictable suffix for temp files: OS randomness where
/// available, else a time/pid/counter mix. Combined with
/// `create_new` (O_EXCL) a pre-planted symlink at a guessed temp
/// path can never be followed.
pub fn random_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut buf = [0u8; 8];
        if std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut buf))
            .is_ok()
        {
            return format!(
                "{:016x}-{}-{}",
                u64::from_le_bytes(buf),
                std::process::id(),
                n
            );
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut x = nanos
        ^ (std::process::id() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ n.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    // splitmix64 finaliser
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    format!("{x:016x}-{}-{n}", std::process::id())
}

/// Resolve a symlink chain at `path` to the file it ultimately
/// points at (which may not exist yet for a dangling link, whose
/// target is then where the write must land so the link itself
/// survives). Non-symlinks resolve to themselves. Loops error.
fn resolve_symlink_target(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = std::fs::read_link(&current)?;
                current = if target.is_absolute() {
                    target
                } else {
                    match current.parent() {
                        Some(parent) => parent.join(target),
                        None => target,
                    }
                };
            }
            _ => return Ok(current),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("too many levels of symbolic links: {}", path.display()),
    ))
}

/// Atomically replace `path` with `bytes`: write a temp file in
/// the same directory, fsync, then rename over the target, so a
/// crash mid-save can never truncate the original.
///
/// * A symlinked `path` keeps its link: the write lands on the
///   link's target (a dangling link's target is created).
/// * The temp file is created `create_new` (O_EXCL) under an
///   unpredictable name, so a pre-planted symlink/file at a
///   guessed temp path is never followed or truncated.
/// * Existing permissions are applied to the temp file *before*
///   any content is written, so a private file's new content is
///   never briefly world-readable under a predictable name.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_mode(path, bytes, None)
}

/// Like [`write_atomic`], but a newly created file is private
/// (0600 on Unix) — for drafts and config, whose content should
/// not be world-readable just because they are new. Existing
/// files keep their own permissions either way.
pub fn write_atomic_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_mode(path, bytes, Some(0o600))
}

/// Mode for a brand-new file under the process umask (Linux:
/// read from /proc/self/status; elsewhere 0644).
#[cfg(unix)]
fn new_file_mode() -> u32 {
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Umask:") {
                if let Ok(umask) = u32::from_str_radix(rest.trim(), 8) {
                    return 0o666 & !umask;
                }
            }
        }
    }
    0o644
}

fn write_atomic_mode(
    path: &std::path::Path,
    bytes: &[u8],
    new_mode: Option<u32>,
) -> std::io::Result<()> {
    use std::io::Write;
    #[cfg(not(unix))]
    let _ = new_mode;
    let target = resolve_symlink_target(path)?;
    let dir = target
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| d.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "openmd".to_string());
    let existing_perms = std::fs::metadata(&target).ok().map(|m| m.permissions());
    // A read-only target must stay read-only (v17-c): the temp-file +
    // rename dance would otherwise silently overwrite a file the
    // user deliberately chmod'ed 0444, because rename only needs a
    // writable directory. Refuse, like a plain truncating write
    // would, so callers surface "Save failed: … read-only …" and the
    // document stays dirty with its draft intact.
    if let Some(perms) = &existing_perms {
        #[cfg(unix)]
        let readonly = {
            use std::os::unix::fs::PermissionsExt;
            perms.mode() & 0o222 == 0
        };
        #[cfg(not(unix))]
        let readonly = perms.readonly();
        if readonly {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("{} is read-only", target.display()),
            ));
        }
    }
    let mut last_err = None;
    for _ in 0..16 {
        let tmp = dir.join(format!(".{name}.openmd-tmp-{}", random_suffix()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // 0600 until the target's own permissions are applied
            // below; a brand-new file is relaxed to 0644 (before
            // content) so saved documents stay normally readable.
            opts.mode(0o600);
        }
        let mut file = match opts.open(&tmp) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last_err = Some(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        let result = (|| -> std::io::Result<()> {
            // Permissions first, content second.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perms = match &existing_perms {
                    Some(p) => p.clone(),
                    None => std::fs::Permissions::from_mode(
                        new_mode.unwrap_or_else(new_file_mode),
                    ),
                };
                file.set_permissions(perms)?;
            }
            #[cfg(not(unix))]
            if let Some(perms) = &existing_perms {
                file.set_permissions(perms.clone())?;
            }
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp, &target)?;
            // Durability of the rename itself (best effort).
            #[cfg(unix)]
            if let Ok(dir_file) = std::fs::File::open(&dir) {
                let _ = dir_file.sync_all();
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        return result;
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::AlreadyExists, "temp file collision")
    }))
}

/// Byte ranges of `query` in `text`. Case-insensitive matching folds
/// both sides with `to_lowercase`; a byte map back to the original
/// text keeps offsets exact even when folding changes byte lengths
/// (e.g. 'İ' folds to two chars).
pub fn find_matches_case(text: &str, query: &str, case_sensitive: bool) -> Vec<(usize, usize)> {
    if query.is_empty() || text.is_empty() {
        return Vec::new();
    }
    if case_sensitive {
        let mut out = Vec::new();
        let mut from = 0usize;
        while let Some(pos) = text[from..].find(query) {
            let s = from + pos;
            out.push((s, s + query.len()));
            from = s + query.len().max(1);
        }
        return out;
    }
    // ASCII fast path: lowercasing preserves byte offsets, so no
    // byte map is needed (the map was 8 bytes per input byte —
    // the dominant allocation when searching a large document).
    if text.is_ascii() && query.is_ascii() {
        let lower = text.to_ascii_lowercase();
        let q = query.to_ascii_lowercase();
        let mut out = Vec::new();
        let mut from = 0usize;
        while let Some(pos) = lower[from..].find(&q) {
            let s = from + pos;
            out.push((s, s + q.len()));
            from = s + q.len().max(1);
        }
        return out;
    }
    // Lowercase the text char by char, remembering which original
    // byte each lowercased byte came from.
    let mut lower = String::with_capacity(text.len());
    let mut byte_map: Vec<u32> = Vec::with_capacity(text.len() + 1);
    for (orig_pos, ch) in text.char_indices() {
        for folded in ch.to_lowercase() {
            let start = lower.len();
            lower.push(folded);
            for _ in start..lower.len() {
                byte_map.push(orig_pos.min(u32::MAX as usize) as u32);
            }
        }
    }
    byte_map.push(text.len().min(u32::MAX as usize) as u32);
    let q = query.to_lowercase();
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(pos) = lower[from..].find(&q) {
        let s = from + pos;
        let e = s + q.len();
        out.push((byte_map[s] as usize, byte_map[e] as usize));
        from = e.max(s + 1);
    }
    out
}

/// [`find_matches_case`] plus optional whole-word filtering: with
/// `whole_word`, a match flanked by a word character (Unicode
/// alphanumeric or `_`) on either side is dropped, so `cat` does not
/// match inside `concatenate` / `cat2` / `_cat`.
pub fn find_matches_ex(
    text: &str,
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
) -> Vec<(usize, usize)> {
    let matches = find_matches_case(text, query, case_sensitive);
    if !whole_word {
        return matches;
    }
    fn is_word(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }
    matches
        .into_iter()
        .filter(|&(s, e)| {
            let before_ok = text[..s].chars().next_back().is_none_or(|c| !is_word(c));
            let after_ok = text[e..].chars().next().is_none_or(|c| !is_word(c));
            before_ok && after_ok
        })
        .collect()
}


/// Build the find/replace regex (Typora `(.*)` toggle):
/// case-insensitive unless `case_sensitive`, whole-word
/// wraps the pattern in `\b(?:…)\b`. Err on invalid syntax.
pub fn build_search_regex(
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
) -> Result<fancy_regex::Regex, ()> {
    let pattern = if whole_word {
        format!(r"\b(?:{query})\b")
    } else {
        query.to_string()
    };
    fancy_regex::RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .multi_line(true)
        .build()
        .map_err(|_| ())
}

/// Regex matches of `query` in `text` (byte ranges,
/// non-overlapping, zero-width matches skipped). Err on
/// invalid syntax so the find bar can flag it.
pub fn find_matches_regex(
    text: &str,
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
) -> Result<Vec<(usize, usize)>, ()> {
    if query.is_empty() || text.is_empty() {
        return Ok(Vec::new());
    }
    let re = build_search_regex(query, case_sensitive, whole_word)?;
    let mut out = Vec::new();
    for m in re.find_iter(text) {
        let m = m.map_err(|_| ())?;
        if m.start() < m.end() {
            out.push((m.start(), m.end()));
        }
    }
    Ok(out)
}

/// Expand a regex replacement with Typora/JavaScript
/// substitution semantics (F-31): `$$` is a literal `$`,
/// `$&` the whole match, `` $` `` / `$'` the text before /
/// after the match, `$1`…`$99` capture groups (the two-digit
/// form only when that group exists, so `c$1g` is group 1
/// followed by `g` — fancy-regex's own expansion reads `$1g`
/// as a capture *name* and silently drops it), and
/// `$<name>` named groups. A `$` that starts no valid
/// substitution stays literal, as in JS.
pub fn expand_regex_replacement(
    replacement: &str,
    caps: &fancy_regex::Captures<'_>,
    text: &str,
    match_range: std::ops::Range<usize>,
    capture_names: &[Option<&str>],
) -> String {
    let mut out = String::with_capacity(replacement.len());
    let bytes = replacement.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'$' || i + 1 >= bytes.len() {
            // Copy one whole char (replacement may be UTF-8).
            let ch_len = replacement[i..].chars().next().unwrap().len_utf8();
            out.push_str(&replacement[i..i + ch_len]);
            i += ch_len;
            continue;
        }
        let next = bytes[i + 1];
        match next {
            b'$' => {
                out.push('$');
                i += 2;
            }
            b'&' => {
                out.push_str(&text[match_range.clone()]);
                i += 2;
            }
            b'`' => {
                out.push_str(&text[..match_range.start]);
                i += 2;
            }
            b'\'' => {
                out.push_str(&text[match_range.end..]);
                i += 2;
            }
            b'<' => {
                let named: Vec<&str> =
                    capture_names.iter().filter_map(|n| *n).collect();
                match replacement[i + 2..].find('>') {
                    Some(rel) if !named.is_empty() => {
                        let name = &replacement[i + 2..i + 2 + rel];
                        if named.contains(&name) {
                            if let Some(m) = caps.name(name) {
                                out.push_str(m.as_str());
                            }
                            i += 2 + rel + 1;
                        } else {
                            out.push('$');
                            i += 1;
                        }
                    }
                    _ => {
                        out.push('$');
                        i += 1;
                    }
                }
            }
            b'0'..=b'9' => {
                let d1 = (next - b'0') as usize;
                let two = if i + 2 < bytes.len() && bytes[i + 2].is_ascii_digit() {
                    Some(d1 * 10 + (bytes[i + 2] - b'0') as usize)
                } else {
                    None
                };
                // JS: prefer the two-digit group when it
                // exists, else the one-digit group (the second
                // digit stays literal), else literal `$n`.
                let (group, consumed) = match two {
                    Some(nn) if nn >= 1 && nn < caps.len() => (Some(nn), 3),
                    _ if d1 >= 1 && d1 < caps.len() => (Some(d1), 2),
                    _ => (None, 0),
                };
                match group {
                    Some(g) => {
                        if let Some(m) = caps.get(g) {
                            out.push_str(m.as_str());
                        }
                        i += consumed;
                    }
                    None => {
                        out.push('$');
                        i += 1;
                    }
                }
            }
            _ => {
                out.push('$');
                i += 1;
            }
        }
    }
    out
}

/// Replace every (non-zero-width) regex match in `text`,
/// expanding `replacement` per match with
/// [`expand_regex_replacement`]. Zero-width matches are
/// skipped, matching the find bar's match list (F-31).
pub fn regex_replace_all(
    re: &fancy_regex::Regex,
    text: &str,
    replacement: &str,
) -> Result<String, ()> {
    let names: Vec<Option<&str>> = re.capture_names().collect();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for caps in re.captures_iter(text) {
        let caps = caps.map_err(|_| ())?;
        let Some(m) = caps.get(0) else { continue };
        if m.start() >= m.end() || m.start() < cursor {
            continue;
        }
        out.push_str(&text[cursor..m.start()]);
        out.push_str(&expand_regex_replacement(
            replacement,
            &caps,
            text,
            m.start()..m.end(),
            &names,
        ));
        cursor = m.end();
    }
    out.push_str(&text[cursor..]);
    Ok(out)
}

/// Expand `replacement` for the single match at `range` in
/// `text` (replace-current), with full-text context for
/// `` $` `` / `$'` and lookaround (F-31).
pub fn regex_expand_at(
    re: &fancy_regex::Regex,
    text: &str,
    range: std::ops::Range<usize>,
    replacement: &str,
) -> Option<String> {
    let names: Vec<Option<&str>> = re.capture_names().collect();
    for caps in re.captures_iter(text) {
        let caps = caps.ok()?;
        let m = caps.get(0)?;
        if m.start() == range.start && m.end() == range.end {
            return Some(expand_regex_replacement(
                replacement, &caps, text, range, &names,
            ));
        }
        if m.start() > range.start {
            break;
        }
    }
    None
}

/// Convert a char-index range to a byte range in `text`.
/// Single pass with early exit (v15): the old form scanned the
/// whole text twice (`char_indices` plus a `chars().count()`)
/// even for a cursor at the start — this runs per frame in
/// Source mode, where the text can be megabytes. Out-of-range
/// indices clamp to the end, as before.
pub fn char_range_to_byte_range(text: &str, start_char: usize, end_char: usize) -> (usize, usize) {
    let (lo, hi) = (start_char.min(end_char), start_char.max(end_char));
    let mut s = text.len();
    let mut e = text.len();
    for (ci, (bi, _)) in text.char_indices().enumerate() {
        if ci == lo {
            s = bi;
        }
        if ci == hi {
            e = bi;
            break;
        }
        if ci > hi {
            break;
        }
    }
    if lo == hi {
        e = s;
    }
    (s.min(e), e)
}

fn is_table_sep(line: &str) -> bool {
    let t = line.trim().trim_matches('|');
    !t.is_empty()
        && t.split('|').all(|cell| {
            let c = cell.trim();
            !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':')
        })
}

fn table_cells(line: &str) -> Vec<String> {
    line.trim()
        .trim_start_matches('|')
        .trim_end_matches('|')
        .split('|')
        .map(|c| c.trim().to_string())
        .collect()
}

fn join_table_rows(rows: &[Vec<String>], aligns: &[String]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let cells: Vec<String> = row.iter().map(|c| format!(" {} ", c.trim())).collect();
        lines.push(format!("|{}|", cells.join("|")));
        if i == 0 {
            let seps: Vec<String> = (0..row.len())
                .map(|k| match aligns.get(k) {
                    // The raw separator token is preserved verbatim,
                    // so an explicit-left `:---` stays `:---`
                    // instead of being normalised to `---`.
                    Some(sep) => format!(" {} ", sep),
                    None => " --- ".to_string(),
                })
                .collect();
            lines.push(format!("|{}|", seps.join("|")));
        }
    }
    lines.join("\n")
}

fn split_source_table(source: &str) -> (Vec<Vec<String>>, Vec<String>, Vec<String>) {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut aligns: Vec<String> = Vec::new();
    let mut other: Vec<String> = Vec::new();
    for line in source.lines() {
        if line.trim_start().starts_with('|') {
            if is_table_sep(line) {
                aligns = table_cells(line)
                    .iter()
                    .map(|c| c.trim().to_string())
                    .collect();
            } else {
                rows.push(table_cells(line));
            }
        } else {
            other.push(line.to_string());
        }
    }
    (rows, aligns, other)
}

/// Table source edits. Each returns the new table source (or the input
/// unchanged when the operation does not apply).
#[allow(dead_code)] // table ops kept for tests/menu parity
pub fn table_add_row(source: &str) -> String {
    let (mut rows, aligns, _) = split_source_table(source);
    if rows.is_empty() {
        return source.to_string();
    }
    let ncols = rows[0].len();
    rows.push(vec![String::new(); ncols]);
    join_table_rows(&rows, &aligns)
}

#[allow(dead_code)] // table ops kept for tests/menu parity
pub fn table_del_row(source: &str) -> String {
    let (mut rows, aligns, _) = split_source_table(source);
    if rows.len() <= 2 {
        return source.to_string();
    }
    rows.pop();
    join_table_rows(&rows, &aligns)
}

#[allow(dead_code)] // table ops kept for tests/menu parity
pub fn table_add_col(source: &str) -> String {
    let (mut rows, aligns, _) = split_source_table(source);
    if rows.is_empty() {
        return source.to_string();
    }
    for row in rows.iter_mut() {
        row.push(String::new());
    }
    let mut aligns = aligns;
    aligns.push("---".to_string());
    join_table_rows(&rows, &aligns)
}

#[allow(dead_code)] // table ops kept for tests/menu parity
pub fn table_del_col(source: &str) -> String {
    let (mut rows, aligns, _) = split_source_table(source);
    if rows.is_empty() || rows[0].len() <= 1 {
        return source.to_string();
    }
    for row in rows.iter_mut() {
        row.pop();
    }
    let mut aligns = aligns;
    aligns.pop();
    join_table_rows(&rows, &aligns)
}

/// Byte offset in a table block's source for a click on the rendered
/// cell at (`row`, `col`), where row 0 is the header and rows 1.. are
/// body rows (the separator line is not a rendered row). `x_frac` is
/// where across the rendered column the click landed (0..=1); it maps
/// proportionally into the cell's trimmed source text, so clicking a
/// cell puts the editor cursor inside that cell — never at the end of
/// the block, where typing would append after the last row and
/// corrupt the table. Returns None when the row/column does not exist
/// in the source. Escaped pipes (`\|`) do not split cells; a leading
/// or trailing pipe is optional.
pub fn table_cell_source_offset(
    source: &str,
    row: usize,
    col: usize,
    x_frac: f32,
) -> Option<usize> {
    let mut data_row = 0usize;
    let mut line_start = 0usize;
    for line in source.split('\n') {
        let this_start = line_start;
        line_start += line.len() + 1;
        if !line.contains('|') || is_table_sep(line) {
            continue;
        }
        if data_row != row {
            data_row += 1;
            continue;
        }
        // Segment ranges between unescaped pipes, in line coordinates.
        let bytes = line.as_bytes();
        let mut segments: Vec<(usize, usize)> = Vec::new();
        let mut seg_start = 0usize;
        for (i, &b) in bytes.iter().enumerate() {
            if b != b'|' {
                continue;
            }
            let mut backslashes = 0usize;
            let mut j = i;
            while j > 0 && bytes[j - 1] == b'\\' {
                backslashes += 1;
                j -= 1;
            }
            if backslashes % 2 == 1 {
                continue; // \| is cell content, not a delimiter
            }
            segments.push((seg_start, i));
            seg_start = i + 1;
        }
        segments.push((seg_start, line.len()));
        // Drop the empty edge segment outside a leading/trailing pipe.
        if segments.len() > 1 && line.trim_start().starts_with('|') {
            segments.remove(0);
        }
        let trimmed_end = line.trim_end();
        let ends_with_pipe = trimmed_end.ends_with('|') && {
            let before = &trimmed_end[..trimmed_end.len() - 1];
            before.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 0
        };
        if segments.len() > 1 && ends_with_pipe {
            segments.pop();
        }
        let &(seg_s, seg_e) = segments.get(col)?;
        let seg = &line[seg_s..seg_e];
        let lead = seg.len() - seg.trim_start().len();
        let content = seg.trim();
        if content.is_empty() {
            // Empty cell: cursor where the content would go (just
            // before the closing pipe for an all-space segment).
            return Some(this_start + seg_s + lead);
        }
        let content_start = this_start + seg_s + lead;
        let nchars = content.chars().count();
        let at = ((x_frac.clamp(0.0, 1.0) * nchars as f32).round() as usize).min(nchars);
        let within = content
            .char_indices()
            .nth(at)
            .map(|(b, _)| b)
            .unwrap_or(content.len());
        return Some(content_start + within);
    }
    None
}

/// Set one column's alignment token (`:---`, `---:`, `:---:` or
/// `---`). The separator row is rewritten through the same
/// split/join path as the other table edits; other columns keep
/// their raw tokens. Returns the input unchanged when the column
/// does not exist.
///
/// The written token is Typora's three-character form (dyn21 B,
/// R32: the toolbar right-align rewrite landed `--:` where
/// OpenMD wrote `---:`, one byte longer): the colon replaces a
/// dash instead of extending the token, so `:---` / `:---:` /
/// `---:` are stored as `:--` / `:-:` / `--:`.
pub fn table_set_col_align(source: &str, col: usize, token: &str) -> String {
    let (rows, mut aligns, _) = split_source_table(source);
    let ncols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if col >= ncols || rows.is_empty() {
        return source.to_string();
    }
    aligns.resize(ncols, "---".to_string());
    aligns[col] = match token {
        ":---" => ":--".to_string(),
        ":---:" => ":-:".to_string(),
        "---:" => "--:".to_string(),
        other => other.to_string(),
    };
    join_table_rows(&rows, &aligns)
}

/// Pad a ragged data row (row 0 = header, separator not counted)
/// with empty cells up to `ncols`, surgically: only that line
/// changes, the rest of the table source is byte-identical.
/// Returns the new source and the byte offset inside the first
/// padded cell (where the editor cursor should land), or None
/// when the row already has `ncols` cells / does not exist.
pub fn table_pad_ragged_row(
    source: &str,
    row: usize,
    ncols: usize,
) -> Option<(String, usize)> {
    let mut data_row = 0usize;
    let mut line_start = 0usize;
    for line in source.split('\n') {
        let this_start = line_start;
        line_start += line.len() + 1;
        if !line.contains('|') || is_table_sep(line) {
            continue;
        }
        if data_row != row {
            data_row += 1;
            continue;
        }
        // Count existing cells the same way the click offset does.
        let cells = table_cells(line).len();
        if cells >= ncols {
            return None;
        }
        let trimmed = line.trim_end();
        let trailing_ws = line.len() - trimmed.len();
        let has_trailing_pipe = trimmed.ends_with('|')
            && trimmed[..trimmed.len() - 1]
                .bytes()
                .rev()
                .take_while(|&b| b == b'\\')
                .count()
                % 2
                == 0;
        let insert_at = this_start + trimmed.len() - trailing_ws.min(0);
        let mut addition = String::new();
        if !has_trailing_pipe {
            addition.push_str(" |");
        }
        let first_cell_offset = insert_at + addition.len() + 1;
        for _ in cells..ncols {
            addition.push_str("  |");
        }
        let mut out = String::with_capacity(source.len() + addition.len());
        out.push_str(&source[..insert_at]);
        out.push_str(&addition);
        out.push_str(&source[insert_at..]);
        return Some((out, first_cell_offset));
    }
    None
}

/// Rewrite the fence language of the code block spanning
/// `start..end` in the full document text, preserving container
/// prefixes (`> `, list indent). Returns the byte range of the
/// fence line and its replacement, or None when no fence line is
/// found in the range (indented/HTML code). This is what makes
/// the language label work for code nested in lists/quotes,
/// where the top-level block is the container, not the code.
pub fn rewrite_fence_lang_at(
    text: &str,
    start: usize,
    end: usize,
    lang: &str,
) -> Option<(std::ops::Range<usize>, String)> {
    let end = end.min(text.len());
    let mut line_start = text[..start.min(text.len())]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    loop {
        if line_start >= end {
            return None;
        }
        let line_end = text[line_start..]
            .find('\n')
            .map(|i| line_start + i)
            .unwrap_or(text.len());
        let line = &text[line_start..line_end];
        // Strip container prefixes: indent and quote markers.
        let mut rest = line;
        loop {
            let trimmed = rest.trim_start_matches(' ');
            if let Some(r) = trimmed.strip_prefix('>') {
                rest = r.strip_prefix(' ').unwrap_or(r);
            } else {
                rest = trimmed;
                break;
            }
        }
        let fence_char = rest.chars().next();
        if matches!(fence_char, Some('`') | Some('~')) {
            let fc = fence_char.unwrap();
            let fence_len = rest.chars().take_while(|&c| c == fc).count();
            if fence_len >= 3 {
                let prefix = &line[..line.len() - rest.len()];
                let fence: String = std::iter::repeat_n(fc, fence_len).collect();
                let new_line = if lang.is_empty() || lang == "text" {
                    format!("{prefix}{fence}")
                } else {
                    format!("{prefix}{fence}{lang}")
                };
                return Some((line_start..line_end, new_line));
            }
        }
        if line_end >= end {
            return None;
        }
        line_start = line_end + 1;
    }
}

/// Indexed table edits (row indices are BODY rows: 0 = first row under
/// the header; column indices are 0-based). Each returns the new table
/// source, or the input unchanged when the operation does not apply.

/// Insert an empty body row at body index `at` (0 = first body row;
/// `at >= body rows` appends).
pub fn table_insert_row_at(source: &str, at: usize) -> String {
    let (mut rows, aligns, _) = split_source_table(source);
    if rows.is_empty() {
        return source.to_string();
    }
    let ncols = rows[0].len();
    // Body rows live at rows[1..]; inserting at body index `at` means
    // rows index `at + 1` (`at == nbody` appends).
    let at = at.min(rows.len().saturating_sub(1));
    rows.insert(at + 1, vec![String::new(); ncols]);
    join_table_rows(&rows, &aligns)
}

/// Delete the body row at index `at`. Keeps the header and at least
/// one body row.
pub fn table_delete_row_at(source: &str, at: usize) -> String {
    let (mut rows, aligns, _) = split_source_table(source);
    if rows.len() <= 2 || at + 1 >= rows.len() {
        return source.to_string();
    }
    rows.remove(at + 1);
    join_table_rows(&rows, &aligns)
}

/// Move the body row at `from` so it ends up at final index `to`.
pub fn table_move_row(source: &str, from: usize, to: usize) -> String {
    let (mut rows, aligns, _) = split_source_table(source);
    let nbody = rows.len().saturating_sub(1);
    if from >= nbody || to >= nbody || from == to {
        return source.to_string();
    }
    let row = rows.remove(from + 1);
    rows.insert(to + 1, row);
    join_table_rows(&rows, &aligns)
}

/// Move the body row at `from` to final all-rows index
/// `to` (dyn25-c row drag: `to == 0` makes it the
/// header, the old header becoming the first body row,
/// as Typora's row drag released over the header does).
pub fn table_move_row_to(source: &str, from: usize, to: usize) -> String {
    let (mut rows, aligns, _) = split_source_table(source);
    let n = rows.len();
    if from + 1 >= n || to >= n || to == from + 1 {
        return source.to_string();
    }
    let row = rows.remove(from + 1);
    rows.insert(to, row);
    join_table_rows(&rows, &aligns)
}

/// Insert an empty column at index `at` (`at >= columns` appends).
pub fn table_insert_col_at(source: &str, at: usize) -> String {
    let (mut rows, mut aligns, _) = split_source_table(source);
    if rows.is_empty() {
        return source.to_string();
    }
    let at = at.min(rows[0].len());
    for row in rows.iter_mut() {
        row.insert(at, String::new());
    }
    aligns.insert(at.min(aligns.len()), "---".to_string());
    join_table_rows(&rows, &aligns)
}

/// Delete the column at index `at`. Keeps at least one column.
pub fn table_delete_col_at(source: &str, at: usize) -> String {
    let (mut rows, mut aligns, _) = split_source_table(source);
    if rows.is_empty() || rows[0].len() <= 1 || at >= rows[0].len() {
        return source.to_string();
    }
    for row in rows.iter_mut() {
        row.remove(at);
    }
    if at < aligns.len() {
        aligns.remove(at);
    }
    join_table_rows(&rows, &aligns)
}

/// Move the column at `from` so it ends up at final index `to`
/// (alignments move with it).
pub fn table_move_col(source: &str, from: usize, to: usize) -> String {
    let (mut rows, mut aligns, _) = split_source_table(source);
    let ncols = rows.first().map(|r| r.len()).unwrap_or(0);
    if from >= ncols || to >= ncols || from == to {
        return source.to_string();
    }
    for row in rows.iter_mut() {
        let cell = row.remove(from);
        row.insert(to, cell);
    }
    if from < aligns.len() {
        let a = aligns.remove(from);
        aligns.insert(to.min(aligns.len()), a);
    }
    join_table_rows(&rows, &aligns)
}

/// Put pasted Markdown on its own lines when it has block structure
/// (multi-line, or starts with a block marker): a heading pasted
/// mid-paragraph would otherwise land mid-line and not be a heading.
/// Inline content (a bold word, a link) is returned unchanged.
/// `buf` is the text being pasted into, `pos` the byte cursor.
pub fn wrap_paste_for_block(buf: &str, pos: usize, md: &str) -> String {
    let blockish = md.contains('\n')
        || md.starts_with('#')
        || md.starts_with("- ")
        || md.starts_with("> ")
        || md.starts_with("```")
        || md.starts_with('|')
        || (md
            .chars()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false)
            && md.contains(". "));
    if !blockish {
        return md.to_string();
    }
    let before = &buf[..pos.min(buf.len())];
    let after = &buf[pos.min(buf.len())..];
    let mut s = String::new();
    if !before.is_empty() && !before.ends_with("\n\n") {
        if before.ends_with('\n') {
            s.push('\n');
        } else {
            s.push_str("\n\n");
        }
    }
    s.push_str(md);
    if !after.is_empty() && !after.starts_with('\n') {
        s.push('\n');
    }
    s
}

    #[test]
    fn find_matches_is_case_insensitive() {
        let m = find_matches_case("Hello hello HELLO", "hello", false);
        assert_eq!(m.len(), 3);
        assert_eq!(m[0], (0, 5));
    }

    #[test]
    fn find_matches_case_sensitive() {
        let m = find_matches_case("Hello hello HELLO", "hello", true);
        assert_eq!(m, vec![(6, 11)]);
        let m = find_matches_case("Hello hello HELLO", "Hello", true);
        assert_eq!(m, vec![(0, 5)]);
        // Folding that changes byte length keeps original offsets:
        // 'İ' (2 bytes) folds to 'i̇' (3 bytes).
        let m = find_matches_case("aİb İ", "i̇", false);
        assert_eq!(m, vec![(1, 3), (5, 7)]);
    }

    #[test]
    fn table_edits_roundtrip() {
        let src = "| A | B |\n| --- | --- |\n| 1 | 2 |";
        let added = table_add_row(src);
        assert_eq!(added.lines().count(), 4);
        let col = table_add_col(src);
        assert!(col.lines().next().unwrap().matches('|').count() == 4);
        let del = table_del_row(&added);
        assert_eq!(del.lines().count(), 3);
        assert_eq!(table_del_col(&col).lines().count(), 3);
    }

/// Length of the common byte prefix of `a` and `b`. Chunked
/// slice compares (memcmp) instead of a byte iterator: this runs
/// over multi-MB buffers on every Source-mode keystroke.
pub fn common_prefix_len(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut i = 0;
    while i + 32 <= n && a[i..i + 32] == b[i..i + 32] {
        i += 32;
    }
    while i < n && a[i] == b[i] {
        i += 1;
    }
    i
}

fn common_suffix_len(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut i = 0;
    while i + 32 <= n && a[a.len() - i - 32..a.len() - i] == b[b.len() - i - 32..b.len() - i] {
        i += 32;
    }
    while i < n && a[a.len() - 1 - i] == b[b.len() - 1 - i] {
        i += 1;
    }
    i
}

/// Is the position `byte_pos` inside a fenced code block
/// (``` or ~~~) in `text`? Used to disable auto-pair / smart
/// punctuation while editing code in the source editor, where
/// there is no block model to consult. The fence line itself
/// counts as inside (typing the info string should not pair).
pub fn in_fenced_code(text: &str, byte_pos: usize) -> bool {
    let mut fence: Option<(u8, usize)> = None;
    let mut offset = 0usize;
    // Line scan via memchr-backed find: only fence-candidate
    // lines need any real work, the rest is skipped by length.
    while offset < text.len() {
        let line_end = match text[offset..].find('\n') {
            Some(i) => offset + i + 1,
            None => text.len(),
        };
        let content = text[offset..line_end].trim_end_matches(['\n', '\r']);
        let trimmed = content.trim_start_matches(' ');
        let indent = content.len() - trimmed.len();
        let is_fence_line = indent <= 3
            && (trimmed.starts_with("```") || trimmed.starts_with("~~~"));
        if byte_pos < line_end || (byte_pos == line_end && line_end == text.len()) {
            // Cursor on this line: inside if a fence is open, or
            // this line opens/closes one.
            return fence.is_some() || is_fence_line;
        }
        if is_fence_line {
            let ch = trimmed.as_bytes()[0];
            let run = trimmed.bytes().take_while(|&b| b == ch).count();
            match fence {
                None => fence = Some((ch, run)),
                Some((fch, flen)) if fch == ch && run >= flen => fence = None,
                _ => {}
            }
        }
        offset = line_end;
    }
    fence.is_some()
}

/// Tab / Shift+Tab inside a fenced code block's edit buffer
/// (F-38). Returns `(new_buf, sel_start, sel_end)`, or `None`
/// when there is nothing to indent (no content lines).
///
/// * No selection, Tab: insert `width` spaces at the cursor
///   (Typora code indent). On a fence line — where Typora
///   shows no editable fence at all — indent the nearest
///   content line instead and land after its indent.
/// * Selection, Tab: indent every selected *content* line;
///   the fence lines are never indented (select-all + Tab
///   used to push the fences in too, breaking the block).
/// * Shift+Tab: dedent the selected content lines (or the
///   cursor's content line) by up to `width` spaces.
pub fn code_tab_edit(
    buf: &str,
    s: usize,
    e: usize,
    width: usize,
    shift: bool,
) -> Option<(String, usize, usize)> {
    let width = width.max(1);
    let (s, e) = (s.min(buf.len()), e.min(buf.len()));
    let (s, e) = (s.min(e), s.max(e));
    // Line starts and whether each line is a fence line.
    let mut lines: Vec<(usize, bool)> = Vec::new(); // (start, is_fence)
    let mut offset = 0usize;
    loop {
        let line_end = buf[offset..]
            .find('\n')
            .map(|i| offset + i)
            .unwrap_or(buf.len());
        let content = &buf[offset..line_end];
        let trimmed = content.trim_start_matches(' ');
        let is_fence = content.len() - trimmed.len() <= 3
            && (trimmed.starts_with("```") || trimmed.starts_with("~~~"));
        lines.push((offset, is_fence));
        if line_end >= buf.len() {
            break;
        }
        offset = line_end + 1;
        if offset > buf.len() {
            break;
        }
        if offset == buf.len() {
            lines.push((offset, false));
            break;
        }
    }
    // Content lines: between the opening and closing fences
    // when both are present; a lone opening fence still
    // protects its own line.
    let first_fence = lines.first().is_some_and(|&(_, f)| f);
    let last_fence = lines.len() > 1 && lines.last().is_some_and(|&(_, f)| f);
    let lo = usize::from(first_fence);
    let hi = lines.len() - usize::from(last_fence);
    let content: Vec<usize> = lines[lo..hi.max(lo)]
        .iter()
        .map(|&(start, _)| start)
        .collect();
    if content.is_empty() {
        return None;
    }
    let line_start_of = |pos: usize| -> usize {
        buf[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0)
    };
    if !shift && s == e {
        let ls = line_start_of(s);
        if content.contains(&ls) {
            let mut out = buf.to_string();
            out.insert_str(s, &" ".repeat(width));
            return Some((out, s + width, s + width));
        }
        // Cursor on a fence line: indent the nearest content
        // line (first for the opener, last for the closer).
        let target = if ls == 0 { content[0] } else { *content.last().unwrap() };
        let mut out = buf.to_string();
        out.insert_str(target, &" ".repeat(width));
        return Some((out, target + width, target + width));
    }
    // Selected (or cursor) content lines.
    let first_ls = line_start_of(s);
    let mut starts: Vec<usize> = content
        .iter()
        .copied()
        .filter(|&ls| {
            if s == e {
                ls == first_ls
            } else {
                ls >= first_ls && ls < e
            }
        })
        .collect();
    if starts.is_empty() {
        // Selection covers only fence line(s): indent the
        // nearest content line rather than the fence.
        starts.push(if first_ls == 0 {
            content[0]
        } else {
            *content.last().unwrap()
        });
    }
    // Per-line deltas first, so selection mapping can tell a
    // selection starting on the fence (before the first
    // indented line: unmoved) from one inside the content.
    let deltas: Vec<(usize, isize)> = starts
        .iter()
        .map(|&ls| {
            if shift {
                let strip = buf[ls..]
                    .bytes()
                    .take_while(|b| *b == b' ')
                    .count()
                    .min(width);
                (ls, -(strip as isize))
            } else {
                (ls, width as isize)
            }
        })
        .collect();
    let mut out = buf.to_string();
    for &(ls, delta) in deltas.iter().rev() {
        if delta > 0 {
            out.insert_str(ls, &" ".repeat(delta as usize));
        } else if delta < 0 {
            out.replace_range(ls..ls + (-delta) as usize, "");
        }
    }
    let map_pos = |pos: usize| -> usize {
        let mut mapped = pos as isize;
        for &(ls, delta) in &deltas {
            if ls < pos {
                mapped += delta;
                // Dedent: a position inside the stripped
                // indent clamps to the (shifted) line start.
                if delta < 0 && pos < ls + (-delta) as usize {
                    mapped = mapped.max(ls as isize + deltas
                        .iter()
                        .filter(|&&(l2, _)| l2 < ls)
                        .map(|&(_, d)| d)
                        .sum::<isize>());
                }
            }
        }
        mapped.max(0) as usize
    };
    let ns = map_pos(s);
    let ne = map_pos(e).max(ns).min(out.len());
    Some((out, ns, ne))
}

/// Move a byte position by `delta` source lines, keeping the
/// character column (clamped to the target line's length).
/// PageUp/PageDown in the source editor and inside one huge
/// Preview block (F-32).
pub fn move_by_lines(text: &str, pos: usize, delta: isize) -> usize {
    let mut pos = pos.min(text.len());
    while pos > 0 && !text.is_char_boundary(pos) {
        pos -= 1;
    }
    let line_start = text[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let col = text[line_start..pos].chars().count();
    let mut start = line_start;
    if delta > 0 {
        for _ in 0..delta {
            match text[start..].find('\n') {
                Some(i) => start += i + 1,
                None => break,
            }
        }
    } else {
        for _ in 0..(-delta) {
            if start == 0 {
                break;
            }
            start = text[..start - 1].rfind('\n').map(|i| i + 1).unwrap_or(0);
        }
    }
    let line_end = text[start..]
        .find('\n')
        .map(|i| start + i)
        .unwrap_or(text.len());
    let mut at = start;
    for (n, (b, _)) in text[start..line_end].char_indices().enumerate() {
        if n == col {
            at = start + b;
            return at;
        }
        at = start + b;
    }
    // Column past the line end (or empty line): land at end.
    if text[start..line_end].chars().count() > col {
        at
    } else {
        line_end
    }
}

/// Enter at the end of (or inside) a list item / quote line:
/// continue the marker on the new line (Typora behaviour).
/// `before` is the buffer up to the insertion point (the newline
/// itself excluded), `after` the rest. Returns the rewritten
/// buffer and cursor char index, or `None` for a plain newline.
///
/// * `- item` / `* item` / `+ item` -> next line `- ` (task items
///   get a fresh `- [ ] `), ordered items increment (`3.` -> `4.`,
///   delimiter preserved), indentation preserved.
/// * `> text` -> `> `, nested quotes and quote+list keep their
///   full prefix (with the ordered number incremented).
/// * Enter on an *empty* item/quote exits it: the marker is
///   removed instead of endlessly continuing.
fn enter_continuation(before: &str, after: &str, preview: bool) -> Option<(String, usize)> {
    let (delete_before, insert, cursor_from_edit_start) =
        enter_continuation_edit(before, after, preview)?;
    let edit_start = before.len() - delete_before;
    let text = format!("{}{}{}", &before[..edit_start], insert, after);
    let cursor = before[..edit_start].chars().count()
        + insert[..cursor_from_edit_start].chars().count();
    Some((text, cursor))
}

/// [`enter_continuation`] as a local edit instead of a rewritten
/// buffer: `(bytes to delete before the cursor, text to insert,
/// cursor byte offset within the inserted text)`. The
/// virtualized Source editor applies this in place; rebuilding
/// the whole document string per Enter is exactly what it
/// exists to avoid.
pub fn enter_continuation_edit(
    before: &str,
    after: &str,
    preview: bool,
) -> Option<(usize, String, usize)> {
    let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line = &before[line_start..];
    // Split the line into container prefix (quote markers, indent)
    // and the innermost content. Indent may be spaces or tabs;
    // `>text` (no space) is still a quote.
    let mut rest = line;
    let mut prefix = String::new();
    let indent_width: usize;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t']);
        let indent = &rest[..rest.len() - trimmed.len()];
        if let Some(q) = trimmed.strip_prefix('>') {
            prefix.push_str(indent);
            prefix.push_str("> ");
            rest = q.strip_prefix(' ').unwrap_or(q);
        } else {
            indent_width = indent.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum();
            prefix.push_str(indent);
            rest = trimmed;
            break;
        }
    }
    // Innermost list marker, if any.
    let (marker, content) = match list_marker_len(rest) {
        Some(n) => (Some(&rest[..n]), &rest[n..]),
        None => (None, rest),
    };
    let has_quote = prefix.contains('>');
    if marker.is_none() && !has_quote {
        return None;
    }
    // Indented code (4+ columns, no ancestor list item above with a
    // smaller indent) must stay literal: `    - x` at top level is
    // code, while the same line nested under `- a` is a list item.
    if marker.is_some() && !has_quote && indent_width >= 4 {
        let mut ancestor = false;
        for prev in before[..line_start].lines().rev() {
            let t = prev.trim_start_matches([' ', '\t']);
            if t.is_empty() {
                continue;
            }
            if t.starts_with('#') || t.starts_with("```") || t.starts_with("~~~") {
                break;
            }
            let w: usize = prev[..prev.len() - t.len()]
                .chars()
                .map(|c| if c == '\t' { 4 } else { 1 })
                .sum();
            if list_marker_len(t).is_some() && w < indent_width {
                ancestor = true;
                break;
            }
            if w < indent_width && !t.starts_with('>') {
                // A shallower non-list line ends any enclosing list.
                break;
            }
        }
        if !ancestor {
            return None;
        }
    }
    // Empty item/quote at end of its line exits one level, even in
    // the middle of the document (following lines are preserved).
    // The indent (and any quote container) is kept, so a nested
    // empty item outdents to its parent level instead of column 0.
    let after_line = after.split('\n').next().unwrap_or("");
    if content.trim().is_empty() && after_line.trim().is_empty() {
        let head = &before[..line_start];
        let keep = if marker.is_some() {
            prefix.clone()
        } else {
            // Pure quote: drop the innermost `> ` only.
            prefix
                .strip_suffix("> ")
                .map(|p| p.to_string())
                .unwrap_or_default()
        };
        // Replace the whole line-so-far with the kept prefix
        // (quote markers normalize to `> `, so the kept text
        // is not always a prefix of the typed line: `>>`
        // exits to `> `).
        // Exiting to column 0 after a list/quote needs a blank
        // line before whatever is typed next, or the new
        // paragraph is a lazy continuation of the last item
        // (`- a\npara` is still the item). Nested exits keep
        // their indent/quote container and stay inside.
        let keep = if preview
            && keep.is_empty()
            && !head.is_empty()
            && !head.ends_with("\n\n")
            && !after.starts_with('\n')
        {
            "\n".to_string()
        } else {
            keep
        };
        let cursor = keep.len();
        return Some((before.len() - line_start, keep, cursor));
    }
    let next_marker = match marker {
        Some(m) => {
            let bytes = m.as_bytes();
            if matches!(bytes[0], b'-' | b'*' | b'+') {
                if m.ends_with("[] ") {
                    // Typora's compact task form stays compact.
                    format!("{} [] ", bytes[0] as char)
                } else if m.len() > 2 {
                    // Task item: fresh unchecked box.
                    format!("{} [ ] ", bytes[0] as char)
                } else {
                    m.to_string()
                }
            } else {
                let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
                // Saturating: a huge ordinal must not overflow-panic
                // (debug) or wrap to 0 (release).
                let num: u64 = m[..digits].parse().unwrap_or(u64::MAX);
                let num = num.saturating_add(1);
                let delim = bytes[digits] as char;
                if m.ends_with("[] ") {
                    format!("{}{} [] ", num, delim)
                } else if m.len() > digits + 2 {
                    format!("{}{} [ ] ", num, delim)
                } else {
                    format!("{}{} ", num, delim)
                }
            }
        }
        None => String::new(),
    };
    // Preview Enter inside a pure quote is a paragraph
    // break within the quote (R15 D-201): Typora writes an
    // empty `>` line between the two quote paragraphs
    // (`> QuoteOne\n>\n> X`), where a soft `\n> ` left the
    // new text in the same paragraph. Quote+list items and
    // Source mode keep the plain continuation.
    let inserted = if preview && has_quote && marker.is_none() {
        format!("\n{}\n{prefix}", prefix.trim_end())
    } else {
        format!("\n{prefix}{next_marker}")
    };
    let cursor = inserted.len();
    Some((0, inserted, cursor))
}

/// Enter in the Preview (WYSIWYG) block editor, Typora-style:
/// a heading / hr / `[toc]` line ends the block and starts a
/// new paragraph below; a `| A | B |` line becomes a table
/// (delimiter row + one empty row, cursor in its first cell);
/// a code/math fence opens with its closing fence already in
/// place and the cursor on the empty line between; a plain
/// paragraph line breaks into a new paragraph (`\n\n`, where
/// Shift+Enter keeps the soft break — the caller suppresses
/// this transform then). `before`/`after` split the buffer at
/// the Enter insertion point (newline excluded). Returns the
/// rewritten buffer and cursor char index.
/// A default code-block language safe to write into a fence
/// info string, or `None` when the configured value is
/// malformed (R7 review P1-3): whitespace, backticks,
/// tildes, braces, quotes or any other punctuation would
/// corrupt the fence (` ```rust x `, ` ```ru`st `), so the
/// injection is refused instead of writing a broken info
/// string. Real language names (`rust`, `c++`, `c#`,
/// `objective-c`, `asp.net`, `shell-session`) pass.
pub fn sanitized_code_language(raw: &str) -> Option<&str> {
    let lang = raw.trim();
    (!lang.is_empty()
        && lang.len() <= 32
        && lang
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '#' | '.' | '-' | '_')))
    .then_some(lang)
}

fn enter_preview_transform(
    before: &str,
    after: &str,
    default_code_lang: Option<&str>,
) -> Option<(String, usize)> {
    // Enter inside a link/image destination (the Ctrl+K flow:
    // `[word](https://…|` + Enter) confirms the link: the
    // cursor jumps out of the closing paren and the rest of
    // the line stays in the same paragraph (F-07 — the old
    // form started a new paragraph and dragged ` here` into
    // it, so typing landed as `AFTERhere` below). Only when
    // nothing but whitespace follows the link does Enter
    // also open the new paragraph, like Enter at a line end.
    if let Some(rest) = after.strip_prefix(')') {
        if let Some(open) = before.rfind("](") {
            let dest = &before[open + 2..];
            if !dest.contains([')', '\n'])
                && !dest.trim().is_empty()
            {
                if rest.trim().is_empty() {
                    let text = format!("{before})\n\n{rest}");
                    let cursor = before.chars().count() + 3;
                    return Some((text, cursor));
                }
                // F-07: exit the link with a space on each
                // side of the cursor, so typing continues as
                // `) AFTER here` — not `)AFTER here` (cursor
                // before the existing space) and not
                // `) AFTERhere` (cursor past it). With one
                // existing space, insert a second and land
                // between them; with none, insert both.
                // Punctuation tails stay glued.
                let spaces = rest.bytes().take_while(|b| *b == b' ').count();
                let tail = &rest[spaces..];
                if tail.starts_with(|c: char| c.is_alphanumeric()) {
                    let text = format!("{before})  {tail}");
                    let cursor = before.chars().count() + 2;
                    return Some((text, cursor));
                }
                let text = format!("{before}){rest}");
                let cursor = before.chars().count() + 1;
                return Some((text, cursor));
            }
        }
    }
    let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line = &before[line_start..];
    let trimmed = line.trim();
    let at = before.chars().count();
    let after_line = after.split('\n').next().unwrap_or("");
    // Heading: Enter at the end starts a new paragraph below;
    // Enter in the middle splits into two headings of the same
    // level (Typora, F-29 — the tail used to demote to a plain
    // paragraph). An empty heading converts back to a paragraph.
    let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
    if (1..=6).contains(&hashes)
        && line.trim_start().starts_with('#')
        && (trimmed.len() == hashes || trimmed[hashes..].starts_with(' '))
    {
        if trimmed[hashes..].trim().is_empty() && after_line.trim().is_empty() {
            let text = format!("{}{}", &before[..line_start], after);
            return Some((text, before[..line_start].chars().count()));
        }
        if !after_line.trim().is_empty() {
            if trimmed[hashes..].trim().is_empty() {
                // Enter at the heading's content start: an empty
                // paragraph above, the heading stays intact below.
                let text = format!("{}\n\n{}{}", &before[..line_start], line, after);
                let cursor = before[..line_start].chars().count()
                    + 2
                    + line.chars().count();
                return Some((text, cursor));
            }
            // Mid-heading split: the tail keeps the heading level.
            // A space the split left at the tail's head is the word
            // separator, not content (`# Hello| World`).
            let tail = after.strip_prefix(' ').unwrap_or(after);
            let marker = format!("{} ", "#".repeat(hashes));
            let text = format!("{before}\n\n{marker}{tail}");
            return Some((text, at + 2 + marker.chars().count()));
        }
        return Some((format!("{before}\n\n{after}"), at + 2));
    }
    // Thematic break / [toc]: block ends, new paragraph below.
    let is_hr = trimmed.len() >= 3
        && (trimmed.bytes().all(|b| b == b'-')
            || trimmed.bytes().all(|b| b == b'*')
            || trimmed.bytes().all(|b| b == b'_'));
    if (is_hr || trimmed.eq_ignore_ascii_case("[toc]"))
        && after_line.trim().is_empty()
    {
        return Some((format!("{before}\n\n{after}"), at + 2));
    }
    // Code fence opener with no closing fence below: insert
    // the empty code line and the closing fence, cursor
    // between them (typing the fence by hand afterwards used
    // to leave a stray auto-paired backtick line).
    for fence in ["```", "~~~"] {
        if trimmed.starts_with(fence)
            && !trimmed[fence.len()..].contains(fence.chars().next().unwrap())
            && after_line.trim().is_empty()
            && !after.lines().any(|l| l.trim_start().starts_with(fence))
            && !in_fenced_code(&before[..line_start], line_start)
        {
            let close = &trimmed[..fence.len()];
            // Default code language (R7 review P1-3): Typora's
            // "Inserting a code block via Markdown" option
            // applies here — a bare hand-typed fence completed
            // with Enter gains the configured language. A
            // fence the user already gave a language keeps it.
            if trimmed == fence {
                if let Some(lang) = default_code_lang {
                    let fence_end = line_start + line.find(fence).unwrap_or(0) + fence.len();
                    let head = &before[..fence_end];
                    return Some((
                        format!("{head}{lang}\n\n{close}{after}"),
                        head.chars().count() + lang.chars().count() + 1,
                    ));
                }
            }
            return Some((
                format!("{before}\n\n{close}{after}"),
                at + 1,
            ));
        }
    }
    if trimmed == "$$" && after_line.trim().is_empty() {
        return Some((format!("{before}\n\n$${after}"), at + 1));
    }
    // Table header row: `| A | B |` becomes a table with a
    // delimiter row and one empty row. Outer pipes are
    // required: prose like `a | b` must not turn into a table
    // on Enter.
    if after_line.trim().is_empty()
        && trimmed.starts_with('|')
        && trimmed.ends_with('|')
        && trimmed.matches('|').count() >= 3
        && !trimmed.starts_with('>')
        && list_marker_len(trimmed).is_none()
    {
        let inner = trimmed
            .strip_prefix('|')
            .unwrap_or(trimmed)
            .strip_suffix('|')
            .unwrap_or(trimmed.strip_prefix('|').unwrap_or(trimmed));
        let cells: Vec<&str> = inner.split('|').collect();
        let is_delim = cells.iter().all(|c| {
            let c = c.trim();
            !c.is_empty()
                && c.bytes().all(|b| matches!(b, b'-' | b':' | b' '))
                && c.contains('-')
        });
        let next_is_delim = after
            .lines()
            .next()
            .is_some_and(|l| l.contains("---") && l.contains('|'));
        if cells.len() >= 2
            && cells.iter().all(|c| !c.trim().is_empty())
            && !is_delim
            && !next_is_delim
        {
            let delim = format!("|{}|", vec![" --- "; cells.len()].join("|"));
            let empty = format!("|{}|", vec!["  "; cells.len()].join("|"));
            let text = format!("{before}\n{delim}\n{empty}{after}");
            // Cursor inside the first empty cell, after "| ".
            let cursor = at + 1 + delim.chars().count() + 1 + 2;
            return Some((text, cursor));
        }
        // A lone pipe row that is not a header stays literal.
        if trimmed.starts_with('|') {
            return None;
        }
    }
    // Plain paragraph: Enter starts a new paragraph. Lines
    // that are structure (table row, indented code, HTML,
    // footnote/link definition, setext underline, definition
    // list) and empty lines keep the single newline; list and
    // quote lines never reach here (continuation ran first).
    if trimmed.is_empty()
        || line.starts_with("    ")
        || line.starts_with('\t')
        || trimmed.starts_with('|')
        || trimmed.starts_with('<')
        || trimmed.starts_with("[^")
        || trimmed.starts_with(": ")
        || trimmed.bytes().all(|b| b == b'=')
        || (trimmed.starts_with('[') && trimmed.contains("]:"))
    {
        return None;
    }
    Some((format!("{before}\n\n{after}"), at + 2))
}

/// Smart-punctuation switches, independently gated (F-35):
/// Typora's Smart Quotes and Smart Dashes checkboxes each
/// control only their own conversion (dashes also covers the
/// ellipsis, as in the document-wide conversion). The master
/// "Convert while typing" mode gates both at the call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SmartPunct {
    pub quotes: bool,
    pub dashes: bool,
}

impl SmartPunct {
    pub fn both(on: bool) -> Self {
        Self { quotes: on, dashes: on }
    }
    pub fn any(self) -> bool {
        self.quotes || self.dashes
    }
}

/// Typing transforms for the editors (settings: auto-pair brackets,
/// smart punctuation, tab width). Compares the buffer before/after one
/// edit; when exactly one character was inserted, applies:
///
/// * Tab -> `tab_width` spaces (when `tab_width` is set).
/// * Auto-pair: typing `(`, `[`, `{`, `"`, `'`, `` ` `` inserts the
///   closing partner and leaves the cursor between them; typing a
///   closing bracket over an existing identical one skips over it
///   instead of doubling. `'` after a letter (don't) is not paired.
/// * Smart punctuation: `--` -> en dash, `---` -> em dash,
///   `...` -> ellipsis, straight quotes -> curly quotes (combined
///   with auto-pair when both are on).
///
/// Returns `(new_text, cursor_char_index)`, or `None` when no
/// transform applies (multi-char paste, deletion, replacement...).
#[cfg(test)]
pub fn typing_transform(
    prev: &str,
    new: &str,
    auto_pair: bool,
    smart: bool,
    tab_width: Option<u8>,
) -> Option<(String, usize)> {
    typing_transform_ex(prev, new, auto_pair, smart, tab_width, true, false, None)
}

/// `typing_transform` (test helper) plus Enter continuation of lists/quotes
/// (`continue_lists` is false inside fenced code, where Enter must
/// stay literal even when auto-pair/smart punctuation are off).
/// `preview_breaks` enables the WYSIWYG Enter semantics
/// (paragraph break, heading/table/fence generation); Source
/// mode passes false so Enter stays a literal newline there.
/// `cursor_char` is the editor cursor after the edit: the
/// diff alone cannot tell typing `)` before an auto-paired
/// `)` from typing it after one (both diff to an insertion
/// at the end of the run), so skip-over needs the real
/// insertion point.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub fn typing_transform_ex(
    prev: &str,
    new: &str,
    auto_pair: bool,
    smart: bool,
    tab_width: Option<u8>,
    continue_lists: bool,
    preview_breaks: bool,
    cursor_char: Option<usize>,
) -> Option<(String, usize)> {
    typing_transform_full(
        prev, new, auto_pair, SmartPunct::both(smart), tab_width,
        continue_lists, preview_breaks, cursor_char, false, None,
    )
}

/// `typing_transform_ex` plus Typora's "Match Markdown
/// characters": typing `* _ ~ = $` inserts the closing partner
/// (a second same char builds the double form `**…**` etc.).
#[allow(clippy::too_many_arguments)]
pub fn typing_transform_full(
    prev: &str,
    new: &str,
    auto_pair: bool,
    smart: SmartPunct,
    tab_width: Option<u8>,
    continue_lists: bool,
    preview_breaks: bool,
    cursor_char: Option<usize>,
    match_md: bool,
    default_code_lang: Option<&str>,
) -> Option<(String, usize)> {
    // Find the single inserted character via common byte
    // prefix/suffix. The old form collected Vec<char> of both
    // buffers (and rebuilt before/after Strings) on *every*
    // keystroke — in Source mode on a 5 MB document that is
    // ~20 MB of allocation per key before any transform even
    // applies. A single inserted char grows the byte length by
    // 1..=4; anything else cannot be a typing transform.
    let (pb, nb) = (prev.as_bytes(), new.as_bytes());
    if nb.len() <= pb.len() || nb.len() - pb.len() > 4 {
        return None;
    }
    let ins_len = nb.len() - pb.len();
    // Prefer the cursor-anchored insertion point (see
    // `cursor_char` above); fall back to the diff when the
    // cursor does not describe a pure insertion (programmatic
    // edits, stale cursor).
    let cursor_anchored = cursor_char.and_then(|cc| {
        let end = new
            .char_indices()
            .nth(cc)
            .map(|(b, _)| b)
            .unwrap_or(new.len());
        let start = end.checked_sub(ins_len)?;
        (new.is_char_boundary(start)
            && prev[..start.min(prev.len())] == new[..start]
            && prev[start.min(prev.len())..] == new[end..])
            .then_some(start)
    });
    let p = match cursor_anchored {
        Some(p) => p,
        None => {
            let p = common_prefix_len(pb, nb);
            let suffix = common_suffix_len(&pb[p..], &nb[p..]);
            if pb.len() - p - suffix != 0 {
                return None; // not a pure insertion
            }
            p
        }
    };
    let ins_end = p + ins_len;
    if !new.is_char_boundary(p) || !new.is_char_boundary(ins_end) {
        // The inserted bytes share a prefix/suffix byte with a
        // neighbouring multibyte char; the inserted char is then
        // never one of the ASCII triggers below.
        return None;
    }
    let ins = &new[p..ins_end];
    let mut ins_chars = ins.chars();
    let inserted = ins_chars.next()?;
    if ins_chars.next().is_some() {
        return None;
    }
    let before = &new[..p];
    let after = &new[ins_end..];
    let prev_char = before.chars().next_back();
    let next_char = after.chars().next();
    // Char index of the insertion point, computed only when a
    // transform actually fires (the common keystroke pays no
    // whole-buffer char count).
    let at = || before.chars().count();

    // Tab -> spaces.
    if inserted == '\t' {
        if let Some(w) = tab_width {
            let spaces = " ".repeat(w.max(1) as usize);
            return Some((
                format!("{before}{spaces}{after}"),
                at() + spaces.len(),
            ));
        }
        return None;
    }

    if inserted == '\n' && continue_lists {
        // The common-prefix diff attributes the inserted newline to
        // the end of a run of identical newlines, but the user may
        // have pressed Enter on an empty list item above the blank
        // lines. Try every equivalent insertion point in the run,
        // earliest first, so an empty item mid-document still exits.
        let mut lo = p;
        while lo > 0 && nb[lo - 1] == b'\n' {
            lo -= 1;
        }
        let mut hi = p;
        while hi + 1 < nb.len() && nb[hi + 1] == b'\n' {
            hi += 1;
        }
        for q in lo..=hi {
            let b = &new[..q];
            let a = &new[q + 1..];
            // Earlier equivalent positions are only honoured for the
            // empty-item/quote exit; otherwise Enter on a blank line
            // after a list would be stolen as a list continuation.
            if q != p {
                let last = b.rsplit('\n').next().unwrap_or("");
                let mut t = last.trim_start_matches([' ', '\t']);
                while let Some(qq) = t.strip_prefix('>') {
                    t = qq.strip_prefix(' ').unwrap_or(qq).trim_start_matches([' ', '\t']);
                }
                let empty_item = match list_marker_len(t) {
                    Some(n) => t[n..].trim().is_empty(),
                    None => t.is_empty() && last.contains('>'),
                };
                if !empty_item {
                    continue;
                }
            }
            if let Some(r) = enter_continuation(b, a, preview_breaks) {
                return Some(r);
            }
        }
        if preview_breaks {
            return enter_preview_transform(before, after, default_code_lang);
        }
        return None;
    }

    if smart.dashes {
        // Dashes and ellipsis: the just-typed char completes a run.
        if inserted == '-' && prev_char == Some('-') {
            // "--" -> en dash; a third "-" upgrades it to em dash.
            let stem = &before[..before.len() - 1];
            return Some((format!("{stem}\u{2013}{after}"), at()));
        }
        if inserted == '-' && prev_char == Some('\u{2013}') {
            let stem = &before[..before.len() - '\u{2013}'.len_utf8()];
            return Some((format!("{stem}\u{2014}{after}"), at()));
        }
        if inserted == '.'
            && prev_char == Some('.')
            && before.len() >= 2
            && before.as_bytes()[before.len() - 2] == b'.'
        {
            let stem = &before[..before.len() - 2];
            return Some((format!("{stem}\u{2026}{after}"), at() - 1));
        }
    }

    if match_md && matches!(inserted, '*' | '_' | '~' | '=' | '$') {
        // Not at line start (list marker / fence / setext), and
        // not intraword for `_` (snake_case).
        let line_before = before.rsplit('\n').next().unwrap_or("");
        let at_line_start = line_before.trim().is_empty();
        let intraword = inserted == '_'
            && prev_char.is_some_and(|c| c.is_alphanumeric());
        if !intraword && !(at_line_start && inserted != '$') {
            if next_char == Some(inserted) && prev_char == Some(inserted) {
                // Second char of a pair: build the double form.
                return Some((
                    format!("{before}{inserted}{inserted}{after}"),
                    at() + 1,
                ));
            }
            if next_char == Some(inserted) {
                // Typing the closer over the auto-inserted one.
                return Some((format!("{before}{after}"), at() + 1));
            }
            return Some((
                format!("{before}{inserted}{inserted}{after}"),
                at() + 1,
            ));
        }
    }

    // Smart-quote skip-over (F-35): typing the closing quote
    // over the auto-paired curly closer steps past it, exactly
    // like the straight-quote skip below. Without this the
    // closer branch inserted a second “” pair and
    // `"hello"` came out as `“hello“”`.
    if smart.quotes
        && ((inserted == '"' && next_char == Some('\u{201d}'))
            || (inserted == '\'' && next_char == Some('\u{2019}')))
        && prev_char.is_some_and(|c| !c.is_whitespace())
    {
        return Some((format!("{before}{after}"), at() + 1));
    }

    if auto_pair {
        // Typing a closer over the auto-inserted one skips over it.
        if matches!(inserted, ')' | ']' | '}' | '"' | '\'' | '`')
            && next_char == Some(inserted)
        {
            return Some((format!("{before}{after}"), at() + 1));
        }
        let closer = match inserted {
            '(' => Some(')'),
            '[' => Some(']'),
            '{' => Some('}'),
            '"' => Some('"'),
            // A backtick right after a backtick is building a
            // ``` fence (or a double-backtick span): pairing it
            // left a stray closing backtick on its own line.
            '`' => {
                if prev_char == Some('`') {
                    None
                } else {
                    Some('`')
                }
            }
            '\'' => {
                // Don't pair an apostrophe inside a word.
                if prev_char.is_some_and(|c| c.is_alphanumeric()) {
                    None
                } else {
                    Some('\'')
                }
            }
            _ => None,
        };
        if let Some(close) = closer {
            if smart.quotes && inserted == '"' {
                return Some((format!("{before}\u{201c}\u{201d}{after}"), at() + 1));
            }
            if smart.quotes && inserted == '\'' {
                return Some((format!("{before}\u{2018}\u{2019}{after}"), at() + 1));
            }
            return Some((format!("{before}{inserted}{close}{after}"), at() + 1));
        }
    }

    if smart.quotes && (inserted == '"' || inserted == '\'') {
        // Curly quote: opening after whitespace/start/opening punct,
        // closing otherwise; apostrophe in a word is a right quote.
        let opening = match prev_char {
            None => true,
            Some(c) => c.is_whitespace() || matches!(c, '(' | '[' | '{' | '\u{201c}' | '\u{2018}'),
        };
        let q = match (inserted, opening) {
            ('"', true) => '\u{201c}',
            ('"', false) => '\u{201d}',
            (_, true) => '\u{2018}',
            (_, false) => '\u{2019}',
        };
        return Some((format!("{before}{q}{after}"), at() + 1));
    }
    None
}


/// Batched-typing variant: several characters landed in one
/// frame (fast typing / synthetic input), so the buffer diff
/// is a multi-char pure insertion that the single-char
/// transform would decline — losing auto-pair skip-over and
/// Enter continuation for that frame. Simulate the run
/// character by character. Callers must only use this for
/// real typing, never for paste (paste stays literal).
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub fn typing_transform_batched(
    prev: &str,
    new: &str,
    auto_pair: bool,
    smart: bool,
    tab_width: Option<u8>,
    continue_lists: bool,
    preview_breaks: bool,
    cursor_char: Option<usize>,
) -> Option<(String, usize)> {
    typing_transform_batched_full(
        prev, new, auto_pair, SmartPunct::both(smart), tab_width,
        continue_lists, preview_breaks, cursor_char, false, None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn typing_transform_batched_full(
    prev: &str,
    new: &str,
    auto_pair: bool,
    smart: SmartPunct,
    tab_width: Option<u8>,
    continue_lists: bool,
    preview_breaks: bool,
    cursor_char: Option<usize>,
    match_md: bool,
    default_code_lang: Option<&str>,
) -> Option<(String, usize)> {
    if new.len() <= prev.len() {
        return None;
    }
    let ins_len = new.len() - prev.len();
    // Locate the inserted run, cursor-anchored when possible.
    let start = cursor_char
        .and_then(|cc| {
            let end = new
                .char_indices()
                .nth(cc)
                .map(|(b, _)| b)
                .unwrap_or(new.len());
            let start = end.checked_sub(ins_len)?;
            (new.is_char_boundary(start)
                && prev[..start.min(prev.len())] == new[..start]
                && prev[start.min(prev.len())..] == new[end..])
                .then_some(start)
        })
        .or_else(|| {
            let p = common_prefix_len(prev.as_bytes(), new.as_bytes());
            let suffix =
                common_suffix_len(&prev.as_bytes()[p..], &new.as_bytes()[p..]);
            (prev.len() - p - suffix == 0).then_some(p)
        })?;
    let inserted = &new[start..start + ins_len];
    if inserted.chars().count() <= 1 {
        return typing_transform_full(
            prev,
            new,
            auto_pair,
            smart,
            tab_width,
            continue_lists,
            preview_breaks,
            cursor_char,
            match_md,
            default_code_lang,
        );
    }
    if inserted.chars().count() > 64 {
        return None;
    }
    let mut text = prev.to_string();
    let mut cursor_byte = start;
    let mut changed = false;
    for ch in inserted.chars() {
        let mut next = text.clone();
        next.insert(cursor_byte, ch);
        let cursor_char_now =
            text[..cursor_byte].chars().count() + 1;
        match typing_transform_full(
            &text,
            &next,
            auto_pair,
            smart,
            tab_width,
            continue_lists,
            preview_breaks,
            Some(cursor_char_now),
            match_md,
            default_code_lang,
        ) {
            Some((transformed, cursor)) => {
                changed = true;
                cursor_byte = transformed
                    .char_indices()
                    .nth(cursor)
                    .map(|(b, _)| b)
                    .unwrap_or(transformed.len());
                text = transformed;
            }
            None => {
                cursor_byte += ch.len_utf8();
                text = next;
            }
        }
    }
    if !changed && text == new {
        return None;
    }
    Some((text.clone(), text[..cursor_byte].chars().count()))
}

/// Split a source line into (prefix, content): heading hashes, quote
/// markers, list markers (incl. task checkboxes) and indentation are
/// prefix; the rest is the inline content formatting applies to.
pub fn split_line_prefix(line: &str) -> (&str, &str) {
    let mut rest = line;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t']);
        let indent = rest.len() - trimmed.len();
        let after = if trimmed.starts_with('#')
            && trimmed.trim_start_matches('#').starts_with(' ')
        {
            let hashes = trimmed.len() - trimmed.trim_start_matches('#').len();
            if hashes <= 6 {
                Some(indent + hashes + 1)
            } else {
                None
            }
        } else if let Some(q) = trimmed.strip_prefix("> ") {
            let _ = q;
            Some(indent + 2)
        } else if trimmed == ">" {
            Some(indent + 1)
        } else {
            list_marker_len(trimmed).map(|n| indent + n)
        };
        match after {
            Some(n) if n < rest.len() => rest = &rest[n..],
            Some(n) => {
                rest = &rest[n.min(rest.len())..];
                break;
            }
            None => break,
        }
    }
    let prefix_len = line.len() - rest.len();
    (&line[..prefix_len], rest)
}

/// Length of a list marker at the start of `s` (`- `, `* `, `+ `,
/// `1. `, `1) `, each optionally followed by a task checkbox), or
/// `None` when `s` does not start with one.
pub fn list_marker_len(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut n = if bytes.len() >= 2
        && matches!(bytes[0], b'-' | b'*' | b'+')
        && bytes[1] == b' '
    {
        2
    } else {
        let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0
            && bytes.len() > digits + 1
            && matches!(bytes[digits], b'.' | b')')
            && bytes[digits + 1] == b' '
        {
            digits + 2
        } else {
            return None;
        }
    };
    // Task checkbox: `[ ] ` / `[x] `, plus Typora's compact
    // `[] ` form (typing `- [] task` makes a task in Typora).
    let rest = &s[n..];
    if rest.len() >= 4
        && rest.starts_with('[')
        && matches!(rest.as_bytes()[1], b' ' | b'x' | b'X')
        && rest[2..].starts_with("] ")
    {
        n += 4;
    } else if rest.starts_with("[] ") {
        n += 3;
    }
    Some(n)
}

/// Whether a line is an ordered-list item.
fn is_ordered_item(content: &str) -> bool {
    let trimmed = content.trim_start();
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    digits > 0
        && trimmed.len() > digits + 1
        && matches!(trimmed.as_bytes()[digits], b'.' | b')')
        && trimmed.as_bytes()[digits + 1] == b' '
}

/// Toggle a block's lines between paragraph and list form (Typora
/// Ctrl+Shift+[ ordered / Ctrl+Shift+] unordered). When every
/// non-empty line already is that list type, markers are stripped;
/// otherwise each non-empty line becomes an item (existing markers
/// of the other type are replaced, ordered items renumbered).
pub fn toggle_list_source(src: &str, ordered: bool) -> String {
    let lines: Vec<&str> = src.lines().collect();
    let non_empty: Vec<&&str> = lines.iter().filter(|l| !l.trim().is_empty()).collect();
    if non_empty.is_empty() {
        return if ordered { "1. ".into() } else { "- ".into() };
    }
    let all_that_type = non_empty.iter().all(|l| {
        let t = l.trim_start();
        list_marker_len(t).is_some() && is_ordered_item(t) == ordered
    });
    let mut out: Vec<String> = Vec::new();
    let mut num = 1u64;
    for line in lines {
        if line.trim().is_empty() {
            out.push(line.to_string());
            continue;
        }
        let indent_len = line.len() - line.trim_start().len();
        let (indent, rest) = line.split_at(indent_len);
        let content = match list_marker_len(rest) {
            Some(n) => &rest[n..],
            None => rest,
        };
        if all_that_type {
            out.push(format!("{}{}", indent, content));
        } else if ordered {
            out.push(format!("{}{}. {}", indent, num, content));
            num += 1;
        } else {
            out.push(format!("{}- {}", indent, content));
        }
    }
    out.join("\n")
}



/// Toggle a list inside a block quote (F-13, Typora): when
/// every non-empty line is quoted, the list toggle applies
/// to the quoted content and the quote container is kept
/// (`> text` -> `> - text` -> `> text`), instead of
/// converting the block out of the quote. Nested quotes
/// toggle at the innermost level. `None` when not all
/// quoted.
pub fn toggle_list_in_quote(src: &str, ordered: bool) -> Option<String> {
    let lines: Vec<&str> = src.lines().collect();
    let mut inner: Vec<String> = Vec::new();
    let mut any = false;
    for line in &lines {
        if line.trim().is_empty() {
            inner.push(String::new());
            continue;
        }
        let t = line.trim_start();
        let rest = t.strip_prefix('>')?;
        inner.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        any = true;
    }
    if !any {
        return None;
    }
    // Recurse for nested quotes so `> > text` toggles inside.
    let inner_src = inner.join("\n");
    let toggled = toggle_list_in_quote(&inner_src, ordered)
        .unwrap_or_else(|| toggle_list_source(&inner_src, ordered));
    Some(
        toggled
            .lines()
            .map(|l| {
                if l.trim().is_empty() {
                    ">".to_string()
                } else {
                    format!("> {l}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// How one source line participates in per-line format wrapping.
enum WrapLine {
    /// Wrap the line's inline content (after its prefix).
    Wrap,
    /// Structural line: wrapping it would destroy the construct
    /// (setext underline, thematic break, table row/delimiter,
    /// link reference definition, indented code, fence/math
    /// delimiter). Left verbatim.
    Skip,
    /// Wrap only after this many extra bytes of the content
    /// (definition-list `: ` marker is structure, its text is
    /// prose).
    WrapAfter(usize),
}

/// Indent width of a line's leading whitespace (tab = 4).
fn indent_width(s: &str) -> usize {
    s.chars()
        .take_while(|c| matches!(c, ' ' | '\t'))
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// A link reference definition `[label]: dest "title"` (footnote
/// definitions excluded — their text is prose). A bracketed
/// paragraph lead-in (`[note]: hello world`) is not one: the
/// destination must be a single token (or `<...>`) followed by
/// nothing or a quoted title.
fn is_link_ref_def(trimmed: &str) -> bool {
    if !trimmed.starts_with('[') || trimmed.starts_with("[^") {
        return false;
    }
    let Some(close) = trimmed.find("]:") else {
        return false;
    };
    let label = &trimmed[1..close];
    if label.is_empty() || label.contains('[') {
        return false;
    }
    let rest = trimmed[close + 2..].trim();
    if rest.is_empty() {
        // Destination on the next line: still a definition.
        return true;
    }
    let after_dest = if let Some(stripped) = rest.strip_prefix('<') {
        match stripped.find('>') {
            Some(end) => stripped[end + 1..].trim(),
            None => return false,
        }
    } else {
        let dest_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
        rest[dest_len..].trim()
    };
    after_dest.is_empty()
        || (after_dest.len() >= 2
            && ((after_dest.starts_with('"') && after_dest.ends_with('"'))
                || (after_dest.starts_with('\'') && after_dest.ends_with('\''))
                || (after_dest.starts_with('(') && after_dest.ends_with(')'))))
}

/// Classify `line` (whose structural prefix — heading/list/quote
/// markers — is `prefix_len` bytes) for per-line wrapping.
/// `prev` is the previous source line, when known. Cross-block
/// selections used to wrap every non-skipped line, so Ctrl+B over
/// a whole document destroyed setext headings (`**===**`),
/// definition lists, link reference definitions, tables inside
/// quotes and indented code inside lists (v19 review B-2).
fn classify_wrap_line(line: &str, prefix_len: usize, prev: Option<&str>) -> WrapLine {
    let content = &line[prefix_len.min(line.len())..];
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return WrapLine::Skip;
    }
    let indent = content.len() - content.trim_start().len();
    let prev_trimmed = prev.map(|p| p.trim()).unwrap_or("");
    // Setext underline (`===` under a title line) and any
    // all-dash line (setext / thematic break / empty list item /
    // front-matter delimiter): never prose.
    if trimmed.bytes().all(|b| b == b'=') && !prev_trimmed.is_empty() {
        return WrapLine::Skip;
    }
    if trimmed.bytes().all(|b| b == b'-') {
        return WrapLine::Skip;
    }
    // Thematic break with spaces: `* * *`, `_ _ _`, `- - -`.
    for marker in ['*', '_', '-'] {
        if trimmed.chars().all(|c| c == marker || c == ' ')
            && trimmed.chars().filter(|c| *c == marker).count() >= 3
        {
            return WrapLine::Skip;
        }
    }
    // Table rows and delimiter rows (a table inside a quote/list
    // is not in the caller's skip ranges): a leading-pipe row, or
    // a delimiter row whose cells are all `:---:`-style.
    if trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.matches('|').count() >= 2 {
        return WrapLine::Skip;
    }
    if trimmed.contains('|')
        && trimmed.split('|').all(|cell| {
            let cell = cell.trim();
            !cell.is_empty()
                && cell
                    .trim_matches(':')
                    .bytes()
                    .all(|b| b == b'-')
                && cell.contains('-')
        })
    {
        return WrapLine::Skip;
    }
    // Link reference definition, plus a title-only continuation
    // line directly under one.
    if indent_width(content) <= 3 && is_link_ref_def(trimmed) {
        return WrapLine::Skip;
    }
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
        && prev.is_some_and(|p| {
            let (_, pcontent) = split_line_prefix(p);
            is_link_ref_def(pcontent.trim())
        })
    {
        return WrapLine::Skip;
    }
    // Definition-list definition: `: text` — the colon marker is
    // structure, the text after it wraps.
    if trimmed.starts_with(':')
        && (trimmed.len() == 1 || trimmed[1..].starts_with([' ', '\t']))
    {
        let after_colon = indent + 1;
        let spaces = content[after_colon..].len()
            - content[after_colon..].trim_start().len();
        return WrapLine::WrapAfter(after_colon + spaces);
    }
    // Indented code (inside a list/quote the block is not in the
    // caller's skip ranges): 4+ indent after a blank line (or
    // another indented line). A list continuation paragraph
    // directly under its item is prose and still wraps.
    if indent_width(content) >= 4 {
        let prev_blank = prev_trimmed.is_empty() || prev_trimmed == ">";
        let prev_indented = prev.is_some_and(|p| {
            let (_, pcontent) = split_line_prefix(p);
            indent_width(pcontent) >= 4
        });
        if prev_blank || prev_indented {
            return WrapLine::Skip;
        }
    }
    WrapLine::Wrap
}

/// Fence/math delimiter at the start of a line's content
/// (```` ``` ````, `~~~`, `$$`), for tracking verbatim regions
/// inside quotes/lists during per-line wrapping.
fn wrap_fence_marker(content: &str) -> Option<char> {
    let trimmed = content.trim_start();
    if trimmed.starts_with("```") {
        Some('`')
    } else if trimmed.starts_with("~~~") {
        Some('~')
    } else if trimmed.starts_with("$$") {
        Some('$')
    } else {
        None
    }
}

/// Strip redundant same-kind inline markers from `text` before
/// wrapping it in `open`/`close` markers (dyn20-c, R31
/// candidate): Typora Ctrl+B over a paragraph that already
/// contains `**boldword**` drops the inner pair and keeps one
/// outer layer (`**A paragraph with boldword and…**`, 489B),
/// where wrapping verbatim stacked two layers (493B). Only
/// paired markers of the same kind are stripped — other
/// formats (italic/strike/code/link/underline under Ctrl+B)
/// stay, a `***both***` run loses only its bold component
/// under Ctrl+B (and only its italic component under Ctrl+I),
/// and markers inside code spans, escapes, link destinations,
/// image alt text, HTML tags, and inline math are literal
/// text, never stripped. Literal unpaired markers (a
/// `a ** b` with no pair) stay untouched.
pub fn strip_inner_same_markers(text: &str, open: &str) -> String {
    strip_inner_same_markers_ctx(text, open, "", "")
}

/// `strip_inner_same_markers` with the surrounding source on
/// the same line: a marker inside the selection whose pair
/// lies outside it is also redundant — Typora Ctrl+B on
/// `Alpha bold` (selection ending inside `**boldword**`)
/// saves `**Alpha bold**word** omega plain`, dropping the
/// inner opener, and selecting from inside the span to the
/// line end drops the inner closer likewise. Literal
/// unpaired markers (no pair in context either) stay.
pub fn strip_inner_same_markers_ctx(
    text: &str,
    open: &str,
    before: &str,
    after: &str,
) -> String {
    let before = before.rsplit('\n').next().unwrap_or("");
    let after = after.split('\n').next().unwrap_or("");
    let combined = format!("{before}{text}{after}");
    let text_start = before.len();
    let text_end = text_start + text.len();
    // (marker char, delimiter width, units in a run of length n)
    // Bold/strike/highlight runs carry len/2 delimiters
    // (`***` = bold + italic, `****` = close + open); italic
    // and subscript runs carry one delimiter when odd.
    let specs: &[(u8, usize, fn(usize) -> usize)] = match open {
        "**" => &[(b'*', 2, |n| n / 2), (b'_', 2, |n| n / 2)],
        "*" => &[(b'*', 1, |n| n % 2), (b'_', 1, |n| n % 2)],
        "~~" => &[(b'~', 2, |n| n / 2)],
        "~" => &[(b'~', 1, |n| n % 2)],
        "==" => &[(b'=', 2, |n| n / 2)],
        "^" => &[(b'^', 1, |n| n)],
        "<u>" => return strip_paired_tags_ctx(text, before, after),
        _ => return text.to_string(),
    };
    let bytes = combined.as_bytes();
    // Marker runs outside protected regions: (start, len, spec).
    let mut runs: Vec<(usize, usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            // Escape: the next character is literal.
            b'\\' if i + 1 < bytes.len() => {
                i += 1 + utf8_len(bytes[i + 1]);
            }
            // Code span: verbatim until a backtick run of the
            // same length (unmatched runs are literal text).
            b'`' => {
                let n = run_len(bytes, i, b'`');
                i += n;
                let mut j = i;
                while j < bytes.len() {
                    if bytes[j] == b'`' {
                        let m = run_len(bytes, j, b'`');
                        if m == n {
                            i = j + m;
                            break;
                        }
                        j += m;
                    } else {
                        j += utf8_len(bytes[j]);
                    }
                }
            }
            // Image alt text + destination are not prose.
            b'!' if combined[i..].starts_with("![") => {
                match combined[i..].find("](") {
                    Some(off) => {
                        let dest = i + off + 2;
                        i = combined[dest..]
                            .find(')')
                            .map(|e| dest + e + 1)
                            .unwrap_or(bytes.len());
                    }
                    None => i += 1,
                }
            }
            // Link destination: markers in the URL are literal.
            b']' if combined[i..].starts_with("](") => {
                let dest = i + 2;
                i = combined[dest..]
                    .find(')')
                    .map(|e| dest + e + 1)
                    .unwrap_or(bytes.len());
            }
            // HTML tag / autolink: skip the tag itself, the
            // content between tags is still prose.
            b'<' => match combined[i..].find('>') {
                Some(off) if !combined[i..i + off].contains('\n') => {
                    i += off + 1;
                }
                _ => i += 1,
            },
            // Inline math content is literal (applying a
            // different format over `$a ** b$` must not eat
            // the asterisks).
            b'$' => match combined[i + 1..].find('$') {
                Some(off) if !combined[i..i + 1 + off].contains('\n') => {
                    i += off + 2;
                }
                _ => i += 1,
            },
            _ => {
                if let Some(spec) = specs.iter().position(|s| s.0 == b) {
                    let n = run_len(bytes, i, b);
                    if specs[spec].2(n) > 0 {
                        runs.push((i, n, spec));
                    }
                    i += n;
                } else {
                    i += utf8_len(b);
                }
            }
        }
    }
    if runs.is_empty() {
        return text.to_string();
    }
    // Pair delimiters per spec: a run first closes open spans
    // (when the preceding character is not whitespace), then
    // any remaining delimiters open new spans (when the
    // following character is not whitespace). Underscore
    // delimiters additionally need a word boundary on the
    // outer side (CommonMark intraword rule: `a_b_c` and
    // `a__b__c` are literal).
    let mut strip = vec![0usize; runs.len()];
    for spec in 0..specs.len() {
        let (_, width, units) = specs[spec];
        let underscore = specs[spec].0 == b'_';
        let mut stack: Vec<usize> = Vec::new();
        for (ri, &(start, len, s)) in runs.iter().enumerate() {
            if s != spec {
                continue;
            }
            let prev = combined[..start].chars().next_back();
            let next = combined[start + len..].chars().next();
            let can_close = prev.is_some_and(|c| !c.is_whitespace())
                && (!underscore
                    || next.is_none_or(|c| c.is_whitespace() || c.is_ascii_punctuation()));
            let can_open = next.is_some_and(|c| !c.is_whitespace())
                && (!underscore
                    || prev.is_none_or(|c| c.is_whitespace() || c.is_ascii_punctuation()));
            let mut remaining = units(len);
            if can_close {
                while remaining > 0 {
                    let Some(&opener) = stack.last() else { break };
                    let (ostart, olen, _) = runs[opener];
                    let content = &combined[ostart + olen..start];
                    if content.is_empty()
                        || content.trim().is_empty()
                        || content.contains("\n\n")
                    {
                        break;
                    }
                    stack.pop();
                    strip[opener] += width;
                    strip[ri] += width;
                    remaining -= 1;
                }
            }
            if can_open {
                for _ in 0..remaining {
                    stack.push(ri);
                }
            }
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = text_start;
    for (ri, &(start, len, _)) in runs.iter().enumerate() {
        if start < text_start || start >= text_end || strip[ri] == 0 {
            continue;
        }
        out.push_str(&combined[pos..start]);
        let keep = len - strip[ri].min(len);
        out.push_str(&combined[start..start + keep]);
        pos = start + len;
    }
    out.push_str(&combined[pos..text_end]);
    out
}

/// Length of the run of byte `b` starting at `i`.
fn run_len(bytes: &[u8], i: usize, b: u8) -> usize {
    bytes[i..].iter().take_while(|&&x| x == b).count()
}

/// UTF-8 length of the character whose first byte is `b`
/// (1 for ASCII and for stray continuation bytes).
fn utf8_len(b: u8) -> usize {
    match b {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    }
}

/// Strip paired `<u>…</u>` tags (Ctrl+U over a selection that
/// already contains underlined spans, or partially overlaps
/// one — the pair may lie in the surrounding context);
/// unpaired tags and tags inside code spans stay.
fn strip_paired_tags_ctx(text: &str, before: &str, after: &str) -> String {
    let combined = format!("{before}{text}{after}");
    let text_start = before.len();
    let text_end = text_start + text.len();
    let bytes = combined.as_bytes();
    let mut stack: Vec<usize> = Vec::new(); // open-tag offsets
    let mut strip: Vec<(usize, usize)> = Vec::new(); // (offset, len)
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let n = run_len(bytes, i, b'`');
            let mut j = i + n;
            i += n;
            while j < bytes.len() {
                if bytes[j] == b'`' && run_len(bytes, j, b'`') == n {
                    i = j + n;
                    break;
                }
                j += utf8_len(bytes[j]);
            }
        } else if combined[i..].starts_with("<u>") {
            stack.push(i);
            i += 3;
        } else if combined[i..].starts_with("</u>") {
            if let Some(at) = stack.pop() {
                strip.push((at, 3));
                strip.push((i, 4));
            }
            i += 4;
        } else {
            i += utf8_len(bytes[i]);
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = text_start;
    strip.sort_unstable();
    for (at, len) in strip {
        if at < text_start || at >= text_end {
            continue;
        }
        out.push_str(&combined[pos..at]);
        pos = at + len;
    }
    out.push_str(&combined[pos..text_end]);
    out
}

/// Wrap (or, when every segment is already wrapped, unwrap) the
/// inline content of each line intersecting `range`, returning the
/// replacement text for `range`. This is the per-block formatting
/// path for a cross-block selection (Typora Ctrl+B over several
/// paragraphs bolds each block; wrapping the raw range would put
/// `**` across the blank line and render literally). Line prefixes
/// (heading/list/quote/footnote-definition) stay outside the
/// markers, blank lines and lines inside `skip` ranges (code,
/// table, math, HTML blocks — wrapping those would corrupt them)
/// are left verbatim, and a callout marker line (`> [!NOTE]`) is
/// never wrapped. Returns `None` when nothing is wrappable.
pub fn wrap_range_per_line(
    text: &str,
    range: std::ops::Range<usize>,
    skip: &[std::ops::Range<usize>],
    open: &str,
    close: &str,
) -> Option<String> {
    if range.start >= range.end || range.end > text.len() {
        return None;
    }
    // Core (wrappable) sub-range of each intersected line.
    let mut cores: Vec<std::ops::Range<usize>> = Vec::new();
    let mut piece_start = range.start;
    // Verbatim region inside a quote/list (fenced code / math
    // block): the enclosing block is prose, so the caller's skip
    // ranges do not cover it; track the fence across lines.
    let mut fence: Option<char> = None;
    loop {
        let piece_end = text[piece_start..range.end]
            .find('\n')
            .map(|i| piece_start + i)
            .unwrap_or(range.end);
        let line_start = text[..piece_start].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = text[piece_start..]
            .find('\n')
            .map(|i| piece_start + i)
            .unwrap_or(text.len());
        let line = &text[line_start..line_end];
        let (prefix, content) = split_line_prefix(line);
        let prev_line = (line_start > 0).then(|| {
            let before = &text[..line_start - 1];
            let start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
            &before[start..]
        });
        let mut structural_skip = false;
        let mut extra_prefix = 0usize;
        let single_line_math = fence.is_none()
            && content.trim().len() > 4
            && content.trim().starts_with("$$")
            && content.trim().ends_with("$$");
        match wrap_fence_marker(content) {
            _ if single_line_math => structural_skip = true,
            Some(marker) if fence == Some(marker) => {
                fence = None;
                structural_skip = true;
            }
            Some(marker) if fence.is_none() => {
                fence = Some(marker);
                structural_skip = true;
            }
            _ if fence.is_some() => structural_skip = true,
            _ => match classify_wrap_line(line, prefix.len(), prev_line) {
                WrapLine::Skip => structural_skip = true,
                WrapLine::WrapAfter(n) => extra_prefix = n,
                WrapLine::Wrap => {}
            },
        }
        let mut lo = piece_start
            .max(line_start + prefix.len() + extra_prefix)
            .min(piece_end);
        // Footnote definition label: `[^a]: text` — the label and
        // colon are structure, not content.
        let rest = &text[lo..piece_end];
        let lead = rest.len() - rest.trim_start().len();
        let trimmed = &rest[lead..];
        if trimmed.starts_with("[^") {
            if let Some(close_bracket) = trimmed.find("]:") {
                lo += lead + close_bracket + 2;
            }
        }
        let seg = &text[lo..piece_end];
        let lo = lo + (seg.len() - seg.trim_start().len());
        let hi = piece_end - (seg.len() - seg.trim_end().len());
        let skipped =
            structural_skip || skip.iter().any(|s| lo < s.end && hi > s.start);
        // Callout marker (`[!NOTE]` etc.) is structure too.
        let callout_marker = text[lo..hi].starts_with("[!");
        if lo < hi && !skipped && !callout_marker {
            cores.push(lo..hi);
        }
        if piece_end >= range.end {
            break;
        }
        piece_start = piece_end + 1;
    }
    if cores.is_empty() {
        return None;
    }
    let all_wrapped = cores.iter().all(|c| {
        let s = &text[c.clone()];
        s.len() > open.len() + close.len() && s.starts_with(open) && s.ends_with(close)
    });
    let mut out = text[range.clone()].to_string();
    // Apply from the end so earlier offsets stay valid.
    for core in cores.iter().rev() {
        let rel = core.start - range.start..core.end - range.start;
        if all_wrapped {
            out.replace_range(rel.start..rel.start + open.len(), "");
            out.replace_range(rel.end - open.len() - close.len()..rel.end - open.len(), "");
        } else {
            // Typora drops redundant inner same-kind markers
            // instead of stacking a second layer (dyn20-c).
            let stripped = strip_inner_same_markers_ctx(
                &text[core.clone()],
                open,
                &text[..core.start],
                &text[core.end..],
            );
            out.replace_range(rel, &format!("{open}{stripped}{close}"));
        }
    }
    Some(out)
}

/// Wrap each line's inline content in `open`/`close` markers
/// (prefixes preserved), or unwrap when every non-empty line is
/// already wrapped. Used by formatting shortcuts on a selected but
/// not-being-edited block.
pub fn wrap_block_source(src: &str, open: &str, close: &str) -> String {
    // Same per-line logic as the cross-block path, so a focused
    // setext heading / definition list / quoted table keeps its
    // structural lines intact here too (v19 review B-2).
    wrap_range_per_line(src, 0..src.len(), &[], open, close)
        .unwrap_or_else(|| src.to_string())
}
/// Strip inline formatting markers from `text`: bold/italic/strike/
/// highlight/code/underline markers and link syntax (keeping the
/// link text). Code-span content is kept as plain text.
/// Escape clipboard text so it renders literally when pasted as
/// plain text (Typora Paste as Plain Text): Markdown syntax in
/// the clipboard (`**bold**`, `# head`, `- item`, `[x](y)`) must
/// show as typed, not take effect. Inline markers are escaped
/// everywhere; block markers only where they would start a block
/// (line start).
pub fn plain_text_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for (li, line) in text.split('\n').enumerate() {
        if li > 0 {
            out.push('\n');
        }
        let indent_len = line.len() - line.trim_start_matches(' ').len();
        let (indent, rest) = line.split_at(indent_len.min(3));
        out.push_str(indent);
        // Ordered-list marker `1.` / `1)` at line start.
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        let ordered = digits > 0
            && rest[digits..].starts_with(['.', ')'])
            && rest[digits + 1..].starts_with([' ', '\t']);
        let mut chars = rest.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            let escape = match c {
                '\\' | '`' | '*' | '_' | '~' | '[' | ']' | '|' => true,
                '<' => chars.peek().is_some_and(|(_, n)| {
                    n.is_ascii_alphabetic() || matches!(n, '!' | '/' | '?')
                }),
                '#' | '>' | '-' | '+' | '=' if i == 0 => true,
                '.' | ')' if ordered && i == digits => true,
                _ => false,
            };
            if escape {
                out.push('\\');
            }
            out.push(c);
        }
    }
    out
}

pub fn clear_inline_format(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0usize;
    // Single-char markers currently open (their closing twin is
    // also stripped); unpaired markers stay literal.
    let mut open_markers: Vec<char> = Vec::new();
    while i < bytes.len() {
        let rest = &text[i..];
        // Link / image: [text](url) -> text (image keeps alt text).
        let link_start = if rest.starts_with("![") {
            Some(2)
        } else if rest.starts_with('[') {
            Some(1)
        } else {
            None
        };
        if let Some(off) = link_start {
            if let Some(close) = rest[off..].find("](") {
                if let Some(end) = rest[off + close..].find(')') {
                    out.push_str(&clear_inline_format(&rest[off..off + close]));
                    i += off + close + end + 1;
                    continue;
                }
            }
        }
        let mut matched = false;
        for marker in ["<!-- ", " -->", "<!--", "-->", "**", "__", "~~", "==", "<u>", "</u>"] {
            if rest.starts_with(marker) {
                i += marker.len();
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }
        let c = rest.chars().next().unwrap();
        if matches!(c, '*' | '_' | '`' | '~' | '^') {
            if let Some(pos) = open_markers.iter().position(|&m| m == c) {
                open_markers.remove(pos);
                i += c.len_utf8();
                continue;
            }
            if rest[c.len_utf8()..].contains(c) {
                open_markers.push(c);
                i += c.len_utf8();
                continue;
            }
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Clear inline formatting from every line of a block source
/// (prefixes preserved).
pub fn clear_block_source(src: &str) -> String {
    src.lines()
        .map(|line| {
            let (prefix, content) = split_line_prefix(line);
            format!("{}{}", prefix, clear_inline_format(content))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// -- document encoding -------------------------------------------------------
//
// Files on disk are not always UTF-8: Windows editors still produce
// UTF-16 (with or without BOM), UTF-8 with BOM, and Chinese-locale
// tools produce GBK/GB18030. `decode_document` sniffs the encoding and
// returns clean Unicode text (BOM stripped, so a BOM can never turn
// the first heading / front matter into literal text); the returned
// `DocEncoding` is kept with the document so `encode_document` writes
// the file back in the same encoding instead of silently transcoding
// or corrupting it.

/// On-disk encoding of the open document, remembered from load time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocEncoding {
    /// UTF-8; `bom` preserves a leading EF BB BF on save.
    Utf8 { bom: bool },
    /// UTF-16 little-endian. Always written back with a BOM (a
    /// BOM-less UTF-16 file is ambiguous to every other tool).
    Utf16Le,
    /// UTF-16 big-endian, likewise always written with a BOM.
    Utf16Be,
    /// GBK/GB18030 (decoded with GB18030, a superset of GBK).
    Gbk,
    /// UTF-32 little-endian (BOM-detected; written back with BOM).
    /// Without this, a UTF-32LE BOM (FF FE 00 00) was misread as
    /// UTF-16LE and every character gained a trailing NUL.
    Utf32Le,
    /// UTF-32 big-endian (BOM-detected; written back with BOM).
    Utf32Be,
}

/// The decoded text is probably NOT in the encoding it was decoded
/// as: a legacy file in an encoding OpenMD does not support
/// (Shift_JIS / Big5 / EUC-KR / Latin-1 / Windows-1252 …) fell
/// through to the GB18030 fallback, or the bytes were damaged.
/// Showing the mojibake is unavoidable, but it must never be
/// silent, and saving must not quietly re-encode the mojibake over
/// the original bytes (that would destroy the only copy of the
/// real text). Callers surface `suspected` to the user and gate
/// in-place saves behind an explicit confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodingWarning {
    /// Best guess at the real encoding, for the warning message
    /// (e.g. `"Shift_JIS"`), or `"unknown"` when the bytes simply
    /// do not decode cleanly as anything supported.
    pub suspected: &'static str,
}

impl Default for DocEncoding {
    fn default() -> Self {
        DocEncoding::Utf8 { bom: false }
    }
}

impl DocEncoding {
    /// Short label for status messages.
    pub fn label(self) -> &'static str {
        match self {
            DocEncoding::Utf8 { bom: true } => "UTF-8 BOM",
            DocEncoding::Utf8 { bom: false } => "UTF-8",
            DocEncoding::Utf16Le => "UTF-16LE",
            DocEncoding::Utf16Be => "UTF-16BE",
            DocEncoding::Gbk => "GBK",
            DocEncoding::Utf32Le => "UTF-32LE",
            DocEncoding::Utf32Be => "UTF-32BE",
        }
    }
}

/// Decode raw file bytes to text, detecting BOM / UTF-16 / GBK.
/// Never fails: undecodable sequences become U+FFFD. Use
/// [`decode_document_report`] when the caller can warn the user
/// about a probable mis-detection.
/// Heuristic binary detection for opening a file (v19): a NUL
/// byte or a high control-byte ratio in the first 8 KiB, unless
/// a UTF-16/32 BOM or the no-BOM UTF-16 sniff explains the
/// NULs. Opening a PNG/exe used to show mojibake with no clear
/// "not text" indication (and a save would corrupt it).
pub fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xFE])
        || bytes.starts_with(&[0xFE, 0xFF])
        || bytes.starts_with(&[0x00, 0x00, 0xFE, 0xFF])
        || sniff_utf16_no_bom(bytes).is_some()
    {
        return false;
    }
    let sample = &bytes[..bytes.len().min(8192)];
    if sample.contains(&0) {
        return true;
    }
    let controls = sample
        .iter()
        .filter(|&&b| (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0C)) || b == 0x7F)
        .count();
    controls >= 8 && controls * 10 > sample.len()
}

/// Decode bytes as a *chosen* encoding (File → Reopen with
/// Encoding, D-24), ignoring BOM sniffing. A leading BOM of the
/// chosen encoding is stripped.
pub fn decode_as(bytes: &[u8], enc: DocEncoding) -> String {
    match enc {
        DocEncoding::Utf8 { .. } => {
            let rest = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
            encoding_rs::UTF_8.decode(rest).0.into_owned()
        }
        DocEncoding::Utf16Le => decode_utf16(
            bytes.strip_prefix(&[0xFF, 0xFE]).unwrap_or(bytes), true),
        DocEncoding::Utf16Be => decode_utf16(
            bytes.strip_prefix(&[0xFE, 0xFF]).unwrap_or(bytes), false),
        DocEncoding::Utf32Le => decode_utf32(
            bytes.strip_prefix(&[0xFF, 0xFE, 0x00, 0x00]).unwrap_or(bytes), true).0,
        DocEncoding::Utf32Be => decode_utf32(
            bytes.strip_prefix(&[0x00, 0x00, 0xFE, 0xFF]).unwrap_or(bytes), false).0,
        DocEncoding::Gbk => encoding_rs::GB18030.decode(bytes).0.into_owned(),
    }
}

pub fn decode_document(bytes: &[u8]) -> (String, DocEncoding) {
    let (text, enc, _) = decode_document_report(bytes);
    (text, enc)
}

/// Owned-bytes variant of [`decode_document_report`] for the
/// large-file load path: plain UTF-8 (the overwhelmingly common
/// case) reuses the read buffer as the document text instead of
/// copying it (`text.to_string()` on a 36 MB file was one of
/// several whole-document copies on the old open path). Every
/// other case falls back to the borrowing decoder, byte-for-byte
/// identical results including the encoding warning.
/// [`decode_document_owned`] with the binary refusal applied:
/// `None` when the bytes look binary. Every path that installs
/// a file as the document (synchronous open, background large
/// load, its inline fallback) goes through here, so a >16 MiB
/// binary cannot bypass the check the synchronous path had
/// (v19 review B-4).
pub fn decode_document_owned_checked(
    bytes: Vec<u8>,
) -> Option<(String, DocEncoding, Option<EncodingWarning>)> {
    if looks_binary(&bytes) {
        return None;
    }
    Some(decode_document_owned(bytes))
}

pub fn decode_document_owned(
    bytes: Vec<u8>,
) -> (String, DocEncoding, Option<EncodingWarning>) {
    let has_bom = bytes.starts_with(&[0xFF, 0xFE])
        || bytes.starts_with(&[0xFE, 0xFF])
        || bytes.starts_with(&[0xEF, 0xBB, 0xBF])
        || bytes.starts_with(&[0x00, 0x00, 0xFE, 0xFF]);
    if !has_bom && sniff_utf16_no_bom(&bytes).is_none() {
        match String::from_utf8(bytes) {
            Ok(text) => {
                // Same binary/NUL warning as the borrowing path.
                let nuls = text.bytes().filter(|&b| b == 0).count();
                let warning = (nuls >= 4 && nuls * 4 >= text.len()).then_some(
                    EncodingWarning {
                        suspected: "binary/NUL bytes",
                    },
                );
                return (text, DocEncoding::Utf8 { bom: false }, warning);
            }
            Err(e) => return decode_document_report(e.as_bytes()),
        }
    }
    decode_document_report(&bytes)
}

/// Like [`decode_document`], plus an [`EncodingWarning`] when the
/// bytes look like a legacy encoding OpenMD does not support (or
/// are damaged): Shift_JIS / Big5 / EUC-KR bytes are also *valid*
/// GB18030 byte pairs, so they used to decode to plausible-looking
/// Chinese mojibake with zero indication — and a later save then
/// re-encoded that mojibake as GBK over the original file,
/// destroying it. The warning lets the GUI say so and gate the
/// save; headless export prints it to stderr.
pub fn decode_document_report(
    bytes: &[u8],
) -> (String, DocEncoding, Option<EncodingWarning>) {
    // BOMs first: they are unambiguous. UTF-32 before UTF-16: the
    // UTF-32LE BOM starts with the UTF-16LE BOM.
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE, 0x00, 0x00]) {
        let (text, damaged) = decode_utf32(rest, true);
        return (
            text,
            DocEncoding::Utf32Le,
            damaged.then_some(EncodingWarning { suspected: "damaged UTF-32" }),
        );
    }
    if let Some(rest) = bytes.strip_prefix(&[0x00, 0x00, 0xFE, 0xFF]) {
        let (text, damaged) = decode_utf32(rest, false);
        return (
            text,
            DocEncoding::Utf32Be,
            damaged.then_some(EncodingWarning { suspected: "damaged UTF-32" }),
        );
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        let (text, _, had_errors) = encoding_rs::UTF_8.decode(rest);
        return (
            text.into_owned(),
            DocEncoding::Utf8 { bom: true },
            had_errors.then_some(EncodingWarning {
                suspected: "damaged UTF-8",
            }),
        );
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let damaged = utf16_damaged(rest, true);
        return (
            decode_utf16(rest, true),
            DocEncoding::Utf16Le,
            damaged.then_some(EncodingWarning { suspected: "damaged UTF-16" }),
        );
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let damaged = utf16_damaged(rest, false);
        return (
            decode_utf16(rest, false),
            DocEncoding::Utf16Be,
            damaged.then_some(EncodingWarning { suspected: "damaged UTF-16" }),
        );
    }
    // BOM-less UTF-16 with ASCII markup: structure characters
    // (#, -, space, newline, ASCII letters) produce NUL bytes on
    // one side of every pair. The sniff requires a *strong*
    // pattern (see below): a UTF-8 file that merely contains a
    // stray NUL or two must stay UTF-8 — misdetecting it as
    // UTF-16 and saving would destroy the file.
    if let Some(enc) = sniff_utf16_no_bom(bytes) {
        let le = enc == DocEncoding::Utf16Le;
        // BOM-less UTF-16 that is damaged (odd length / unpaired
        // surrogate) warns like the BOM form, so the save gate
        // protects the original bytes.
        let damaged = utf16_damaged(bytes, le);
        return (
            decode_utf16(bytes, le),
            enc,
            damaged.then_some(EncodingWarning { suspected: "damaged UTF-16" }),
        );
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        // A text file full of NUL bytes is not ordinary UTF-8
        // prose (it is the `a\0a\0…` shape that used to be
        // misdetected as UTF-16 and destroyed on save): keep the
        // bytes verbatim as UTF-8 but warn + gate the save.
        let nuls = bytes.iter().filter(|&&b| b == 0).count();
        let warning = (nuls >= 4 && nuls * 4 >= bytes.len()).then_some(EncodingWarning {
            suspected: "binary/NUL bytes",
        });
        return (text.to_string(), DocEncoding::Utf8 { bom: false }, warning);
    }
    // Not valid UTF-8. Usually GB18030 (superset of GBK, the
    // common Chinese legacy encoding) — but a BOM-less UTF-16
    // document of pure CJK with no ASCII markup has no NUL bytes
    // at all, so the sniff above cannot see it and GB18030 would
    // decode it as garbage. Compare decode plausibility and only
    // pick UTF-16 on a decisive margin: when in doubt, GBK wins,
    // because misdetecting GBK as UTF-16 is just as destructive.
    if let Some(enc) = sniff_utf16_pure_cjk(bytes) {
        let le = enc == DocEncoding::Utf16Le;
        let damaged = utf16_damaged(bytes, le);
        return (
            decode_utf16(bytes, le),
            enc,
            damaged.then_some(EncodingWarning { suspected: "damaged UTF-16" }),
        );
    }
    let (text, _, had_errors) = encoding_rs::GB18030.decode(bytes);
    let warning = suspect_legacy_encoding(bytes, &text, had_errors);
    (text.into_owned(), DocEncoding::Gbk, warning)
}

/// Decode UTF-32 code units; the bool reports damage (a trailing
/// partial unit or an out-of-range / surrogate value, which
/// becomes U+FFFD).
fn decode_utf32(bytes: &[u8], little_endian: bool) -> (String, bool) {
    let mut damaged = bytes.len() % 4 != 0;
    let mut out = String::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        let unit = if little_endian {
            u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
        } else {
            u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
        };
        match char::from_u32(unit) {
            Some(c) => out.push(c),
            None => {
                damaged = true;
                out.push(char::REPLACEMENT_CHARACTER);
            }
        }
    }
    (out, damaged)
}

/// True when UTF-16 bytes are truncated (odd length) or contain an
/// unpaired surrogate — either way the decode lost information and
/// re-encoding would not reproduce the original bytes.
fn utf16_damaged(bytes: &[u8], little_endian: bool) -> bool {
    if bytes.len() % 2 != 0 {
        return true;
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| {
            if little_endian {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    char::decode_utf16(units).any(|r| r.is_err())
}

/// Frequent Hanzi (simplified + traditional + Japanese kanji
/// overlap). Real Chinese/Japanese text is mostly these; mojibake
/// from decoding with the wrong CJK encoding lands on essentially
/// random Hanzi, which are rarely frequent. That gap is the main
/// signal separating genuine GBK from Shift_JIS/Big5/EUC-KR bytes
/// that happen to be valid GB18030.
const COMMON_HAN: &str = "的一是了人我在有他这为之大来以个中上们到说国和地也子时道出而要于就下得可你年生自会那后能对着事其里所去行过家十用发天如然作方成者多日都三小军二无同么经法当起与好看学进种将还分此心前面又定见只主没公从标题中文正文简体字测试内容文档编码这為來個們說國時過發麼經當與學進種將還見沒從繁體標題內容測試文件日本語文章会社員質問問題時間今年明日昨日今日午前午後電車飛行機天気雨雪山川田中小大上下左右前後内外多少長短高低新古明暗強弱早遅近遠広狭重軽暑寒暖涼忙暇便利不便簡単複雑有名元気静安全危険自由便利";

/// Per-non-ASCII-character plausibility of a legacy decode, plus
/// the signature counts the caller gates on.
struct LegacyScore {
    per_char: f64,
    non_ascii: usize,
    common_han: usize,
    han: usize,
    kana_full: usize,
    hangul: usize,
    replacements: usize,
    controls: usize,
    /// Private-use / replacement / non-ASCII control characters:
    /// the only classes that still count as "garbage" in a clean
    /// GB18030 decode (see `suspect_legacy_encoding`).
    garbage: usize,
}

fn legacy_score(text: &str) -> LegacyScore {
    let mut score = 0.0f64;
    let mut s = LegacyScore {
        per_char: 0.0,
        non_ascii: 0,
        common_han: 0,
        han: 0,
        kana_full: 0,
        hangul: 0,
        replacements: 0,
        controls: 0,
        garbage: 0,
    };
    for ch in text.chars() {
        if ch.is_ascii() {
            if ch.is_control() && !matches!(ch, '\t' | '\n' | '\r') {
                s.controls += 1;
                score -= 6.0;
            }
            continue;
        }
        s.non_ascii += 1;
        score += match ch {
            c if COMMON_HAN.contains(c) => {
                s.common_han += 1;
                3.0
            }
            '\u{3040}'..='\u{30FF}' => {
                s.kana_full += 1;
                3.0
            }
            '\u{AC00}'..='\u{D7AF}' => {
                s.hangul += 1;
                3.0
            }
            '\u{4E00}'..='\u{9FFF}' => {
                s.han += 1;
                1.0
            }
            // Latin-1 letters / £¥©®°±×÷ and Windows-1252 punctuation
            // (€ “ ” ‘ ’ — …) are what a Latin-1/1252 file decodes to.
            '\u{00C0}'..='\u{00FF}' => 2.0,
            '\u{2010}'..='\u{2027}' | '\u{20AC}' | '\u{00A0}'..='\u{00BF}' => 1.5,
            '\u{3000}'..='\u{303F}' | '\u{FF00}'..='\u{FF65}' => 1.5,
            '\u{FFFD}' => {
                s.replacements += 1;
                s.garbage += 1;
                -8.0
            }
            '\u{E000}'..='\u{F8FF}' => {
                s.garbage += 1;
                -6.0 // private use
            }
            '\u{F0000}'..='\u{10FFFD}' => {
                s.garbage += 1;
                -6.0 // supplementary private use
            }
            '\u{3400}'..='\u{4DBF}' => -1.0, // Hanzi extension A (rare)
            c if c.is_control() => {
                s.controls += 1;
                s.garbage += 1;
                -6.0
            }
            _ => -2.0,
        };
    }
    if s.non_ascii > 0 {
        s.per_char = score / s.non_ascii as f64;
    }
    s
}

/// Decide whether non-UTF-8 bytes that fell through to GB18030 are
/// probably something else. Conservative by design — zero false
/// positives on genuine GBK/GB18030 is the red line, because a
/// warning blocks in-place save and silently disables autosave.
/// GB18030 covers all of Unicode, so a clean decode full of
/// emoji, ★☆●○ symbols, Greek letters, circled numbers or
/// extension-B Hanzi is a legitimate document, not noise: the
/// plausibility score (which rates those classes -2) must never
/// warn on its own. Only three things warn:
///
/// 1. a candidate legacy encoding (Shift_JIS / Big5 / EUC-KR)
///    decodes cleanly, shows its signature script (kana / hangul /
///    frequent traditional Hanzi), and beats the GB18030 decode's
///    plausibility by a clear margin;
/// 2. the GB18030 decode had errors (Latin-1/Windows-1252, damaged
///    bytes) — the text on screen is then known-lossy, and saving
///    it back would bake the loss in;
/// 3. a clean decode dominated by private-use / replacement /
///    control characters, which no real document is made of.
///
/// Accepted misses (the price of zero false positives): an
/// unconsidered legacy encoding whose bytes happen to be valid
/// GB18030 with no signature script, and Shift_JIS with no kana,
/// decode as GBK without a warning.
fn suspect_legacy_encoding(
    bytes: &[u8],
    gb_text: &str,
    gb_had_errors: bool,
) -> Option<EncodingWarning> {
    // Score on a sample; a multi-MB file needs no more. The sample
    // may split a multi-byte sequence at the cut, so candidate
    // decodes tolerate one trailing replacement character.
    let sample = &bytes[..bytes.len().min(16_384)];
    let gb = legacy_score(&gb_text.chars().take(8192).collect::<String>());
    let candidates: [(&'static str, &'static encoding_rs::Encoding); 3] = [
        ("Shift_JIS", encoding_rs::SHIFT_JIS),
        ("Big5", encoding_rs::BIG5),
        ("EUC-KR", encoding_rs::EUC_KR),
    ];
    let mut best: Option<(&'static str, f64)> = None;
    for (name, enc) in candidates {
        let (text, _, _) = enc.decode(sample);
        let sc = legacy_score(&text);
        let clean = sc.replacements == 0
            || (sample.len() < bytes.len()
                && sc.replacements == 1
                && text.ends_with(char::REPLACEMENT_CHARACTER));
        if !clean || sc.non_ascii < 2 {
            continue;
        }
        let signature = match name {
            // Full-width kana: half-width kana also appears when
            // GBK/Big5 bytes are misread as Shift_JIS, so it does
            // not count as a signature on its own.
            "Shift_JIS" => sc.kana_full >= 2,
            // GBK bytes misread as EUC-KR give a hangul/Hanzi mix;
            // real Korean is overwhelmingly hangul.
            "EUC-KR" => {
                sc.hangul >= 2 && sc.hangul * 5 >= (sc.hangul + sc.han + sc.common_han) * 3
            }
            // Big5 vs GBK: both are Hanzi; real Big5 is frequent
            // (traditional) Hanzi, GB18030 mojibake of it is not.
            _ => {
                sc.common_han >= 2
                    && sc.common_han * 2 >= sc.common_han + sc.han
            }
        };
        if signature && sc.per_char >= 2.2 && sc.per_char > gb.per_char + 0.7 {
            if best.is_none_or(|(_, b)| sc.per_char > b) {
                best = Some((name, sc.per_char));
            }
        }
    }
    if let Some((name, _)) = best {
        return Some(EncodingWarning { suspected: name });
    }
    if gb_had_errors {
        // Latin-1 / Windows-1252: GB18030 chokes on the high bytes,
        // but as 1252 the same bytes are clean accented letters.
        let (text, _, _) = encoding_rs::WINDOWS_1252.decode(sample);
        let sc = legacy_score(&text);
        if sc.non_ascii >= 1 && sc.controls == 0 && sc.per_char >= 1.0 {
            return Some(EncodingWarning {
                suspected: "Latin-1/Windows-1252",
            });
        }
        return Some(EncodingWarning { suspected: "unknown" });
    }
    // Clean GB18030 decode: trust it, however implausible the
    // score looks — emoji / symbols / Greek / circled numbers /
    // extension Hanzi are all legitimate GBK/GB18030 content and
    // used to be false-positived here (per_char < 0.2), blocking
    // save and autosave on real documents. The one exception is a
    // decode dominated by private-use / replacement / control
    // characters: that is binary garbage or a user-defined-area
    // mapping that would not round-trip, never a real document.
    if gb.garbage >= 4 && gb.garbage * 2 >= gb.non_ascii {
        return Some(EncodingWarning { suspected: "unknown" });
    }
    None
}

/// Encode document text back to its on-disk encoding.
pub fn encode_document(text: &str, enc: DocEncoding) -> Vec<u8> {
    match enc {
        DocEncoding::Utf8 { bom } => {
            let mut out = Vec::with_capacity(text.len() + 3);
            if bom {
                out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            }
            out.extend_from_slice(text.as_bytes());
            out
        }
        DocEncoding::Utf16Le | DocEncoding::Utf16Be => {
            let le = enc == DocEncoding::Utf16Le;
            let mut out = Vec::with_capacity(text.len() * 2 + 2);
            out.extend_from_slice(if le { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] });
            for unit in text.encode_utf16() {
                out.extend_from_slice(&if le {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                });
            }
            out
        }
        DocEncoding::Utf32Le | DocEncoding::Utf32Be => {
            let le = enc == DocEncoding::Utf32Le;
            let mut out = Vec::with_capacity(text.len() * 4 + 4);
            out.extend_from_slice(if le {
                &[0xFF, 0xFE, 0x00, 0x00]
            } else {
                &[0x00, 0x00, 0xFE, 0xFF]
            });
            for c in text.chars() {
                let unit = c as u32;
                out.extend_from_slice(&if le {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                });
            }
            out
        }
        DocEncoding::Gbk => {
            // Prefer plain GBK bytes; only fall back to GB18030
            // (4-byte sequences) for characters GBK cannot represent,
            // so nothing is silently replaced.
            let (gbk, _, had_errors) = encoding_rs::GBK.encode(text);
            if !had_errors {
                return gbk.into_owned();
            }
            let (gb18030, _, _) = encoding_rs::GB18030.encode(text);
            gb18030.into_owned()
        }
    }
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| {
            if little_endian {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    // A trailing odd byte (truncated file) is dropped rather than
    // failing the whole open.
    char::decode_utf16(units)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Detect BOM-less UTF-16 from the NUL-byte distribution.
///
/// Only pairs whose non-NUL byte is printable ASCII (or tab /
/// newline / CR) count: in real UTF-16 the NULs come from ASCII
/// markup, while a stray NUL inside UTF-8/GBK text usually sits
/// next to a high byte. The pattern must also be strong — at
/// least four one-sided pairs and an 8:1 majority — so a UTF-8
/// document containing one or two NUL bytes (which the old
/// "a single pair counts" rule misdetected, corrupting the file
/// on save) stays UTF-8. Short BOM-less UTF-16 files with almost
/// no ASCII fall through to the plausibility comparison below;
/// anything still ambiguous is treated as UTF-8/GBK, never
/// UTF-16.
fn sniff_utf16_no_bom(bytes: &[u8]) -> Option<DocEncoding> {
    // Odd length is allowed: a truncated UTF-16 file is damaged,
    // not a different encoding — the sample uses whole pairs and
    // the caller warns via `utf16_damaged`.
    if bytes.len() < 8 {
        return None;
    }
    // Sample at most the first 8 KiB (whole pairs only).
    let sample = &bytes[..bytes.len().min(8192) & !1];
    let is_ascii = |b: u8| matches!(b, 0x09 | 0x0A | 0x0D | 0x20..=0x7E);
    let (mut le_like, mut be_like) = (0usize, 0usize);
    // Distinct ASCII bytes on each side: real UTF-16 prose uses
    // several (letters, space, newline, markup), while the
    // pathological `a\0` repeated file that used to be destroyed
    // by this sniff has exactly one.
    let (mut le_seen, mut be_seen) = ([false; 128], [false; 128]);
    for pair in sample.chunks_exact(2) {
        match (pair[0] == 0, pair[1] == 0) {
            (false, true) if is_ascii(pair[0]) => {
                le_like += 1;
                le_seen[pair[0] as usize] = true;
            }
            (true, false) if is_ascii(pair[1]) => {
                be_like += 1;
                be_seen[pair[1] as usize] = true;
            }
            _ => {}
        }
    }
    let distinct = |seen: &[bool; 128]| seen.iter().filter(|&&v| v).count();
    if le_like >= 4 && le_like >= be_like * 8 && distinct(&le_seen) >= 3 {
        Some(DocEncoding::Utf16Le)
    } else if be_like >= 4 && be_like >= le_like * 8 && distinct(&be_seen) >= 3 {
        Some(DocEncoding::Utf16Be)
    } else {
        None
    }
}

/// Plausibility score of decoded text, per character. Common
/// Hanzi and CJK punctuation score highest; replacement chars,
/// controls, private-use and unrelated scripts (the usual
/// fallout of decoding with the wrong encoding) score negative.
fn decode_plausibility(text: &str) -> f64 {
    let mut score = 0.0f64;
    let mut count = 0usize;
    for ch in text.chars() {
        count += 1;
        score += match ch {
            '\u{4E00}'..='\u{9FFF}' => 3.0, // common Hanzi
            '\u{3000}'..='\u{303F}' | '\u{FF00}'..='\u{FF65}' => 2.0,
            '\u{3400}'..='\u{4DBF}' => 0.5, // Hanzi extension A (rare)
            '\u{3040}'..='\u{30FF}' | '\u{AC00}'..='\u{D7AF}' => 1.0,
            '\t' | '\n' | '\r' => 1.0,
            c if c.is_ascii_graphic() || c == ' ' => 1.0,
            '\u{FFFD}' => -5.0,
            c if c.is_control() => -5.0,
            '\u{E000}'..='\u{F8FF}' => -4.0, // private use
            _ => -2.0,
        };
    }
    if count == 0 {
        return f64::NEG_INFINITY;
    }
    score / count as f64
}

/// Detect BOM-less UTF-16 with (almost) no ASCII markup — pure
/// CJK text has no NUL bytes to sniff. Decode as GB18030 and as
/// UTF-16LE/BE and pick UTF-16 only when it is decisively more
/// plausible than both alternatives: genuine GBK decoded as
/// UTF-16 yields a Hangul/PUA/rare-char mix that scores well
/// below real Hanzi text, and genuine UTF-16 decoded as GB18030
/// yields ASCII/rare-char garbage, so the margin separates them.
/// Anything short or ambiguous returns `None` (GBK wins).
fn sniff_utf16_pure_cjk(bytes: &[u8]) -> Option<DocEncoding> {
    // Need enough characters for the score to mean anything.
    // Odd length (truncated file) still sniffs on the whole-pair
    // sample; the caller warns via `utf16_damaged`.
    if bytes.len() < 8 {
        return None;
    }
    // GB18030 four-byte sequences (astral Hanzi/emoji) pair up
    // into plausible-looking UTF-16 CJK units; when they cover
    // most of the non-ASCII bytes this is GB18030, not UTF-16.
    // (Allowing odd lengths for truncated UTF-16 exposed this:
    // a pure astral GB18030 file plus newline is odd-length.)
    {
        let mut i = 0;
        let mut four = 0usize;
        while i + 4 <= bytes.len() {
            let b = &bytes[i..i + 4];
            if (0x81..=0xFE).contains(&b[0])
                && (0x30..=0x39).contains(&b[1])
                && (0x81..=0xFE).contains(&b[2])
                && (0x30..=0x39).contains(&b[3])
            {
                four += 4;
                i += 4;
            } else {
                i += 1;
            }
        }
        let non_ascii = bytes.iter().filter(|&&b| b >= 0x80).count();
        if four >= 8 && four >= non_ascii {
            return None;
        }
    }
    let sample = &bytes[..bytes.len().min(8192) & !1];
    let (gb_text, _, gb_errors) = encoding_rs::GB18030.decode(sample);
    let mut gb_score = decode_plausibility(&gb_text);
    if gb_errors {
        gb_score -= 1.0;
    }
    let le_score = decode_plausibility(&decode_utf16(sample, true));
    let be_score = decode_plausibility(&decode_utf16(sample, false));
    // The winning UTF-16 decode must look like real CJK text
    // (>= 2.5/char means mostly common Hanzi) and beat GB18030
    // and the other endianness by a full point per character.
    if le_score >= 2.5 && le_score > gb_score + 1.0 && le_score > be_score + 1.0 {
        Some(DocEncoding::Utf16Le)
    } else if be_score >= 2.5 && be_score > gb_score + 1.0 && be_score > le_score + 1.0 {
        Some(DocEncoding::Utf16Be)
    } else {
        None
    }
}

// -- v13 low-frequency editing helpers ------------------------------------

/// Is `first` a plain paragraph/heading line that heading
/// promote/demote/set may retitle? Fences, lists, quotes, tables,
/// math, HTML, rules, YAML and indented code are structural: adding
/// `###### ` to their first line would destroy the block, so they
/// are refused here (callers also check the parsed block kind).
fn heading_retitleable(first: &str) -> bool {
    let trimmed = first.trim_start_matches(' ');
    let indent = first.len() - trimmed.len();
    if indent >= 4 || first.starts_with('\t') {
        return false; // indented code
    }
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with("```")
        || trimmed.starts_with("~~~")
        || trimmed.starts_with("$$")
        || trimmed.starts_with("\\[")
        || trimmed.starts_with('>')
        || trimmed.starts_with('|')
        || trimmed.starts_with('<')
        || trimmed == "---"
        || trimmed == "***"
        || trimmed == "___"
        || trimmed.starts_with("[^")
    {
        return false;
    }
    if list_marker_len(trimmed).is_some() {
        return false;
    }
    // Table separator row (`| --- |` handled above; bare `--- | ---`).
    if trimmed.contains('|')
        && trimmed
            .split('|')
            .all(|c| {
                let c = c.trim();
                c.is_empty() || c.chars().all(|ch| ch == '-' || ch == ':')
            })
    {
        return false;
    }
    true
}

/// Promote (`delta = -1`, Ctrl+=) or demote (`delta = +1`, Ctrl+-)
/// the heading level of a block source. A paragraph promotes to H6
/// then up; demoting past H6 returns to a paragraph. Returns the new
/// source, or `None` when already at the limit (H1 promote) or when
/// the first line is not a paragraph/heading (see
/// [`heading_retitleable`]).
pub fn adjust_heading_level(source: &str, delta: i32) -> Option<String> {
    let (first, rest) = match source.find('\n') {
        Some(n) => (&source[..n], &source[n..]),
        None => (source, ""),
    };
    let first = first.strip_suffix('\r').unwrap_or(first);
    if !heading_retitleable(first) {
        return None;
    }
    let hashes = first.chars().take_while(|c| *c == '#').count();
    let is_heading = (1..=6).contains(&hashes)
        && (first[hashes..].starts_with([' ', '\t']) || first.len() == hashes);
    let level: i32 = if is_heading { hashes as i32 } else { 0 };
    let body = if is_heading {
        first[hashes..].trim_start_matches([' ', '\t'])
    } else {
        first
    };
    let new_level = if level == 0 {
        if delta < 0 { 6 } else { return None }
    } else {
        let n = level + delta;
        if n < 1 {
            return None;
        }
        if n > 6 { 0 } else { n }
    };
    // Preserve a CRLF ending on the first line.
    let cr = if source[..source.len() - rest.len()].ends_with('\r') {
        "\r"
    } else {
        ""
    };
    if new_level == 0 {
        Some(format!("{}{}{}", body, cr, rest))
    } else {
        Some(format!(
            "{} {}{}{}",
            "#".repeat(new_level as usize),
            body,
            cr,
            rest
        ))
    }
}

/// Set the heading level (`0` = paragraph) of a block source's
/// first line, with the same structural guard as
/// [`adjust_heading_level`]. `None` = refused / no change needed
/// is still returned as the (identical) source by callers' checks.
pub fn set_heading_level(source: &str, level: u8) -> Option<String> {
    let (first, rest) = match source.find('\n') {
        Some(n) => (&source[..n], &source[n..]),
        None => (source, ""),
    };
    let first = first.strip_suffix('\r').unwrap_or(first);
    if !heading_retitleable(first) {
        return None;
    }
    let hashes = first.chars().take_while(|c| *c == '#').count();
    let is_heading = (1..=6).contains(&hashes)
        && (first[hashes..].starts_with([' ', '\t']) || first.len() == hashes);
    let body = if is_heading {
        first[hashes..].trim_start_matches([' ', '\t'])
    } else {
        first.trim_start()
    };
    let cr = if source[..source.len() - rest.len()].ends_with('\r') {
        "\r"
    } else {
        ""
    };
    if level == 0 {
        Some(format!("{}{}{}", body, cr, rest))
    } else {
        Some(format!(
            "{} {}{}{}",
            "#".repeat(level.min(6) as usize),
            body,
            cr,
            rest
        ))
    }
}

/// Indent (Ctrl+]) or outdent (Ctrl+[) every list line in `source`
/// by two spaces. Non-list lines are left alone; list lines inside
/// a quote (`> - a`) indent inside the quote; lines inside a fenced
/// code block are never touched. Line endings (LF / CRLF) and a
/// trailing newline are preserved verbatim. Returns `None` when
/// nothing changed (e.g. outdenting a top-level list).
#[cfg(test)]
pub fn indent_list_lines(source: &str, outdent: bool) -> Option<String> {
    indent_list_lines_ex(source, outdent, 2, false)
}

/// Indent/outdent list lines by `width` (Typora default indent).
/// With `align`, the indent step aligns the item under the
/// previous item's text (its marker width: `1. ` -> 3) instead
/// of the fixed width.
pub fn indent_list_lines_ex(
    source: &str,
    outdent: bool,
    width: usize,
    align: bool,
) -> Option<String> {
    let mut changed = false;
    let mut in_fence: Option<u8> = None;
    // (indent, marker_len) of the previous list line, for align.
    let mut prev_marker: Option<(usize, usize)> = None;
    let mut out = String::with_capacity(source.len() + 16);
    for raw in source.split_inclusive('\n') {
        let (line, ending) = match raw.strip_suffix('\n') {
            Some(l) => match l.strip_suffix('\r') {
                Some(l) => (l, "\r\n"),
                None => (l, "\n"),
            },
            None => (raw, ""),
        };
        let trimmed = line.trim_start_matches([' ', '\t']);
        let fence_ch = if trimmed.starts_with("```") {
            Some(b'`')
        } else if trimmed.starts_with("~~~") {
            Some(b'~')
        } else {
            None
        };
        if let Some(ch) = fence_ch {
            match in_fence {
                None => in_fence = Some(ch),
                Some(open) if open == ch => in_fence = None,
                _ => {}
            }
            out.push_str(line);
            out.push_str(ending);
            continue;
        }
        if in_fence.is_some() {
            out.push_str(line);
            out.push_str(ending);
            continue;
        }
        // Split off quote containers (`> > - a`): indent applies to
        // the innermost list line, after the quote markers.
        let mut rest = line;
        let mut quote_prefix = String::new();
        loop {
            let t = rest.trim_start_matches([' ', '\t']);
            let ind = &rest[..rest.len() - t.len()];
            if let Some(q) = t.strip_prefix('>') {
                quote_prefix.push_str(ind);
                quote_prefix.push_str("> ");
                rest = q.strip_prefix(' ').unwrap_or(q);
            } else {
                break;
            }
        }
        let inner_trimmed = rest.trim_start_matches([' ', '\t']);
        let indent = rest.len() - inner_trimmed.len();
        if list_marker_len(inner_trimmed).is_none()
            && inner_trimmed != "-"
            && inner_trimmed != "*"
            && inner_trimmed != "+"
        {
            out.push_str(line);
            out.push_str(ending);
            continue;
        }
        let marker_len = list_marker_len(inner_trimmed).unwrap_or(2);
        if outdent {
            if indent == 0 {
                out.push_str(line);
            } else {
                changed = true;
                // Remove up to `width` spaces, or one tab.
                let remove = if rest.starts_with('\t') {
                    1
                } else {
                    indent.min(width.max(1))
                };
                out.push_str(&quote_prefix);
                out.push_str(&rest[remove..]);
            }
        } else {
            changed = true;
            // Align: step = previous item's marker width when
            // this line sits at or above its level.
            let step = if align {
                match prev_marker {
                    Some((p_indent, p_marker)) if indent <= p_indent => {
                        p_marker.max(1)
                    }
                    _ => width.max(1),
                }
            } else {
                width.max(1)
            };
            out.push_str(&quote_prefix);
            out.push_str(&" ".repeat(step));
            out.push_str(rest);
        }
        prev_marker = Some((indent, marker_len));
        out.push_str(ending);
    }
    if changed {
        Some(out)
    } else {
        None
    }
}

/// Map a byte cursor through a line-wise rewrite (heading retitle,
/// list indent) that keeps the line count: lines before the cursor
/// shift it by their length delta; on the cursor's own line the
/// delta applies only when the cursor is past the line start, so
/// the cursor stays on the same character.
pub fn map_cursor_after_line_rewrite(old: &str, new: &str, cursor: usize) -> usize {
    let cursor = cursor.min(old.len());
    let old_lines: Vec<&str> = old.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = new.split_inclusive('\n').collect();
    if old_lines.len() != new_lines.len() {
        // Fall back to a common prefix/suffix mapping.
        let mut pre = 0;
        while pre < old.len().min(new.len())
            && old.as_bytes()[pre] == new.as_bytes()[pre]
        {
            pre += 1;
        }
        if cursor <= pre {
            return cursor.min(new.len());
        }
        let shift = new.len() as i64 - old.len() as i64;
        return (cursor as i64 + shift).clamp(0, new.len() as i64) as usize;
    }
    let mut offset = 0usize;
    let mut shift: i64 = 0;
    for (o, n) in old_lines.iter().zip(new_lines.iter()) {
        let line_end = offset + o.len();
        if cursor < line_end || (cursor == line_end && o.ends_with('\n')) {
            if cursor > offset {
                shift += n.len() as i64 - o.len() as i64;
            }
            break;
        }
        if cursor == line_end {
            shift += n.len() as i64 - o.len() as i64;
            break;
        }
        shift += n.len() as i64 - o.len() as i64;
        offset = line_end;
    }
    (cursor as i64 + shift).clamp(0, new.len() as i64) as usize
}

/// Byte range of the line containing `byte_pos` (without the newline).
pub fn line_range_at(text: &str, byte_pos: usize) -> std::ops::Range<usize> {
    let pos = byte_pos.min(text.len());
    let start = text[..pos].rfind('\n').map(|n| n + 1).unwrap_or(0);
    let end = text[pos..]
        .find('\n')
        .map(|n| pos + n)
        .unwrap_or(text.len());
    start..end
}

/// Byte range of the word at `byte_pos`, with the same
/// granularity as double-click selection
/// (`crate::docsel::word_range_at`: ICU segmentation when
/// available, script-class runs otherwise). When the cursor
/// sits on whitespace or punctuation, the following word on
/// the line is chosen; `None` when there is none.
pub fn word_range_at(text: &str, byte_pos: usize) -> Option<std::ops::Range<usize>> {
    fn is_word(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }
    let mut pos = byte_pos.min(text.len());
    while pos > 0 && !text.is_char_boundary(pos) {
        pos -= 1;
    }
    // Cursor on a word char (or just after one): expand around it.
    let anchor = if text[pos..].chars().next().is_some_and(is_word) {
        Some(pos)
    } else if pos > 0 && text[..pos].chars().next_back().is_some_and(is_word) {
        Some(pos - text[..pos].chars().next_back().unwrap().len_utf8())
    } else {
        // Skip forward to the next word on the same line.
        let line = line_range_at(text, pos);
        text[pos..line.end]
            .char_indices()
            .find(|(_, c)| is_word(*c))
            .map(|(i, _)| pos + i)
    }?;
    let range = crate::docsel::word_range_at(text, anchor);
    (range.start < range.end).then_some(range)
}

/// Word-count source, Typora-calibrated (D-79; re-measured
/// 2026-12-15 against Typora 1.14.9 with single-construct probe
/// documents plus the four compare fixtures, all exact):
/// words are counted over the raw Markdown source — link/image
/// destinations and titles, HTML tag names, YAML, fence info
/// strings and table cells all count — with these sampled
/// exceptions:
/// - ordered-list markers (`1.` / `2)`) and the task checkbox
///   `[x]` do not count (CSS counters / checkbox inputs);
/// - an emoji shortcode (`:smile:`) adds two words on top of
///   its name (the rendered astral glyph);
/// - a footnote reference whose definition exists adds one;
/// - a paragraph holding both a footnote reference and a link
///   adds one more;
/// - a multi-line blockquote group (callouts included)
///   containing `**bold**` adds one;
/// - each mermaid flowchart edge label (`-->|Yes|`) adds one.
/// The additions are emitted as dummy words at the end.
/// Chars and lines are the raw source's UTF-16 length and
/// `\n + 1` (see `compute_doc_stats`).
pub fn stats_word_source(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut extra = 0usize;
    let mut in_fence = false;
    let mut fence_mermaid = false;
    // Footnote labels defined anywhere in the document.
    let mut defs: Vec<&str> = Vec::new();
    for line in text.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("[^") {
            if let Some(end) = rest.find("]:") {
                defs.push(&rest[..end]);
            }
        }
    }
    // Blockquote-group state (consecutive `>` lines).
    let mut quote_lines = 0usize;
    let mut quote_bold = false;
    // Paragraph state (blank-line separated, outside fences).
    let mut para_footnote = false;
    let mut para_link = false;
    let flush_quote = |lines: &mut usize, bold: &mut bool, extra: &mut usize| {
        if *lines >= 2 && *bold {
            *extra += 1;
        }
        *lines = 0;
        *bold = false;
    };
    let flush_para = |foot: &mut bool, link: &mut bool, extra: &mut usize| {
        if *foot && *link {
            *extra += 1;
        }
        *foot = false;
        *link = false;
    };
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let trimmed = content.trim_start();
        let is_fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if is_fence {
            flush_quote(&mut quote_lines, &mut quote_bold, &mut extra);
            flush_para(&mut para_footnote, &mut para_link, &mut extra);
            if !in_fence {
                let info = trimmed.trim_start_matches(['`', '~']).trim();
                fence_mermaid = info == "mermaid";
            }
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            if fence_mermaid {
                // Edge labels: `-->|Yes|` / `--- |Yes|`.
                let mut rest = content;
                while let Some(pos) = rest.find("--") {
                    rest = &rest[pos + 2..];
                    let r = rest.trim_start_matches(['-', '>', '.', '=']);
                    if let Some(r) = r.strip_prefix('|') {
                        if let Some(end) = r.find('|') {
                            if end > 0 {
                                extra += 1;
                            }
                            rest = &r[end + 1..];
                            continue;
                        }
                    }
                }
            }
            out.push_str(line);
            continue;
        }
        if content.trim().is_empty() {
            flush_quote(&mut quote_lines, &mut quote_bold, &mut extra);
            flush_para(&mut para_footnote, &mut para_link, &mut extra);
            out.push_str(line);
            continue;
        }
        // Blockquote group tracking.
        let after_indent = content.trim_start_matches(' ');
        if let Some(q) = after_indent.strip_prefix('>') {
            if !q.trim().trim_start_matches('>').trim().is_empty() {
                quote_lines += 1;
            }
            if content.contains("**") {
                quote_bold = true;
            }
        } else {
            flush_quote(&mut quote_lines, &mut quote_bold, &mut extra);
        }
        // Emoji shortcodes: `:name:` (name starts with a letter
        // or underscore, then word chars / `+` / `-`).
        {
            let bytes = content.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b':'
                    && i + 1 < bytes.len()
                    && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
                {
                    let mut j = i + 1;
                    while j < bytes.len()
                        && (bytes[j].is_ascii_alphanumeric()
                            || matches!(bytes[j], b'_' | b'+' | b'-'))
                    {
                        j += 1;
                    }
                    if j > i + 2 && j < bytes.len() && bytes[j] == b':' {
                        extra += 2;
                        i = j + 1;
                        continue;
                    }
                }
                i += 1;
            }
        }
        // Footnote references (not the definition line itself).
        {
            let is_def = trimmed.starts_with("[^") && trimmed.contains("]:");
            if !is_def {
                let mut rest = content;
                while let Some(pos) = rest.find("[^") {
                    rest = &rest[pos + 2..];
                    if let Some(end) = rest.find(']') {
                        if defs.contains(&&rest[..end]) {
                            extra += 1;
                            para_footnote = true;
                        }
                        rest = &rest[end + 1..];
                    } else {
                        break;
                    }
                }
            }
            if content.contains("](") {
                para_link = true;
            }
        }
        // Strip the ordered-list marker and task checkbox so
        // they do not count; keep everything else verbatim.
        out.push_str(&strip_list_marker(content));
        out.push_str(&line[content.len()..]);
    }
    flush_quote(&mut quote_lines, &mut quote_bold, &mut extra);
    flush_para(&mut para_footnote, &mut para_link, &mut extra);
    for _ in 0..extra {
        out.push_str(" x");
    }
    out
}

/// Remove a leading ordered-list marker (`1.` / `2)`) and/or a
/// task checkbox `[x]` after a list marker, preserving indent
/// and any blockquote prefixes. Other lines pass through.
fn strip_list_marker(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut i = 0;
    // Indent and blockquote prefixes.
    loop {
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'>' {
            i += 1;
            continue;
        }
        break;
    }
    let mut remove: Vec<(usize, usize)> = Vec::new();
    // Ordered marker: digits then `.` or `)` then space.
    let digit_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let ordered = i > digit_start
        && i < bytes.len()
        && matches!(bytes[i], b'.' | b')')
        && bytes.get(i + 1).is_some_and(|b| *b == b' ');
    if ordered {
        remove.push((digit_start, i));
        i += 2;
    } else {
        i = digit_start;
        // Unordered marker.
        if i < bytes.len()
            && matches!(bytes[i], b'-' | b'*' | b'+')
            && bytes.get(i + 1).is_some_and(|b| *b == b' ')
        {
            i += 2;
        } else {
            return line.to_string();
        }
    }
    while i < bytes.len() && bytes[i] == b' ' {
        i += 1;
    }
    // Task checkbox `[x]` / `[X]` followed by space or EOL.
    if i + 2 < bytes.len()
        && bytes[i] == b'['
        && matches!(bytes[i + 1], b'x' | b'X')
        && bytes[i + 2] == b']'
        && bytes.get(i + 3).is_none_or(|b| *b == b' ')
    {
        remove.push((i + 1, i + 2));
    }
    if remove.is_empty() {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len());
    let mut last = 0;
    for (s, e) in remove {
        out.push_str(&line[last..s]);
        out.push(' ');
        last = e;
    }
    out.push_str(&line[last..]);
    out
}

/// Text a cross-block document selection is counted over
/// (dyn11-b, Typora 1.14.9 measured 2026-12-18): the source
/// slice verbatim — inline markers, list markers and blank
/// lines included, like the total count — except the block
/// syntax Typora's selection text does not carry:
/// - code fence lines (opening fence with its info string and
///   the closing fence) are dropped, so the language tag is
///   not a selected word (total count still includes it);
/// - table separator rows are dropped and table rows lose
///   their outer pipes (`| Column A | Column B |` counts as
///   `Column A | Column B`).
/// Trailing whitespace is trimmed. Measured against Typora
/// drag selections: rich.md paragraph→list→code→table-header
/// 38 words / 239 chars (this transform: 38 / 240),
/// paragraph+table 11 / 58 (exact), paragraph+list and
/// list-only exact, paragraph-only unchanged. The drag
/// endpoint itself already matched Typora (pointer above the
/// header row in column B lands at the B cell start in both;
/// inside the row both map by character) — the R20-R22
/// "whole-cell snap" candidate was this counting basis, not
/// endpoint mapping.
pub fn selection_stats_text(slice: &str) -> String {
    let mut out = String::with_capacity(slice.len());
    let mut in_fence = false;
    for line in slice.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let newline = &line[content.len()..];
        let trimmed = content.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        // Table separator row: only pipes, dashes, colons and
        // spaces, with at least one dash.
        let t = trimmed.trim();
        if t.contains('|')
            && t.contains('-')
            && t.chars()
                .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
        {
            continue;
        }
        // Table row: drop the outer pipes (and one padding
        // space inside each), keep the inner separators.
        if t.starts_with('|') && t.matches('|').count() >= 2 {
            let mut row = t;
            row = row.strip_prefix('|').unwrap_or(row);
            row = row.strip_prefix(' ').unwrap_or(row);
            if let Some(stripped) = row.strip_suffix('|') {
                row = stripped.strip_suffix(' ').unwrap_or(stripped);
            }
            out.push_str(row);
            out.push_str(newline);
            continue;
        }
        out.push_str(line);
    }
    out.trim_end().to_string()
}

pub fn strip_markdown_for_stats(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            if !in_fence {
                let info = trimmed.trim_start_matches(['`', '~']).trim();
                if !info.is_empty() {
                    out.push_str(info);
                    out.push('\n');
                }
            }
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        // Table separator rows carry no words.
        let t = trimmed.trim_matches('|');
        if !t.is_empty()
            && t.split('|').all(|c| {
                let c = c.trim();
                !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':')
            })
        {
            continue;
        }
        let mut s = trimmed;
        // Heading / quote / list markers.
        loop {
            let before = s;
            s = s.trim_start_matches('#').trim_start_matches('>');
            s = s.trim_start();
            if let Some(rest) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")).or_else(|| s.strip_prefix("+ ")) {
                s = rest;
            } else {
                let digits = s.chars().take_while(|c| c.is_ascii_digit()).count();
                if digits > 0 && (s[digits..].starts_with(". ") || s[digits..].starts_with(") ")) {
                    s = &s[digits + 2..];
                }
            }
            if s == before {
                break;
            }
        }
        // Inline: drop link/image destinations and HTML tags,
        // keep the visible text. Byte-wise scan (v14): the old
        // version collected a Vec<char> for every line, which
        // made the status-bar stats of a 5 MB document cost
        // ~40 ms on the first frame. Every marker byte is ASCII
        // and UTF-8 continuation bytes never alias ASCII, so
        // ordinary runs (including multi-byte text) copy through
        // as slices; only the inside of a `<...>` candidate is
        // examined char-wise, exactly as before.
        let bytes = s.as_bytes();
        let mut i = 0;
        let mut run = 0; // start of the pending ordinary run
        while i < bytes.len() {
            match bytes[i] {
                b']' if bytes.get(i + 1) == Some(&b'(') => {
                    out.push_str(&s[run..i]);
                    // Keep the destination text: Typora counts it
                    // (`[link text](https://example.com/some/path)`
                    // adds https + example.com/some/path; sampled
                    // v18). Only the `](` … `)` punctuation drops.
                    i += 2;
                    let dest_start = i;
                    let mut depth = 1;
                    while i < bytes.len() && depth > 0 {
                        match bytes[i] {
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            _ => {}
                        }
                        i += 1;
                    }
                    let dest_end = if depth == 0 { i - 1 } else { i };
                    out.push(' ');
                    out.push_str(&s[dest_start..dest_end]);
                    out.push(' ');
                    run = i;
                }
                b'<' => {
                    // Only real markup is dropped: a tag needs a
                    // letter (or `/letter`) right after `<` and a
                    // name of 2+ chars, attributes, or a closing
                    // slash — so comparisons (`a < b and c > d`) and
                    // `a<b>c` keep their text. Autolinks keep the
                    // visible URL/address.
                    match bytes[i..].iter().position(|b| *b == b'>') {
                        Some(end) => {
                            let inner = &s[i + 1..i + end];
                            let inner_t = inner.trim();
                            let is_autolink = !inner_t.contains(char::is_whitespace)
                                && (inner_t.contains("://") || inner_t.contains('@'));
                            // A tag starts immediately: `< b … >`
                            // (comparison) has a space after `<`.
                            let tag_body = inner.strip_prefix('/').unwrap_or(inner);
                            let name_len = tag_body
                                .chars()
                                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                                .count();
                            let is_tag = name_len > 0
                                && tag_body.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                                && (name_len >= 2
                                    || inner.starts_with('/')
                                    || inner.contains(char::is_whitespace)
                                    || inner.ends_with('/'));
                            if is_autolink {
                                out.push_str(&s[run..i]);
                                out.push_str(inner_t);
                                out.push(' ');
                                i += end + 1;
                                run = i;
                            } else if is_tag {
                                out.push_str(&s[run..i]);
                                i += end + 1;
                                out.push(' ');
                                run = i;
                            } else {
                                i += 1; // '<' stays in the run
                            }
                        }
                        None => {
                            i += 1; // '<' stays in the run
                        }
                    }
                }
                b'`' | b'*' | b'~' | b'|' => {
                    out.push_str(&s[run..i]);
                    out.push(' ');
                    i += 1;
                    run = i;
                }
                _ => {
                    i += 1;
                }
            }
        }
        out.push_str(&s[run..]);
        out.push('\n');
    }
    out
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_stats_text_drops_fence_and_table_syntax() {
        // dyn11-b: Typora 1.14.9 drag-selection counts
        // (2026-12-18). The rich.md cross-block drag
        // (paragraph→list→code→table header, focus at the
        // Column B cell start) reads 38 words / 239 chars in
        // Typora; the raw source slice is 259 chars and
        // counts the fence language as a 39th word.
        let slice = "paragraph with **boldword** and plain text following it for selection and cursor tests in the editor area.\n\n- First list item alpha\n- Second list item beta\n- Third list item gamma\n\n```python\ndef sample_function(value):\n    return value + 42\n```\n\n| Column A | ";
        let text = selection_stats_text(slice);
        assert!(!text.contains("python"), "fence info dropped: {text}");
        assert!(!text.contains("```"), "fence lines dropped: {text}");
        assert!(text.ends_with("Column A"), "outer pipes dropped: {text}");
        assert_eq!(text.encode_utf16().count(), 240);
        // Paragraph + table, whole table selected: Typora
        // 11 words / 58 chars, exact.
        let table = selection_stats_text(
            "Alpha beta gamma.\n\n| Column A | Column B |\n| --- | --- |\n| cell one | cell two |\n",
        );
        assert_eq!(
            table,
            "Alpha beta gamma.\n\nColumn A | Column B\ncell one | cell two"
        );
        assert_eq!(table.encode_utf16().count(), 58);
        // Paragraph + fence: fence language is not a word.
        let fence = selection_stats_text(
            "Alpha beta gamma.\n\n```python\ncode line here\n```\n",
        );
        assert_eq!(fence, "Alpha beta gamma.\n\ncode line here");
        // No fence/table syntax: slice verbatim (inline and
        // list markers kept), trailing newline trimmed.
        assert_eq!(
            selection_stats_text("- First item alpha\n- Second item beta\n"),
            "- First item alpha\n- Second item beta"
        );
        assert_eq!(
            selection_stats_text("paragraph with **boldword** and plain"),
            "paragraph with **boldword** and plain"
        );
        // A pipe line inside a code fence is code, not a
        // table row; a partial table row keeps inner pipes.
        assert_eq!(
            selection_stats_text("```\n| a | b |\n```\n"),
            "| a | b |"
        );
        assert_eq!(
            selection_stats_text("| Column A | Column B | Colu"),
            "Column A | Column B | Colu"
        );
    }

    #[test]
    fn proxy_selection_by_scheme_and_bypass() {
        let env = |pairs: &[(&str, &str)]| {
            let map: std::collections::HashMap<String, String> = pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            move |name: &str| map.get(name).cloned()
        };
        let p = "http://proxy.invalid:8080";
        // https prefers the https pair, lowercase first.
        let get = env(&[("HTTPS_PROXY", "http://upper.invalid"), ("https_proxy", p)]);
        assert_eq!(
            proxy_for_url("https://example.com/x", &get).as_deref(),
            Some(p)
        );
        // A lone HTTP_PROXY still covers https (fallback pair).
        let get = env(&[("HTTP_PROXY", p)]);
        assert_eq!(
            proxy_for_url("https://example.com/x", &get).as_deref(),
            Some(p)
        );
        // http prefers the http pair.
        let get = env(&[("https_proxy", "http://s.invalid"), ("http_proxy", p)]);
        assert_eq!(proxy_for_url("http://example.com/x", &get).as_deref(), Some(p));
        // No proxy configured: direct.
        assert_eq!(proxy_for_url("https://example.com/x", &env(&[])), None);
        // Empty value counts as unset.
        assert_eq!(
            proxy_for_url("https://example.com/x", &env(&[("https_proxy", "  ")])),
            None
        );
        // Loopback always bypasses (local test servers).
        let get = env(&[("http_proxy", p), ("https_proxy", p)]);
        for url in [
            "http://127.0.0.1:18700/img.png",
            "http://localhost:8080/",
            "http://[::1]:8080/",
        ] {
            assert_eq!(proxy_for_url(url, &get), None, "{url}");
        }
        // NO_PROXY: exact, subdomain, leading dot, port, wildcard.
        let get = env(&[("https_proxy", p), ("NO_PROXY", "example.com, .internal:8443")]);
        assert_eq!(proxy_for_url("https://example.com/x", &get), None);
        assert_eq!(proxy_for_url("https://api.example.com/x", &get), None);
        assert_eq!(proxy_for_url("https://host.internal/x", &get), None);
        assert_eq!(
            proxy_for_url("https://other.org/x", &get).as_deref(),
            Some(p)
        );
        let get = env(&[("https_proxy", p), ("no_proxy", "*")]);
        assert_eq!(proxy_for_url("https://example.com/x", &get), None);
        // Userinfo/port in the URL do not confuse host parsing.
        let get = env(&[("https_proxy", p), ("NO_PROXY", "example.com")]);
        assert_eq!(
            proxy_for_url("https://user:pw@example.com:8443/x", &get),
            None
        );
    }

    #[test]
    fn natural_sort_orders_numbers_numerically() {
        let mut names = vec!["file10.md", "file2.md", "file1.md"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, vec!["file1.md", "file2.md", "file10.md"]);
    }


    #[test]
    fn wrap_paste_for_block_inline_and_block() {
        // Inline content: unchanged.
        assert_eq!(wrap_paste_for_block("hello ", 6, "**world**"), "**world**");
        // A heading mid-paragraph goes on its own lines.
        assert_eq!(
            wrap_paste_for_block("hello world", 5, "# Title"),
            "\n\n# Title\n"
        );
        // At the start of an empty buffer: no leading newlines.
        assert_eq!(wrap_paste_for_block("", 0, "# Title"), "# Title");
        // After a blank line: no extra newlines.
        assert_eq!(
            wrap_paste_for_block("para\n\n", 6, "# Title"),
            "# Title"
        );
        // Multi-line content after text: blank line before, newline after.
        assert_eq!(
            wrap_paste_for_block("abc", 3, "- one\n- two"),
            "\n\n- one\n- two"
        );
    }

    #[test]
    fn table_indexed_edits() {
        let src = "| A | B |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |";
        // Insert a body row at index 1 (between the two body rows).
        let ins = table_insert_row_at(src, 1);
        assert_eq!(ins.lines().count(), 5);
        assert_eq!(ins.lines().nth(3).unwrap(), "|  |  |");
        // Delete the first body row.
        let del = table_delete_row_at(src, 0);
        assert!(del.contains("| 3 | 4 |") && !del.contains("| 1 | 2 |"));
        // Header + one body row: delete is refused.
        let one = "| A |\n| --- |\n| 1 |";
        assert_eq!(table_delete_row_at(one, 0), one);
        // Move the first body row to the end.
        let moved = table_move_row(src, 0, 1);
        assert!(moved.contains("| 3 | 4 |\n| 1 | 2 |"));
        assert_eq!(table_move_row(src, 0, 0), src);
        // Columns: insert at 1, delete at 0, move 0 -> 1 (with alignment).
        let src2 = "| A | B |\n| --- | ---: |\n| 1 | 2 |";
        let ins_c = table_insert_col_at(src2, 1);
        assert!(ins_c.lines().next().unwrap().matches('|').count() == 4);
        let del_c = table_delete_col_at(src2, 0);
        assert!(del_c.starts_with("| B |"));
        let moved_c = table_move_col(src2, 0, 1);
        assert!(moved_c.starts_with("| B | A |"));
        assert!(moved_c.contains("| ---: | --- |"), "alignment moves: {}", moved_c);
        // Explicit-left `:---` survives edits verbatim.
        let src3 = "| A | B |\n| :--- | :---: |\n| 1 | 2 |";
        assert!(table_add_row(src3).contains("| :--- | :---: |"));
        assert!(table_add_col(src3).contains("| :--- | :---: | --- |"));
    }

    #[test]
    fn table_cell_source_offset_lands_inside_clicked_cell() {
        let src = "| Header | Header |\n| --- | --- |\n| a | b |";
        // Header row (separator line skipped), left edge of cell 0.
        let off = table_cell_source_offset(src, 0, 0, 0.0).unwrap();
        assert_eq!(&src[off..off + 6], "Header");
        // Body cell (1, 0) clicked at its right edge: cursor after
        // "a", inside the cell — typing must not append after the
        // last row (the old `| a | b |ZZ` corruption).
        let off = table_cell_source_offset(src, 1, 0, 1.0).unwrap();
        let mut typed = src.to_string();
        typed.insert_str(off, "ZZ");
        assert_eq!(typed.lines().last().unwrap(), "| aZZ | b |");
        // Body cell (1, 1) centre.
        let off = table_cell_source_offset(src, 1, 1, 0.5).unwrap();
        assert!(src[..off].ends_with("| b") || src[..off].ends_with("| "), "{off}");
        assert!(off < src.len());
        // Proportional mapping inside longer content.
        let src2 = "| abcdefghij | x |\n| --- | --- |\n| 1 | 2 |";
        let off = table_cell_source_offset(src2, 0, 0, 0.5).unwrap();
        assert_eq!(&src2[..off], "| abcde");
        // Empty cell: cursor inside the segment, before its pipe.
        let src3 = "| A | B |\n| --- | --- |\n|  | 2 |";
        let off = table_cell_source_offset(src3, 1, 0, 0.5).unwrap();
        let mut typed = src3.to_string();
        typed.insert_str(off, "ZZ");
        assert_eq!(typed.lines().last().unwrap(), "|  ZZ| 2 |");
        // Escaped pipe is content, not a delimiter.
        let src4 = "| A \\| B | C |\n| --- | --- |\n| 1 | 2 |";
        let off = table_cell_source_offset(src4, 0, 1, 0.0).unwrap();
        assert_eq!(&src4[off..off + 1], "C");
        // No leading/trailing pipes.
        let src5 = "A | B\n--- | ---\n1 | 2";
        let off = table_cell_source_offset(src5, 1, 1, 0.0).unwrap();
        assert_eq!(&src5[off..], "2");
        // CJK content: offset stays on a char boundary.
        let src6 = "| 中文标题 | B |\n| --- | --- |\n| 1 | 2 |";
        let off = table_cell_source_offset(src6, 0, 0, 0.5).unwrap();
        assert!(src6.is_char_boundary(off));
        assert_eq!(&src6[..off], "| 中文");
        // Out of range.
        assert_eq!(table_cell_source_offset(src, 5, 0, 0.5), None);
        assert_eq!(table_cell_source_offset(src, 0, 5, 0.5), None);
    }

    #[test]
    fn rewrite_fence_lang_at_nested() {
        // Top-level fence.
        let text = "```\ncode\n```\n";
        let (range, line) = rewrite_fence_lang_at(text, 0, text.len(), "rust").unwrap();
        assert_eq!(&text[range], "```");
        assert_eq!(line, "```rust");
        // Clearing to text.
        let text = "```python\ncode\n```\n";
        let (_, line) = rewrite_fence_lang_at(text, 0, text.len(), "text").unwrap();
        assert_eq!(line, "```");
        // Nested in a list: prefix preserved, fence found past
        // the item line.
        let text = "- item\n\n  ```js\n  x\n  ```\n";
        let start = text.find("```js").unwrap();
        let (range, line) =
            rewrite_fence_lang_at(text, start, text.len(), "ts").unwrap();
        assert_eq!(&text[range], "  ```js");
        assert_eq!(line, "  ```ts");
        // Nested in a quote.
        let text = "> ```go\n> x\n> ```\n";
        let (_, line) = rewrite_fence_lang_at(text, 0, text.len(), "rust").unwrap();
        assert_eq!(line, "> ```rust");
        // Indented / HTML code: no fence.
        assert_eq!(rewrite_fence_lang_at("    code\n", 0, 9, "rust"), None);
        assert_eq!(rewrite_fence_lang_at("<pre>x</pre>", 0, 12, "rust"), None);
    }

    #[test]
    fn table_align_and_ragged_pad() {
        let src = "| A | B | C |\n| :--- | --- | ---: |\n| 1 | 2 | 3 |";
        let out = table_set_col_align(src, 1, ":---:");
        assert!(out.contains("| :--- | :-: | ---: |"), "{out}");
        // dyn21 B (R32): Typora writes three-character tokens —
        // right-align `--:`, not `---:` (one byte shorter);
        // left/center follow the same form, other columns keep
        // their raw tokens.
        assert!(table_set_col_align(src, 0, "---:").contains("| --: | --- | ---: |"));
        assert!(table_set_col_align(src, 0, ":---").contains("| :-- | --- | ---: |"));
        // Out-of-range column: unchanged.
        assert_eq!(table_set_col_align(src, 9, ":---:"), src);
        // Ragged row pads surgically; other lines byte-identical.
        let src = "| A | B | C |\n| --- | --- | --- |\n| 1 |\n| 4 | 5 | 6 |";
        let (out, cursor) = table_pad_ragged_row(src, 1, 3).expect("pad");
        assert_eq!(
            out,
            "| A | B | C |\n| --- | --- | --- |\n| 1 |  |  |\n| 4 | 5 | 6 |"
        );
        // Cursor inside the first padded cell: typing lands there.
        let mut typed = out.clone();
        typed.insert_str(cursor, "ZZ");
        assert!(typed.contains("| 1 | ZZ |  |"), "{typed}");
        // No trailing pipe form.
        let src = "| A | B |\n| --- | --- |\n| 1";
        let (out, _) = table_pad_ragged_row(src, 1, 2).expect("pad");
        assert_eq!(out.lines().last().unwrap(), "| 1 |  |");
        // Already full / missing row: None.
        assert_eq!(table_pad_ragged_row(src, 0, 2), None);
        assert_eq!(table_pad_ragged_row(src, 9, 2), None);
    }

    #[test]
    fn fenced_code_detection() {
        let text = "para\n\n```rust\nfn main() {}\n```\n\nafter\n";
        assert!(!in_fenced_code(text, 2));
        assert!(in_fenced_code(text, 8)); // fence line
        assert!(in_fenced_code(text, 16)); // code line
        assert!(in_fenced_code(text, 30)); // closing fence
        assert!(!in_fenced_code(text, 36));
        let tilde = "~~~\ncode\n~~~\ntext\n";
        assert!(in_fenced_code(tilde, 5));
        assert!(!in_fenced_code(tilde, 15));
        // Unclosed fence: everything after is code.
        assert!(in_fenced_code("```\ncode\nmore\n", 12));
        // Indented code is not fenced code.
        assert!(!in_fenced_code("para\n\n    code\n", 10));
    }

    #[test]
    fn typing_transforms() {
        // Auto-pair brackets and quotes, cursor between.
        assert_eq!(
            typing_transform("x", "x(", true, false, None),
            Some(("x()".to_string(), 2))
        );
        assert_eq!(
            typing_transform("", "[", true, false, None),
            Some(("[]".to_string(), 1))
        );
        assert_eq!(
            typing_transform("a", "a\"", true, false, None),
            Some(("a\"\"".to_string(), 2))
        );
        // Typing the closer over the auto-inserted one skips it.
        assert_eq!(
            typing_transform("x()", "x())", true, false, None),
            None,
            "insertion at end is not a skip"
        );
        assert_eq!(
            typing_transform("(a)", "(a))", true, false, None),
            None
        );
        // Apostrophe in a word is not paired.
        assert_eq!(typing_transform("don", "don'", true, false, None), None);
        // Off means off.
        assert_eq!(typing_transform("x", "x(", false, false, None), None);
        // Tab expands to the configured width.
        assert_eq!(
            typing_transform("a", "a\t", false, false, Some(4)),
            Some(("a    ".to_string(), 5))
        );
        assert_eq!(typing_transform("a", "a\t", false, false, None), None);
        // Smart punctuation.
        assert_eq!(
            typing_transform("a-", "a--", false, true, None),
            Some(("a\u{2013}".to_string(), 2))
        );
        assert_eq!(
            typing_transform("a\u{2013}", "a\u{2013}-", false, true, None),
            Some(("a\u{2014}".to_string(), 2))
        );
        assert_eq!(
            typing_transform("wait..", "wait...", false, true, None),
            Some(("wait\u{2026}".to_string(), 5))
        );
        assert_eq!(
            typing_transform("say ", "say \"", false, true, None),
            Some(("say \u{201c}".to_string(), 5))
        );
        assert_eq!(
            typing_transform("don", "don'", false, true, None),
            Some(("don\u{2019}".to_string(), 4))
        );
        // Smart + auto-pair: curly pair.
        assert_eq!(
            typing_transform("", "\"", true, true, None),
            Some(("\u{201c}\u{201d}".to_string(), 1))
        );
        // Paste / deletion / replacement: no transform.
        assert_eq!(typing_transform("a", "a(bc", true, true, Some(4)), None);
        assert_eq!(typing_transform("abc", "ab", true, true, Some(4)), None);
        assert_eq!(typing_transform("abc", "axc", true, true, Some(4)), None);
        // Enter continuation: unordered / ordered / task / quote.
        assert_eq!(
            typing_transform("- item", "- item\n", false, false, None),
            Some(("- item\n- ".to_string(), 9))
        );
        assert_eq!(
            typing_transform("3. item", "3. item\n", false, false, None),
            Some(("3. item\n4. ".to_string(), 11))
        );
        assert_eq!(
            typing_transform("9) item", "9) item\n", false, false, None),
            Some(("9) item\n10) ".to_string(), 12))
        );
        assert_eq!(
            typing_transform("- [x] done", "- [x] done\n", false, false, None),
            Some(("- [x] done\n- [ ] ".to_string(), 17))
        );
        assert_eq!(
            typing_transform("  - nested", "  - nested\n", false, false, None),
            Some(("  - nested\n  - ".to_string(), 15))
        );
        assert_eq!(
            typing_transform("> quoted", "> quoted\n", false, false, None),
            Some(("> quoted\n> ".to_string(), 11))
        );
        assert_eq!(
            typing_transform("> - item", "> - item\n", false, false, None),
            Some(("> - item\n> - ".to_string(), 13))
        );
        assert_eq!(
            typing_transform("> 2. item", "> 2. item\n", false, false, None),
            Some(("> 2. item\n> 3. ".to_string(), 15))
        );
        // Empty item/quote exits instead of continuing forever.
        assert_eq!(
            typing_transform("- ", "- \n", false, false, None),
            Some(("".to_string(), 0))
        );
        assert_eq!(
            typing_transform_ex("a\n> ", "a\n> \n", false, false, None, true, true, None),
            Some(("a\n\n".to_string(), 3)),
            "exiting a quote leaves a blank line before the next paragraph"
        );
        // Preview Enter in a pure quote is a paragraph break
        // inside the quote (R15 D-201): an empty `>` line
        // between the paragraphs. Source mode (above) and
        // quote+list keep the plain continuation.
        assert_eq!(
            typing_transform_ex(
                "> QuoteOne",
                "> QuoteOne\n",
                false,
                false,
                None,
                true,
                true,
                None
            ),
            Some(("> QuoteOne\n>\n> ".to_string(), 15))
        );
        assert_eq!(
            typing_transform_ex(
                "> - item",
                "> - item\n",
                false,
                false,
                None,
                true,
                true,
                None
            ),
            Some(("> - item\n> - ".to_string(), 13))
        );
        // Plain paragraph and fenced code: literal newline.
        assert_eq!(typing_transform("para", "para\n", false, false, None), None);
        assert_eq!(
            typing_transform_ex("- item", "- item\n", false, false, None, false, false, None),
            None
        );
        // Mid-item Enter splits with a fresh marker.
        assert_eq!(
            typing_transform("- ab", "- a\nb", false, false, None),
            Some(("- a\n- b".to_string(), 6))
        );
    }

    #[test]
    fn preview_enter_generates_blocks() {
        let preview = |prev: &str, new: &str| {
            typing_transform_ex(prev, new, true, false, Some(4), true, true, None)
        };
        // Heading Enter starts a new paragraph; list Enter
        // still continues the list (F-01/F-02).
        assert_eq!(
            preview("# Head", "# Head\n"),
            Some(("# Head\n\n".to_string(), 8))
        );
        // Mid-heading Enter: the tail stays a heading of the same
        // level (Typora, F-29), cursor at its content start.
        assert_eq!(
            preview("# HeadingWord", "# He\nadingWord"),
            Some(("# He\n\n# adingWord".to_string(), 8))
        );
        assert_eq!(
            preview("## Hello World", "## Hello\n World"),
            Some(("## Hello\n\n## World".to_string(), 13))
        );
        // Enter at the content start: empty paragraph above, the
        // heading itself intact below.
        assert_eq!(
            preview("# Head", "# \nHead"),
            Some(("\n\n# Head".to_string(), 4))
        );
        assert_eq!(
            preview("- item one", "- item one\n"),
            Some(("- item one\n- ".to_string(), 13))
        );
        // Compact task form continues as a task.
        assert_eq!(
            preview("- [] task one", "- [] task one\n"),
            Some(("- [] task one\n- [] ".to_string(), 19))
        );
        assert_eq!(
            preview("1. ordered one", "1. ordered one\n"),
            Some(("1. ordered one\n2. ".to_string(), 18))
        );
        // Paragraph Enter breaks the paragraph; Source mode
        // (preview off) keeps the literal newline.
        assert_eq!(
            preview("para", "para\n"),
            Some(("para\n\n".to_string(), 6))
        );
        assert_eq!(typing_transform("para", "para\n", false, false, None), None);
        // Table header row generates delimiter + empty row,
        // cursor in the first empty cell.
        let (text, cursor) = preview("| A | B |", "| A | B |\n").unwrap();
        assert_eq!(text, "| A | B |\n| --- | --- |\n|  |  |");
        assert_eq!(&text[..cursor], "| A | B |\n| --- | --- |\n| ");
        // Prose with a pipe is not a table header.
        assert_eq!(
            preview("a | b", "a | b\n"),
            Some(("a | b\n\n".to_string(), 7))
        );
        // Code fence opens with closing fence in place.
        assert_eq!(
            preview("```rust", "```rust\n"),
            Some(("```rust\n\n```".to_string(), 8))
        );
        // hr / [toc] end the block with a new paragraph.
        assert_eq!(
            preview("---", "---\n"),
            Some(("---\n\n".to_string(), 5))
        );
        assert_eq!(
            preview("[toc]", "[toc]\n"),
            Some(("[toc]\n\n".to_string(), 7))
        );
        // Empty list item exits with a blank line separator.
        assert_eq!(
            preview("- a\n- ", "- a\n- \n"),
            Some(("- a\n\n".to_string(), 5))
        );
    }

    #[test]
    fn default_code_language_sanitized_and_injected_on_typed_fence() {
        // R7 review P1-3: malformed languages are refused,
        // real ones pass.
        for bad in ["", "  ", "rust x", "ru`st", "```rust", "rust}", "a/b", "x\ny", "~rust"] {
            assert_eq!(sanitized_code_language(bad), None, "{bad:?}");
        }
        for good in ["rust", "c++", "c#", "objective-c", "asp.net", "shell-session", " python "] {
            assert_eq!(sanitized_code_language(good), Some(good.trim()), "{good:?}");
        }
        // Hand-typed bare fence + Enter gains the language,
        // cursor on the empty code line.
        let typed = |prev: &str, new: &str, lang: Option<&str>| {
            typing_transform_full(
                prev, new, false, SmartPunct::both(false), None, true, true, None, false, lang,
            )
        };
        assert_eq!(
            typed("```", "```\n", Some("rust")),
            Some(("```rust\n\n```".to_string(), 8))
        );
        // No default configured / "never": bare fence stays bare.
        assert_eq!(
            typed("```", "```\n", None),
            Some(("```\n\n```".to_string(), 4))
        );
        // A language the user typed is never overwritten.
        assert_eq!(
            typed("```go", "```go\n", Some("rust")),
            Some(("```go\n\n```".to_string(), 6))
        );
    }

    #[test]
    fn auto_pair_skip_over_uses_cursor() {
        // Typing `)` before the auto-paired `)` skips over it;
        // the diff alone attributes the insertion to the end
        // of the run and used to duplicate the closer (stray
        // `)` / `]` lines).
        assert_eq!(
            typing_transform_ex(
                "(paren)",
                "(paren))",
                true,
                false,
                None,
                true,
                true,
                Some(7)
            ),
            Some(("(paren)".to_string(), 7))
        );
        assert_eq!(
            typing_transform_ex(
                "[toc]",
                "[toc]]",
                true,
                false,
                None,
                true,
                true,
                Some(5)
            ),
            Some(("[toc]".to_string(), 5))
        );
        // Backtick after backtick builds a fence, no pairing.
        assert_eq!(
            typing_transform_ex(
                "``",
                "```",
                true,
                false,
                None,
                true,
                true,
                Some(3)
            ),
            None
        );
    }

    #[test]
    fn batched_typing_simulates_each_char() {
        // "(paren)" typed in one frame: pair + skip-over.
        let (text, cursor) = typing_transform_batched(
            "",
            "(paren)",
            true,
            false,
            Some(4),
            true,
            true,
            Some(7),
        )
        .unwrap();
        assert_eq!(text, "(paren)");
        assert_eq!(cursor, 7);
        // Enter + text in one frame still continues the list.
        let (text, _) = typing_transform_batched(
            "- item one",
            "- item one\nitem two",
            true,
            false,
            Some(4),
            true,
            true,
            Some(19),
        )
        .unwrap();
        assert_eq!(text, "- item one\n- item two");
    }


    #[test]
    fn toggle_list_inside_quote() {
        // F-13: list toggle inside a quote keeps the quote.
        assert_eq!(
            toggle_list_in_quote("> headtext", false).as_deref(),
            Some("> - headtext")
        );
        assert_eq!(
            toggle_list_in_quote("> - headtext", false).as_deref(),
            Some("> headtext")
        );
        assert_eq!(
            toggle_list_in_quote("> one\n> two", true).as_deref(),
            Some("> 1. one\n> 2. two")
        );
        assert_eq!(
            toggle_list_in_quote("> > deep", false).as_deref(),
            Some("> > - deep")
        );
        assert_eq!(toggle_list_in_quote("plain", false), None);
        assert_eq!(toggle_list_in_quote("> a\nplain", false), None);
    }

    #[test]
    fn code_tab_indents_content_not_fences() {
        // F-38.
        let buf = "```rust\nlet x = 1;\nlet y = 2;\n```";
        // Cursor at content line start / end: insert indent.
        let at = buf.find("let x").unwrap();
        let (out, s, e) = code_tab_edit(buf, at, at, 4, false).unwrap();
        assert_eq!(out, "```rust\n    let x = 1;\nlet y = 2;\n```");
        assert_eq!((s, e), (at + 4, at + 4));
        let end = buf.find(";\nlet y").unwrap() + 1;
        let (out, _, _) = code_tab_edit(buf, end, end, 2, false).unwrap();
        assert_eq!(out, "```rust\nlet x = 1;  \nlet y = 2;\n```");
        // Cursor on the fence line indents the first content line.
        let (out, s, _) = code_tab_edit(buf, 3, 3, 4, false).unwrap();
        assert_eq!(out, "```rust\n    let x = 1;\nlet y = 2;\n```");
        assert_eq!(s, at + 4);
        // Select-all + Tab: content lines only, fences stay put.
        let (out, s, e) = code_tab_edit(buf, 0, buf.len(), 4, false).unwrap();
        assert_eq!(out, "```rust\n    let x = 1;\n    let y = 2;\n```");
        assert_eq!((s, e), (0, buf.len() + 8));
        // Shift+Tab dedents content, not fences.
        let buf2 = "```rust\n    let x = 1;\n  let y = 2;\n```";
        let (out, _, _) = code_tab_edit(buf2, 0, buf2.len(), 4, true).unwrap();
        assert_eq!(out, "```rust\nlet x = 1;\nlet y = 2;\n```");
    }

    #[test]
    fn smart_punct_subswitches_are_independent() {
        // F-35: quotes-only must not convert dashes/ellipsis,
        // dashes-only must not convert quotes, and the full
        // typed sequence must not corrupt the closing quote.
        let type_all = |smart: SmartPunct, text: &str| -> String {
            let mut buf = String::new();
            let mut cursor = 0usize; // char index
            for ch in text.chars() {
                let byte = buf
                    .char_indices()
                    .nth(cursor)
                    .map(|(b, _)| b)
                    .unwrap_or(buf.len());
                let mut next = buf.clone();
                next.insert(byte, ch);
                match typing_transform_full(
                    &buf,
                    &next,
                    true,
                    smart,
                    None,
                    true,
                    true,
                    Some(cursor + 1),
                    false,
                    None,
                ) {
                    Some((t, c)) => {
                        buf = t;
                        cursor = c;
                    }
                    None => {
                        buf = next;
                        cursor += 1;
                    }
                }
            }
            buf
        };
        let quotes_only = SmartPunct { quotes: true, dashes: false };
        let dashes_only = SmartPunct { quotes: false, dashes: true };
        let both = SmartPunct::both(true);
        assert_eq!(
            type_all(both, "\"hello\" -- world..."),
            "\u{201c}hello\u{201d} \u{2013} world\u{2026}"
        );
        assert_eq!(
            type_all(quotes_only, "\"hello\" -- world..."),
            "\u{201c}hello\u{201d} -- world..."
        );
        // Dashes-only: straight quotes still auto-pair, dashes
        // and ellipsis convert.
        assert_eq!(
            type_all(dashes_only, "\"hello\" -- world..."),
            "\"hello\" \u{2013} world\u{2026}"
        );
        assert_eq!(
            type_all(SmartPunct::default(), "\"hello\" -- world..."),
            "\"hello\" -- world..."
        );
        // Single quotes pair and close cleanly too.
        assert_eq!(type_all(both, "'hi' there"), "\u{2018}hi\u{2019} there");
    }

    #[test]
    fn enter_inside_link_destination_jumps_out() {
        // F-07: Ctrl+K URL + Enter confirms the link.
        let prev = "[word](https://example.com)";
        let new = "[word](https://example.com\n)";
        let (text, cursor) = typing_transform_ex(
            prev, new, true, false, None, true, true, Some(27),
        )
        .unwrap();
        assert_eq!(text, "[word](https://example.com)\n\n");
        assert_eq!(cursor, text.chars().count());
        // With text after the link, Enter only jumps out of
        // the paren: the tail stays in the same paragraph
        // (F-07 residual — it used to move below as
        // `AFTERhere`).
        let prev = "[word](https://example.com) here";
        let new = "[word](https://example.com\n) here";
        let (text, cursor) = typing_transform_ex(
            prev, new, true, false, None, true, true, Some(27),
        )
        .unwrap();
        // F-07: a space on each side of the cursor, so
        // typing AFTER yields `) AFTER here`.
        assert_eq!(text, "[word](https://example.com)  here");
        assert_eq!(cursor, 28, "cursor between the two spaces");
        // Glued tail: both separator spaces are inserted.
        let prev = "[word](https://example.com)here";
        let new = "[word](https://example.com\n)here";
        let (text, cursor) = typing_transform_ex(
            prev, new, true, false, None, true, true, Some(27),
        )
        .unwrap();
        assert_eq!(text, "[word](https://example.com)  here");
        assert_eq!(cursor, 28);
        // Punctuation tail stays glued, cursor right after `)`.
        let prev = "[word](https://example.com). Next";
        let new = "[word](https://example.com\n). Next";
        let (text, cursor) = typing_transform_ex(
            prev, new, true, false, None, true, true, Some(27),
        )
        .unwrap();
        assert_eq!(text, "[word](https://example.com). Next");
        assert_eq!(cursor, 27);
    }

    #[test]
    fn regex_replace_expands_groups_js_style() {
        // F-31: `c(.)t` -> `c$1g` over `cat cot cut` used to
        // yield `c c c` (fancy-regex read `$1g` as a capture
        // name). Typora/JS semantics:
        let re = build_search_regex(r"c(.)t", true, false).unwrap();
        assert_eq!(
            regex_replace_all(&re, "cat cot cut", "c$1g").unwrap(),
            "cag cog cug"
        );
        // $$, $&, $`, $', named groups, invalid refs stay literal.
        let re = build_search_regex(r"(?<w>c)(.)t", true, false).unwrap();
        assert_eq!(
            regex_replace_all(&re, "x cat y", "$$$&|$<w>$2|$`|$'|$9|$x").unwrap(),
            "x $cat|ca|x | y|$9|$x y"
        );
        // Two-digit group only when it exists; else one digit
        // plus a literal second digit.
        let re = build_search_regex(r"(c)(a)(t)", true, false).unwrap();
        assert_eq!(
            regex_replace_all(&re, "cat", "$12-$3").unwrap(),
            "c2-t"
        );
        // Unmatched optional group expands to empty.
        let re = build_search_regex(r"c(a)?t", true, false).unwrap();
        assert_eq!(
            regex_replace_all(&re, "cat ct", "[$1]").unwrap(),
            "[a] []"
        );
        // Replace-current expansion with full-text context.
        let re = build_search_regex(r"c(.)t", true, false).unwrap();
        assert_eq!(
            regex_expand_at(&re, "cat cot", 4..7, "c$1g").as_deref(),
            Some("cog")
        );
    }

    #[test]
    fn toggle_list_source_forms() {
        assert_eq!(toggle_list_source("one\ntwo", false), "- one\n- two");
        assert_eq!(toggle_list_source("one\ntwo", true), "1. one\n2. two");
        // Toggle off.
        assert_eq!(toggle_list_source("- one\n- two", false), "one\ntwo");
        assert_eq!(toggle_list_source("1. one\n2. two", true), "one\ntwo");
        // Convert between types, renumbering.
        assert_eq!(toggle_list_source("- one\n- two", true), "1. one\n2. two");
        assert_eq!(toggle_list_source("3. one\n7. two", false), "- one\n- two");
        // Task items become plain items; indent preserved.
        assert_eq!(toggle_list_source("  - [x] done", true), "  1. done");
        assert_eq!(toggle_list_source("", false), "- ");
    }

    #[test]
    fn wrap_and_clear_block_source() {
        assert_eq!(wrap_block_source("hello", "**", "**"), "**hello**");
        assert_eq!(wrap_block_source("**hello**", "**", "**"), "hello");
        assert_eq!(wrap_block_source("# Title", "<u>", "</u>"), "# <u>Title</u>");
        assert_eq!(
            wrap_block_source("- one\n- two", "*", "*"),
            "- *one*\n- *two*"
        );
        assert_eq!(
            clear_block_source("**bold** and *it* `code` <u>u</u> [link](http://x)"),
            "bold and it code u link"
        );
        assert_eq!(clear_block_source("- **one**"), "- one");
        // Unpaired markers stay.
        assert_eq!(clear_inline_format("2 * 3 = 6"), "2 * 3 = 6");
    }

    #[test]
    fn strip_inner_same_markers_cases() {
        // dyn20-c (R31): paragraph Ctrl+B over an inner bold
        // span drops the inner pair, one outer layer remains.
        assert_eq!(
            strip_inner_same_markers("A paragraph with **boldword** and plain", "**"),
            "A paragraph with boldword and plain"
        );
        // Two inner spans, spans at both edges, no-space span.
        assert_eq!(strip_inner_same_markers("**one** mid **two** end", "**"), "one mid two end");
        assert_eq!(strip_inner_same_markers("**boldword** omega", "**"), "boldword omega");
        assert_eq!(strip_inner_same_markers("Alpha**boldword**omega", "**"), "Alphaboldwordomega");
        // Underscore bold is the same kind; intraword
        // underscores are literal.
        assert_eq!(strip_inner_same_markers("Alpha __boldword__ omega", "**"), "Alpha boldword omega");
        assert_eq!(strip_inner_same_markers("a__b__c", "**"), "a__b__c");
        // Other formats stay under Ctrl+B.
        assert_eq!(
            strip_inner_same_markers("A *ital* and ~~strike~~ and `code` and <u>u</u> z", "**"),
            "A *ital* and ~~strike~~ and `code` and <u>u</u> z"
        );
        // `***both***` loses only the component being applied.
        assert_eq!(strip_inner_same_markers("Alpha ***bothword*** omega", "**"), "Alpha *bothword* omega");
        assert_eq!(strip_inner_same_markers("Alpha ***bothword*** omega", "*"), "Alpha **bothword** omega");
        // Ctrl+I strips inner italic, keeps inner bold.
        assert_eq!(strip_inner_same_markers("Alpha *italword* omega", "*"), "Alpha italword omega");
        assert_eq!(strip_inner_same_markers("Alpha **boldword** omega", "*"), "Alpha **boldword** omega");
        // Strike / highlight / subscript / superscript /
        // underline same-kind stripping.
        assert_eq!(strip_inner_same_markers("A ~~strike~~ z", "~~"), "A strike z");
        assert_eq!(strip_inner_same_markers("A ==hi== z", "=="), "A hi z");
        assert_eq!(strip_inner_same_markers("H~2~O and H~2~O", "~"), "H2O and H2O");
        assert_eq!(strip_inner_same_markers("E=mc^2^ z", "^"), "E=mc2 z");
        assert_eq!(strip_inner_same_markers("A <u>under</u> z", "<u>"), "A under z");
        assert_eq!(strip_inner_same_markers("A <u>under z", "<u>"), "A <u>under z");
        // Code spans, escapes, link destinations, image alt,
        // and inline math are literal.
        assert_eq!(strip_inner_same_markers("A `**code**` z", "**"), "A `**code**` z");
        assert_eq!(strip_inner_same_markers(r"A \**literal\** z", "**"), r"A \**literal\** z");
        assert_eq!(
            strip_inner_same_markers("A [link](https://x.test/**y**) z", "**"),
            "A [link](https://x.test/**y**) z"
        );
        assert_eq!(
            strip_inner_same_markers("A ![**alt**](img.png) z", "**"),
            "A ![**alt**](img.png) z"
        );
        assert_eq!(strip_inner_same_markers("A $x ** y$ z", "**"), "A $x ** y$ z");
        // Bold inside link text is redundant under an outer
        // bold wrap.
        assert_eq!(
            strip_inner_same_markers("A [**link**](https://x.test) z", "**"),
            "A [link](https://x.test) z"
        );
        // Unpaired / literal markers stay (partial overlaps
        // keep their previous behaviour).
        assert_eq!(strip_inner_same_markers("Alpha **bold", "**"), "Alpha **bold");
        assert_eq!(strip_inner_same_markers("word** omega", "**"), "word** omega");
        assert_eq!(strip_inner_same_markers("a ** b ** c", "**"), "a ** b ** c");
        assert_eq!(strip_inner_same_markers("2 * 3 = 6", "*"), "2 * 3 = 6");
        // Adjacent spans share a `****` run (close + open).
        assert_eq!(strip_inner_same_markers("**a****b**", "**"), "ab");
        // Nested bold collapses to plain inner text.
        assert_eq!(strip_inner_same_markers("**a **b** c**", "**"), "a b c");
        // Link/code kinds never strip.
        assert_eq!(strip_inner_same_markers("A **bold** z", "["), "A **bold** z");
        assert_eq!(strip_inner_same_markers("A `code` z", "`"), "A `code` z");
        // Partial overlaps (Typora-measured): a marker whose
        // pair lies outside the selection is dropped too.
        // Selection `Alpha bold` ending inside `**boldword**`
        // wraps to `**Alpha bold**word** omega plain`.
        assert_eq!(
            strip_inner_same_markers_ctx("Alpha **bold", "**", "", "word** omega plain"),
            "Alpha bold"
        );
        // Selection from inside the span to the line end
        // drops the inner closer:
        // `Alpha **b**oldword omega plain**`.
        assert_eq!(
            strip_inner_same_markers_ctx(
                "oldword** omega plain",
                "**",
                "Alpha **b",
                ""
            ),
            "oldword omega plain"
        );
        // No pair in context either: literal markers stay.
        assert_eq!(
            strip_inner_same_markers_ctx("Alpha **bold", "**", "", " omega"),
            "Alpha **bold"
        );
        assert_eq!(
            strip_inner_same_markers_ctx("word** omega", "**", "Alpha ", ""),
            "word** omega"
        );
        // Underline partial overlap.
        assert_eq!(
            strip_inner_same_markers_ctx("Alpha <u>under", "<u>", "", "word</u> z"),
            "Alpha under"
        );
        // Per-line wrap strips per core segment.
        assert_eq!(
            wrap_block_source("Alpha **boldword** omega", "**", "**"),
            "**Alpha boldword omega**"
        );
        assert_eq!(
            wrap_range_per_line(
                "Alpha **one** x.\n\nBeta **two** y.\n",
                0..33,
                &[],
                "**",
                "**"
            )
            .unwrap(),
            "**Alpha one x.**\n\n**Beta two y.**"
        );
    }

    #[test]
    fn wrap_range_per_line_cross_block() {
        // Per-block bold: prefixes stay outside, blank line and
        // skipped (code) ranges verbatim, partial edge lines trim.
        let text = "# Title\n\n- one\n- two\n\n```\ncode\n```\n\ntail end\n";
        let code_start = text.find("```").unwrap();
        let code_end = text.find("tail").unwrap() - 2;
        let out = wrap_range_per_line(
            text,
            0..text.len() - 1,
            &[code_start..code_end],
            "**",
            "**",
        )
        .unwrap();
        assert_eq!(
            out,
            "# **Title**\n\n- **one**\n- **two**\n\n```\ncode\n```\n\n**tail end**"
        );
        // Partial selection starting mid-line / ending mid-line.
        let text2 = "Alpha one.\n\nBeta two.\n";
        let out = wrap_range_per_line(text2, 6..16, &[], "**", "**").unwrap();
        assert_eq!(out, "**one.**\n\n**Beta**");
        // Footnote label and callout marker are structure.
        let text3 = "> [!NOTE] hi\n> body\n\n[^a]: note text\n";
        let out = wrap_range_per_line(text3, 0..text3.len() - 1, &[], "*", "*").unwrap();
        assert_eq!(out, "> [!NOTE] hi\n> *body*\n\n[^a]: *note text*");
        // Nothing wrappable inside a skipped range.
        assert_eq!(
            wrap_range_per_line(text, code_start..code_end, &[code_start..code_end], "**", "**"),
            None
        );
    }

    #[test]
    fn wrap_range_per_line_keeps_structural_lines() {
        // B-2: Ctrl+B over a whole document must not destroy
        // setext underlines, definition lists, link reference
        // definitions, tables/fences inside quotes, or indented
        // code inside lists.
        let text = "Title\n=====\n\nTerm\n: definition here\n\n[ref]: http://example.com \"T\"\n\nBody text.\n\n> | A | B |\n> |---|---|\n> | 1 | 2 |\n> quoted\n\n- item\n\n        code line\n\nSub\n---\n";
        let out = wrap_range_per_line(text, 0..text.len() - 1, &[], "**", "**").unwrap();
        assert_eq!(
            out,
            "**Title**\n=====\n\n**Term**\n: **definition here**\n\n[ref]: http://example.com \"T\"\n\n**Body text.**\n\n> | A | B |\n> |---|---|\n> | 1 | 2 |\n> **quoted**\n\n- **item**\n\n        code line\n\n**Sub**\n---"
        );
        // Fenced code inside a quote stays verbatim.
        let text2 = "> before\n> ```\n> code **raw**\n> ```\n> after\n";
        let out = wrap_range_per_line(text2, 0..text2.len() - 1, &[], "*", "*").unwrap();
        assert_eq!(
            out,
            "> *before*\n> ```\n> code **raw**\n> ```\n> *after*"
        );
        // A bracketed lead-in is prose, not a link definition.
        let text3 = "[note]: hello world\n";
        let out = wrap_range_per_line(text3, 0..text3.len() - 1, &[], "**", "**").unwrap();
        assert_eq!(out, "**[note]: hello world**");
        // Focused-block path shares the structural rules.
        assert_eq!(
            wrap_block_source("Title\n=====", "**", "**"),
            "**Title**\n====="
        );
        assert_eq!(
            wrap_block_source("Term\n: definition", "**", "**"),
            "**Term**\n: **definition**"
        );
        // Toggling off still unwraps prose around structure.
        assert_eq!(
            wrap_block_source("**Title**\n=====", "**", "**"),
            "Title\n====="
        );
    }

    #[test]
    fn encoding_utf8_bom_stripped_and_preserved() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice("# 标题\n\n正文\n".as_bytes());
        let (text, enc) = decode_document(&bytes);
        assert_eq!(text, "# 标题\n\n正文\n", "BOM must not pollute first line");
        assert_eq!(enc, DocEncoding::Utf8 { bom: true });
        assert_eq!(encode_document(&text, enc), bytes, "BOM round-trips");
        // BOM + front matter: the --- is at offset 0 after decode.
        let mut fm = vec![0xEF, 0xBB, 0xBF];
        fm.extend_from_slice(b"---\ntitle: x\n---\n\n# Hi\n");
        let (text, _) = decode_document(&fm);
        assert!(text.starts_with("---\n"), "front matter intact: {text:?}");
    }

    #[test]
    fn encoding_utf16_bom_and_no_bom_round_trip() {
        let src = "# 标题\r\n\r\n- [ ] 任务 task\r\n";
        for enc in [DocEncoding::Utf16Le, DocEncoding::Utf16Be] {
            let bytes = encode_document(src, enc);
            assert_eq!(&bytes[..2], if enc == DocEncoding::Utf16Le { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] });
            let (text, detected) = decode_document(&bytes);
            assert_eq!(text, src, "CRLF preserved for {enc:?}");
            assert_eq!(detected, enc);
            // BOM-less variant is sniffed from NUL distribution.
            let (text2, detected2) = decode_document(&bytes[2..]);
            assert_eq!(text2, src, "no-BOM {enc:?} decoded");
            assert_eq!(detected2, enc);
            // Saving a no-BOM file writes BOM + same payload.
            assert_eq!(encode_document(&text2, detected2), bytes);
        }
    }

    #[test]
    fn encoding_gbk_round_trip() {
        let src = "# 中文标题\n\n这是一个 GBK 编码的文档，包含标点：，。！？\n";
        let bytes = encode_document(src, DocEncoding::Gbk);
        assert!(std::str::from_utf8(&bytes).is_err(), "fixture is really not UTF-8");
        let (text, enc) = decode_document(&bytes);
        assert_eq!(text, src);
        assert_eq!(enc, DocEncoding::Gbk);
        assert_eq!(encode_document(&text, enc), bytes, "GBK bytes round-trip");
    }

    #[test]
    fn encoding_plain_utf8_and_ascii_unchanged() {
        for src in ["# Hello\n\nplain ascii\n", "# 你好\n\nUTF-8 中文\n", ""] {
            let (text, enc) = decode_document(src.as_bytes());
            assert_eq!(text, src);
            assert_eq!(enc, DocEncoding::Utf8 { bom: false });
            assert_eq!(encode_document(&text, enc), src.as_bytes());
        }
    }

    #[test]
    fn encoding_utf8_with_stray_nul_stays_utf8() {
        // Regression: a single NUL used to flip detection to
        // UTF-16LE, and saving then destroyed the file.
        for src in [
            "# hi\n\na\0b text\n",
            "one\0two\0three\0four\n",
            "# 标题\n\n正文\0含空字节\n",
        ] {
            let (text, enc) = decode_document(src.as_bytes());
            assert_eq!(enc, DocEncoding::Utf8 { bom: false }, "{src:?}");
            assert_eq!(text, src);
            assert_eq!(encode_document(&text, enc), src.as_bytes());
        }
    }

    #[test]
    fn encoding_utf16_pure_cjk_no_bom_no_ascii() {
        // Regression: pure-CJK BOM-less UTF-16 has no NUL bytes,
        // so it used to fall through to GB18030 garbage.
        for src in [
            "中文文档内容测试",
            "这是一个纯中文的文档，没有任何英文标记",
            "学习中文编辑器性能优化与字体显示问题研究",
        ] {
            for enc in [DocEncoding::Utf16Le, DocEncoding::Utf16Be] {
                let bytes = encode_document(src, enc);
                let (text, detected) = decode_document(&bytes[2..]);
                assert_eq!(detected, enc, "{src} as {enc:?}");
                assert_eq!(text, src);
            }
        }
        // Genuine GBK pure Chinese must not flip to UTF-16.
        for src in ["中文文档内容测试", "这是一个纯中文的文档，没有任何英文标记"] {
            let bytes = encode_document(src, DocEncoding::Gbk);
            let (text, detected) = decode_document(&bytes);
            assert_eq!(detected, DocEncoding::Gbk, "GBK {src}");
            assert_eq!(text, src);
        }
    }
    #[test]
    fn encoding_suspect_legacy_warns_and_genuine_gbk_does_not() {
        // Regression (v14 F4): Shift_JIS/Big5/EUC-KR bytes are valid
        // GB18030 pairs and Latin-1/1252 high bytes are not, but all
        // used to decode silently to mojibake labelled "GBK", and a
        // save then re-encoded the mojibake over the original.
        let cases: [(&str, &encoding_rs::Encoding, &str); 5] = [
            (
                "# 日本語タイトル\n\nこれはテストです。日本語の文章です。\n",
                encoding_rs::SHIFT_JIS,
                "Shift_JIS",
            ),
            (
                "# 繁體標題\n\n繁體中文內容測試，這是繁體文件。\n",
                encoding_rs::BIG5,
                "Big5",
            ),
            (
                "# 한국어 제목\n\n한국어 본문 테스트, 이것은 한국어 문서입니다.\n",
                encoding_rs::EUC_KR,
                "EUC-KR",
            ),
            (
                "# Café\n\nnaïve résumé £100, señor, façade.\n",
                encoding_rs::WINDOWS_1252,
                "Latin-1/Windows-1252",
            ),
            (
                "# \u{201c}Smart quotes\u{201d}\n\n\u{20ac} euro \u{2014} dash\n",
                encoding_rs::WINDOWS_1252,
                "Latin-1/Windows-1252",
            ),
        ];
        for (src, enc, suspected) in cases {
            let (bytes, _, had_errors) = enc.encode(src);
            assert!(!had_errors, "fixture {suspected} encodes cleanly");
            let (_text, detected, warning) = decode_document_report(&bytes);
            assert_eq!(detected, DocEncoding::Gbk, "{suspected} falls through");
            assert_eq!(
                warning.map(|w| w.suspected),
                Some(suspected),
                "{suspected} must warn instead of silent mojibake"
            );
        }
        // Genuine GBK / GB18030 (incl. a 4-byte character and an
        // ASCII-heavy file) must NOT warn.
        for src in [
            "# 中文标题\n\n这是一个 GBK 编码的文档，包含标点：，。！？\n",
            "# 标题\n\n中文正文，简体字测试。这是中文文档内容。\n",
            "# Title\n\nmostly ascii text with a little 中文 at the end.\n",
        ] {
            let bytes = encode_document(src, DocEncoding::Gbk);
            let (text, detected, warning) = decode_document_report(&bytes);
            assert_eq!(text, src);
            assert_eq!(detected, DocEncoding::Gbk);
            assert_eq!(warning, None, "genuine GBK {src:?} must not warn");
        }
        let gb18030 = {
            let (bytes, _, _) = encoding_rs::GB18030.encode("# 标题\n\n𠀀中文\n");
            bytes.into_owned()
        };
        let (_t, _e, warning) = decode_document_report(&gb18030);
        assert_eq!(warning, None, "GB18030 4-byte must not warn");
        // Regression (v14 F4 review B3, data-safety red line):
        // genuine GBK/GB18030 documents made of emoji, symbols,
        // Greek letters, circled numbers or extension Hanzi were
        // 5/5 false-positived by the old noise rule (per_char <
        // 0.2, those classes scoring -2), which blocked in-place
        // save and silently disabled autosave. Mixed with a
        // Chinese title and as pure content, none may warn, and
        // the text must round-trip exactly.
        let genuine: [(&str, &encoding_rs::Encoding); 12] = [
            ("# 标题\n\n😀😃😄😁🎉🚀🔥 表情测试\n", encoding_rs::GB18030),
            ("😀😃😄😁🎉🚀🔥\n", encoding_rs::GB18030),
            ("# 标题\n\n★☆●○◆◇■□▲△▼▽\n", encoding_rs::GBK),
            ("★☆●○★☆●○★☆●○\n", encoding_rs::GBK),
            ("# 标题\n\nαβγδεζηθικλμνξπρστυφχψω\n", encoding_rs::GBK),
            ("αβγδεζηθικλμνξπρστυφχψω\n", encoding_rs::GBK),
            ("# 标题\n\n①②③④⑤⑥⑦⑧⑨⑩\n", encoding_rs::GBK),
            ("①②③④⑤⑥⑦⑧⑨⑩\n", encoding_rs::GBK),
            ("# 标题\n\n𠀀𠀁𠀂𠀃𠀄𠀅𠀆𠀇\n", encoding_rs::GB18030),
            ("𠀀𠀁𠀂𠀃𠀄𠀅𠀆𠀇\n", encoding_rs::GB18030),
            // Other legitimate GB18030 repertoire: Cyrillic, math
            // symbols and arrows are not noise either.
            ("# 标题\n\nПривет мир, математика ∑∫√∞ ≤≥≠ →←↑↓\n", encoding_rs::GB18030),
            ("∑∫√∞∂∇∈∉⊂⊃∪∩∀∃\n", encoding_rs::GB18030),
        ];
        for (src, enc) in genuine {
            let (bytes, _, had_errors) = enc.encode(src);
            assert!(!had_errors, "fixture {src:?} encodes cleanly");
            let (text, detected, warning) = decode_document_report(&bytes);
            assert_eq!(text, src, "genuine {src:?} decodes exactly");
            assert_eq!(detected, DocEncoding::Gbk, "{src:?}");
            assert_eq!(warning, None, "genuine GBK/GB18030 {src:?} must not warn");
        }
        // A clean decode dominated by private-use characters is
        // still garbage (binary data / user-defined-area mapping
        // that would not round-trip) and warns as unknown.
        let (bytes, _, _) =
            encoding_rs::GB18030.encode("\u{E000}\u{E001}\u{E002}\u{E003}\u{E004}\n");
        let (_t, _e, warning) = decode_document_report(&bytes);
        assert_eq!(
            warning.map(|w| w.suspected),
            Some("unknown"),
            "PUA-dominated decode must warn"
        );
        // Damaged bytes (GB18030 decode errors) warn as unknown.
        let (_t, _e, warning) = decode_document_report(b"# hi\n\n\x81\x20\xff\xfe\x81\n");
        assert!(warning.is_some(), "damaged bytes must warn");
    }

    #[test]
    fn encoding_repeated_nul_pair_not_utf16_and_damaged_no_bom_utf16_warns() {
        // `a\0` repeated: one distinct ASCII byte — not UTF-16
        // prose. Kept verbatim as UTF-8 with a save-gating
        // warning instead of being "decoded" to `aaaa…` and
        // destroyed on save.
        let bytes: Vec<u8> = b"a\0".iter().copied().cycle().take(10_000).collect();
        let (text, enc, warning) = decode_document_report(&bytes);
        assert_eq!(enc, DocEncoding::Utf8 { bom: false });
        assert_eq!(text.len(), 10_000, "bytes kept verbatim");
        assert_eq!(warning.map(|w| w.suspected), Some("binary/NUL bytes"));
        // Genuine BOM-less UTF-16 (ASCII markup): detected, no warning.
        let src = "# Title\n\nhello world, this is a document.\n";
        let bytes = encode_document(src, DocEncoding::Utf16Le);
        let bytes = &bytes[2..]; // strip BOM if the encoder added one
        let (text, enc, warning) = decode_document_report(bytes);
        assert_eq!(text, src);
        assert_eq!(enc, DocEncoding::Utf16Le);
        assert_eq!(warning, None);
        // Truncated (odd length): still UTF-16, but damaged.
        let (text, enc, warning) = decode_document_report(&bytes[..bytes.len() - 1]);
        assert_eq!(enc, DocEncoding::Utf16Le);
        assert!(text.starts_with("# Title"), "{text:?}");
        assert_eq!(warning.map(|w| w.suspected), Some("damaged UTF-16"));
        // Unpaired surrogate: damaged too.
        let mut damaged = bytes.to_vec();
        damaged.extend_from_slice(&[0x00, 0xD8]); // lone high surrogate
        let (_t, enc, warning) = decode_document_report(&damaged);
        assert_eq!(enc, DocEncoding::Utf16Le);
        assert_eq!(warning.map(|w| w.suspected), Some("damaged UTF-16"));
        // Pure-CJK BOM-less UTF-16, truncated: detected + damaged.
        let src = "中文中文中文中文中文中文";
        let bytes = encode_document(src, DocEncoding::Utf16Le);
        let bytes = &bytes[2..];
        let (_t, enc, warning) = decode_document_report(bytes);
        assert_eq!(enc, DocEncoding::Utf16Le);
        assert_eq!(warning, None);
        let (_t, enc, warning) = decode_document_report(&bytes[..bytes.len() - 1]);
        assert_eq!(enc, DocEncoding::Utf16Le);
        assert_eq!(warning.map(|w| w.suspected), Some("damaged UTF-16"));
    }

    #[test]
    fn encoding_utf32_bom_round_trip_not_utf16() {
        // Regression: UTF-32LE BOM starts with the UTF-16LE BOM and
        // used to decode with a NUL after every character.
        let src = "# 编码标题\n\n正文 text\n";
        for enc in [DocEncoding::Utf32Le, DocEncoding::Utf32Be] {
            let bytes = encode_document(src, enc);
            let (text, detected, warning) = decode_document_report(&bytes);
            assert_eq!(text, src, "{enc:?}");
            assert_eq!(detected, enc);
            assert_eq!(warning, None);
            assert_eq!(encode_document(&text, detected), bytes);
        }
    }

    #[test]
    fn open_command_per_platform() {
        use crate::config::Platform;
        let path = std::path::Path::new("/tmp/some file.json");
        assert_eq!(
            open_command_for(Platform::Windows, path),
            ("explorer.exe".to_string(), vec![std::ffi::OsString::from("/tmp/some file.json")])
        );
        assert_eq!(open_command_for(Platform::MacOs, path).0, "open");
        assert_eq!(open_command_for(Platform::Linux, path).0, "xdg-open");
        // Path travels as one argument (spaces survive) on all three.
        for platform in [Platform::Windows, Platform::MacOs, Platform::Linux] {
            assert_eq!(open_command_for(platform, path).1.len(), 1);
        }
    }

    #[test]
    fn open_in_system_missing_path_is_an_error_not_silence() {
        let missing = std::env::temp_dir().join("openmd-definitely-missing-xyz");
        let err = open_in_system(&missing).unwrap_err();
        assert!(err.contains("does not exist"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_preserves_symlink_and_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!(
            "openmd-atomic-link-{}-{}",
            std::process::id(),
            random_suffix()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let target = base.join("real.md");
        std::fs::write(&target, "old\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600))
            .unwrap();
        let link = base.join("link.md");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write_atomic(&link, b"new\n").unwrap();
        // Link survives, target updated, permissions preserved.
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new\n");
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Dangling symlink: target created, link preserved.
        let dangling_target = base.join("created.md");
        let dangling = base.join("dangling.md");
        std::os::unix::fs::symlink(&dangling_target, &dangling).unwrap();
        write_atomic(&dangling, b"made\n").unwrap();
        assert!(std::fs::symlink_metadata(&dangling)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(&dangling_target).unwrap(), "made\n");
        // Symlink loop: error, not a hang.
        let loop_a = base.join("loop-a");
        let loop_b = base.join("loop-b");
        std::os::unix::fs::symlink(&loop_b, &loop_a).unwrap();
        std::os::unix::fs::symlink(&loop_a, &loop_b).unwrap();
        assert!(write_atomic(&loop_a, b"x").is_err());
        // No temp residue.
        let leftovers: Vec<_> = std::fs::read_dir(&base)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("openmd-tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_refuses_readonly_target() {
        // v17-c: rename would silently overwrite a 0444 file.
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!(
            "openmd-atomic-ro-{}-{}",
            std::process::id(),
            random_suffix()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join("ro.md");
        std::fs::write(&path, "protected\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
        let err = write_atomic(&path, b"changed\n").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "protected\n");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn atomic_write_concurrent_same_path() {
        let base = std::env::temp_dir().join(format!(
            "openmd-atomic-conc-{}-{}",
            std::process::id(),
            random_suffix()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join("doc.md");
        std::fs::write(&path, "start\n").unwrap();
        let mut handles = Vec::new();
        for i in 0..8 {
            let p = path.clone();
            handles.push(std::thread::spawn(move || {
                write_atomic(&p, format!("writer {i}\n").as_bytes())
            }));
        }
        for h in handles {
            h.join().unwrap().unwrap();
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("writer "), "torn write: {text:?}");
        let _ = std::fs::remove_dir_all(&base);
    }
    #[test]
    fn heading_promote_demote() {
        assert_eq!(adjust_heading_level("## Hi", -1).unwrap(), "# Hi");
        assert_eq!(adjust_heading_level("# Hi", -1), None);
        assert_eq!(adjust_heading_level("###### Hi", 1).unwrap(), "Hi");
        assert_eq!(adjust_heading_level("Hi", -1).unwrap(), "###### Hi");
        assert_eq!(adjust_heading_level("Hi", 1), None);
        assert_eq!(adjust_heading_level("## Hi\nbody", 1).unwrap(), "### Hi\nbody");
    }

    #[test]
    fn list_indent_outdent() {
        let src = "- a\n- b\ntext";
        assert_eq!(indent_list_lines(src, false).unwrap(), "  - a\n  - b\ntext");
        assert_eq!(indent_list_lines("  - a\n    1. b", true).unwrap(), "- a\n  1. b");
        assert_eq!(indent_list_lines("- a", true), None);
        // Default indent width + align-under-text step.
        assert_eq!(
            indent_list_lines_ex("- a", false, 4, false).unwrap(),
            "    - a"
        );
        assert_eq!(
            indent_list_lines_ex("1. a\n- b", false, 2, true).unwrap(),
            "  1. a\n   - b"
        );
    }

    #[test]
    fn match_markdown_chars_pairs() {
        let t = |prev: &str, new: &str| {
            typing_transform_full(
                prev, new, false, SmartPunct::both(false), None, true, false, None, true, None,
            )
        };
        assert_eq!(t("a ", "a *").unwrap(), ("a **".to_string(), 3));
        // Second * typed between the auto pair builds **…**.
        assert_eq!(
            typing_transform_full(
                "a **", "a ***", false, SmartPunct::both(false), None, true, false,
                Some(4), true, None,
            )
            .unwrap(),
            ("a ****".to_string(), 4)
        );
        // Typing the closer over the auto-inserted one skips it.
        assert_eq!(
            typing_transform_full(
                "a *x*", "a *x**", false, SmartPunct::both(false), None, true, false,
                Some(5), true, None,
            )
            .unwrap(),
            ("a *x*".to_string(), 5)
        );
        // Line-start * is a list marker, not emphasis.
        assert_eq!(t("", "*"), None);
        // Intraword underscore stays literal.
        assert_eq!(t("snake", "snake_"), None);
        assert_eq!(t("a ", "a $").unwrap(), ("a $$".to_string(), 3));
    }

    #[test]
    fn heading_and_indent_structural_guards() {
        // Structural blocks are never retitled.
        for src in [
            "```rust\ncode\n```",
            "- a\n- b",
            "> quote",
            "| A |\n| --- |",
            "$$x$$",
            "    code",
            "<div>hi</div>",
            "---",
            "1. item",
        ] {
            assert_eq!(adjust_heading_level(src, -1), None, "{src:?}");
            assert_eq!(set_heading_level(src, 2), None, "{src:?}");
        }
        assert_eq!(set_heading_level("Hi", 2).unwrap(), "## Hi");
        assert_eq!(set_heading_level("## Hi", 0).unwrap(), "Hi");
        assert_eq!(adjust_heading_level("Hi\r\nbody", -1).unwrap(), "###### Hi\r\nbody");
        // Indent preserves trailing newline / CRLF, works in quotes,
        // and never touches fenced code.
        assert_eq!(indent_list_lines("- a\n", false).unwrap(), "  - a\n");
        assert_eq!(indent_list_lines("- a\r\n- b\r\n", false).unwrap(), "  - a\r\n  - b\r\n");
        assert_eq!(indent_list_lines("> - a", false).unwrap(), ">   - a");
        assert_eq!(indent_list_lines(">   - a", true).unwrap(), "> - a");
        assert_eq!(
            indent_list_lines("```\n- code\n```\n- real", false).unwrap(),
            "```\n- code\n```\n  - real"
        );
        // Cursor mapping keeps the cursor on the same character.
        assert_eq!(map_cursor_after_line_rewrite("Hi", "###### Hi", 1), 8);
        assert_eq!(map_cursor_after_line_rewrite("## Hi", "# Hi", 4), 3);
        assert_eq!(map_cursor_after_line_rewrite("- a\n- b", "  - a\n  - b", 6), 10);
    }

    #[test]
    fn enter_continuation_boundaries() {
        // Ordered overflow saturates instead of panicking/wrapping.
        let big = "18446744073709551615. item";
        assert_eq!(
            typing_transform(big, &format!("{big}\n"), false, false, None)
                .unwrap()
                .0,
            format!("{big}\n18446744073709551615. ")
        );
        // Empty item in the middle exits, following items preserved.
        assert_eq!(
            typing_transform("- a\n- \n- b", "- a\n- \n\n- b", false, false, None),
            Some(("- a\n\n- b".to_string(), 4))
        );
        // Nested empty item keeps its indent.
        assert_eq!(
            typing_transform("  - ", "  - \n", false, false, None),
            Some(("  ".to_string(), 2))
        );
        // Indented code does not continue; nested under a parent does.
        assert_eq!(typing_transform("    - x", "    - x\n", false, false, None), None);
        assert_eq!(
            typing_transform("- a\n    - x", "- a\n    - x\n", false, false, None)
                .unwrap()
                .0,
            "- a\n    - x\n    - "
        );
        // Tab-indented nested item and `>text` quote continue.
        assert_eq!(
            typing_transform("- a\n\t- x", "- a\n\t- x\n", false, false, None)
                .unwrap()
                .0,
            "- a\n\t- x\n\t- "
        );
        assert_eq!(
            typing_transform(">text", ">text\n", false, false, None).unwrap().0,
            ">text\n> "
        );
        // Enter on a blank line after a list is not stolen.
        assert_eq!(
            typing_transform("- a\n\npara", "- a\n\n\npara", false, false, None),
            None
        );
    }

    #[test]
    fn line_and_word_ranges() {
        let text = "hello world\nsecond line";
        assert_eq!(line_range_at(text, 8), 0..11);
        assert_eq!(line_range_at(text, 13), 12..23);
        assert_eq!(word_range_at(text, 8), Some(6..11));
        assert_eq!(word_range_at(text, 5), Some(0..5));
        assert_eq!(word_range_at("a  b", 1), Some(0..1));
        assert_eq!(word_range_at("a  b", 2), Some(3..4));
        assert_eq!(word_range_at("   ", 1), None);
    }

    #[test]
    fn stats_strip_markup_tokens() {
        let md = "# Title\n\nSee [the docs](https://example.com/a/b) and `code`.\n\n| A | B |\n| :--- | ---: |\n| 1 | 2 |\n";
        let plain = strip_markdown_for_stats(md);
        // Typora counts link destinations too.
        assert!(plain.contains("example.com/a/b"), "{plain}");
        assert!(plain.contains("the docs"));
        assert!(plain.contains("Title"));
        assert!(!plain.contains(":---"));
        // Comparisons and single-letter pseudo-tags keep their text.
        let plain = strip_markdown_for_stats("a < b and c > d and a<b>c\n");
        assert!(plain.contains('b') && plain.contains('c'), "{plain}");
        assert_eq!(plain.split_whitespace().count(), 9, "{plain}");
        // Real tags drop, autolinks keep the visible address.
        let plain = strip_markdown_for_stats("x <strong>bold</strong> <https://example.com>\n");
        assert!(plain.contains("bold") && plain.contains("example.com"), "{plain}");
        assert!(!plain.contains("strong"), "{plain}");
    }
}
