//! Large-file handling (v18), behaviour-aligned with the
//! reference editor's large-file rules:
//!
//! - Files over [`LARGE_FILE_BYTES`] (16 MiB) are "large": they
//!   open in the background — the window (or the in-app open)
//!   shows a loading state with progress immediately and the
//!   read + decode + parse happens on a worker thread, so the
//!   first frame is never blocked on a multi-second read/parse.
//!   There is deliberately **no warning dialog** before opening
//!   a large file (the reference editor shows none either; it
//!   just opens, with a "large file" status indication).
//! - Files over [`OPEN_LIMIT_BYTES`] (4 GiB) are refused with an
//!   error message instead of being read into memory (same
//!   limit, same no-dialog behaviour as the reference).
//! - Source/Split view switches to a virtualized editor above
//!   [`VIRTUAL_SOURCE_BYTES`]: only visible lines are laid out
//!   (see `vsource.rs`), where the plain egui `TextEdit` laid
//!   out the whole document into one galley (~1 GiB at 5 MB).
//!
//! What is *not* migrated from the reference: its piece-table
//! on-disk text store (the original file stays on disk, edits
//! are recorded as pieces). OpenMD's document model is a
//! whole-text `String` + parsed block tree (Typora-style live
//! preview needs the parsed form anyway), so a >16 MiB document
//! still ends up resident; the win here is a non-blocking open,
//! fewer whole-document copies on the load path, and a Source
//! view whose cost is O(viewport), not O(document).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;

/// Above this size a file opens in the background (16 MiB).
pub const LARGE_FILE_BYTES: u64 = 16 << 20;
/// Above this size a file is refused outright (4 GiB).
pub const OPEN_LIMIT_BYTES: u64 = 4 << 30;
/// Above this size Source/Split uses the virtualized editor
/// instead of egui's whole-document `TextEdit` (512 KiB — the
/// same threshold at which the source layout job already fell
/// back to a single plain run).
pub const VIRTUAL_SOURCE_BYTES: usize = 512 * 1024;

/// Size of `path` when it is a regular file over the large-file
/// threshold, else `None`.
pub fn large_file_size(path: &Path) -> Option<u64> {
    let meta = std::fs::metadata(path).ok()?;
    (meta.is_file() && meta.len() > LARGE_FILE_BYTES).then_some(meta.len())
}

/// Human-readable size for the loading UI / status bar.
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Phase of a background load, for the loading UI label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadPhase {
    Reading,
    Decoding,
    Parsing,
}

impl LoadPhase {
    fn as_u8(self) -> u8 {
        match self {
            LoadPhase::Reading => 0,
            LoadPhase::Decoding => 1,
            LoadPhase::Parsing => 2,
        }
    }
    fn from_u8(v: u8) -> LoadPhase {
        match v {
            1 => LoadPhase::Decoding,
            2 => LoadPhase::Parsing,
            _ => LoadPhase::Reading,
        }
    }
}

/// Shared progress of one background load: bytes read so far,
/// total size, current phase, cancellation flag. Cloned into
/// the worker thread; the UI polls it each frame.
#[derive(Debug, Default)]
pub struct LoadProgress {
    read: AtomicU64,
    total: AtomicU64,
    phase: AtomicU8,
    cancelled: AtomicBool,
}

impl LoadProgress {
    pub fn new(total: u64) -> Arc<LoadProgress> {
        Arc::new(LoadProgress {
            read: AtomicU64::new(0),
            total: AtomicU64::new(total),
            phase: AtomicU8::new(0),
            cancelled: AtomicBool::new(false),
        })
    }
    pub fn add_read(&self, bytes: u64) {
        self.read.fetch_add(bytes, Ordering::Relaxed);
    }
    pub fn set_phase(&self, phase: LoadPhase) {
        self.phase.store(phase.as_u8(), Ordering::Relaxed);
    }
    pub fn phase(&self) -> LoadPhase {
        LoadPhase::from_u8(self.phase.load(Ordering::Relaxed))
    }
    /// Read fraction 0..=1 (reading phase only; decode/parse
    /// have no byte count, the UI shows them as indeterminate
    /// past the read).
    pub fn fraction(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 {
            return 0.0;
        }
        (self.read.load(Ordering::Relaxed) as f64 / total as f64).min(1.0) as f32
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// A document read + decoded + parsed on the worker thread,
/// ready to install on the UI thread without further O(document)
/// work there.
pub struct LoadedDocument {
    pub text: String,
    pub encoding: crate::util::DocEncoding,
    pub suspect: Option<&'static str>,
    pub parsed: openmd_markdown::ParsedDoc,
    /// (mtime, len, content hash) for external-change detection,
    /// computed from the bytes as read (the UI thread must not
    /// re-read or re-hash a multi-MB file to build the stamp).
    pub stamp_mtime: Option<std::time::SystemTime>,
    pub stamp_len: u64,
    pub stamp_hash: u64,
}

pub enum LoadOutcome {
    Loaded(Box<LoadedDocument>),
    Failed(String),
    /// The file is binary, not text: refused like the
    /// synchronous open path refuses it (B-4), with the same
    /// user-facing message.
    Binary,
    Cancelled,
}

/// Whether a finished load may be installed: only when it is
/// still the window's current load generation (not superseded
/// by opening another file / a new document) and was not
/// cancelled. Pure, for tests — this is the state-machine guard
/// that keeps a slow 36 MB read from clobbering whatever the
/// user opened in the meantime.
pub fn accept_result(current_generation: u64, result_generation: u64, cancelled: bool) -> bool {
    current_generation == result_generation && !cancelled
}

/// Chunked read with a hard cumulative cap: a file that grows
/// past `limit` while being read (appended to, replaced by a
/// larger file, a special file reporting a small size) fails
/// instead of being buffered without bound — the metadata size
/// checked before the read is not a guarantee about the bytes
/// that follow. Cancellation is honoured between chunks.
/// `capacity_hint` only pre-sizes the buffer (clamped to the
/// limit); the cap is enforced on bytes actually read.
pub fn read_capped(
    reader: &mut impl std::io::Read,
    limit: u64,
    capacity_hint: u64,
    progress: &LoadProgress,
) -> Result<Vec<u8>, LoadOutcome> {
    let mut bytes = Vec::with_capacity(capacity_hint.min(limit) as usize);
    let mut chunk = vec![0u8; 1 << 20];
    loop {
        if progress.is_cancelled() {
            return Err(LoadOutcome::Cancelled);
        }
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(bytes),
            Ok(n) => {
                if bytes.len() as u64 + n as u64 > limit {
                    return Err(LoadOutcome::Failed(format!(
                        "file grew past {} while reading (limit {})",
                        size_text(bytes.len() as u64 + n as u64),
                        size_text(limit)
                    )));
                }
                bytes.extend_from_slice(&chunk[..n]);
                progress.add_read(n as u64);
            }
            Err(e) => return Err(LoadOutcome::Failed(e.to_string())),
        }
    }
}

/// Read + decode + parse `path` on the calling (worker) thread.
/// Cancellation is honoured between read chunks and between
/// phases; a cancelled load returns promptly and its result is
/// discarded by the generation guard as well (belt and braces:
/// cancelling also bumps the generation on the UI side).
pub fn load_document_blocking(
    path: &Path,
    ext: &openmd_markdown::Extensions,
    progress: &LoadProgress,
) -> LoadOutcome {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => return LoadOutcome::Failed(e.to_string()),
    };
    let meta = file.metadata().ok();
    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    if size > OPEN_LIMIT_BYTES {
        return LoadOutcome::Failed(format!(
            "file is {} (limit {})",
            size_text(size),
            size_text(OPEN_LIMIT_BYTES)
        ));
    }
    // Chunked read so progress is real and cancellation is
    // prompt even on slow storage. Capacity is the file size:
    // the buffer becomes the document text (zero-copy decode
    // for plain UTF-8), it is not a second copy. The cumulative
    // cap is enforced on bytes actually read: the metadata
    // size above does not stop a file growing past the limit
    // mid-read.
    let bytes = match read_capped(&mut file, OPEN_LIMIT_BYTES, size, progress) {
        Ok(bytes) => bytes,
        Err(outcome) => return outcome,
    };
    if progress.is_cancelled() {
        return LoadOutcome::Cancelled;
    }
    // Stamp from the bytes as read, before decode consumes them.
    let stamp_hash = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut h);
        h.finish()
    };
    let stamp_len = bytes.len() as u64;
    let stamp_mtime = meta.and_then(|m| m.modified().ok());
    progress.set_phase(LoadPhase::Decoding);
    let Some((text, encoding, warning)) =
        crate::util::decode_document_owned_checked(bytes)
    else {
        return LoadOutcome::Binary;
    };
    if progress.is_cancelled() {
        return LoadOutcome::Cancelled;
    }
    crate::startup_prof::mark("bigfile_read_decode_done");
    progress.set_phase(LoadPhase::Parsing);
    let parsed = openmd_markdown::parse(&text, ext);
    crate::startup_prof::mark("bigfile_parse_done");
    // No word-count stats here: counting delays the install,
    // and the status bar already counts large documents on its
    // own background job after the document is visible (the
    // reference editor drops word count for large files
    // entirely; ours lands a moment later instead of blocking).
    if progress.is_cancelled() {
        return LoadOutcome::Cancelled;
    }
    LoadOutcome::Loaded(Box::new(LoadedDocument {
        text,
        encoding,
        suspect: warning.map(|w| w.suspected),
        parsed,
        stamp_mtime,
        stamp_len,
        stamp_hash,
    }))
}

/// Spawn the worker for one background load. The result is sent
/// as `(generation, outcome)`; the UI installs it only when
/// [`accept_result`] passes. Spawn failure is reported as a
/// failed load through the same channel shape by the caller.
pub fn spawn_load(
    generation: u64,
    path: PathBuf,
    ext: openmd_markdown::Extensions,
    progress: Arc<LoadProgress>,
) -> Option<std::sync::mpsc::Receiver<(u64, LoadOutcome)>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let worker_progress = progress.clone();
    let spawned = std::thread::Builder::new()
        .name("openmd-bigfile-load".to_string())
        // Parsing recurses on deeply nested documents; match
        // the main thread's stack like the startup prep thread.
        .stack_size(8 << 20)
        .spawn(move || {
            let outcome = load_document_blocking(&path, &ext, &worker_progress);
            let _ = tx.send((generation, outcome));
        });
    match spawned {
        Ok(_) => Some(rx),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds_match_reference_rules() {
        assert_eq!(LARGE_FILE_BYTES, 16 * 1024 * 1024);
        assert_eq!(OPEN_LIMIT_BYTES, 4 * 1024 * 1024 * 1024);
        assert_eq!(size_text(512), "512 B");
        assert_eq!(size_text(1536), "1.5 KiB");
        assert_eq!(size_text(36 * 1024 * 1024), "36.0 MiB");
    }

    #[test]
    fn progress_fraction_phase_and_cancel() {
        let p = LoadProgress::new(200);
        assert_eq!(p.fraction(), 0.0);
        assert_eq!(p.phase(), LoadPhase::Reading);
        p.add_read(50);
        assert_eq!(p.fraction(), 0.25);
        p.add_read(500);
        assert_eq!(p.fraction(), 1.0, "clamped");
        p.set_phase(LoadPhase::Parsing);
        assert_eq!(p.phase(), LoadPhase::Parsing);
        assert!(!p.is_cancelled());
        p.cancel();
        assert!(p.is_cancelled());
    }

    #[test]
    fn accept_result_state_machine() {
        // Current generation, not cancelled: install.
        assert!(accept_result(3, 3, false));
        // Superseded by a newer open: discard, however it ended.
        assert!(!accept_result(4, 3, false));
        assert!(!accept_result(4, 3, true));
        // Cancelled current load: discard.
        assert!(!accept_result(3, 3, true));
    }

    #[test]
    fn load_blocking_reads_decodes_and_parses() {
        let dir = std::env::temp_dir().join(format!("openmd-bigfile-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("doc.md");
        std::fs::write(&path, "# Title\n\nhello world\n").unwrap();
        let progress = LoadProgress::new(21);
        let ext = openmd_markdown::Extensions::default();
        match load_document_blocking(&path, &ext, &progress) {
            LoadOutcome::Loaded(doc) => {
                assert_eq!(doc.text, "# Title\n\nhello world\n");
                assert_eq!(doc.parsed.blocks.len(), 2);
                assert_eq!(doc.stamp_len, 21);
            }
            _ => panic!("expected Loaded"),
        }
        // Pre-cancelled: no read happens.
        let progress = LoadProgress::new(21);
        progress.cancel();
        assert!(matches!(
            load_document_blocking(&path, &ext, &progress),
            LoadOutcome::Cancelled
        ));
        // Missing file: Failed, not a panic.
        let progress = LoadProgress::new(0);
        assert!(matches!(
            load_document_blocking(&dir.join("nope.md"), &ext, &progress),
            LoadOutcome::Failed(_)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_blocking_refuses_binary() {
        // B-4: a large binary file must not bypass the binary
        // refusal through the background load path.
        let dir = std::env::temp_dir().join(format!("openmd-bigfile-bin-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("pic.png");
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend(std::iter::repeat_n(0u8, 1024));
        std::fs::write(&path, &bytes).unwrap();
        let progress = LoadProgress::new(bytes.len() as u64);
        let ext = openmd_markdown::Extensions::default();
        assert!(matches!(
            load_document_blocking(&path, &ext, &progress),
            LoadOutcome::Binary
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_capped_enforces_cumulative_limit() {
        // A reader yielding more than the limit (file grew after
        // its metadata was checked) fails instead of buffering
        // without bound; exactly-at-limit and cancellation keep
        // their semantics.
        let progress = LoadProgress::new(10);
        let mut over = std::io::Cursor::new(vec![b'x'; 11]);
        assert!(matches!(
            read_capped(&mut over, 10, 5, &progress),
            Err(LoadOutcome::Failed(_))
        ));
        let progress = LoadProgress::new(10);
        let mut exact = std::io::Cursor::new(vec![b'x'; 10]);
        assert!(matches!(
            read_capped(&mut exact, 10, 5, &progress),
            Ok(bytes) if bytes.len() == 10
        ));
        let progress = LoadProgress::new(10);
        progress.cancel();
        let mut some = std::io::Cursor::new(vec![b'x'; 3]);
        assert!(matches!(
            read_capped(&mut some, 10, 5, &progress),
            Err(LoadOutcome::Cancelled)
        ));
    }

    #[test]
    fn large_file_size_threshold() {
        let dir = std::env::temp_dir().join(format!("openmd-bigfile-size-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let small = dir.join("small.md");
        std::fs::write(&small, "x").unwrap();
        assert_eq!(large_file_size(&small), None);
        let big = dir.join("big.md");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(LARGE_FILE_BYTES + 1).unwrap();
        drop(f);
        assert_eq!(large_file_size(&big), Some(LARGE_FILE_BYTES + 1));
        assert_eq!(large_file_size(&dir.join("missing.md")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
