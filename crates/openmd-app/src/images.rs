//! Image loading + egui texture cache.
//!
//! Three sources, in order of preference:
//!
//! * **Local files** under the document's directory (or absolute paths):
//!   loaded synchronously, cached by path.
//! * **`http(s)` URLs**: fetched on a background thread (10 s timeout,
//!   16 MiB cap, redirects only to `http(s)`, no credentials sent), cached
//!   on disk under `~/.cache/openmd/images/` (keyed by a hash of the URL)
//!   and in memory as textures. While a download is in flight the
//!   renderer shows a loading placeholder; any failure shows a failed
//!   placeholder. Neither ever blocks the UI thread.
//! * **`data:` URLs** (base64 or percent-encoded): decoded
//!   synchronously, cached in memory.
//!
//! SVG images from any of the three sources are rasterised locally
//! (see `rasterize_svg`); script and external references inside an SVG
//! are never executed or fetched.
//!
//! Failed remote fetches retry automatically with backoff (up to
//! [`MAX_REMOTE_ATTEMPTS`] attempts), and the disk cache is pruned to
//! [`DISK_CACHE_MAX_BYTES`] / [`DISK_CACHE_MAX_AGE`] so it cannot grow
//! without bound.
//!
//! The cache also owns the *selected image* state used by the corner
//! resize handles in `render.rs` (which image is selected, and the
//! in-progress drag anchor / live width).

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use egui::{ColorImage, Context, Pos2, Rect, TextureHandle};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::rc::Rc;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

/// True for `http://` / `https://` URLs, scheme case-insensitively
/// (`HTTP://…` is a remote URL, not a local file named that).
pub fn is_http_url(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// True for `data:` URLs, scheme case-insensitively.
pub fn is_data_url(url: &str) -> bool {
    url.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:"))
}

/// Image format named by magic bytes: canonical extension, or
/// `None` when the bytes are not a recognised image. SVG is
/// recognised by its root element (see [`is_svg_bytes`]); gzip
/// alone does not count here (any file can be gzipped) — `.svgz`
/// is accepted only with the matching extension, see
/// [`validate_image_bytes`].
pub fn image_magic_kind(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.starts_with(b"BM")
        && bytes.len() > 26
        && bytes[6..10] == [0, 0, 0, 0]
        && matches!(u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]), 12 | 16 | 40 | 52 | 56 | 108 | 124)
    {
        Some("bmp")
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        Some("tif")
    } else if bytes.starts_with(&[0, 0, 1, 0]) {
        Some("ico")
    } else if bytes.len() > 12
        && &bytes[4..8] == b"ftyp"
        && matches!(&bytes[8..12], b"avif" | b"avis" | b"heic" | b"heix" | b"mif1")
    {
        Some("avif")
    } else if is_svg_bytes(bytes) && !bytes.starts_with(&[0x1F, 0x8B]) {
        Some("svg")
    } else {
        None
    }
}

/// Whether `bytes` may be treated as the image at `path` for
/// embedding/copying/uploading: the extension must be a known
/// image extension *and* the magic bytes must match it. A
/// document pointing `![x](../secret.txt)` (or a text file
/// renamed `.png`) at an exporter/uploader is rejected, so
/// arbitrary local files are never embedded or uploaded just
/// because Markdown called them an image. `path: None` (remote /
/// data: payloads with no file name) checks magic only.
pub fn validate_image_bytes(path: Option<&Path>, bytes: &[u8]) -> bool {
    let Some(kind) = image_magic_kind(bytes) else {
        // .svgz: gzip magic + matching extension; the payload is
        // validated again when rasterised.
        return bytes.starts_with(&[0x1F, 0x8B])
            && path
                .and_then(|p| p.extension())
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("svgz"));
    };
    let Some(path) = path else { return true };
    let Some(ext) = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
    else {
        return false;
    };
    match kind {
        "jpg" => ext == "jpg" || ext == "jpeg" || ext == "jfif",
        "tif" => ext == "tif" || ext == "tiff",
        "avif" => ext == "avif" || ext == "heic" || ext == "heif",
        other => ext == other,
    }
}

/// Validate the file at `path` as an image (extension + magic,
/// reading only a header window).
pub fn validate_image_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 8192];
    let mut filled = 0usize;
    while filled < head.len() {
        match file.read(&mut head[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return false,
        }
    }
    validate_image_bytes(Some(path), &head[..filled])
}

/// Create `dir` (and parents) for copied/extracted media,
/// refusing when the final component already exists as a symlink
/// (a planted `assets -> /victim` link must not redirect copies
/// outside the export folder) or as a non-directory.
pub fn ensure_real_dir(dir: &Path) -> std::io::Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("refusing to use symlinked directory {}", dir.display()),
            ));
        }
        if !meta.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("{} exists and is not a directory", dir.display()),
            ));
        }
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    // Re-check after creation (a racing symlink swap).
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => Ok(()),
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("refusing to use symlinked directory {}", dir.display()),
        )),
    }
}

/// Per-image download cap: larger responses are rejected, never buffered.
/// 16 MiB covers camera-photo JPEGs served at full size; the failure
/// placeholder names the cap when a download is rejected for size.
pub const MAX_REMOTE_BYTES: u64 = 16 * 1024 * 1024;
/// Whole-request timeout for a remote image fetch.
pub const REMOTE_TIMEOUT: Duration = Duration::from_secs(10);
/// Resize-handle width limits (px): the `{width=N}` value is clamped here.
pub const MIN_IMAGE_WIDTH: u32 = 40;
pub const MAX_IMAGE_WIDTH: u32 = 1200;
/// Largest SVG raster produced (either dimension).
const MAX_DIMENSION: u32 = 4096;
/// Largest texture dimension kept for display: bigger rasters (5000 px
/// screenshots, camera photos) are downsampled to fit instead of being
/// rejected. 2560 px covers a full-width image on a HiDPI display; the
/// preview never paints wider than the window (height is capped too).
pub const MAX_TEXTURE_DIMENSION: u32 = 2560;
/// Decode guard, checked from the image header *before* decoding: a
/// header claiming more pixels than this is refused without ever
/// allocating the full raster (dimension-bomb protection). 100 MP is
/// far past any real photo/screenshot a document would embed.
const MAX_DECODE_PIXELS: u64 = 100_000_000;
/// Per-axis decode guard, also from the header.
const MAX_DECODE_DIMENSION: u32 = 32_768;
/// Local files larger than this are not read into memory at all.
const MAX_LOCAL_BYTES: u64 = 128 * 1024 * 1024;
/// Total attempts for one remote image (initial try + retries).
pub const MAX_REMOTE_ATTEMPTS: u32 = 3;
/// Disk-cache size cap; oldest entries are pruned beyond this.
pub const DISK_CACHE_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Disk-cache age cap; entries older than this are pruned.
pub const DISK_CACHE_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
/// In-memory texture cache caps (v15): the local + remote maps
/// used to grow without bound for the life of a window — a
/// document (or a session of documents in one window) with
/// hundreds of distinct images kept every decoded texture
/// resident. Least-recently-used entries are evicted beyond
/// these caps; an evicted image simply reloads if it scrolls
/// back into view. 256 MiB of RGBA is ~64 full-HD textures,
/// far past any single viewport.
const MAX_TEXTURE_CACHE_ENTRIES: usize = 128;
const MAX_TEXTURE_CACHE_BYTES: u64 = 256 * 1024 * 1024;

/// Backoff before retry attempt `attempt` (1-based retry number):
/// 1 s, then 3 s.
fn retry_backoff(attempt: u32) -> Duration {
    match attempt {
        0 | 1 => Duration::from_secs(1),
        _ => Duration::from_secs(3),
    }
}

/// What the renderer should paint for an image URL.
#[derive(Clone)]
pub enum ImageState {
    /// Decoded texture, ready to draw. `natural` is the display
    /// size in px — the texture itself may be 2x (HiDPI SVG raster)
    /// or downsampled (huge photo), so layout must use `natural`.
    Ready { tex: TextureHandle, natural: egui::Vec2 },
    /// Download in flight; show a loading placeholder.
    Loading,
    /// The last download attempt failed and an automatic retry is
    /// scheduled (backoff). The placeholder says so — it must not keep
    /// claiming "loading" while nothing is in flight.
    Retrying { attempts: u32 },
    /// Missing / undecodable / download failed for good (until the
    /// user hits the placeholder's retry button, or a local file
    /// appears/changes on disk). `reason` carries the last remote
    /// error (e.g. the size cap) when there is one worth showing.
    Failed { reason: Option<String> },
}

/// One decoded image: one texture, or several for an animated
/// GIF/WebP (played back by wall clock, looping).
#[derive(Clone)]
struct CachedImage {
    frames: Vec<(TextureHandle, Duration)>,
    /// Quarter-resolution twin of each frame (large
    /// frames only), painted while drag-selecting on
    /// software GL (D-216): sampling a 1200x675 texture
    /// into its ~964x315 display rect cost ~2.6 ms of
    /// the ~11 ms median llvmpipe doc frame, and the
    /// quarter-res twin recovers nearly all of it
    /// (measured med 10.9 -> 8.6 ms, same as dropping
    /// the image). The full texture returns on the
    /// release frame; layout uses `natural` either
    /// way, so nothing moves.
    low_frames: Vec<Option<TextureHandle>>,
    natural: egui::Vec2,
    started: Instant,
}

impl CachedImage {
    /// Resident RGBA bytes across all animation frames.
    fn bytes(&self) -> u64 {
        let tex_bytes = |tex: &TextureHandle| {
            let [w, h] = tex.size();
            (w as u64).saturating_mul(h as u64).saturating_mul(4)
        };
        self.frames.iter().map(|(tex, _)| tex_bytes(tex)).sum::<u64>()
            + self
                .low_frames
                .iter()
                .flatten()
                .map(tex_bytes)
                .sum::<u64>()
    }

    fn current(&self, ctx: &Context, drag_low: bool) -> (TextureHandle, egui::Vec2) {
        let pick = |i: usize| {
            if drag_low {
                if let Some(Some(low)) = self.low_frames.get(i) {
                    return low.clone();
                }
            }
            self.frames[i].0.clone()
        };
        if self.frames.len() <= 1 {
            return (pick(0), self.natural);
        }
        let total: Duration = self.frames.iter().map(|(_, d)| *d).sum();
        let mut t = self.started.elapsed();
        if total > Duration::ZERO {
            t = Duration::from_millis((t.as_millis() % total.as_millis().max(1)) as u64);
        }
        let mut acc = Duration::ZERO;
        for (i, (_, delay)) in self.frames.iter().enumerate() {
            if t < acc + *delay {
                // Wake for the next frame.
                ctx.request_repaint_after((acc + *delay - t).max(Duration::from_millis(5)));
                return (pick(i), self.natural);
            }
            acc += *delay;
        }
        (pick(0), self.natural)
    }
}

#[derive(Clone)]
enum RemoteSlot {
    Ready(CachedImage),
    /// Download in flight; `attempt` is the 1-based attempt number
    /// and `generation` the cache generation that started it (a
    /// `clear()` bumps the generation, so a pre-clear download can
    /// never land in — or poison the disk cache for — a later
    /// request for the same URL).
    Loading { attempt: u32, generation: u64 },
    /// Last attempt failed. Retried automatically once `retry_at`
    /// passes, until `attempts` reaches [`MAX_REMOTE_ATTEMPTS`]; after
    /// that it stays failed until [`ImageCache::retry_image`].
    Failed {
        attempts: u32,
        retry_at: Instant,
        reason: Option<String>,
    },
}

/// The image the user clicked in the preview: its block index + URL
/// identify it across repaints, and the drag fields track an in-progress
/// corner resize (anchor = pointer x + width when the drag started, so
/// the width is computed from a fixed origin instead of the moving edge).
#[derive(Debug, Clone)]
pub struct SelectedImage {
    pub block_idx: usize,
    pub url: String,
    /// Source offset of this exact image span: distinguishes two
    /// same-URL images in one block (dragging the second must not
    /// resize/rewrite the first).
    pub source_start: usize,
    pub drag: Option<ResizeDrag>,
    /// Live width (px) while dragging or sliding; `None` = parsed width.
    pub live_width: Option<u32>,
}

/// Anchor for one corner-resize drag.
#[derive(Debug, Clone, Copy)]
pub struct ResizeDrag {
    /// Pointer x (screen px) when the drag started.
    pub start_pointer_x: f32,
    /// Image width (px) when the drag started.
    pub start_width: u32,
    /// True when the dragged handle is on the left edge.
    pub left: bool,
}

/// One cached local texture plus the file stamp it was loaded from.
/// The stamp (mtime + length) is re-checked on every lookup, so an
/// externally replaced / newly created file refreshes without a
/// document switch — and a cached failure is not permanent.
struct CachedLocal {
    tex: Option<CachedImage>,
    /// (mtime, length, inode on Unix / 0 elsewhere): the inode catches
    /// replace-by-rename within the same mtime tick at the same size.
    stamp: Option<(SystemTime, u64, u64)>,
}

/// Which map an LRU-order entry belongs to.
#[derive(Clone, PartialEq, Eq)]
enum CacheKey {
    Local(PathBuf),
    Remote(String),
}

/// Cache of decoded images, keyed by absolute path (local) or URL (remote).
pub struct ImageCache {
    textures: HashMap<PathBuf, CachedLocal>,
    remote: HashMap<String, RemoteSlot>,
    /// Least-recently-used order across both maps (front =
    /// coldest), for the entry/byte caps above. Touched on
    /// every hit and insert.
    lru: std::collections::VecDeque<CacheKey>,
    /// egui context of the owning window, remembered so a download
    /// thread can wake the UI the moment it finishes instead of
    /// waiting for the next input event / heartbeat frame.
    ctx: Option<Context>,
    completed_tx: Sender<(String, u64, Result<Vec<u8>, String>)>,
    completed_rx: Receiver<(String, u64, Result<Vec<u8>, String>)>,
    /// Bumped by `clear()`; downloads carry the generation they
    /// started in and stale results are dropped on arrival.
    generation: u64,
    selected: Option<SelectedImage>,
    /// (block_idx, url, rect) of images rendered this frame; the block
    /// row's click handler routes image clicks through these, because
    /// the row interact is topmost for clicks and the image widget
    /// itself never sees them (egui hit-testing). Cleared each frame
    /// by `render_blocks`.
    image_rects: Vec<(usize, String, usize, Rect)>,
    /// (block_idx, rect) of the selection slider row rendered this frame.
    control_rects: Vec<(usize, Rect)>,
    /// (block_idx, rect) of the corner resize handles rendered this frame.
    handle_rects: Vec<(usize, Rect)>,
    /// (block_idx, url, rect) of failed-image retry buttons rendered
    /// this frame (routed clicks, like `image_rects`).
    retry_rects: Vec<(usize, String, Rect)>,
}

impl Default for ImageCache {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            textures: HashMap::new(),
            remote: HashMap::new(),
            lru: std::collections::VecDeque::new(),
            completed_tx: tx,
            completed_rx: rx,
            generation: 0,
            selected: None,
            image_rects: Vec::new(),
            control_rects: Vec::new(),
            handle_rects: Vec::new(),
            retry_rects: Vec::new(),
            ctx: None,
        }
    }
}

impl ImageCache {
    /// Resolve `url` (as written in the Markdown) against the document dir.
    /// Returns `None` for remote URLs.
    ///
    /// `root_url` is the document's `typora-root-url` front matter value,
    /// with Typora's semantics:
    ///
    /// * Root-relative URLs (`/red.png`) resolve against the root.
    /// * Ordinary relative URLs resolve against the document directory
    ///   first — the root never hijacks them when the document-relative
    ///   file exists. When it does not, the root-joined path is the
    ///   fallback, so documents written against the old
    ///   root-for-everything behaviour (image only under the root)
    ///   keep working.
    /// * Absolute paths are taken as written; with a root set, a
    ///   `/…` path that exists literally but not under the root still
    ///   resolves to the literal file.
    ///
    /// Among the candidates the first that exists wins; if none does,
    /// the most specific candidate is returned so the placeholder (and
    /// the mtime refresh when the file appears) tracks the right path.
    /// Resolution runs every frame, so a file appearing at a
    /// higher-priority candidate is picked up on the next frame.
    pub fn resolve(doc_dir: Option<&Path>, root_url: Option<&str>, url: &str) -> Option<PathBuf> {
        if is_http_url(url) || is_data_url(url) {
            return None;
        }
        let clean = url.split(['#', '?']).next().unwrap_or(url);
        let clean = if clean.get(..16).is_some_and(|p| p.eq_ignore_ascii_case("file://localhost")) {
            &clean[16..]
        } else if clean.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://")) {
            &clean[7..]
        } else {
            clean
        };
        // Percent-encoded destinations (`my%20pic.png`,
        // `%E4%B8%AD%E6%96%87.png` — what other tools and browsers
        // write, and what `image_markdown` emits for `%`/`#`/`?` in
        // file names) decode to the real file name. If the decoded
        // path does not exist but a file literally named with the
        // `%XX` sequence does, the literal name wins, so documents
        // that worked before keep working.
        let decoded = percent_decode_path(clean);
        let root_base: Option<PathBuf> = root_url
            .map(str::trim)
            .filter(|root| !root.is_empty())
            // An http(s) root is a remote base (see
            // `resolve_remote_url`), never a filesystem path.
            .filter(|root| !is_http_url(root))
            .and_then(|root| {
                let root_path = PathBuf::from(percent_decode_path(root));
                if root_path.is_absolute() {
                    Some(root_path)
                } else {
                    doc_dir.map(|base| base.join(root_path))
                }
            });
        let candidates = |path_str: &str| -> Vec<PathBuf> {
            let p = PathBuf::from(path_str);
            let mut out: Vec<PathBuf> = Vec::new();
            if p.is_absolute() {
                // Root-relative (`/red.png`): root first, literal
                // absolute path as the fallback.
                if let Some(root) = &root_base {
                    if let Ok(rel) = p.strip_prefix("/") {
                        out.push(root.join(rel));
                    }
                }
                out.push(p);
            } else {
                if let Some(base) = doc_dir {
                    out.push(base.join(&p));
                }
                if let Some(root) = &root_base {
                    let rooted = root.join(&p);
                    if !out.contains(&rooted) {
                        out.push(rooted);
                    }
                }
            }
            out
        };
        let decoded_candidates = candidates(&decoded);
        if let Some(hit) = decoded_candidates.iter().find(|c| c.is_file()) {
            return Some(hit.clone());
        }
        if decoded != clean {
            if let Some(hit) = candidates(clean).into_iter().find(|c| c.is_file()) {
                return Some(hit);
            }
        }
        // Nothing exists yet: prefer the root candidate for relative
        // URLs when a root is configured (the placeholder then tracks
        // the path old documents expect the file to appear at), else
        // the first (document-relative / literal) candidate.
        let rel_with_root = !PathBuf::from(&decoded).is_absolute() && root_base.is_some();
        if rel_with_root {
            if let Some(last) = decoded_candidates.last() {
                return Some(last.clone());
            }
        }
        decoded_candidates.into_iter().next()
    }

    /// Remote URL for `url` under an http(s) `typora-root-url`, or
    /// `None` when the root is not remote / the URL is already
    /// absolute. Root-relative (`/pic.png`) resolves against the
    /// origin; ordinary relative paths join under the root path.
    pub fn resolve_remote_url(root_url: Option<&str>, url: &str) -> Option<String> {
        let root = root_url.map(str::trim).filter(|r| is_http_url(r))?;
        if is_http_url(url)
            || is_data_url(url)
            || url.starts_with("file:")
            || url.starts_with("//")
        {
            return None;
        }
        if let Some(rel) = url.strip_prefix('/') {
            // Origin = scheme://authority of the root.
            let after_scheme = root.split_once("://")?.1;
            let authority = after_scheme.split('/').next()?;
            let scheme = root.split_once("://")?.0;
            return Some(format!("{scheme}://{authority}/{rel}"));
        }
        let rel = url.strip_prefix("./").unwrap_or(url);
        Some(format!("{}/{}", root.trim_end_matches('/'), rel))
    }

    /// Mark `key` most-recently-used.
    fn touch(&mut self, key: CacheKey) {
        if let Some(pos) = self.lru.iter().position(|k| *k == key) {
            self.lru.remove(pos);
        }
        self.lru.push_back(key);
    }

    /// Evict least-recently-used entries until both caps hold.
    /// In-flight (`Loading`) remote slots are never evicted —
    /// dropping one would orphan its download; the
    /// just-inserted entry sits at the back and is kept even
    /// if it alone exceeds the byte cap (a visible image must
    /// still paint). Stale order entries (removed via
    /// `retry_image` / direct map edits in tests) are skipped.
    fn evict_over_cap(&mut self) {
        loop {
            let entries = self.textures.len() + self.remote.len();
            if entries <= 1 {
                return;
            }
            let bytes: u64 = self
                .textures
                .values()
                .filter_map(|c| c.tex.as_ref().map(|img| img.bytes()))
                .sum::<u64>()
                + self
                    .remote
                    .values()
                    .map(|slot| match slot {
                        RemoteSlot::Ready(img) => img.bytes(),
                        _ => 0,
                    })
                    .sum::<u64>();
            if entries <= MAX_TEXTURE_CACHE_ENTRIES && bytes <= MAX_TEXTURE_CACHE_BYTES {
                return;
            }
            // Find the coldest evictable entry.
            let mut victim: Option<usize> = None;
            for (i, key) in self.lru.iter().enumerate() {
                let evictable = match key {
                    CacheKey::Local(path) => self.textures.contains_key(path),
                    CacheKey::Remote(url) => matches!(
                        self.remote.get(url),
                        Some(RemoteSlot::Ready(_)) | Some(RemoteSlot::Failed { .. })
                    ),
                };
                if evictable {
                    victim = Some(i);
                    break;
                }
            }
            let Some(i) = victim else {
                // Everything resident is in flight; leave it.
                // Prune stale order entries so the queue cannot
                // grow without bound either.
                self.lru.retain(|key| match key {
                    CacheKey::Local(path) => self.textures.contains_key(path),
                    CacheKey::Remote(url) => self.remote.contains_key(url),
                });
                return;
            };
            if let Some(key) = self.lru.remove(i) {
                match key {
                    CacheKey::Local(path) => {
                        self.textures.remove(&path);
                    }
                    CacheKey::Remote(url) => {
                        self.remote.remove(&url);
                    }
                }
            }
        }
    }

    /// Load (or reuse) a texture for a local image path.
    /// Returns `None` when the file is missing or undecodable.
    ///
    /// The cached entry is keyed by the file's (mtime, length) stamp,
    /// re-stat'ed on every lookup: replacing the file externally, or
    /// creating a previously missing one, refreshes the texture on the
    /// next frame instead of showing the stale image / placeholder
    /// until the document is reopened. Failures are cached only for
    /// the stamp that produced them, never permanently.
    pub fn texture(
        &mut self,
        ctx: &Context,
        path: &Path,
        drag_low: bool,
    ) -> Option<(TextureHandle, egui::Vec2)> {
        let stamp = std::fs::metadata(path).ok().and_then(|m| {
            #[cfg(unix)]
            let ino = {
                use std::os::unix::fs::MetadataExt as _;
                m.ino()
            };
            #[cfg(not(unix))]
            let ino = 0u64;
            m.modified().ok().map(|mtime| (mtime, m.len(), ino))
        });
        if let Some(hit) = self.textures.get(path) {
            if hit.stamp == stamp {
                let out = hit.tex.as_ref().map(|img| img.current(ctx, drag_low));
                self.touch(CacheKey::Local(path.to_path_buf()));
                return out;
            }
        }
        let loaded = if stamp.is_some() {
            load_texture(ctx, path)
        } else {
            None
        };
        let out = loaded.as_ref().map(|img| img.current(ctx, drag_low));
        self.textures.insert(
            path.to_path_buf(),
            CachedLocal { tex: loaded, stamp },
        );
        self.touch(CacheKey::Local(path.to_path_buf()));
        self.evict_over_cap();
        out
    }

    /// Manual retry for a failed image (the placeholder's retry
    /// button): drop the cached failure so the next frame reloads —
    /// a fresh download for remote URLs, a fresh read for local files
    /// and `data:` URLs. No-op for images that are not failed.
    pub fn retry_image(&mut self, doc_dir: Option<&Path>, root_url: Option<&str>, url: &str) {
        if is_http_url(url) {
            if matches!(self.remote.get(url), Some(RemoteSlot::Failed { .. })) {
                self.remote.remove(url);
            }
            return;
        }
        // Remote root-url: the slot is keyed by the resolved URL,
        // unless a document-relative file shadows it (same rule as
        // `texture_for`).
        if let Some(remote) = Self::resolve_remote_url(root_url, url) {
            let local_shadow = !url.starts_with('/')
                && doc_dir.is_some_and(|d| d.join(url.split(['#', '?']).next().unwrap_or(url)).is_file());
            if !local_shadow {
                if matches!(self.remote.get(&remote), Some(RemoteSlot::Failed { .. })) {
                    self.remote.remove(&remote);
                }
                return;
            }
        }
        if is_data_url(url) {
            let key = format!("data:{:016x}", hash_str(url));
            if matches!(self.remote.get(&key), Some(RemoteSlot::Failed { .. })) {
                self.remote.remove(&key);
            }
            return;
        }
        if let Some(path) = Self::resolve(doc_dir, root_url, url) {
            self.textures.remove(&path);
        }
    }

    /// Texture for any image URL: local path, `http(s)` remote, or `data:`.
    /// Never blocks: a remote fetch runs on a background thread and this
    /// returns `Loading` until it completes (callers should repaint when
    /// the state changes; egui repaints on texture load anyway).
    pub fn texture_for(
        &mut self,
        ctx: &Context,
        doc_dir: Option<&Path>,
        root_url: Option<&str>,
        url: &str,
        drag_low: bool,
    ) -> ImageState {
        // Remember the window's context so download threads can wake
        // the UI on completion (see `texture_remote`).
        self.ctx = Some(ctx.clone());
        self.poll_completed(ctx);
        if is_http_url(url) {
            return self.texture_remote(ctx, url, drag_low);
        }
        if is_data_url(url) {
            return self.texture_data(ctx, url, drag_low);
        }
        // http(s) typora-root-url: relative images load from the
        // remote root, except a document-relative file that exists
        // locally still wins for ordinary relative paths (the root
        // never hijacks a local file).
        if let Some(remote) = Self::resolve_remote_url(root_url, url) {
            let local_shadow = !url.starts_with('/')
                && doc_dir.is_some_and(|d| {
                    d.join(percent_decode_path(url.split(['#', '?']).next().unwrap_or(url)))
                        .is_file()
                });
            if !local_shadow {
                return self.texture_remote(ctx, &remote, drag_low);
            }
        }
        match Self::resolve(doc_dir, root_url, url) {
            Some(path) => match self.texture(ctx, &path, drag_low) {
                Some((tex, natural)) => ImageState::Ready { tex, natural },
                None => ImageState::Failed { reason: None },
            },
            None => ImageState::Failed { reason: None },
        }
    }

    /// Move finished background downloads into the texture cache.
    /// Runs on the UI thread (texture creation needs the egui context).
    fn poll_completed(&mut self, ctx: &Context) {
        let mut landed = false;
        while let Ok((key, generation, result)) = self.completed_rx.try_recv() {
            // Only the Loading slot that started this exact download
            // (same generation) accepts the result. A `clear()` in
            // between bumps the generation: the stale result — even
            // if a fresh request for the same URL is now Loading —
            // is dropped, and never reaches the disk cache.
            let attempt = match self.remote.get(&key) {
                Some(RemoteSlot::Loading { attempt, generation: g })
                    if *g == generation && generation == self.generation =>
                {
                    *attempt
                }
                _ => continue,
            };
            landed = true;
            let failed = |cache: &mut Self, key: String, attempt: u32, reason: Option<String>| {
                let backoff = retry_backoff(attempt);
                if attempt < MAX_REMOTE_ATTEMPTS {
                    // Wake the UI when the automatic retry comes due,
                    // so the retry starts on time even if the user
                    // never touches the window (no heartbeat wait).
                    ctx.request_repaint_after(backoff);
                }
                cache.touch(CacheKey::Remote(key.clone()));
                cache.remote.insert(
                    key,
                    RemoteSlot::Failed {
                        attempts: attempt,
                        retry_at: Instant::now() + backoff,
                        reason,
                    },
                );
            };
            match result {
                Ok(bytes) => match make_cached_image(ctx, &format!("remote:{key}"), &bytes) {
                    Some(img) => {
                        // Cache the bytes on disk only once they decoded:
                        // a corrupt download must not poison the disk cache.
                        write_disk_cache(&key, &bytes);
                        self.touch(CacheKey::Remote(key.clone()));
                        self.remote.insert(key, RemoteSlot::Ready(img));
                        self.evict_over_cap();
                    }
                    None => failed(
                        self,
                        key,
                        attempt,
                        Some("downloaded data is not a decodable image".to_string()),
                    ),
                },
                Err(e) => failed(self, key, attempt, Some(e)),
            }
        }
        // Something landed (success or failure): paint the frame that
        // shows the new state now. The download thread also requests a
        // repaint itself, so this frame happens promptly even when the
        // window was idle — `poll_completed` only runs inside a frame,
        // and without the thread's wake-up that frame could be the
        // 20 s heartbeat. Only repaint when something completed, or
        // the UI would spin.
        if landed {
            ctx.request_repaint();
        }
    }

    fn texture_remote(&mut self, ctx: &Context, url: &str, drag_low: bool) -> ImageState {
        let key = url.to_string();
        let mut attempt = 1;
        match self.remote.get(&key) {
            Some(RemoteSlot::Ready(img)) => {
                let (tex, natural) = img.current(ctx, drag_low);
                self.touch(CacheKey::Remote(key));
                return ImageState::Ready { tex, natural };
            }
            Some(RemoteSlot::Loading { .. }) => return ImageState::Loading,
            Some(RemoteSlot::Failed {
                attempts,
                retry_at,
                reason,
            }) => {
                if *attempts >= MAX_REMOTE_ATTEMPTS {
                    return ImageState::Failed {
                        reason: reason.clone(),
                    };
                }
                let now = Instant::now();
                if now < *retry_at {
                    // Wake up when the retry comes due.
                    ctx.request_repaint_after(*retry_at - now);
                    // Report the failure honestly while backing off —
                    // nothing is loading right now.
                    return ImageState::Retrying {
                        attempts: *attempts,
                    };
                }
                attempt = attempts + 1;
            }
            None => {}
        }
        // Disk cache first: a previous session may already have the bytes.
        if let Ok(bytes) = std::fs::read(disk_cache_path(&key)) {
            if bytes.len() as u64 <= MAX_REMOTE_BYTES {
                if let Some(img) = make_cached_image(ctx, &format!("remote:{key}"), &bytes) {
                    touch_disk_cache(&key);
                    let (tex, natural) = img.current(ctx, drag_low);
                    self.touch(CacheKey::Remote(key.clone()));
                    self.remote.insert(key, RemoteSlot::Ready(img));
                    self.evict_over_cap();
                    return ImageState::Ready { tex, natural };
                }
            }
            // Corrupt / oversize disk entry: drop it so we refetch.
            let _ = std::fs::remove_file(disk_cache_path(&key));
        }
        // Kick off the background download; placeholder until it lands.
        // The thread wakes the UI itself when it finishes: success
        // shows immediately and a failure flips to the retrying /
        // unavailable placeholder at once, instead of both waiting
        // for the next input event or the 20 s heartbeat frame.
        let tx = self.completed_tx.clone();
        let url_owned = url.to_string();
        let key_owned = key.clone();
        let generation = self.generation;
        let wake = self.ctx.clone().unwrap_or_else(|| ctx.clone());
        std::thread::spawn(move || {
            let result = fetch_remote_bytes(&url_owned, REMOTE_TIMEOUT);
            let _ = tx.send((key_owned, generation, result));
            wake.request_repaint();
        });
        self.touch(CacheKey::Remote(key.clone()));
        self.remote.insert(key, RemoteSlot::Loading { attempt, generation });
        self.evict_over_cap();
        ImageState::Loading
    }

    fn texture_data(&mut self, ctx: &Context, url: &str, drag_low: bool) -> ImageState {
        let key = format!("data:{:016x}", hash_str(url));
        match self.remote.get(&key) {
            Some(RemoteSlot::Ready(img)) => {
                let (tex, natural) = img.current(ctx, drag_low);
                self.touch(CacheKey::Remote(key));
                return ImageState::Ready { tex, natural };
            }
            Some(RemoteSlot::Failed { .. }) => {
                return ImageState::Failed { reason: None }
            }
            Some(RemoteSlot::Loading { .. }) => return ImageState::Loading,
            None => {}
        }
        let slot = match decode_data_url(url)
            .and_then(|bytes| make_cached_image(ctx, &format!("remote:{key}"), &bytes))
        {
            Some(img) => RemoteSlot::Ready(img),
            None => RemoteSlot::Failed {
                attempts: MAX_REMOTE_ATTEMPTS,
                retry_at: Instant::now(),
                reason: None,
            },
        };
        let state = match &slot {
            RemoteSlot::Ready(img) => {
                let (tex, natural) = img.current(ctx, drag_low);
                ImageState::Ready { tex, natural }
            }
            _ => ImageState::Failed { reason: None },
        };
        self.touch(CacheKey::Remote(key.clone()));
        self.remote.insert(key, slot);
        self.evict_over_cap();
        state
    }

    /// Drop cached textures (call when switching documents).
    pub fn clear(&mut self) {
        // Invalidate every in-flight download: results arriving
        // after this carry the old generation and are dropped.
        self.generation = self.generation.wrapping_add(1);
        self.textures.clear();
        self.remote.clear();
        self.lru.clear();
        self.selected = None;
        self.clear_frame_rects();
        // Drain stale download results so they cannot land in the new doc.
        while self.completed_rx.try_recv().is_ok() {}
    }

    // -- per-frame hit-test rects (routed clicks, see render.rs) -----------

    /// Clear the rects recorded this frame (call at the top of each frame).
    pub fn clear_frame_rects(&mut self) {
        self.image_rects.clear();
        self.control_rects.clear();
        self.handle_rects.clear();
        self.retry_rects.clear();
    }

    /// Record where a failed image's retry button was rendered.
    pub fn record_retry_rect(&mut self, block_idx: usize, url: &str, rect: Rect) {
        self.retry_rects
            .retain(|(bi, u, _)| !(*bi == block_idx && u == url));
        self.retry_rects.push((block_idx, url.to_string(), rect));
    }

    /// URL of the retry button in `block_idx` containing `pos`, if any.
    pub fn retry_at(&self, block_idx: usize, pos: Pos2) -> Option<String> {
        self.retry_rects
            .iter()
            .find(|(bi, _, r)| *bi == block_idx && r.contains(pos))
            .map(|(_, u, _)| u.clone())
    }

    /// Record where an image was rendered this frame.
    pub fn record_image_rect(&mut self, block_idx: usize, url: &str, source_start: usize, rect: Rect) {
        self.image_rects
            .retain(|(bi, u, ss, _)| !(*bi == block_idx && u == url && *ss == source_start));
        self.image_rects.push((block_idx, url.to_string(), source_start, rect));
    }

    /// Record where the selection slider row was rendered this frame.
    pub fn record_controls_rect(&mut self, block_idx: usize, rect: Rect) {
        self.control_rects.retain(|(bi, _)| *bi != block_idx);
        self.control_rects.push((block_idx, rect));
    }

    /// Record where a corner resize handle was rendered this frame.
    pub fn record_handle_rect(&mut self, block_idx: usize, rect: Rect) {
        self.handle_rects.push((block_idx, rect));
    }

    /// (block_idx, URL, source_start) of any painted image
    /// at `pos` — the blank-area / Split right-click route,
    /// where no block row claimed the click (R4-03).
    pub fn image_at_pos(&self, pos: Pos2) -> Option<(usize, String, usize)> {
        self.image_rects
            .iter()
            .rev()
            .find(|(_, _, _, r)| r.contains(pos))
            .map(|(bi, u, ss, _)| (*bi, u.clone(), *ss))
    }

    /// Painted rect of the image at `pos`, if any
    /// (dyn21 B: drag focus snaps to the nearer syntax
    /// edge by the rect's vertical centre).
    pub fn image_rect_at_pos(&self, pos: Pos2) -> Option<Rect> {
        self.image_rects
            .iter()
            .rev()
            .find(|(_, _, _, r)| r.contains(pos))
            .map(|(_, _, _, r)| *r)
    }

    /// True when any image rect was recorded for
    /// `block_idx` this frame (dyn19 B review): a press
    /// that then misses every rect is on the blank
    /// margin beside the image or on its expanded
    /// source line, not on the image body.
    pub fn has_image_rect(&self, block_idx: usize) -> bool {
        self.image_rects.iter().any(|(bi, _, _, _)| *bi == block_idx)
    }

    /// (URL, source_start) of the image in `block_idx` at `pos`.
    pub fn image_at(&self, block_idx: usize, pos: Pos2) -> Option<(String, usize)> {
        self.image_rects
            .iter()
            .find(|(bi, _, _, r)| *bi == block_idx && r.contains(pos))
            .map(|(_, u, ss, _)| (u.clone(), *ss))
    }

    /// True when `pos` is on this block's selection controls (slider row).
    pub fn controls_hit(&self, block_idx: usize, pos: Pos2) -> bool {
        self.control_rects
            .iter()
            .any(|(bi, r)| *bi == block_idx && r.contains(pos))
    }

    /// True when `pos` is on one of this block's corner resize handles.
    pub fn handle_hit(&self, block_idx: usize, pos: Pos2) -> bool {
        self.handle_rects
            .iter()
            .any(|(bi, r)| *bi == block_idx && r.contains(pos))
    }

    // -- selection / corner resize ------------------------------------------

    /// True when this exact image (block + URL + source offset) is selected.
    pub fn is_selected(&self, block_idx: usize, url: &str, source_start: usize) -> bool {
        matches!(&self.selected, Some(s) if s.block_idx == block_idx && s.url == url && s.source_start == source_start)
    }

    /// Select an image (click). Selecting another image replaces it.
    pub fn select(&mut self, block_idx: usize, url: &str, source_start: usize) {
        if !self.is_selected(block_idx, url, source_start) {
            self.selected = Some(SelectedImage {
                block_idx,
                url: url.to_string(),
                source_start,
                drag: None,
                live_width: None,
            });
        }
    }

    /// Live width for this exact image only — dragging one image
    /// must not make every other image in the document follow.
    pub fn live_width_for(&self, block_idx: usize, url: &str, source_start: usize) -> Option<u32> {
        if self.is_selected(block_idx, url, source_start) {
            self.live_width()
        } else {
            None
        }
    }

    /// Drop the live-width override (write-back failed: show the
    /// real parsed width again instead of a fake success).
    pub fn clear_live_width(&mut self) {
        if let Some(sel) = &mut self.selected {
            sel.live_width = None;
            sel.drag = None;
        }
    }

    /// True while a corner-resize drag is in progress (the
    /// document-selection drag must not fight it).
    pub fn is_resizing(&self) -> bool {
        self.selected.as_ref().is_some_and(|s| s.drag.is_some())
    }

    /// (block_idx, url, source_start) of the selected image.
    pub fn selected_image(&self) -> Option<(usize, String, usize)> {
        self.selected
            .as_ref()
            .map(|s| (s.block_idx, s.url.clone(), s.source_start))
    }

    /// Reload all images: drop cached textures/downloads so the
    /// next frame re-reads from disk/network (selection kept).
    pub fn reload(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.textures.clear();
        self.remote.clear();
        self.lru.clear();
        while self.completed_rx.try_recv().is_ok() {}
    }

    /// Clear the selection (e.g. Escape, or the image left the document).
    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    /// Start a corner drag: remember the pointer x and width at grab time.
    pub fn begin_resize(&mut self, pointer_x: f32, start_width: u32, left: bool) {
        if let Some(sel) = &mut self.selected {
            sel.drag = Some(ResizeDrag {
                start_pointer_x: pointer_x,
                start_width,
                left,
            });
            sel.live_width = Some(start_width);
        }
    }

    /// Update the live width from the current pointer x. Returns the new
    /// (clamped) width, or `None` when no drag is in progress.
    pub fn resize_to_pointer(&mut self, pointer_x: f32) -> Option<u32> {
        let sel = self.selected.as_mut()?;
        let drag = sel.drag?;
        let w = dragged_width(drag.start_width, drag.start_pointer_x, pointer_x, drag.left);
        sel.live_width = Some(w);
        Some(w)
    }

    /// End a drag, returning the final width to commit (if any). The
    /// live width is kept (not cleared) so the release frame and the
    /// slider keep showing the committed width until the reparse lands
    /// and the parsed width catches up — clearing it here made the
    /// slider/image show the pre-drag width for one frame.
    /// `clear_live_width_if` drops it once parsed == live.
    pub fn end_resize(&mut self) -> Option<u32> {
        let sel = self.selected.as_mut()?;
        let drag = sel.drag.take()?;
        // Width unchanged from grab time (click on a handle,
        // or press lost before any move): nothing to commit
        // — writing it back would rewrite `![](url)` into
        // `<img width="N">` for no change (R6 review).
        if sel.live_width == Some(drag.start_width) {
            sel.live_width = None;
            return None;
        }
        sel.live_width
    }

    /// Drop the live-width override once the parsed `{width=N}` equals
    /// it (the commit has landed in the document).
    pub fn clear_live_width_if(&mut self, parsed: Option<u32>) {
        if let Some(sel) = &mut self.selected {
            if sel.drag.is_none() && sel.live_width.is_some() && sel.live_width == parsed {
                sel.live_width = None;
            }
        }
    }

    /// Live width override while dragging / sliding; `None` = parsed width.
    pub fn live_width(&self) -> Option<u32> {
        self.selected.as_ref().and_then(|s| s.live_width)
    }

    /// Set the live width (slider drag); only when an image is selected.
    pub fn set_live_width(&mut self, width: u32) {
        if let Some(sel) = &mut self.selected {
            sel.live_width = Some(clamp_image_width(width));
        }
    }

    /// The live width to commit for a slider drag. Kept (not taken)
    /// for the same one-frame-lag reason as `end_resize`.
    pub fn take_live_width(&mut self) -> Option<u32> {
        self.selected.as_ref().and_then(|s| s.live_width)
    }

    /// True while a corner drag is in progress on the selected image.
    pub fn resizing(&self) -> bool {
        matches!(&self.selected, Some(s) if s.drag.is_some())
    }
}

/// Clamp a `{width=N}` value to the supported range (40–1200 px).
pub fn clamp_image_width(width: u32) -> u32 {
    width.clamp(MIN_IMAGE_WIDTH, MAX_IMAGE_WIDTH)
}

/// Width (px) for a corner drag, from the drag anchor: moving the pointer
/// right grows the image for a right handle and shrinks it for a left one
/// (and vice versa). Result is clamped to 40–1200 px.
pub fn dragged_width(start_width: u32, start_pointer_x: f32, pointer_x: f32, left: bool) -> u32 {
    let delta = pointer_x - start_pointer_x;
    let w = if left {
        start_width as f32 - delta
    } else {
        start_width as f32 + delta
    };
    clamp_image_width(w.round() as u32)
}

/// Parse the selected-image px width box (F-42): a bare
/// number, optionally with a `px` suffix and surrounding
/// space. The result is clamped to the same range as the
/// slider / corner drag, so all three write back through
/// `set_image_width` identically. `None` = not a width
/// (empty, text, negative, fractional) — the box reverts.
pub fn parse_image_px_input(input: &str) -> Option<u32> {
    let text = input.trim();
    let digits = text
        .strip_suffix("px")
        .or_else(|| text.strip_suffix("PX"))
        .map(str::trim_end)
        .unwrap_or(text);
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().map(clamp_image_width)
}

/// Disk-cache file for a remote URL. Overridable in tests through the
/// `OPENMD_IMAGE_CACHE_DIR` environment variable.
pub fn disk_cache_path(key: &str) -> PathBuf {
    if let Ok(dir) = std::env::var("OPENMD_IMAGE_CACHE_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join(format!("{:016x}", hash_str(key)));
        }
    }
    // Platform cache dir (LOCALAPPDATA / ~/Library/Caches /
    // XDG_CACHE_HOME or ~/.cache) — never `$HOME/.cache` on
    // Windows/macOS, never relative to the launch directory.
    crate::config::cache_dir()
        .join("images")
        .join(format!("{:016x}", hash_str(key)))
}

fn hash_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Write decoded remote bytes to the disk cache, creating the cache
/// directory on first use. Failures are ignored (memory cache still works).
fn write_disk_cache(key: &str, bytes: &[u8]) {
    let path = disk_cache_path(key);
    if let Some(parent) = path.parent().map(|p| p.to_path_buf()) {
        if std::fs::create_dir_all(&parent).is_ok() {
            let _ = std::fs::write(path, bytes);
            prune_disk_cache_once(&parent);
        }
    }
}

/// Refresh a cache entry's mtime on use, so pruning evicts the
/// least-recently-used entries first.
fn touch_disk_cache(key: &str) {
    let path = disk_cache_path(key);
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&path) {
        let _ = f.set_modified(SystemTime::now());
    }
}

/// Prune the disk cache at most once per process (on first write).
fn prune_disk_cache_once(dir: &Path) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let dir = dir.to_path_buf();
    ONCE.call_once(move || {
        prune_cache_dir(&dir, DISK_CACHE_MAX_BYTES, DISK_CACHE_MAX_AGE);
    });
}

/// Delete cache entries older than `max_age`, then oldest-first until
/// the directory is at most `max_bytes`. Returns bytes freed.
pub fn prune_cache_dir(dir: &Path, max_bytes: u64, max_age: Duration) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total: u64 = 0;
    let mut freed: u64 = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(now);
        let size = meta.len();
        if now.duration_since(modified).unwrap_or(Duration::ZERO) > max_age {
            if std::fs::remove_file(entry.path()).is_ok() {
                freed += size;
            }
            continue;
        }
        total += size;
        files.push((entry.path(), size, modified));
    }
    files.sort_by_key(|(_, _, m)| *m);
    for (path, size, _) in files {
        if total <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= size;
            freed += size;
        }
    }
    freed
}

/// GET `url` with a timeout and a hard body cap. Only `http(s)` is ever
/// requested; ureq follows redirects only within `http(s)`, and no
/// credentials are attached. Errors are strings (status / timeout / size).
pub fn fetch_remote_bytes(url: &str, timeout: Duration) -> Result<Vec<u8>, String> {
    let response = crate::util::http_agent(url)
        .get(url)
        .timeout(timeout)
        .call()
        .map_err(|e| crate::util::http_error(&e))?;
    let mut reader = response.into_reader().take(MAX_REMOTE_BYTES + 1);
    let mut buf = Vec::new();
    reader
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 > MAX_REMOTE_BYTES {
        return Err(format!(
            "remote image exceeds the {} MiB download cap",
            MAX_REMOTE_BYTES / (1024 * 1024)
        ));
    }
    Ok(buf)
}

/// Decode a `data:[<mediatype>][;base64],<data>` URL. Image payloads
/// only, in either encoding: base64, or percent-encoded raw bytes
/// (the usual form for inline SVG: `data:image/svg+xml,%3Csvg...%3E`).
pub fn decode_data_url(url: &str) -> Option<Vec<u8>> {
    if !is_data_url(url) {
        return None;
    }
    let rest = &url[5..];
    let (meta, data) = rest.split_once(',')?;
    let mut parts = meta.split(';');
    let media = parts.next().unwrap_or("");
    if !media.is_empty() && !media.to_ascii_lowercase().starts_with("image/") {
        return None;
    }
    let is_base64 = parts.any(|p| p.eq_ignore_ascii_case("base64"));
    let bytes = if is_base64 {
        BASE64.decode(data.trim()).ok()?
    } else {
        percent_decode(data)?
    };
    if bytes.is_empty() || bytes.len() as u64 > MAX_REMOTE_BYTES {
        return None;
    }
    Some(bytes)
}

/// Percent-decode `%XX` escapes to raw bytes. `+` is a literal plus
/// (data URLs are not form-encoded). Invalid escapes are `None`.
fn percent_decode(data: &str) -> Option<Vec<u8>> {
    let bytes = data.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

/// Bytes for a remote/`data:` image for PDF export: disk cache first,
/// then a synchronous fetch (export already blocks; same caps and
/// no-credential rules as the background loader), caching the result.
/// `None` when unavailable — the exporter draws a placeholder.
pub fn remote_image_bytes(url: &str) -> Option<Vec<u8>> {
    if is_data_url(url) {
        return decode_data_url(url);
    }
    if !is_http_url(url) {
        return None;
    }
    if let Ok(bytes) = std::fs::read(disk_cache_path(url)) {
        if !bytes.is_empty() && bytes.len() as u64 <= MAX_REMOTE_BYTES {
            touch_disk_cache(url);
            return Some(bytes);
        }
    }
    let bytes = fetch_remote_bytes(url, REMOTE_TIMEOUT).ok()?;
    // Only cache bytes that actually decode as an image.
    decode_image_bytes(&bytes)?;
    write_disk_cache(url, &bytes);
    Some(bytes)
}

/// Header dimensions of a raster image, without decoding any pixels.
/// `None` for SVG / unknown / corrupt headers.
pub fn probe_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.into_dimensions().ok()
}

/// True when header dimensions are beyond the decode guard (see
/// [`MAX_DECODE_PIXELS`]): such images are refused *before* decoding,
/// so a hostile header never triggers a giant allocation.
fn dimensions_too_large(w: u32, h: u32) -> bool {
    w == 0
        || h == 0
        || w > MAX_DECODE_DIMENSION
        || h > MAX_DECODE_DIMENSION
        || w as u64 * h as u64 > MAX_DECODE_PIXELS
}

/// Decode raster bytes to a `DynamicImage` with the header guard
/// applied first. No downsampling — the PDF exporter uses this and
/// scales to the page itself. `None` for undecodable / absurd images.
pub fn decode_raster_bytes(bytes: &[u8]) -> Option<image::DynamicImage> {
    if let Some((w, h)) = probe_image_dimensions(bytes) {
        if dimensions_too_large(w, h) {
            return None;
        }
    }
    // Decode with an allocation limit as the second line of defence
    // (headers that lie, or formats whose probe failed).
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    if dimensions_too_large(img.width(), img.height()) {
        return None;
    }
    // EXIF orientation: a portrait phone photo must not embed sideways.
    Some(apply_exif_orientation(img, exif_orientation(bytes)))
}

/// EXIF orientation (1..=8) from JPEG APP1 / PNG eXIf / WebP EXIF
/// chunks, parsed directly (no extra dependency, bounded scan).
pub fn exif_orientation(bytes: &[u8]) -> Option<u8> {
    fn tiff_orientation(tiff: &[u8]) -> Option<u8> {
        let le = match tiff.get(0..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let u16_at = |off: usize| -> Option<u16> {
            let b = tiff.get(off..off + 2)?;
            Some(if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) })
        };
        let u32_at = |off: usize| -> Option<u32> {
            let b = tiff.get(off..off + 4)?;
            Some(if le { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) })
        };
        if u16_at(2)? != 42 {
            return None;
        }
        let ifd = u32_at(4)? as usize;
        let count = u16_at(ifd)? as usize;
        for i in 0..count.min(256) {
            let entry = ifd + 2 + i * 12;
            if u16_at(entry)? == 0x0112 {
                // Orientation is defined as SHORT (type 3), count 1.
                // Anything else is malformed EXIF: reject instead of
                // truncating a LONG / oversized count into a bogus
                // rotation (262 must not become orientation 6).
                if u16_at(entry + 2)? != 3 || u32_at(entry + 4)? != 1 {
                    return None;
                }
                let v = u16_at(entry + 8)?;
                return (1..=8).contains(&v).then_some(v as u8);
            }
        }
        None
    }
    // JPEG: walk segments looking for APP1 Exif\0\0.
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2usize;
        while i + 4 <= bytes.len() && bytes[i] == 0xFF {
            let marker = bytes[i + 1];
            if marker == 0xDA || marker == 0xD9 {
                break;
            }
            let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if len < 2 || i + 2 + len > bytes.len() {
                break;
            }
            let seg = &bytes[i + 4..i + 2 + len];
            if marker == 0xE1 && seg.starts_with(b"Exif\0\0") {
                return tiff_orientation(&seg[6..]);
            }
            i += 2 + len;
        }
        return None;
    }
    // PNG eXIf chunk (raw TIFF stream).
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        let mut i = 8usize;
        while i + 8 <= bytes.len() {
            let len = u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) as usize;
            let kind = &bytes[i + 4..i + 8];
            if kind == b"eXIf" {
                return tiff_orientation(bytes.get(i + 8..i + 8 + len)?);
            }
            if kind == b"IDAT" || len > bytes.len() {
                break;
            }
            i += 12 + len;
        }
        return None;
    }
    // WebP EXIF chunk (raw TIFF stream, RIFF chunk walk).
    if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let mut i = 12usize;
        while i + 8 <= bytes.len() {
            let kind = &bytes[i..i + 4];
            let len = u32::from_le_bytes([bytes[i + 4], bytes[i + 5], bytes[i + 6], bytes[i + 7]]) as usize;
            if kind == b"EXIF" {
                return tiff_orientation(bytes.get(i + 8..i + 8 + len)?);
            }
            i += 8 + len + (len % 2);
        }
    }
    None
}

fn apply_exif_orientation(img: image::DynamicImage, orientation: Option<u8>) -> image::DynamicImage {
    match orientation {
        Some(2) => img.fliph(),
        Some(3) => img.rotate180(),
        Some(4) => img.flipv(),
        Some(5) => img.rotate90().fliph(),
        Some(6) => img.rotate90(),
        Some(7) => img.rotate270().fliph(),
        Some(8) => img.rotate270(),
        _ => img,
    }
}

/// One decoded frame: pixels, display delay, natural (layout) size.
pub struct DecodedFrame {
    pub color: ColorImage,
    pub delay: Duration,
    pub natural: (f32, f32),
}

/// Cap on animated frames kept (a 10k-frame GIF must not OOM the UI).
const MAX_ANIM_FRAMES: usize = 240;
/// Cap on total animated pixels across frames.
const MAX_ANIM_PIXELS: u64 = 64_000_000;

/// Decode image bytes into frames: animated GIF/WebP yield every
/// frame (played back by the cache), everything else one frame.
/// SVG rasterises at 2x natural size for HiDPI sharpness — layout
/// uses `natural`, not the texture size. EXIF orientation applied.
pub fn decode_image_frames(bytes: &[u8]) -> Option<Vec<DecodedFrame>> {
    if is_svg_bytes(bytes) {
        let (nat_w, nat_h) = svg_natural_size_bytes(bytes)?;
        let target = (nat_w * 2.0).round().clamp(1.0, MAX_DIMENSION as f32) as u32;
        let frame_at = |t: f32, delay: Duration| -> Option<DecodedFrame> {
            let raster = rasterize_svg_at(bytes, Some(target), t)?;
            Some(DecodedFrame {
                color: ColorImage::from_rgba_unmultiplied(
                    [raster.width as usize, raster.height as usize],
                    &raster.rgba,
                ),
                delay,
                natural: (nat_w, nat_h),
            })
        };
        // Animated SVG: sample at 10 fps over one loop (capped), so
        // the cache plays it like a GIF. Static: one frame.
        if let Some(total) = svg_animation_total(bytes) {
            let total = total.clamp(0.2, 10.0);
            let desired = ((total * 10.0).round() as usize).clamp(2, 100);
            // Same total-pixel cap as GIF/WebP, checked *before*
            // sampling: a 2000x2000 animated SVG must not retain
            // 100 full rasters. Estimate the raster size the same
            // way rasterize_svg_at clamps it (8M px ceiling).
            let est_h = ((target as f32 * nat_h / nat_w).round() as u64)
                .clamp(1, MAX_DIMENSION as u64);
            let frame_px = (target as u64 * est_h).min(8_000_000).max(1);
            let count = desired.min(anim_frame_cap(frame_px));
            if count < 2 {
                // Over the total-pixel cap even for 2 frames:
                // degrade to the first frame, like GIF/WebP.
                return Some(vec![frame_at(0.0, Duration::ZERO)?]);
            }
            let delay = Duration::from_secs_f32(total / count as f32);
            // One shared work budget across all sampled frames:
            // animation must not multiply the per-raster budget
            // (a filter-heavy SVG sampled 100x froze the UI).
            let per_frame_budget = MAX_SVG_WORK / count as u64;
            let mut frames = Vec::with_capacity(count);
            for i in 0..count {
                let t = total * i as f32 / count as f32;
                let raster = rasterize_svg_at_budget(bytes, Some(target), t, per_frame_budget)?;
                frames.push(DecodedFrame {
                    color: ColorImage::from_rgba_unmultiplied(
                        [raster.width as usize, raster.height as usize],
                        &raster.rgba,
                    ),
                    delay,
                    natural: (nat_w, nat_h),
                });
            }
            return Some(frames);
        }
        return Some(vec![frame_at(0.0, Duration::ZERO)?]);
    }
    if let Some(frames) = decode_animated_frames(bytes) {
        if frames.len() > 1 {
            return Some(frames);
        }
    }
    let img = decode_raster_bytes(bytes)?;
    let natural = (img.width() as f32, img.height() as f32);
    let img = if img.width() > MAX_TEXTURE_DIMENSION || img.height() > MAX_TEXTURE_DIMENSION {
        img.thumbnail(MAX_TEXTURE_DIMENSION, MAX_TEXTURE_DIMENSION)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    if w == 0 || h == 0 {
        return None;
    }
    Some(vec![DecodedFrame {
        color: ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw()),
        delay: Duration::ZERO,
        natural,
    }])
}

/// How many frames of `frame_pixels` fit the total animated-pixel
/// cap (also bounded by the frame-count cap). 0 = even one frame
/// exceeds the cap, so animation degrades to a static first frame.
fn anim_frame_cap(frame_pixels: u64) -> usize {
    if frame_pixels == 0 || frame_pixels > MAX_ANIM_PIXELS {
        return 0;
    }
    ((MAX_ANIM_PIXELS / frame_pixels) as usize).min(MAX_ANIM_FRAMES)
}

/// Animated GIF/WebP frames, or `None` when not animated/undecodable
/// (caller falls back to the static decode). Frame delays below
/// 20 ms become 100 ms (browser convention for legacy GIFs).
fn decode_animated_frames(bytes: &[u8]) -> Option<Vec<DecodedFrame>> {
    use image::AnimationDecoder;
    let is_gif = bytes.starts_with(b"GIF8");
    let is_webp = bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP";
    if !is_gif && !is_webp {
        return None;
    }
    // Total-pixel cap is checked from the header *before* any frame
    // is collected: collecting 240 full-canvas frames first and
    // checking afterwards allocated gigabytes for a tiny solid GIF.
    let mut max_frames = MAX_ANIM_FRAMES;
    if let Some((w, h)) = probe_image_dimensions(bytes) {
        if dimensions_too_large(w, h) {
            return None;
        }
        max_frames = anim_frame_cap(w as u64 * h as u64);
        if max_frames < 2 {
            // One/two frames already bust the cap: caller falls
            // back to the static first-frame decode.
            return None;
        }
    }
    let orientation = exif_orientation(bytes);
    let mut out: Vec<DecodedFrame> = Vec::new();
    let mut total_pixels: u64 = 0;
    // Stream frames: convert (EXIF + thumbnail) and drop each source
    // buffer as it arrives, and abort to the static fallback the
    // moment the cumulative pixel count would exceed the cap
    // (covers headers the probe could not read).
    let mut push_frame = |frame: image::Frame, out: &mut Vec<DecodedFrame>| -> bool {
        let (fw, fh) = frame.buffer().dimensions();
        if fw == 0 || fh == 0 {
            return false;
        }
        total_pixels = total_pixels.saturating_add(fw as u64 * fh as u64);
        if total_pixels > MAX_ANIM_PIXELS {
            return false;
        }
        let (num, den) = frame.delay().numer_denom_ms();
        let ms = if den == 0 { 100 } else { num / den.max(1) };
        let delay = Duration::from_millis(if ms < 20 { 100 } else { ms.min(10_000) as u64 });
        let img = apply_exif_orientation(
            image::DynamicImage::ImageRgba8(frame.into_buffer()),
            orientation,
        );
        let natural = (img.width() as f32, img.height() as f32);
        let img = if img.width() > MAX_TEXTURE_DIMENSION || img.height() > MAX_TEXTURE_DIMENSION {
            img.thumbnail(MAX_TEXTURE_DIMENSION, MAX_TEXTURE_DIMENSION)
        } else {
            img
        };
        let rgba = img.to_rgba8();
        out.push(DecodedFrame {
            color: ColorImage::from_rgba_unmultiplied(
                [rgba.width() as usize, rgba.height() as usize],
                rgba.as_raw(),
            ),
            delay,
            natural,
        });
        true
    };
    macro_rules! collect_frames {
        ($decoder:expr) => {{
            let mut frames = $decoder.into_frames();
            for _ in 0..max_frames {
                match frames.next() {
                    Some(Ok(frame)) => {
                        if !push_frame(frame, &mut out) {
                            return None;
                        }
                    }
                    Some(Err(_)) => return None,
                    None => break,
                }
            }
        }};
    }
    if is_gif {
        collect_frames!(image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes)).ok()?);
    } else {
        collect_frames!(image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(bytes)).ok()?);
    }
    if out.len() <= 1 {
        return None;
    }
    Some(out)
}

/// Decode image bytes (first frame) into an egui color image.
/// Returns `None` for undecodable data or absurd dimensions.
pub fn decode_image_bytes(bytes: &[u8]) -> Option<ColorImage> {
    decode_image_frames(bytes)?.into_iter().next().map(|f| f.color)
}

/// Quarter-resolution (per axis) box-averaged copy
/// for the drag-time twin texture (see
/// `CachedImage::low_frames`). `None` for frames too
/// small to be worth a twin.
fn drag_low_image(color: &ColorImage) -> Option<ColorImage> {
    let [w, h] = color.size;
    if w < 256 || h < 256 {
        return None;
    }
    let (w2, h2) = (w / 4, h / 4);
    let mut pixels = Vec::with_capacity(w2 * h2);
    for y in 0..h2 {
        for x in 0..w2 {
            let (mut r, mut g, mut b, mut a) = (0u32, 0u32, 0u32, 0u32);
            for dy in 0..4 {
                for dx in 0..4 {
                    let c = color.pixels[(y * 4 + dy) * w + x * 4 + dx];
                    r += c.r() as u32;
                    g += c.g() as u32;
                    b += c.b() as u32;
                    a += c.a() as u32;
                }
            }
            // Averaging premultiplied components, so
            // construct premultiplied (unmultiplied
            // would double-apply alpha).
            pixels.push(egui::Color32::from_rgba_premultiplied(
                (r / 16) as u8,
                (g / 16) as u8,
                (b / 16) as u8,
                (a / 16) as u8,
            ));
        }
    }
    Some(ColorImage {
        size: [w2, h2],
        source_size: color.source_size,
        pixels,
    })
}

/// Decode + upload textures for one image (all animation frames).
fn make_cached_image(ctx: &Context, name: &str, bytes: &[u8]) -> Option<CachedImage> {
    let frames = decode_image_frames(bytes)?;
    let natural = frames.first().map(|f| egui::vec2(f.natural.0, f.natural.1))?;
    let mut textures = Vec::with_capacity(frames.len());
    let mut low_frames = Vec::with_capacity(frames.len());
    for (i, f) in frames.into_iter().enumerate() {
        low_frames.push(drag_low_image(&f.color).map(|low| {
            ctx.load_texture(
                format!("{name}#{i}-drag"),
                low,
                egui::TextureOptions::LINEAR,
            )
        }));
        textures.push((
            ctx.load_texture(format!("{name}#{i}"), f.color, egui::TextureOptions::LINEAR),
            f.delay,
        ));
    }
    Some(CachedImage {
        frames: textures,
        low_frames,
        natural,
        started: Instant::now(),
    })
}

fn load_texture(ctx: &Context, path: &Path) -> Option<CachedImage> {
    // Refuse absurd local files without reading them into memory.
    if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) > MAX_LOCAL_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    make_cached_image(ctx, &path.to_string_lossy(), &bytes)
}

// ---------------------------------------------------------------------------
// Copy-to-folder insertion helpers (Typora `typora-copy-images-to`)
// ---------------------------------------------------------------------------

/// Path of `target` relative to directory `from_dir`, computing
/// `../` segments when the target is outside the directory (the old
/// strip_prefix-only code fell back to an absolute path, which broke
/// when the document moved). Lexical only (no symlink resolution);
/// `.`/`..` components are normalised. `None` when the paths share
/// no root (different Windows drives / one relative, one absolute).
pub fn relative_path(from_dir: &Path, target: &Path) -> Option<PathBuf> {
    use std::path::Component;
    fn normalize(p: &Path) -> Option<Vec<std::ffi::OsString>> {
        let mut out: Vec<std::ffi::OsString> = Vec::new();
        for c in p.components() {
            match c {
                Component::RootDir => out.push(std::ffi::OsString::from("/")),
                Component::Prefix(prefix) => {
                    out.push(prefix.as_os_str().to_os_string());
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    match out.last().map(|s| s.to_string_lossy().into_owned()) {
                        Some(ref last) if last != ".." && last != "/" => {
                            out.pop();
                        }
                        _ => {
                            if out.first().map(|s| s.to_string_lossy().into_owned())
                                .as_deref() == Some("/") {
                                // `/..` is `/`.
                            } else {
                                out.push(std::ffi::OsString::from(".."));
                            }
                        }
                    }
                }
                Component::Normal(part) => out.push(part.to_os_string()),
            }
        }
        Some(out)
    }
    if from_dir.is_absolute() != target.is_absolute() {
        return None;
    }
    let from = normalize(from_dir)?;
    let to = normalize(target)?;
    // Roots ("/" or a drive prefix) must agree.
    let root_of = |v: &Vec<std::ffi::OsString>| {
        v.first().filter(|s| {
            let t = s.to_string_lossy();
            t == "/" || t.ends_with(':')
        }).cloned()
    };
    if root_of(&from) != root_of(&to) {
        return None;
    }
    let mut common = 0;
    while common < from.len() && common < to.len() && from[common] == to[common] {
        // A leading `..` is not a shared directory.
        if from[common].to_string_lossy() == ".." {
            break;
        }
        common += 1;
    }
    let mut out = PathBuf::new();
    for _ in common..from.len() {
        out.push("..");
    }
    for part in &to[common..] {
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    Some(out)
}

/// Expand the `${filename}` variable in a copy-images-to folder (and
/// the bare `$filename` form some Typora configs use) to the document's
/// file stem: `./${filename}.assets` next to `notes.md` becomes
/// `./notes.assets`. Unknown `${…}` variables are left as written.
pub fn expand_filename_var(folder: &str, doc_stem: &str) -> String {
    folder
        .replace("${filename}", doc_stem)
        .replace("$filename", doc_stem)
}

/// A path inside `dir` for `file_name` that does not collide with an
/// existing file: `pic.png`, then `pic-1.png`, `pic-2.png`, …
pub fn unique_dest_path(dir: &Path, file_name: &std::ffi::OsStr) -> PathBuf {
    let first = dir.join(file_name);
    // symlink_metadata, not exists(): a dangling symlink is a
    // collision — copying onto it would create its target.
    if std::fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let name = Path::new(file_name);
    let stem = name
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".to_string());
    let ext = name.extension().map(|e| e.to_string_lossy().into_owned());
    for n in 1.. {
        let candidate = match &ext {
            Some(ext) => dir.join(format!("{stem}-{n}.{ext}")),
            None => dir.join(format!("{stem}-{n}")),
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("the counter is unbounded")
}

/// True when two paths name the same file (canonical comparison, so
/// `./assets/pic.png` and `assets/pic.png` match). Missing files are
/// never "the same".
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Byte-for-byte file equality (chunked; same length first).
fn files_identical(a: &Path, b: &Path) -> bool {
    use std::io::Read as _;
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if ma.len() != mb.len() {
        return false;
    }
    let (Ok(mut fa), Ok(mut fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else {
        return false;
    };
    let mut ba = [0u8; 8192];
    let mut bb = [0u8; 8192];
    loop {
        match (fa.read(&mut ba), fb.read(&mut bb)) {
            (Ok(0), Ok(0)) => return true,
            (Ok(na), Ok(nb)) if na == nb && ba[..na] == bb[..nb] => {}
            _ => return false,
        }
    }
}

/// Copy `src` into `target_dir` (created if needed) and return the
/// destination path. Never destroys data:
///
/// * `src` already inside `target_dir` (dest == src) is returned
///   as-is — `fs::copy` onto itself would truncate the original.
/// * A same-named file with identical bytes is reused (re-inserting
///   the same image does not litter `pic-1.png`, `pic-2.png`, …).
/// * A same-named file with *different* bytes is never silently
///   overwritten: the copy lands at the next free `pic-N.png` name.
pub fn copy_image_to_folder(src: &Path, target_dir: &Path) -> std::io::Result<PathBuf> {
    ensure_real_dir(target_dir)?;
    let name = src
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no file name"))?;
    let dest = target_dir.join(name);
    if same_file(src, &dest) {
        return Ok(dest);
    }
    if dest.exists() {
        if files_identical(src, &dest) {
            return Ok(dest);
        }
        let renamed = unique_dest_path(target_dir, name);
        std::fs::copy(src, &renamed)?;
        return Ok(renamed);
    }
    std::fs::copy(src, &dest)?;
    Ok(dest)
}

// ---------------------------------------------------------------------------
// Markdown generation for inserted images + percent-decoding
// ---------------------------------------------------------------------------

/// Re-exported so insertion call sites have one import path; the
/// canonical implementation lives in `openmd-markdown` because the
/// HTML-paste converter there generates image Markdown too.
pub use openmd_markdown::image_markdown;

/// Percent-decode a local image path as written in Markdown
/// (`my%20pic.png`, `%E4%B8%AD%E6%96%87.png`) to the file-system path.
/// `+` stays a literal plus (paths are not form-encoded); invalid
/// escapes are left as written rather than failing the whole path.
pub fn percent_decode_path(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("00");
            out.push(u8::from_str_radix(hex, 16).unwrap_or(b'%'));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------
// SVG images: rasterisation for the preview and PDF export
// ---------------------------------------------------------------------------
//
// `image` cannot decode SVG, so SVG bytes (local file, remote fetch or
// `data:` URL) are rasterised here with tiny-skia — the same engine the
// Pandoc exporter uses for diagram SVGs — instead of showing the
// "unavailable" placeholder. This is a small, dependency-light renderer
// for the SVG subset real-world image files use: shapes, paths (all
// commands incl. arcs), groups/nested `<svg>`/`<use>` of internal
// references, transforms, `viewBox` + `preserveAspectRatio`, linear and
// radial gradients, clip paths, `<style>` class rules, presentation
// attributes and inline `style=`, text (embedded CJK font outlines) and
// embedded `data:` raster images.
//
// Safety: the parser is hand-rolled and never executes anything.
// `<script>` and `<foreignObject>` are skipped, event-handler attributes
// are ignored, DOCTYPE entities are never expanded (no XXE), and
// external references (`<image href="http://…">`, `<use href="file…">`,
// CSS `url(http://…)`) are refused — rendering an SVG image never
// triggers a network request or a file read beyond the image itself.
// Input size, element count, recursion and raster dimensions are capped.

/// Largest SVG source accepted for rasterisation.
const MAX_SVG_BYTES: usize = 8 * 1024 * 1024;
/// Element cap while parsing (a hostile file cannot exhaust memory).
const MAX_SVG_NODES: usize = 60_000;
/// Shapes actually painted cap (bounds `<use>` expansion blow-ups).
const MAX_SVG_SHAPES: usize = 100_000;
/// Unified rasterisation work budget (see [`SvgWork`]). Counting
/// shapes alone does not bound time: 3 000 clipped groups each
/// allocating a full-canvas mask, 500 embedded PNGs each decoded, or
/// 200 `<use>`s of a 20 000-segment path are all "few shapes" but
/// minutes of work. Every expensive operation therefore charges this
/// budget roughly in proportion to its real cost (mask/decode/fill
/// pixels, path segments, glyphs, CSS candidates, node visits), and
/// work that no longer fits is skipped (truncated) instead of
/// freezing the UI / export. Repeated resources (clip masks, parsed
/// paths, decoded `data:` images) are cached, so the common
/// repeated-reference case stays fast *and* complete. 64M units is
/// ~seconds in a debug build and far above any real diagram/badge
/// (those charge well under 1M).
const MAX_SVG_WORK: u64 = 64_000_000;

/// Work budget for one rasterisation. `charge` only deducts when the
/// work fits, so one unaffordable item is skipped while cheaper
/// following content still renders.
#[derive(Debug)]
struct SvgWork {
    remaining: u64,
}

impl SvgWork {
    fn with_budget(remaining: u64) -> Self {
        Self { remaining }
    }
    fn charge(&mut self, units: u64) -> bool {
        if units > self.remaining {
            return false;
        }
        self.remaining -= units;
        true
    }
}

/// True when `bytes` look like an SVG document (XML prolog, comments
/// and DOCTYPE before the root `<svg>` are allowed). Content sniffing,
/// not extension: a remote `.svg` URL may serve anything, and a local
/// file may be misnamed.
pub fn is_svg_bytes(bytes: &[u8]) -> bool {
    // .svgz: gzip-compressed SVG (validated after decompression in
    // rasterize_svg / svg_natural_size_bytes).
    if bytes.starts_with(&[0x1F, 0x8B]) {
        return true;
    }
    let mut s = &bytes[..bytes.len().min(4096)];
    if s.starts_with(&[0xEF, 0xBB, 0xBF]) {
        s = &s[3..];
    }
    let text = String::from_utf8_lossy(s);
    let mut rest = text.trim_start();
    loop {
        if let Some(r) = rest.strip_prefix("<?") {
            match r.find("?>") {
                Some(i) => rest = r[i + 2..].trim_start(),
                None => return false,
            }
        } else if let Some(r) = rest.strip_prefix("<!--") {
            match r.find("-->") {
                Some(i) => rest = r[i + 3..].trim_start(),
                None => return false,
            }
        } else if rest.len() >= 9 && rest[..9].eq_ignore_ascii_case("<!doctype") {
            // Skip to `>`, honouring an internal subset `[ ... ]`.
            let mut depth = 0i32;
            let mut end = None;
            for (i, c) in rest.char_indices() {
                match c {
                    '[' => depth += 1,
                    ']' => depth -= 1,
                    '>' if depth <= 0 => {
                        end = Some(i + 1);
                        break;
                    }
                    _ => {}
                }
            }
            match end {
                Some(i) => rest = rest[i..].trim_start(),
                None => return false,
            }
        } else {
            break;
        }
    }
    let lower = rest.get(..4).unwrap_or("").to_ascii_lowercase();
    lower == "<svg"
        && rest[4..]
            .chars()
            .next()
            .map(|c| c.is_whitespace() || c == '>' || c == '/')
            .unwrap_or(false)
}

/// A rasterised SVG: natural (display) size in px plus straight-alpha
/// RGBA pixels at the requested raster resolution.
#[allow(dead_code)] // natural size kept for callers that lay out by it
pub struct SvgRaster {
    pub natural_w: f32,
    pub natural_h: f32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Decompress `.svgz` (gzip) with a hard output cap; plain SVG
/// passes through borrowed. `None` for corrupt/oversize gzip.
fn svg_plain_bytes<'a>(bytes: &'a [u8]) -> Option<std::borrow::Cow<'a, [u8]>> {
    if bytes.starts_with(&[0x1F, 0x8B]) {
        let mut decoder = flate2::read::GzDecoder::new(bytes);
        let mut out = Vec::new();
        decoder
            .by_ref()
            .take((MAX_SVG_BYTES + 1) as u64)
            .read_to_end(&mut out)
            .ok()?;
        if out.len() > MAX_SVG_BYTES || !is_svg_bytes(&out) {
            return None;
        }
        Some(std::borrow::Cow::Owned(out))
    } else {
        Some(std::borrow::Cow::Borrowed(bytes))
    }
}

/// One fallback font for SVG text: family class + parsed face.
/// The embedded CJK subset only covers ~3500 Hanzi + Latin, so
/// rare characters (生僻字, symbols, emoji-adjacent dingbats)
/// rendered as .notdef boxes. System fonts are loaded once and
/// leaked for the process lifetime (a few MB, same trade as the
/// GUI font mmap) and consulted per character.
struct SvgFont {
    family: &'static str, // "sans" | "serif" | "mono" | "symbol"
    font: ab_glyph::FontRef<'static>,
}

fn svg_fallback_fonts() -> &'static [SvgFont] {
    use std::sync::OnceLock;
    static FONTS: OnceLock<Vec<SvgFont>> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut out: Vec<SvgFont> = Vec::new();
        if let Ok(font) =
            ab_glyph::FontRef::try_from_slice(crate::export::EMBEDDED_CJK_FONT)
        {
            out.push(SvgFont { family: "sans", font });
        }
        // (family, candidate paths) — first existing file per row,
        // rows in fallback order. TTC collections use face 0.
        let rows: &[(&str, &[&str])] = &[
            ("sans", &[
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
                "/System/Library/Fonts/PingFang.ttc",
                "C:\\Windows\\Fonts\\msyh.ttc",
                "C:\\Windows\\Fonts\\simsun.ttc",
            ]),
            ("sans", &[
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                "/System/Library/Fonts/Helvetica.ttc",
                "C:\\Windows\\Fonts\\arial.ttf",
                "C:\\Windows\\Fonts\\segoeui.ttf",
            ]),
            ("symbol", &[
                "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
                "/usr/share/fonts/truetype/noto/NotoSansSymbols-Regular.ttf",
                "/usr/share/fonts/truetype/noto/NotoEmoji-Regular.ttf",
                "/System/Library/Fonts/Apple Symbols.ttf",
                "C:\\Windows\\Fonts\\seguisym.ttf",
            ]),
            ("serif", &[
                "/usr/share/fonts/opentype/noto/NotoSerifCJK-Regular.ttc",
                "/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSerif-Regular.ttf",
                "/System/Library/Fonts/Supplemental/Times New Roman.ttf",
                "C:\\Windows\\Fonts\\times.ttf",
            ]),
            ("mono", &[
                "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
                "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf",
                "/System/Library/Fonts/Menlo.ttc",
                "C:\\Windows\\Fonts\\consola.ttf",
            ]),
        ];
        for (family, candidates) in rows {
            for path in *candidates {
                let Ok(bytes) = std::fs::read(path) else { continue };
                if bytes.len() > 64 * 1024 * 1024 {
                    continue;
                }
                let leaked: &'static [u8] = Box::leak(bytes.into_boxed_slice());
                if let Ok(font) =
                    ab_glyph::FontRef::try_from_slice_and_index(leaked, 0)
                {
                    out.push(SvgFont { family, font });
                    break;
                }
            }
        }
        out
    })
}

/// Pick the font + glyph for one character: preferred family class
/// first (when it covers the char), then the fallback chain;
/// `.notdef` of the first font only when nothing covers it.
fn svg_glyph_for(
    c: char,
    font_family: &str,
) -> (usize, ab_glyph::FontRef<'static>, ab_glyph::GlyphId) {
    use ab_glyph::Font as _;
    let fonts = svg_fallback_fonts();
    let preferred = if font_family.contains("mono")
        || font_family.contains("courier")
        || font_family.contains("consolas")
    {
        "mono"
    } else if font_family.contains("serif") && !font_family.contains("sans") {
        "serif"
    } else {
        "sans"
    };
    for pass in 0..2 {
        for (idx, entry) in fonts.iter().enumerate() {
            if pass == 0 && entry.family != preferred {
                continue;
            }
            let id = entry.font.glyph_id(c);
            if id.0 != 0 {
                return (idx, entry.font.clone(), id);
            }
        }
    }
    // Nothing covers it: first font's .notdef (visible box).
    let font = fonts[0].font.clone();
    let id = font.glyph_id(c);
    (0, font, id)
}

/// Rasterise SVG bytes. `target_width` is the raster width in px
/// (height follows the aspect ratio); `None` rasterises at natural
/// size, which is what the preview wants — the renderer derives the
/// display size from the texture size, so a 2x raster would display
/// twice as large. PDF export passes a larger target for sharpness
/// and lays out by `natural_w/h` instead. `None` when the bytes are
/// not a usable SVG.
pub fn rasterize_svg(bytes: &[u8], target_width: Option<u32>) -> Option<SvgRaster> {
    rasterize_svg_at(bytes, target_width, 0.0)
}

/// Total animation loop duration in seconds when the SVG is
/// animated (SMIL or CSS), else `None`. Indefinite repeats report
/// one cycle; finite totals are capped by the caller.
pub fn svg_animation_total(bytes: &[u8]) -> Option<f32> {
    let plain = svg_plain_bytes(bytes)?;
    let text = String::from_utf8_lossy(&plain);
    let root = svg_parse(&text)?;
    fn walk(node: &SvgNode, total: &mut Option<f32>) {
        let bump = |total: &mut Option<f32>, v: f32| {
            if v > 0.0 && v.is_finite() {
                *total = Some(total.map(|t: f32| t.max(v)).unwrap_or(v));
            }
        };
        match node.name.as_str() {
            "animate" | "animatetransform" | "animatemotion" | "set" => {
                let dur = node.attr("dur").and_then(parse_css_time).unwrap_or(0.0);
                let begin = node.attr("begin").and_then(parse_css_time).unwrap_or(0.0);
                let repeat = node.attr("repeatcount").unwrap_or("1");
                let cycle = if repeat == "indefinite" {
                    dur
                } else {
                    dur * repeat.parse::<f32>().unwrap_or(1.0)
                };
                bump(total, begin + cycle);
            }
            "style" => {
                if node.text.contains("@keyframes") {
                    // Duration comes from the animation declarations;
                    // default one 2s cycle when unspecified.
                    bump(total, 2.0);
                }
            }
            _ => {}
        }
        if let Some(style) = node.attr("style") {
            for (prop, value) in parse_decls(style) {
                if prop == "animation" || prop == "animation-duration" {
                    for tok in value.split_whitespace() {
                        if let Some(sec) = parse_css_time(tok.trim_end_matches(',')) {
                            if sec > 0.0 {
                                bump(total, sec);
                                break;
                            }
                        }
                    }
                }
            }
        }
        for child in &node.children {
            walk(child, total);
        }
    }
    let mut total = None;
    walk(&root, &mut total);
    total
}

/// Progress 0..=1 of one SMIL animation at time `t`, plus whether
/// it is active/frozen. `None` = not started or finished (remove).
fn smil_progress(node: &SvgNode, t: f32) -> Option<f32> {
    let begin = node.attr("begin").and_then(parse_css_time).unwrap_or(0.0);
    let dur = node.attr("dur").and_then(parse_css_time).unwrap_or(0.0);
    if t < begin {
        return None;
    }
    if dur <= 0.0 {
        return Some(1.0);
    }
    let elapsed = t - begin;
    let repeat = node.attr("repeatcount").unwrap_or("1");
    let total = if repeat == "indefinite" {
        f32::INFINITY
    } else {
        dur * repeat.parse::<f32>().unwrap_or(1.0)
    };
    if elapsed >= total {
        if node.attr("fill") == Some("freeze") {
            return Some(1.0);
        }
        return None;
    }
    Some((elapsed % dur) / dur)
}

/// Interpolate a SMIL value list at progress `p`.
fn smil_value(node: &SvgNode, p: f32) -> Option<String> {
    if node.name == "set" {
        return node.attr("to").map(|v| v.to_string());
    }
    let mut values: Vec<String> = Vec::new();
    if let Some(vals) = node.attr("values") {
        values = vals.split(';').map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).collect();
    } else if let (Some(from), Some(to)) = (node.attr("from"), node.attr("to")) {
        values = vec![from.to_string(), to.to_string()];
    } else if let Some(to) = node.attr("to") {
        values = vec![String::new(), to.to_string()];
    } else if let Some(by) = node.attr("by") {
        values = vec![String::new(), by.to_string()];
    }
    if values.is_empty() {
        return None;
    }
    if values.len() == 1 {
        return Some(values[0].clone());
    }
    let discrete = node.attr("calcmode") == Some("discrete");
    // keyTimes remap.
    let mut p = p;
    if let Some(kt) = node.attr("keytimes") {
        let times: Vec<f32> = kt.split(';').filter_map(|v| v.trim().parse().ok()).collect();
        if times.len() == values.len() && times.len() > 1 {
            // Piecewise-linear map p through keyTimes.
            let mut mapped = 1.0;
            for i in 0..times.len() - 1 {
                if p <= times[i + 1] {
                    let span = (times[i + 1] - times[i]).max(1e-6);
                    mapped = (i as f32 + (p - times[i]) / span) / (times.len() - 1) as f32;
                    break;
                }
            }
            p = mapped.clamp(0.0, 1.0);
        }
    }
    let scaled = p * (values.len() - 1) as f32;
    let idx = (scaled.floor() as usize).min(values.len() - 2);
    let frac = if discrete { 0.0 } else { scaled - idx as f32 };
    Some(interpolate_value(&values[idx], &values[idx + 1], frac))
}

/// Interpolate two CSS/SMIL values: numbers (with units), number
/// lists, colours; anything else snaps at the midpoint.
fn interpolate_value(a: &str, b: &str, f: f32) -> String {
    if f <= 0.0 {
        return a.to_string();
    }
    if f >= 1.0 {
        return b.to_string();
    }
    if let (Some(ca), Some(cb)) = (parse_css_color(a), parse_css_color(b)) {
        let mix = |x: f32, y: f32| ((x + (y - x) * f) * 255.0).round() as u8;
        return format!(
            "rgba({},{},{},{})",
            mix(ca.0, cb.0), mix(ca.1, cb.1), mix(ca.2, cb.2),
            ca.3 + (cb.3 - ca.3) * f
        );
    }
    let nums_a = parse_num_list(a);
    let nums_b = parse_num_list(b);
    if !nums_a.is_empty() && nums_a.len() == nums_b.len() {
        // Preserve a trailing unit from b (%, px, deg...).
        let unit: String = b.chars().rev().take_while(|c| c.is_ascii_alphabetic() || *c == '%').collect::<String>().chars().rev().collect();
        let parts: Vec<String> = nums_a
            .iter()
            .zip(&nums_b)
            .map(|(x, y)| format!("{}", x + (y - x) * f))
            .collect();
        return format!("{}{}", parts.join(" "), unit);
    }
    if f < 0.5 { a.to_string() } else { b.to_string() }
}

/// Apply SMIL animations to the tree in place at time `t`: each
/// `<animate*>` child rewrites its parent's attribute/transform.
fn apply_smil(root: &mut SvgNode, t: f32) {
    fn set_attr(node: &mut SvgNode, name: &str, value: String) {
        if let Some(slot) = node.attrs.iter_mut().find(|(n, _)| n == name) {
            slot.1 = value;
        } else {
            node.attrs.push((name.to_string(), value));
        }
    }
    fn walk(node: &mut SvgNode, t: f32) {
        let animations: Vec<SvgNode> = node
            .children
            .iter()
            .filter(|c| matches!(c.name.as_str(), "animate" | "animatetransform" | "animatemotion" | "set"))
            .cloned()
            .collect();
        for anim in &animations {
            let Some(p) = smil_progress(anim, t) else { continue };
            match anim.name.as_str() {
                "animate" | "set" => {
                    let Some(attr) = anim.attr("attributename") else { continue };
                    let attr = attr.to_ascii_lowercase();
                    let Some(mut value) = smil_value(anim, p) else { continue };
                    // from-less `to`/`by`: interpolate from current.
                    if anim.attr("values").is_none() && anim.attr("from").is_none() {
                        if let Some(cur) = node.attr(&attr).map(|v| v.to_string()) {
                            value = if anim.attr("by").is_some() {
                                let cur_n = parse_num_list(&cur);
                                let by_n = parse_num_list(&value);
                                if cur_n.len() == by_n.len() && !cur_n.is_empty() {
                                    cur_n.iter().zip(&by_n).map(|(x, y)| format!("{}", x + y * p)).collect::<Vec<_>>().join(" ")
                                } else {
                                    value
                                }
                            } else {
                                interpolate_value(&cur, &value, p)
                            };
                        }
                    }
                    if anim.attr("additive") == Some("sum") {
                        if let Some(cur) = node.attr(&attr).map(|v| v.to_string()) {
                            let cur_n = parse_num_list(&cur);
                            let val_n = parse_num_list(&value);
                            if cur_n.len() == val_n.len() && !cur_n.is_empty() {
                                value = cur_n.iter().zip(&val_n).map(|(x, y)| format!("{}", x + y)).collect::<Vec<_>>().join(" ");
                            }
                        }
                    }
                    set_attr(node, &attr, value);
                }
                "animatetransform" => {
                    let kind = anim.attr("type").unwrap_or("translate");
                    let Some(value) = smil_value(anim, p) else { continue };
                    let nums = parse_num_list(&value);
                    let frag = match kind {
                        "scale" => format!("scale({})", nums.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(" ")),
                        "rotate" => format!("rotate({})", nums.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(" ")),
                        "skewx" => format!("skewX({})", nums.first().copied().unwrap_or(0.0)),
                        "skewy" => format!("skewY({})", nums.first().copied().unwrap_or(0.0)),
                        _ => format!("translate({})", nums.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(" ")),
                    };
                    let cur = node.attr("transform").unwrap_or("").to_string();
                    set_attr(node, "transform", format!("{cur} {frag}"));
                }
                "animatemotion" => {
                    // Path from `path` attr, mpath href (resolved by
                    // caller tree search is skipped: values/from-to
                    // points cover the common generated forms), or
                    // values list of points.
                    let point = if let Some(path) = anim.attr("path") {
                        let mut pb = tiny_skia::PathBuilder::new();
                        parse_path_data(path, &mut pb);
                        pb.finish().and_then(|path| {
                            let pts = flatten_path(&path);
                            point_at_fraction(&pts, p)
                        })
                    } else {
                        smil_value(anim, p).and_then(|v| {
                            let nums = parse_num_list(&v);
                            (nums.len() >= 2).then_some((nums[0], nums[1], 0.0))
                        })
                    };
                    if let Some((x, y, angle)) = point {
                        let rotate = if anim.attr("rotate") == Some("auto") {
                            format!(" rotate({angle})")
                        } else if anim.attr("rotate") == Some("auto-reverse") {
                            format!(" rotate({})", angle + 180.0)
                        } else {
                            String::new()
                        };
                        let cur = node.attr("transform").unwrap_or("").to_string();
                        set_attr(node, "transform", format!("{cur} translate({x} {y}){rotate}"));
                    }
                }
                _ => {}
            }
        }
        for child in &mut node.children {
            walk(child, t);
        }
    }
    walk(root, t);
}

/// Flatten a path to polyline points (curves subdivided).
fn flatten_path(path: &tiny_skia::Path) -> Vec<(f32, f32)> {
    let mut pts: Vec<(f32, f32)> = Vec::new();
    let mut cur = (0.0f32, 0.0f32);
    let mut start = (0.0f32, 0.0f32);
    for seg in path.segments() {
        match seg {
            tiny_skia::PathSegment::MoveTo(p) => {
                cur = (p.x, p.y);
                start = cur;
                pts.push(cur);
            }
            tiny_skia::PathSegment::LineTo(p) => {
                cur = (p.x, p.y);
                pts.push(cur);
            }
            tiny_skia::PathSegment::QuadTo(c, p) => {
                for i in 1..=16 {
                    let t = i as f32 / 16.0;
                    let mt = 1.0 - t;
                    pts.push((
                        mt * mt * cur.0 + 2.0 * mt * t * c.x + t * t * p.x,
                        mt * mt * cur.1 + 2.0 * mt * t * c.y + t * t * p.y,
                    ));
                }
                cur = (p.x, p.y);
            }
            tiny_skia::PathSegment::CubicTo(c1, c2, p) => {
                for i in 1..=24 {
                    let t = i as f32 / 24.0;
                    let mt = 1.0 - t;
                    pts.push((
                        mt * mt * mt * cur.0 + 3.0 * mt * mt * t * c1.x + 3.0 * mt * t * t * c2.x + t * t * t * p.x,
                        mt * mt * mt * cur.1 + 3.0 * mt * mt * t * c1.y + 3.0 * mt * t * t * c2.y + t * t * t * p.y,
                    ));
                }
                cur = (p.x, p.y);
            }
            tiny_skia::PathSegment::Close => {
                pts.push(start);
                cur = start;
            }
        }
        if pts.len() > 200_000 {
            break;
        }
    }
    pts
}

/// Arc-length table for a polyline: cumulative lengths built once,
/// then each lookup is a binary search. textPath positions every
/// glyph this way; rebuilding + linearly scanning the table per
/// glyph was O(glyphs x path points).
struct ArcLength {
    /// cumulative[i] = length of segments before point i.
    cumulative: Vec<f32>,
    total: f32,
}

impl ArcLength {
    fn new(pts: &[(f32, f32)]) -> Self {
        let mut cumulative = Vec::with_capacity(pts.len());
        let mut total = 0.0f32;
        for (i, w) in pts.windows(2).enumerate() {
            if i == 0 {
                cumulative.push(0.0);
            }
            total += ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
            cumulative.push(total);
        }
        if cumulative.is_empty() {
            cumulative.push(0.0);
        }
        Self { cumulative, total }
    }

    /// Point + tangent angle (degrees) at arc-length fraction `p`.
    fn point_at_fraction(&self, pts: &[(f32, f32)], p: f32) -> Option<(f32, f32, f32)> {
        if pts.len() < 2 || self.total <= 0.0 {
            return pts.first().map(|&(x, y)| (x, y, 0.0));
        }
        let target = self.total * p.clamp(0.0, 1.0);
        // Segment i spans cumulative[i]..cumulative[i+1].
        let i = match self
            .cumulative
            .binary_search_by(|v| v.partial_cmp(&target).unwrap_or(std::cmp::Ordering::Equal))
        {
            Ok(i) => i.min(pts.len() - 2),
            Err(i) => i.saturating_sub(1).min(pts.len() - 2),
        };
        let seg = self.cumulative[i + 1] - self.cumulative[i];
        let f = if seg > 0.0 {
            ((target - self.cumulative[i]) / seg).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[i + 1];
        Some((
            x0 + (x1 - x0) * f,
            y0 + (y1 - y0) * f,
            (y1 - y0).atan2(x1 - x0).to_degrees(),
        ))
    }
}

/// Point + tangent angle (degrees) at arc-length fraction `p`
/// (one-shot; repeated lookups should reuse an [`ArcLength`]).
fn point_at_fraction(pts: &[(f32, f32)], p: f32) -> Option<(f32, f32, f32)> {
    ArcLength::new(pts).point_at_fraction(pts, p)
}

/// Interpolate a CSS declaration value (transform function lists
/// included: translate/scale/rotate with numeric args).
fn interpolate_css_value(a: &str, b: &str, f: f32) -> String {
    if a.contains('(') && b.contains('(') {
        // Same function sequence: interpolate each argument list.
        let parse_fns = |s: &str| -> Vec<(String, Vec<f32>)> {
            let mut out = Vec::new();
            let mut rest = s;
            while let Some(open) = rest.find('(') {
                let name = rest[..open].trim().rsplit(|c: char| c.is_whitespace()).next().unwrap_or("").to_string();
                let Some(close) = rest[open..].find(')') else { break };
                out.push((name, parse_num_list(&rest[open + 1..open + close])));
                rest = &rest[open + close + 1..];
            }
            out
        };
        let fa = parse_fns(a);
        let fb = parse_fns(b);
        if fa.len() == fb.len() && fa.iter().zip(&fb).all(|(x, y)| x.0 == y.0) {
            return fa
                .iter()
                .zip(&fb)
                .map(|((name, na), (_, nb))| {
                    let args: Vec<String> = na
                        .iter()
                        .enumerate()
                        .map(|(i, x)| {
                            let y = nb.get(i).copied().unwrap_or(*x);
                            format!("{}", x + (y - x) * f)
                        })
                        .collect();
                    format!("{name}({})", args.join(" "))
                })
                .collect::<Vec<_>>()
                .join(" ");
        }
    }
    interpolate_value(a, b, f)
}

/// @keyframes rules from <style> elements.
fn collect_keyframes(root: &SvgNode) -> HashMap<String, Vec<(f32, Vec<(String, String)>)>> {
    let mut out: HashMap<String, Vec<(f32, Vec<(String, String)>)>> = HashMap::new();
    fn walk(node: &SvgNode, out: &mut HashMap<String, Vec<(f32, Vec<(String, String)>)>>) {
        if node.name == "style" {
            let css = &node.text;
            let mut rest = css.as_str();
            while let Some(at) = rest.find("@keyframes") {
                rest = &rest[at + "@keyframes".len()..];
                let rest_trim = rest.trim_start();
                let name_end = rest_trim.find(|c: char| c.is_whitespace() || c == '{').unwrap_or(rest_trim.len());
                let name = rest_trim[..name_end].to_string();
                let Some(open) = rest_trim.find('{') else { break };
                // Match braces for the keyframes block.
                let mut depth = 0i32;
                let mut end = None;
                for (i, c) in rest_trim[open..].char_indices() {
                    match c {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end = Some(open + i);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let Some(end) = end else { break };
                let body = &rest_trim[open + 1..end];
                let mut frames = Vec::new();
                for chunk in body.split('}') {
                    let Some((selectors, decls)) = chunk.split_once('{') else { continue };
                    let decls = parse_decls(decls);
                    if decls.is_empty() {
                        continue;
                    }
                    for sel in selectors.split(',') {
                        let sel = sel.trim();
                        let offset = match sel {
                            "from" => Some(0.0),
                            "to" => Some(1.0),
                            _ => sel.strip_suffix('%').and_then(|v| v.trim().parse::<f32>().ok()).map(|v| v / 100.0),
                        };
                        if let Some(offset) = offset {
                            frames.push((offset.clamp(0.0, 1.0), decls.clone()));
                        }
                    }
                }
                frames.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
                if !name.is_empty() && !frames.is_empty() {
                    out.insert(name, frames);
                }
                rest = &rest_trim[end + 1..];
            }
        }
        for child in &node.children {
            walk(child, out);
        }
    }
    walk(root, &mut out);
    out
}

/// Rasterise at animation time `time` seconds (SMIL + CSS
/// animations evaluated at that instant).
pub fn rasterize_svg_at(bytes: &[u8], target_width: Option<u32>, time: f32) -> Option<SvgRaster> {
    rasterize_svg_at_budget(bytes, target_width, time, MAX_SVG_WORK)
}

/// `rasterize_svg_at` with an explicit work budget (animated-SVG
/// sampling shares one budget across frames). Nested rasterisation
/// (`<image>`/`<feImage>` embedding another SVG) is depth-capped so
/// each level cannot mint a fresh budget indefinitely.
fn rasterize_svg_at_budget(
    bytes: &[u8],
    target_width: Option<u32>,
    time: f32,
    work_budget: u64,
) -> Option<SvgRaster> {
    thread_local! {
        static SVG_RASTER_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    let depth = SVG_RASTER_DEPTH.with(|d| d.get());
    if depth >= 4 {
        return None;
    }
    SVG_RASTER_DEPTH.with(|d| d.set(depth + 1));
    let out = rasterize_svg_inner(bytes, target_width, time, work_budget);
    SVG_RASTER_DEPTH.with(|d| d.set(depth));
    out
}

fn rasterize_svg_inner(
    bytes: &[u8],
    target_width: Option<u32>,
    time: f32,
    work_budget: u64,
) -> Option<SvgRaster> {
    if bytes.len() > MAX_SVG_BYTES || !is_svg_bytes(bytes) {
        return None;
    }
    let plain = svg_plain_bytes(bytes)?;
    let bytes: &[u8] = &plain;
    let text = String::from_utf8_lossy(bytes);
    let mut root = svg_parse(&text)?;
    if root.name != "svg" {
        return None;
    }
    apply_smil(&mut root, time);
    let (nat_w, nat_h) = svg_natural_size(&root);
    // Huge natural sizes / viewBoxes (100000x100000, 200000x100000)
    // are clamped at raster time below, not rejected: the layout
    // size stays the natural size (callers scale it to the page /
    // column), only the pixel dimensions are bounded.
    if !(nat_w.is_finite() && nat_h.is_finite() && nat_w > 0.0 && nat_h > 0.0) {
        return None;
    }
    let mut pw = target_width
        .unwrap_or_else(|| nat_w.round().clamp(1.0, MAX_DIMENSION as f32) as u32)
        .clamp(1, MAX_DIMENSION);
    let mut ph = ((pw as f32 * nat_h / nat_w).round() as u32).max(1);
    if ph > MAX_DIMENSION {
        ph = MAX_DIMENSION;
        pw = ((ph as f32 * nat_w / nat_h).round() as u32).clamp(1, MAX_DIMENSION);
    }
    // Bound total pixels too (a square 4096x4096 raster is 64 MiB of
    // RGBA): scale both axes down past ~8M pixels.
    const MAX_SVG_PIXELS: u64 = 8_000_000;
    if pw as u64 * ph as u64 > MAX_SVG_PIXELS {
        let k = (MAX_SVG_PIXELS as f64 / (pw as f64 * ph as f64)).sqrt();
        pw = ((pw as f64 * k) as u32).max(1);
        ph = ((ph as f64 * k) as u32).max(1);
    }
    let mut pixmap = tiny_skia::Pixmap::new(pw, ph)?;
    let mut renderer = SvgRenderer::with_time_budget(&root, pw, ph, time, work_budget);
    // Root viewport: natural size maps onto the raster.
    let scale = pw as f32 / nat_w;
    let view = svg_view_transform(&root, nat_w, nat_h);
    let base = Affine::scale(scale, ph as f32 / nat_h).mul(view);
    // Root element style (fill/color/font-size/opacity) inherits into
    // the whole document.
    let style = renderer.style_for(&root, &SvgStyle::default());
    if !style.display_none {
        renderer.render_children(&root, &mut pixmap, base, &style, None, 0);
    }
    // tiny-skia stores premultiplied RGBA; egui / `image` want straight.
    let mut rgba = pixmap.data().to_vec();
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a > 0 && a < 255 {
            for c in &mut px[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    Some(SvgRaster {
        natural_w: nat_w,
        natural_h: nat_h,
        width: pw,
        height: ph,
        rgba,
    })
}

/// Natural (display) size of an SVG document without rasterising
/// it — PDF export probes this first and then rasterises exactly
/// once at the size the page actually needs, instead of rasterising
/// at natural size (100000x100000!) and embedding that.
pub fn svg_natural_size_bytes(bytes: &[u8]) -> Option<(f32, f32)> {
    if bytes.len() > MAX_SVG_BYTES || !is_svg_bytes(bytes) {
        return None;
    }
    let plain = svg_plain_bytes(bytes)?;
    let text = String::from_utf8_lossy(&plain);
    let root = svg_parse(&text)?;
    if root.name != "svg" {
        return None;
    }
    let (w, h) = svg_natural_size(&root);
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some((w, h))
}

/// Natural size of the root `<svg>`: `width`/`height` attributes (with
/// CSS units), falling back to the `viewBox`, then the CSS default
/// replaced size 300x150. A percentage width resolves against the
/// viewBox (or 300), matching how an `<img>` with no CSS size behaves
/// closely enough for a Markdown preview.
fn svg_natural_size(root: &SvgNode) -> (f32, f32) {
    let vb = root.attr("viewBox").and_then(parse_view_box);
    let dim = |name: &str, vb_dim: Option<f32>, default: f32| -> Option<f32> {
        let raw = root.attr(name)?;
        if let Some(pct) = raw.trim().strip_suffix('%') {
            let p: f32 = pct.trim().parse().ok()?;
            return Some(vb_dim.unwrap_or(default) * p / 100.0);
        }
        parse_svg_len(raw)
    };
    let w = dim("width", vb.map(|v| v.2), 300.0);
    let h = dim("height", vb.map(|v| v.3), 150.0);
    match (w, h, vb) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some((_, _, vw, vh))) if vw > 0.0 => (w, w * vh / vw),
        (None, Some(h), Some((_, _, vw, vh))) if vh > 0.0 => (h * vw / vh, h),
        (Some(w), None, None) => (w, 150.0),
        (None, Some(h), None) => (300.0, h),
        (None, None, Some((_, _, vw, vh))) => (vw, vh),
        (None, None, None) => (300.0, 150.0),
        // Degenerate viewBox (zero width/height): keep the given
        // dimension, default the other.
        (Some(w), None, Some(_)) => (w, 150.0),
        (None, Some(h), Some(_)) => (300.0, h),
    }
}

fn parse_view_box(s: &str) -> Option<(f32, f32, f32, f32)> {
    let nums = parse_num_list(s);
    if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
        Some((nums[0], nums[1], nums[2], nums[3]))
    } else {
        None
    }
}

/// Transform mapping an `<svg>` element's user units into its viewport
/// of `vp_w` x `vp_h` (the `viewBox` + `preserveAspectRatio` rules).
fn svg_view_transform(node: &SvgNode, vp_w: f32, vp_h: f32) -> Affine {
    let Some((min_x, min_y, vb_w, vb_h)) = node.attr("viewBox").and_then(parse_view_box) else {
        return Affine::IDENTITY;
    };
    let par = node.attr("preserveAspectRatio").unwrap_or("xMidYMid meet");
    let mut parts = par.split_whitespace();
    let align = parts.next().unwrap_or("xMidYMid");
    if align == "none" {
        return Affine::scale(vp_w / vb_w, vp_h / vb_h)
            .mul(Affine::translate(-min_x, -min_y));
    }
    let slice = parts.next() == Some("slice");
    let s = if slice {
        (vp_w / vb_w).max(vp_h / vb_h)
    } else {
        (vp_w / vb_w).min(vp_h / vb_h)
    };
    let (ax, ay) = (
        if align.contains("xMin") {
            0.0
        } else if align.contains("xMax") {
            vp_w - vb_w * s
        } else {
            (vp_w - vb_w * s) / 2.0
        },
        if align.contains("YMin") {
            0.0
        } else if align.contains("YMax") {
            vp_h - vb_h * s
        } else {
            (vp_h - vb_h * s) / 2.0
        },
    );
    Affine::translate(ax, ay)
        .mul(Affine::scale(s, s))
        .mul(Affine::translate(-min_x, -min_y))
}

/// Parse an SVG length with optional CSS unit to px (96 dpi).
/// Percentages return `None` here (callers resolve them in context).
fn parse_svg_len(s: &str) -> Option<f32> {
    let s = s.trim();
    let (num, unit) = s.split_at(
        s.find(|c: char| c.is_ascii_alphabetic() || c == '%')
            .unwrap_or(s.len()),
    );
    let v: f32 = num.trim().parse().ok()?;
    let factor = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "px" => 1.0,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        "mm" => 96.0 / 25.4,
        "cm" => 96.0 / 2.54,
        "in" => 96.0,
        "em" | "rem" => 16.0,
        "ex" => 8.0,
        _ => return None,
    };
    Some(v * factor)
}

/// Split a list of numbers separated by whitespace/commas (also handles
/// the SVG compact form `10-20` and `10.5.5` via the scanner).
fn parse_num_list(s: &str) -> Vec<f32> {
    let mut out = Vec::new();
    let mut sc = NumScanner::new(s);
    while let Some(v) = sc.next_num() {
        out.push(v);
        if out.len() > 100_000 {
            break;
        }
    }
    out
}

/// Scanner for SVG number lists / path data.
struct NumScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> NumScanner<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_sep(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r' | b',')
        {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_sep();
        self.bytes.get(self.pos).copied()
    }

    fn next_num(&mut self) -> Option<f32> {
        self.skip_sep();
        let start = self.pos;
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'+' | b'-') {
            self.pos += 1;
        }
        let mut seen_digit = false;
        let mut seen_dot = false;
        while self.pos < self.bytes.len() {
            let c = self.bytes[self.pos];
            if c.is_ascii_digit() {
                seen_digit = true;
                self.pos += 1;
            } else if c == b'.' && !seen_dot {
                seen_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        if !seen_digit {
            self.pos = start;
            return None;
        }
        // Exponent, only when digits follow the e/E (else it is a
        // command letter in path data).
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'e' | b'E') {
            let mut p = self.pos + 1;
            if p < self.bytes.len() && matches!(self.bytes[p], b'+' | b'-') {
                p += 1;
            }
            if p < self.bytes.len() && self.bytes[p].is_ascii_digit() {
                self.pos = p;
                while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                    self.pos += 1;
                }
            }
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()?
            .parse()
            .ok()
    }

    /// One arc flag: a single `0`/`1` digit, possibly glued to the
    /// following number (`A 5 5 0 0110 10`).
    fn next_flag(&mut self) -> Option<bool> {
        self.skip_sep();
        match self.bytes.get(self.pos) {
            Some(b'0') => {
                self.pos += 1;
                Some(false)
            }
            Some(b'1') => {
                self.pos += 1;
                Some(true)
            }
            _ => None,
        }
    }
}

/// 2D affine transform, SVG `matrix(a b c d e f)` convention:
/// `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
#[derive(Clone, Copy)]
struct Affine {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl Affine {
    const IDENTITY: Affine = Affine {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    fn translate(x: f32, y: f32) -> Affine {
        Affine { e: x, f: y, ..Affine::IDENTITY }
    }

    fn scale(x: f32, y: f32) -> Affine {
        Affine {
            a: x,
            d: y,
            ..Affine::IDENTITY
        }
    }

    fn rotate(deg: f32) -> Affine {
        let (sin, cos) = deg.to_radians().sin_cos();
        Affine {
            a: cos,
            b: sin,
            c: -sin,
            d: cos,
            e: 0.0,
            f: 0.0,
        }
    }

    /// `self ∘ other` (apply `other` first, then `self`).
    fn mul(self, o: Affine) -> Affine {
        Affine {
            a: self.a * o.a + self.c * o.b,
            b: self.b * o.a + self.d * o.b,
            c: self.a * o.c + self.c * o.d,
            d: self.b * o.c + self.d * o.d,
            e: self.a * o.e + self.c * o.f + self.e,
            f: self.b * o.e + self.d * o.f + self.f,
        }
    }

    fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    fn to_skia(&self) -> tiny_skia::Transform {
        tiny_skia::Transform::from_row(self.a, self.b, self.c, self.d, self.e, self.f)
    }
}

/// Parse a `transform` attribute list (`translate(..) rotate(..) …`).
fn parse_transform_list(s: &str) -> Affine {
    let mut result = Affine::IDENTITY;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && !bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        if start == i {
            break;
        }
        let name = &s[start..i];
        while i < bytes.len() && bytes[i] != b'(' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let close = s[i..].find(')').map(|j| i + j).unwrap_or(s.len());
        let args = parse_num_list(&s[i + 1..close]);
        i = close + 1;
        let arg = |n: usize, default: f32| args.get(n).copied().unwrap_or(default);
        let m = match name {
            "translate" => Affine::translate(arg(0, 0.0), arg(1, 0.0)),
            "scale" => Affine::scale(arg(0, 1.0), arg(1, arg(0, 1.0))),
            "rotate" => {
                if args.len() >= 3 {
                    Affine::translate(args[1], args[2])
                        .mul(Affine::rotate(args[0]))
                        .mul(Affine::translate(-args[1], -args[2]))
                } else {
                    Affine::rotate(arg(0, 0.0))
                }
            }
            "skewX" => Affine {
                c: arg(0, 0.0).to_radians().tan(),
                ..Affine::IDENTITY
            },
            "skewY" => Affine {
                b: arg(0, 0.0).to_radians().tan(),
                ..Affine::IDENTITY
            },
            "matrix" if args.len() >= 6 => Affine {
                a: args[0],
                b: args[1],
                c: args[2],
                d: args[3],
                e: args[4],
                f: args[5],
            },
            _ => Affine::IDENTITY,
        };
        result = result.mul(m);
    }
    result
}

/// One parsed SVG element. Text content is kept (for `<text>`/`<style>`);
/// children are elements only.
#[derive(Clone)]
struct SvgNode {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<SvgNode>,
    text: String,
}

impl SvgNode {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn num(&self, name: &str, default: f32) -> f32 {
        self.attr(name)
            .and_then(|v| parse_svg_len(v).or_else(|| v.trim().parse().ok()))
            .unwrap_or(default)
    }
}

/// Decode the five predefined XML entities plus numeric references.
/// Unknown entities (incl. anything a DOCTYPE might define) are left
/// literal — never expanded, so no XXE / entity-expansion attacks.
fn xml_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(semi) = tail.find(';').filter(|&j| j <= 12) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let ent = &tail[1..semi];
        let decoded = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{00A0}'),
            _ => ent
                .strip_prefix("#x")
                .or_else(|| ent.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => out.push(c),
            None => out.push_str(&tail[..=semi]),
        }
        rest = &tail[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// Tolerant XML tree parser for SVG: comments, processing instructions,
/// DOCTYPE (skipped whole, internal subset included), CDATA. Malformed
/// nesting is recovered by popping to the matching open tag; nothing is
/// ever fetched or executed.
fn svg_parse(text: &str) -> Option<SvgNode> {
    let bytes = text.as_bytes();
    let mut stack: Vec<SvgNode> = vec![SvgNode {
        name: String::new(),
        attrs: Vec::new(),
        children: Vec::new(),
        text: String::new(),
    }];
    let mut nodes = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let next = text[i..].find('<').map(|j| i + j).unwrap_or(bytes.len());
            let chunk = xml_unescape(&text[i..next]);
            if let Some(top) = stack.last_mut() {
                if top.text.len() < 100_000 {
                    top.text.push_str(&chunk);
                }
            }
            i = next;
            continue;
        }
        let rest = &text[i..];
        if let Some(r) = rest.strip_prefix("<!--") {
            i += 4 + r.find("-->").map(|j| j + 3).unwrap_or(r.len());
        } else if let Some(r) = rest.strip_prefix("<![CDATA[") {
            let end = r.find("]]>").unwrap_or(r.len());
            if let Some(top) = stack.last_mut() {
                if top.text.len() < 100_000 {
                    top.text.push_str(&r[..end]);
                }
            }
            i += 9 + end + 3.min(r.len() - end);
        } else if rest.starts_with("<?") {
            i += 2 + rest[2..].find("?>").map(|j| j + 2).unwrap_or(rest.len() - 2);
        } else if rest.starts_with("<!") {
            // DOCTYPE and friends: skip to `>`, honouring `[ ... ]`.
            let mut depth = 0i32;
            let mut j = 0;
            for (k, c) in rest.char_indices() {
                match c {
                    '[' => depth += 1,
                    ']' => depth -= 1,
                    '>' if depth <= 0 => {
                        j = k + 1;
                        break;
                    }
                    _ => {}
                }
            }
            i += if j == 0 { rest.len() } else { j };
        } else if let Some(r) = rest.strip_prefix("</") {
            let end = r.find('>').unwrap_or(r.len());
            let name = r[..end].trim().to_ascii_lowercase();
            // Pop to the matching open element (recover from mismatch).
            if let Some(pos) = stack.iter().rposition(|n| n.name == name) {
                while stack.len() > pos {
                    let done = stack.pop().unwrap();
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(done);
                    }
                }
            }
            i += 2 + end + 1;
        } else {
            // Opening tag: find `>` outside quotes.
            let mut j = i + 1;
            let mut quote = 0u8;
            while j < bytes.len() {
                match bytes[j] {
                    b'"' | b'\'' if quote == 0 => quote = bytes[j],
                    c if c == quote => quote = 0,
                    b'>' if quote == 0 => break,
                    _ => {}
                }
                j += 1;
            }
            let inner = &text[i + 1..j.min(bytes.len())];
            let self_closing = inner.trim_end().ends_with('/');
            let inner = inner.trim_end().strip_suffix('/').unwrap_or(inner);
            let (name, attrs) = parse_tag_inner(inner);
            nodes += 1;
            if nodes > MAX_SVG_NODES || stack.len() > 256 {
                return None;
            }
            let node = SvgNode {
                name,
                attrs,
                children: Vec::new(),
                text: String::new(),
            };
            if self_closing {
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                }
            } else {
                stack.push(node);
            }
            i = (j + 1).min(bytes.len());
        }
    }
    while stack.len() > 1 {
        let done = stack.pop().unwrap();
        if let Some(parent) = stack.last_mut() {
            parent.children.push(done);
        }
    }
    stack
        .pop()
        .and_then(|mut doc| doc.children.drain(..).find(|n| n.name == "svg"))
}

/// Split `name attr="v" attr2='v' attr3=v` into name + attributes.
/// Names are lower-cased except the case-sensitive SVG ones that matter
/// (`viewBox`, `preserveAspectRatio`, gradient/clip units, `refX`…).
fn parse_tag_inner(inner: &str) -> (String, Vec<(String, String)>) {
    let inner = inner.trim();
    let name_end = inner
        .find(|c: char| c.is_whitespace())
        .unwrap_or(inner.len());
    let raw_name = &inner[..name_end];
    // Strip any namespace prefix (`svg:rect`).
    let name = raw_name
        .rsplit(':')
        .next()
        .unwrap_or(raw_name)
        .to_ascii_lowercase();
    let mut attrs = Vec::new();
    let rest = &inner[name_end..];
    let b = rest.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' {
            i += 1;
        }
        let attr_name = rest[start..i].to_string();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                i += 1;
                let vstart = i;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                value = xml_unescape(&rest[vstart..i]);
                i = (i + 1).min(b.len());
            } else {
                let vstart = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                value = xml_unescape(&rest[vstart..i]);
            }
        }
        if !attr_name.is_empty() {
            let key = match attr_name.as_str() {
                "viewBox" | "preserveAspectRatio" | "gradientUnits" | "gradientTransform"
                | "clipPathUnits" | "patternUnits" | "patternTransform" | "markerUnits"
                | "markerWidth" | "markerHeight" | "refX" | "refY" | "textLength"
                | "lengthAdjust" | "startOffset" | "pathLength" => attr_name,
                _ => attr_name.to_ascii_lowercase(),
            };
            attrs.push((key, value));
        }
    }
    (name, attrs)
}

/// An RGBA colour, channels 0..=1 (straight alpha).
type Rgba = (f32, f32, f32, f32);

/// Parse a CSS colour: `#rgb`/`#rrggbb`/`#rrggbbaa`, `rgb()`/`rgba()`
/// (comma or space/slash syntax, percentages), and the CSS named
/// colours. `none`/`transparent`/`currentColor` are the caller's job.
fn parse_css_color(s: &str) -> Option<Rgba> {
    let s = s.trim().to_ascii_lowercase();
    if let Some(hex) = s.strip_prefix('#') {
        let v = |a: usize, b: usize| u8::from_str_radix(&hex[a..b], 16).ok().map(|n| n as f32 / 255.0);
        return match hex.len() {
            3 => {
                let d = |i: usize| {
                    u8::from_str_radix(&hex[i..i + 1], 16)
                        .ok()
                        .map(|n| (n * 17) as f32 / 255.0)
                };
                Some((d(0)?, d(1)?, d(2)?, 1.0))
            }
            4 => {
                let d = |i: usize| {
                    u8::from_str_radix(&hex[i..i + 1], 16)
                        .ok()
                        .map(|n| (n * 17) as f32 / 255.0)
                };
                Some((d(0)?, d(1)?, d(2)?, d(3)?))
            }
            6 => Some((v(0, 2)?, v(2, 4)?, v(4, 6)?, 1.0)),
            8 => Some((v(0, 2)?, v(2, 4)?, v(4, 6)?, v(6, 8)?)),
            _ => None,
        };
    }
    if let Some(inner) = s
        .strip_prefix("rgb(")
        .or_else(|| s.strip_prefix("rgba("))
        .and_then(|r| r.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner
            .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() < 3 {
            return None;
        }
        let chan = |p: &str| -> Option<f32> {
            if let Some(pct) = p.strip_suffix('%') {
                pct.parse::<f32>().ok().map(|n| (n / 100.0).clamp(0.0, 1.0))
            } else {
                p.parse::<f32>().ok().map(|n| (n / 255.0).clamp(0.0, 1.0))
            }
        };
        let alpha = if parts.len() >= 4 {
            let p = parts[3];
            if let Some(pct) = p.strip_suffix('%') {
                pct.parse::<f32>().ok().map(|n| (n / 100.0).clamp(0.0, 1.0))?
            } else {
                p.parse::<f32>().ok().map(|n| n.clamp(0.0, 1.0))?
            }
        } else {
            1.0
        };
        return Some((chan(parts[0])?, chan(parts[1])?, chan(parts[2])?, alpha));
    }
    named_color(&s)
}

/// CSS named colours (the full keyword table, compactly encoded).
fn named_color(name: &str) -> Option<Rgba> {
    let rgb: u32 = match name {
        "aliceblue" => 0xF0F8FF, "antiquewhite" => 0xFAEBD7, "aqua" => 0x00FFFF,
        "aquamarine" => 0x7FFFD4, "azure" => 0xF0FFFF, "beige" => 0xF5F5DC,
        "bisque" => 0xFFE4C4, "black" => 0x000000, "blanchedalmond" => 0xFFEBCD,
        "blue" => 0x0000FF, "blueviolet" => 0x8A2BE2, "brown" => 0xA52A2A,
        "burlywood" => 0xDEB887, "cadetblue" => 0x5F9EA0, "chartreuse" => 0x7FFF00,
        "chocolate" => 0xD2691E, "coral" => 0xFF7F50, "cornflowerblue" => 0x6495ED,
        "cornsilk" => 0xFFF8DC, "crimson" => 0xDC143C, "cyan" => 0x00FFFF,
        "darkblue" => 0x00008B, "darkcyan" => 0x008B8B, "darkgoldenrod" => 0xB8860B,
        "darkgray" | "darkgrey" => 0xA9A9A9, "darkgreen" => 0x006400,
        "darkkhaki" => 0xBDB76B, "darkmagenta" => 0x8B008B, "darkolivegreen" => 0x556B2F,
        "darkorange" => 0xFF8C00, "darkorchid" => 0x9932CC, "darkred" => 0x8B0000,
        "darksalmon" => 0xE9967A, "darkseagreen" => 0x8FBC8F, "darkslateblue" => 0x483D8B,
        "darkslategray" | "darkslategrey" => 0x2F4F4F, "darkturquoise" => 0x00CED1,
        "darkviolet" => 0x9400D3, "deeppink" => 0xFF1493, "deepskyblue" => 0x00BFFF,
        "dimgray" | "dimgrey" => 0x696969, "dodgerblue" => 0x1E90FF,
        "firebrick" => 0xB22222, "floralwhite" => 0xFFFAF0, "forestgreen" => 0x228B22,
        "fuchsia" => 0xFF00FF, "gainsboro" => 0xDCDCDC, "ghostwhite" => 0xF8F8FF,
        "gold" => 0xFFD700, "goldenrod" => 0xDAA520, "gray" | "grey" => 0x808080,
        "green" => 0x008000, "greenyellow" => 0xADFF2F, "honeydew" => 0xF0FFF0,
        "hotpink" => 0xFF69B4, "indianred" => 0xCD5C5C, "indigo" => 0x4B0082,
        "ivory" => 0xFFFFF0, "khaki" => 0xF0E68C, "lavender" => 0xE6E6FA,
        "lavenderblush" => 0xFFF0F5, "lawngreen" => 0x7CFC00, "lemonchiffon" => 0xFFFACD,
        "lightblue" => 0xADD8E6, "lightcoral" => 0xF08080, "lightcyan" => 0xE0FFFF,
        "lightgoldenrodyellow" => 0xFAFAD2, "lightgray" | "lightgrey" => 0xD3D3D3,
        "lightgreen" => 0x90EE90, "lightpink" => 0xFFB6C1, "lightsalmon" => 0xFFA07A,
        "lightseagreen" => 0x20B2AA, "lightskyblue" => 0x87CEFA,
        "lightslategray" | "lightslategrey" => 0x778899, "lightsteelblue" => 0xB0C4DE,
        "lightyellow" => 0xFFFFE0, "lime" => 0x00FF00, "limegreen" => 0x32CD32,
        "linen" => 0xFAF0E6, "magenta" => 0xFF00FF, "maroon" => 0x800000,
        "mediumaquamarine" => 0x66CDAA, "mediumblue" => 0x0000CD,
        "mediumorchid" => 0xBA55D3, "mediumpurple" => 0x9370DB,
        "mediumseagreen" => 0x3CB371, "mediumslateblue" => 0x7B68EE,
        "mediumspringgreen" => 0x00FA9A, "mediumturquoise" => 0x48D1CC,
        "mediumvioletred" => 0xC71585, "midnightblue" => 0x191970,
        "mintcream" => 0xF5FFFA, "mistyrose" => 0xFFE4E1, "moccasin" => 0xFFE4B5,
        "navajowhite" => 0xFFDEAD, "navy" => 0x000080, "oldlace" => 0xFDF5E6,
        "olive" => 0x808000, "olivedrab" => 0x6B8E23, "orange" => 0xFFA500,
        "orangered" => 0xFF4500, "orchid" => 0xDA70D6, "palegoldenrod" => 0xEEE8AA,
        "palegreen" => 0x98FB98, "paleturquoise" => 0xAFEEEE, "palevioletred" => 0xDB7093,
        "papayawhip" => 0xFFEFD5, "peachpuff" => 0xFFDAB9, "peru" => 0xCD853F,
        "pink" => 0xFFC0CB, "plum" => 0xDDA0DD, "powderblue" => 0xB0E0E6,
        "purple" => 0x800080, "rebeccapurple" => 0x663399, "red" => 0xFF0000,
        "rosybrown" => 0xBC8F8F, "royalblue" => 0x4169E1, "saddlebrown" => 0x8B4513,
        "salmon" => 0xFA8072, "sandybrown" => 0xF4A460, "seagreen" => 0x2E8B57,
        "seashell" => 0xFFF5EE, "sienna" => 0xA0522D, "silver" => 0xC0C0C0,
        "skyblue" => 0x87CEEB, "slateblue" => 0x6A5ACD, "slategray" | "slategrey" => 0x708090,
        "snow" => 0xFFFAFA, "springgreen" => 0x00FF7F, "steelblue" => 0x4682B4,
        "tan" => 0xD2B48C, "teal" => 0x008080, "thistle" => 0xD8BFD8,
        "tomato" => 0xFF6347, "turquoise" => 0x40E0D0, "violet" => 0xEE82EE,
        "wheat" => 0xF5DEB3, "white" => 0xFFFFFF, "whitesmoke" => 0xF5F5F5,
        "yellow" => 0xFFFF00, "yellowgreen" => 0x9ACD32,
        "transparent" => return Some((0.0, 0.0, 0.0, 0.0)),
        _ => return None,
    };
    Some((
        ((rgb >> 16) & 0xFF) as f32 / 255.0,
        ((rgb >> 8) & 0xFF) as f32 / 255.0,
        (rgb & 0xFF) as f32 / 255.0,
        1.0,
    ))
}

/// What a `fill`/`stroke` value paints with.
#[derive(Clone, Debug, PartialEq)]
enum SvgPaint {
    None,
    Color(Rgba),
    /// `url(#id)` with an optional fallback colour after it.
    Ref(String, Option<Rgba>),
}

fn parse_paint(s: &str, current: Rgba) -> Option<SvgPaint> {
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    if lower == "none" {
        return Some(SvgPaint::None);
    }
    if lower == "currentcolor" {
        return Some(SvgPaint::Color(current));
    }
    if lower.starts_with("url(") {
        let close = s.find(')')?;
        let inner = s[4..close].trim().trim_matches(['"', '\'']);
        // Only internal references; external paint servers are refused
        // (fall back to the fallback colour, if any).
        let fallback = s[close + 1..]
            .trim()
            .split_whitespace()
            .next()
            .and_then(|w| {
                if w.eq_ignore_ascii_case("currentcolor") {
                    Some(current)
                } else {
                    parse_css_color(w)
                }
            });
        if let Some(id) = inner.strip_prefix('#') {
            if !id.is_empty() {
                return Some(SvgPaint::Ref(id.to_string(), fallback));
            }
        }
        return Some(match fallback {
            Some(c) => SvgPaint::Color(c),
            None => SvgPaint::None,
        });
    }
    parse_css_color(s).map(SvgPaint::Color)
}

/// Inherited presentation style for one element.
#[derive(Clone)]
struct SvgStyle {
    fill: SvgPaint,
    stroke: SvgPaint,
    stroke_width: f32,
    fill_opacity: f32,
    stroke_opacity: f32,
    /// Accumulated `opacity` (group opacity approximated by multiplying
    /// down the tree — exact for non-overlapping content).
    opacity: f32,
    color: Rgba,
    font_size: f32,
    font_bold: bool,
    font_family: String,
    text_anchor: String,
    fill_rule_evenodd: bool,
    dash: Option<Vec<f32>>,
    dash_offset: f32,
    line_cap: tiny_skia::LineCap,
    line_join: tiny_skia::LineJoin,
    miter_limit: f32,
    visibility_hidden: bool,
    display_none: bool,
    clip_path: Option<String>,
    filter: Option<String>,
    mask: Option<String>,
    /// CSS animation: (name, duration secs, delay secs, iterations).
    animation: Option<(String, f32, f32, f32)>,
}

impl Default for SvgStyle {
    fn default() -> Self {
        Self {
            fill: SvgPaint::Color((0.0, 0.0, 0.0, 1.0)),
            stroke: SvgPaint::None,
            stroke_width: 1.0,
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            opacity: 1.0,
            color: (0.0, 0.0, 0.0, 1.0),
            font_size: 16.0,
            font_bold: false,
            font_family: String::new(),
            text_anchor: "start".to_string(),
            fill_rule_evenodd: false,
            dash: None,
            dash_offset: 0.0,
            line_cap: tiny_skia::LineCap::Butt,
            line_join: tiny_skia::LineJoin::Miter,
            miter_limit: 4.0,
            visibility_hidden: false,
            display_none: false,
            clip_path: None,
            filter: None,
            mask: None,
            animation: None,
        }
    }
}

/// `url(#id)` reference id, if any.
fn parse_url_ref(value: &str) -> Option<String> {
    let v = value.trim();
    v.strip_prefix("url(")
        .and_then(|r| r.strip_suffix(')'))
        .map(|r| r.trim().trim_matches(['"', '\'']).to_string())
        .and_then(|r| r.strip_prefix('#').map(|id| id.to_string()))
}

/// CSS time (`2s`, `200ms`) or SMIL clock (`2s`, `200ms`, `1.5`,
/// `01:30`) in seconds.
fn parse_css_time(s: &str) -> Option<f32> {
    let s = s.trim();
    if let Some(ms) = s.strip_suffix("ms") {
        return ms.trim().parse::<f32>().ok().map(|v| v / 1000.0);
    }
    if let Some(sec) = s.strip_suffix('s') {
        return sec.trim().parse().ok();
    }
    if let Some(min) = s.strip_suffix("min") {
        return min.trim().parse::<f32>().ok().map(|v| v * 60.0);
    }
    if s.contains(':') {
        let mut total = 0.0f32;
        for part in s.split(':') {
            total = total * 60.0 + part.trim().parse::<f32>().ok()?;
        }
        return Some(total);
    }
    s.parse().ok()
}

impl SvgStyle {
    /// Apply one `property: value` declaration.
    fn apply(&mut self, prop: &str, value: &str) {
        let value = value.trim().trim_end_matches("!important").trim();
        match prop.trim().to_ascii_lowercase().as_str() {
            "fill" => {
                if let Some(p) = parse_paint(value, self.color) {
                    self.fill = p;
                }
            }
            "stroke" => {
                if let Some(p) = parse_paint(value, self.color) {
                    self.stroke = p;
                }
            }
            "stroke-width" => {
                if let Some(v) = parse_svg_len(value) {
                    self.stroke_width = v.max(0.0);
                }
            }
            "fill-opacity" => self.fill_opacity = parse_opacity(value),
            "stroke-opacity" => self.stroke_opacity = parse_opacity(value),
            "opacity" => self.opacity *= parse_opacity(value),
            "color" => {
                if let Some(c) = parse_css_color(value) {
                    self.color = c;
                }
            }
            "font-size" => {
                if let Some(v) = parse_svg_len(value) {
                    if v > 0.0 {
                        self.font_size = v;
                    }
                } else if let Some(pct) = value.strip_suffix('%') {
                    if let Ok(p) = pct.trim().parse::<f32>() {
                        self.font_size *= p / 100.0;
                    }
                }
            }
            "font-weight" => {
                let v = value.to_ascii_lowercase();
                self.font_bold = v == "bold"
                    || v == "bolder"
                    || v.parse::<u32>().map(|n| n >= 600).unwrap_or(false);
            }
            "font-family" => self.font_family = value.to_ascii_lowercase(),
            "text-anchor" => self.text_anchor = value.to_ascii_lowercase(),
            "fill-rule" => self.fill_rule_evenodd = value.eq_ignore_ascii_case("evenodd"),
            "clip-rule" => {}
            "stroke-dasharray" => {
                if value.eq_ignore_ascii_case("none") {
                    self.dash = None;
                } else {
                    let vals: Vec<f32> = value
                        .split(|c: char| c.is_whitespace() || c == ',')
                        .filter(|p| !p.is_empty())
                        .filter_map(|p| parse_svg_len(p))
                        .collect();
                    self.dash = if vals.is_empty() { None } else { Some(vals) };
                }
            }
            "stroke-dashoffset" => {
                if let Some(v) = parse_svg_len(value) {
                    self.dash_offset = v;
                }
            }
            "stroke-linecap" => {
                self.line_cap = match value.to_ascii_lowercase().as_str() {
                    "round" => tiny_skia::LineCap::Round,
                    "square" => tiny_skia::LineCap::Square,
                    _ => tiny_skia::LineCap::Butt,
                };
            }
            "stroke-linejoin" => {
                self.line_join = match value.to_ascii_lowercase().as_str() {
                    "round" => tiny_skia::LineJoin::Round,
                    "bevel" => tiny_skia::LineJoin::Bevel,
                    _ => tiny_skia::LineJoin::Miter,
                };
            }
            "stroke-miterlimit" => {
                if let Ok(v) = value.parse::<f32>() {
                    self.miter_limit = v.max(1.0);
                }
            }
            "visibility" => {
                self.visibility_hidden = matches!(
                    value.to_ascii_lowercase().as_str(),
                    "hidden" | "collapse"
                );
            }
            "display" => self.display_none = value.eq_ignore_ascii_case("none"),
            "clip-path" => {
                let v = value.trim();
                self.clip_path = v
                    .strip_prefix("url(")
                    .and_then(|r| r.strip_suffix(')'))
                    .map(|r| r.trim().trim_matches(['"', '\'']).to_string())
                    .and_then(|r| r.strip_prefix('#').map(|id| id.to_string()));
            }
            "filter" => {
                self.filter = parse_url_ref(value);
            }
            "mask" => {
                self.mask = parse_url_ref(value);
            }
            "animation" => {
                // Shorthand: name duration [delay] [iteration] ...
                let mut name = None;
                let mut times: Vec<f32> = Vec::new();
                let mut iterations = 1.0f32;
                for tok in value.split_whitespace() {
                    let t = tok.trim_end_matches(',');
                    if let Some(sec) = parse_css_time(t) {
                        times.push(sec);
                    } else if t == "infinite" {
                        iterations = f32::INFINITY;
                    } else if let Ok(n) = t.parse::<f32>() {
                        iterations = n;
                    } else if !matches!(
                        t,
                        "linear" | "ease" | "ease-in" | "ease-out" | "ease-in-out"
                            | "normal" | "reverse" | "alternate" | "alternate-reverse"
                            | "forwards" | "backwards" | "both" | "none" | "running"
                            | "paused" | "initial" | "inherit"
                    ) && name.is_none()
                    {
                        name = Some(t.to_string());
                    }
                }
                if let Some(name) = name {
                    self.animation = Some((
                        name,
                        times.first().copied().unwrap_or(0.0),
                        times.get(1).copied().unwrap_or(0.0),
                        iterations,
                    ));
                }
            }
            "animation-name" => {
                let dur = self.animation.as_ref().map(|a| a.1).unwrap_or(0.0);
                let delay = self.animation.as_ref().map(|a| a.2).unwrap_or(0.0);
                let iter = self.animation.as_ref().map(|a| a.3).unwrap_or(1.0);
                self.animation = Some((value.trim().to_string(), dur, delay, iter));
            }
            "animation-duration" => {
                if let Some(sec) = parse_css_time(value.trim()) {
                    let (name, delay, iter) = self
                        .animation
                        .clone()
                        .map(|a| (a.0, a.2, a.3))
                        .unwrap_or_default();
                    self.animation = Some((name, sec, delay, iter));
                }
            }
            "animation-delay" => {
                if let Some(sec) = parse_css_time(value.trim()) {
                    if let Some(a) = &mut self.animation {
                        a.2 = sec;
                    }
                }
            }
            "animation-iteration-count" => {
                let iter = if value.trim() == "infinite" {
                    f32::INFINITY
                } else {
                    value.trim().parse().unwrap_or(1.0)
                };
                if let Some(a) = &mut self.animation {
                    a.3 = iter;
                }
            }
            _ => {}
        }
    }
}

fn parse_opacity(s: &str) -> f32 {
    let s = s.trim();
    if let Some(pct) = s.strip_suffix('%') {
        pct.trim()
            .parse::<f32>()
            .map(|n| (n / 100.0).clamp(0.0, 1.0))
            .unwrap_or(1.0)
    } else {
        s.parse::<f32>()
            .map(|n| n.clamp(0.0, 1.0))
            .unwrap_or(1.0)
    }
}

/// One `<style>` rule: simple selector (`tag`, `.class`, `#id`,
/// `tag.class`, `*`) + declarations. Combinators/pseudo-classes are
/// reduced to their last compound selector — an approximation that
/// covers the class-based styles diagram tools emit.
struct CssRule {
    tag: Option<String>,
    class: Option<String>,
    id: Option<String>,
    specificity: u32,
    order: usize,
    decls: Vec<(String, String)>,
}

fn parse_css_rules(css: &str, order_start: usize) -> Vec<CssRule> {
    // Strip comments.
    let mut clean = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(i) = rest.find("/*") {
        clean.push_str(&rest[..i]);
        match rest[i + 2..].find("*/") {
            Some(j) => rest = &rest[i + 2 + j + 2..],
            None => {
                rest = "";
                break;
            }
        }
    }
    clean.push_str(rest);
    let mut rules = Vec::new();
    let mut order = order_start;
    for chunk in clean.split('}') {
        let Some((selectors, body)) = chunk.split_once('{') else {
            continue;
        };
        // Skip at-rules (@media/@font-face/...): their inner rules are
        // not evaluated (no external fonts are ever loaded).
        if selectors.trim_start().starts_with('@') {
            continue;
        }
        let decls = parse_decls(body);
        if decls.is_empty() {
            continue;
        }
        for sel in selectors.split(',') {
            let sel = sel.trim();
            if sel.is_empty() {
                continue;
            }
            // Last compound of a combinator chain; drop pseudo parts.
            let compound = sel
                .rsplit(|c: char| c.is_whitespace() || c == '>' || c == '+' || c == '~')
                .next()
                .unwrap_or(sel);
            let compound = compound.split(':').next().unwrap_or(compound);
            let (mut tag, mut class, mut id) = (None, None, None);
            let mut spec = 0;
            let mut cur = String::new();
            let mut mode = 't';
            let flush = |mode: char,
                         cur: &mut String,
                         tag: &mut Option<String>,
                         class: &mut Option<String>,
                         id: &mut Option<String>,
                         spec: &mut u32| {
                if cur.is_empty() {
                    return;
                }
                match mode {
                    't' => {
                        if cur != "*" {
                            *tag = Some(cur.to_ascii_lowercase());
                            *spec += 1;
                        }
                    }
                    'c' => {
                        *class = Some(cur.clone());
                        *spec += 10;
                    }
                    'i' => {
                        *id = Some(cur.clone());
                        *spec += 100;
                    }
                    _ => {}
                }
                cur.clear();
            };
            for c in compound.chars() {
                match c {
                    '.' => {
                        flush(mode, &mut cur, &mut tag, &mut class, &mut id, &mut spec);
                        mode = 'c';
                    }
                    '#' => {
                        flush(mode, &mut cur, &mut tag, &mut class, &mut id, &mut spec);
                        mode = 'i';
                    }
                    '[' => break, // attribute selectors unsupported
                    _ => cur.push(c),
                }
            }
            flush(mode, &mut cur, &mut tag, &mut class, &mut id, &mut spec);
            rules.push(CssRule {
                tag,
                class,
                id,
                specificity: spec,
                order,
                decls: decls.clone(),
            });
            order += 1;
        }
    }
    rules
}

fn parse_decls(body: &str) -> Vec<(String, String)> {
    body.split(';')
        .filter_map(|d| {
            let (prop, value) = d.split_once(':')?;
            let prop = prop.trim().to_ascii_lowercase();
            if prop.is_empty() {
                None
            } else {
                Some((prop, value.trim().to_string()))
            }
        })
        .collect()
}

/// Rasteriser state: id index, stylesheet, and safety counters.
struct SvgRenderer<'a> {
    ids: HashMap<String, &'a SvgNode>,
    css: Vec<CssRule>,
    /// CSS rule indices bucketed by their most specific selector
    /// part (id > class > tag > universal), so `style_for` only
    /// examines rules that can match instead of scanning the whole
    /// stylesheet per element (5000 rules x 5000 elements).
    css_by_id: HashMap<String, Vec<usize>>,
    css_by_class: HashMap<String, Vec<usize>>,
    css_by_tag: HashMap<String, Vec<usize>>,
    css_universal: Vec<usize>,
    pw: u32,
    ph: u32,
    shapes: usize,
    work: SvgWork,
    /// Clip masks by (clip id, transform); only for masks with no
    /// inherited clip (the repeated-sibling case). Values are
    /// shared, never mutated after construction.
    clip_cache: HashMap<(String, [u32; 6]), Rc<tiny_skia::Mask>>,
    /// Parsed shape paths by node identity (`<use>` re-parsing a
    /// 20k-segment path 200 times was the blow-up).
    path_cache: HashMap<usize, Rc<(tiny_skia::Path, Vec<(f32, f32)>)>>,
    /// Decoded `data:` images by href (premultiplied pixmaps).
    image_cache: HashMap<String, Rc<tiny_skia::Pixmap>>,
    /// Animation clock (seconds) for SMIL/CSS evaluation.
    time: f32,
    /// @keyframes by name: (offset 0..=1, declarations) sorted.
    keyframes: HashMap<String, Vec<(f32, Vec<(String, String)>)>>,
    /// Nodes currently rendering into a filter/mask temp pixmap
    /// (by pointer), so they do not re-enter the filter path.
    filter_bypass: std::collections::HashSet<usize>,
    /// Pattern tile recursion guard.
    pattern_depth: usize,
}

impl<'a> SvgRenderer<'a> {
    fn with_time_budget(root: &'a SvgNode, pw: u32, ph: u32, time: f32, work_budget: u64) -> Self {
        let mut ids = HashMap::new();
        let mut css = Vec::new();
        fn walk<'a>(
            node: &'a SvgNode,
            ids: &mut HashMap<String, &'a SvgNode>,
            css: &mut Vec<CssRule>,
        ) {
            if let Some(id) = node.attr("id") {
                ids.entry(id.to_string()).or_insert(node);
            }
            if node.name == "style" {
                let order = css.len();
                css.extend(parse_css_rules(&node.text, order));
            }
            for child in &node.children {
                walk(child, ids, css);
            }
        }
        walk(root, &mut ids, &mut css);
        let mut css_by_id: HashMap<String, Vec<usize>> = HashMap::new();
        let mut css_by_class: HashMap<String, Vec<usize>> = HashMap::new();
        let mut css_by_tag: HashMap<String, Vec<usize>> = HashMap::new();
        let mut css_universal: Vec<usize> = Vec::new();
        for (i, rule) in css.iter().enumerate() {
            if let Some(id) = &rule.id {
                css_by_id.entry(id.clone()).or_default().push(i);
            } else if let Some(class) = &rule.class {
                css_by_class.entry(class.clone()).or_default().push(i);
            } else if let Some(tag) = &rule.tag {
                css_by_tag.entry(tag.clone()).or_default().push(i);
            } else {
                css_universal.push(i);
            }
        }
        Self {
            ids,
            css,
            css_by_id,
            css_by_class,
            css_by_tag,
            css_universal,
            pw,
            ph,
            shapes: 0,
            work: SvgWork::with_budget(work_budget),
            clip_cache: HashMap::new(),
            path_cache: HashMap::new(),
            image_cache: HashMap::new(),
            time,
            keyframes: collect_keyframes(root),
            filter_bypass: std::collections::HashSet::new(),
            pattern_depth: 0,
        }
    }

    /// Computed style for `node`: inherited, then presentation
    /// attributes, then matching `<style>` rules (specificity, order),
    /// then the inline `style` attribute.
    fn style_for(&mut self, node: &SvgNode, parent: &SvgStyle) -> SvgStyle {
        let mut decls: Vec<(String, String)> = Vec::new();
        for (name, value) in &node.attrs {
            // Presentation attributes share names with CSS properties.
            // Geometry attributes (x/y/width/d/points…) are not style:
            // skip them instead of cloning (a <use>d 20k-segment path
            // would otherwise clone its `d` on every expansion).
            if matches!(
                name.as_str(),
                "fill" | "stroke" | "stroke-width" | "fill-opacity" | "stroke-opacity"
                    | "opacity" | "color" | "font-size" | "font-weight" | "font-family"
                    | "font-style" | "text-anchor" | "fill-rule" | "clip-rule"
                    | "stroke-dasharray" | "stroke-dashoffset" | "stroke-linecap"
                    | "stroke-linejoin" | "stroke-miterlimit" | "visibility" | "display"
                    | "clip-path" | "filter" | "mask" | "animation" | "animation-name"
                    | "animation-duration" | "animation-delay" | "animation-iteration-count"
                    | "stop-color" | "stop-opacity" | "marker-start" | "marker-mid"
                    | "marker-end" | "letter-spacing"
            ) {
                decls.push((name.clone(), value.clone()));
            }
        }
        let classes: Vec<&str> = node
            .attr("class")
            .map(|c| c.split_whitespace().collect())
            .unwrap_or_default();
        let id = node.attr("id");
        // Only rules bucketed under this element's id / classes /
        // tag (plus universal rules) can match; charge for the
        // candidates examined and declarations cloned.
        let mut candidate_idx: Vec<usize> = Vec::new();
        candidate_idx.extend_from_slice(&self.css_universal);
        if let Some(v) = self.css_by_tag.get(&node.name) {
            candidate_idx.extend_from_slice(v);
        }
        for class in &classes {
            if let Some(v) = self.css_by_class.get(*class) {
                candidate_idx.extend_from_slice(v);
            }
        }
        if let Some(id) = id {
            if let Some(v) = self.css_by_id.get(id) {
                candidate_idx.extend_from_slice(v);
            }
        }
        let _ = self.work.charge(candidate_idx.len() as u64 * 16);
        let mut matched: Vec<&CssRule> = candidate_idx
            .iter()
            .map(|&i| &self.css[i])
            .filter(|r| {
                r.tag.as_deref().map(|t| t == node.name).unwrap_or(true)
                    && r.class
                        .as_deref()
                        .map(|c| classes.contains(&c))
                        .unwrap_or(true)
                    && r.id.as_deref().map(|i| Some(i) == id).unwrap_or(true)
            })
            .collect();
        matched.sort_by_key(|r| (r.specificity, r.order));
        for rule in matched {
            decls.extend(rule.decls.iter().cloned());
        }
        if let Some(inline) = node.attr("style") {
            decls.extend(parse_decls(inline));
        }
        let mut style = parent.clone();
        // Non-inherited properties: clip/filter/mask/animation apply
        // to the element that declares them only (a group clip is
        // passed down as a mask, not via style; inheriting filter/
        // mask would re-apply them to every descendant — and to the
        // mask/filter content itself).
        style.clip_path = None;
        style.filter = None;
        style.mask = None;
        style.animation = None;
        // `color` first so `fill: currentColor` in the same element
        // resolves against this element's colour, not the parent's.
        for (prop, value) in &decls {
            if prop == "color" {
                style.apply(prop, value);
            }
        }
        for (prop, value) in &decls {
            if prop != "color" {
                style.apply(prop, value);
            }
        }
        style
    }

    fn render_children(
        &mut self,
        node: &'a SvgNode,
        pixmap: &mut tiny_skia::Pixmap,
        transform: Affine,
        style: &SvgStyle,
        clip: Option<&tiny_skia::Mask>,
        depth: usize,
    ) {
        for child in &node.children {
            self.render_node(child, pixmap, transform, style, clip, depth);
        }
    }

    fn render_node(
        &mut self,
        node: &'a SvgNode,
        pixmap: &mut tiny_skia::Pixmap,
        transform: Affine,
        parent_style: &SvgStyle,
        clip: Option<&tiny_skia::Mask>,
        depth: usize,
    ) {
        // Depth: 256 nested groups must still paint (parser allows
        // the same); `<use>` cycles / exponential expansion are
        // bounded by the work budget, not by depth alone.
        if depth > 256 || self.shapes > MAX_SVG_SHAPES {
            return;
        }
        if !self.work.charge(1024) {
            return; // budget exhausted: truncate this subtree
        }
        match node.name.as_str() {
            // Never rendered directly. `script`/`foreignObject` content
            // is inert by construction (we only paint shapes); external
            // resources are never fetched.
            "defs" | "style" | "title" | "desc" | "metadata" | "script" | "foreignobject"
            | "symbol" | "marker" | "clippath" | "lineargradient" | "radialgradient"
            | "pattern" | "filter" | "mask" | "animate" | "animatetransform"
            | "animatemotion" | "set" | "mpath" | "view" | "cursor" | "font"
            | "color-profile" => return,
            _ => {}
        }
        let mut style = self.style_for(node, parent_style);
        if style.display_none {
            return;
        }
        // CSS animation: interpolate @keyframes at the renderer clock.
        let mut animated_transform: Option<String> = None;
        if let Some((name, dur, delay, iterations)) = style.animation.clone() {
            if dur > 0.0 {
                if let Some(frames) = self.keyframes.get(&name).cloned() {
                    let elapsed = self.time - delay;
                    if elapsed >= 0.0 {
                        let total = dur * iterations;
                        let progress = if elapsed >= total {
                            1.0
                        } else {
                            (elapsed % dur) / dur
                        };
                        // Find surrounding keyframes and interpolate decls.
                        let before = frames.iter().rev().find(|(o, _)| *o <= progress);
                        let after = frames.iter().find(|(o, _)| *o >= progress);
                        let decls: Vec<(String, String)> = match (before, after) {
                            (Some((o1, d1)), Some((o2, d2))) if o2 > o1 => {
                                let f = (progress - o1) / (o2 - o1);
                                let mut out: Vec<(String, String)> = Vec::new();
                                for (prop, v1) in d1 {
                                    let v = d2
                                        .iter()
                                        .find(|(p, _)| p == prop)
                                        .map(|(_, v2)| interpolate_css_value(v1, v2, f))
                                        .unwrap_or_else(|| v1.clone());
                                    out.push((prop.clone(), v));
                                }
                                for (prop, v2) in d2 {
                                    if !out.iter().any(|(p, _)| p == prop) {
                                        out.push((prop.clone(), v2.clone()));
                                    }
                                }
                                out
                            }
                            (Some((_, d)), _) => d.clone(),
                            (_, Some((_, d))) => d.clone(),
                            _ => Vec::new(),
                        };
                        for (prop, value) in &decls {
                            if prop == "transform" {
                                animated_transform = Some(value.clone());
                            } else {
                                style.apply(prop, value);
                            }
                        }
                    }
                }
            }
        }
        let parent_transform = transform;
        let mut transform = transform;
        if let Some(t) = node.attr("transform") {
            transform = transform.mul(parse_transform_list(t));
        }
        if let Some(t) = &animated_transform {
            transform = transform.mul(parse_transform_list(t));
        }
        let inherited_clip = clip;
        // Clip path (own mask combined with any inherited one).
        // When the mask no longer fits the budget the element paints
        // unclipped rather than vanishing or freezing.
        let owned_mask;
        let clip = if let Some(clip_id) = &style.clip_path {
            owned_mask = self.build_clip_mask(clip_id, transform, clip);
            match &owned_mask {
                Some(m) => Some(&**m),
                None => clip,
            }
        } else {
            clip
        };
        // filter / mask: paint into a temp pixmap, apply, composite.
        let node_ptr = node as *const SvgNode as usize;
        if (style.filter.is_some() || style.mask.is_some())
            && !self.filter_bypass.contains(&node_ptr)
        {
            if self.work.charge(self.pw as u64 * self.ph as u64 * 2) {
                if let Some(mut temp) = tiny_skia::Pixmap::new(self.pw, self.ph) {
                    self.filter_bypass.insert(node_ptr);
                    self.render_node(node, &mut temp, parent_transform, parent_style, inherited_clip, depth);
                    self.filter_bypass.remove(&node_ptr);
                    if let Some(filter_id) = &style.filter {
                        if let Some(filter_node) = self.ids.get(filter_id).copied() {
                            if filter_node.name == "filter" {
                                temp = self.apply_filter(filter_node, temp, transform);
                            }
                        }
                    }
                    if let Some(mask_id) = &style.mask {
                        if let Some(mask_node) = self.ids.get(mask_id).copied() {
                            if mask_node.name == "mask" {
                                self.apply_mask(mask_node, &mut temp, transform, &style, depth);
                            }
                        }
                    }
                    pixmap.draw_pixmap(
                        0, 0, temp.as_ref(),
                        &tiny_skia::PixmapPaint::default(),
                        tiny_skia::Transform::identity(),
                        clip,
                    );
                    return;
                }
            }
            // Over budget / alloc failure: paint unfiltered below.
        }
        match node.name.as_str() {
            "svg" => {
                // Nested viewport.
                let x = node.num("x", 0.0);
                let y = node.num("y", 0.0);
                let (w, h) = svg_natural_size(node);
                let inner = transform
                    .mul(Affine::translate(x, y))
                    .mul(svg_view_transform(node, w, h));
                self.render_children(node, pixmap, inner, &style, clip, depth + 1);
            }
            "g" | "a" | "switch" => {
                self.render_children(node, pixmap, transform, &style, clip, depth + 1);
            }
            "use" => self.render_use(node, pixmap, transform, &style, clip, depth),
            "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "path" => {
                if !style.visibility_hidden {
                    self.draw_shape(node, pixmap, transform, &style, clip);
                }
            }
            "text" => {
                if !style.visibility_hidden {
                    self.draw_text(node, pixmap, transform, &style, clip);
                }
            }
            "image" => {
                if !style.visibility_hidden {
                    self.draw_image(node, pixmap, transform, &style, clip, depth);
                }
            }
            _ => {
                // Unknown container: paint its children (tolerant).
                self.render_children(node, pixmap, transform, &style, clip, depth + 1);
            }
        }
    }

    fn render_use(
        &mut self,
        node: &'a SvgNode,
        pixmap: &mut tiny_skia::Pixmap,
        transform: Affine,
        style: &SvgStyle,
        clip: Option<&tiny_skia::Mask>,
        depth: usize,
    ) {
        let href = node.attr("href").or_else(|| node.attr("xlink:href"));
        let Some(id) = href.and_then(|h| h.trim().strip_prefix('#')) else {
            return; // external references are refused
        };
        let Some(&target) = self.ids.get(id) else {
            return;
        };
        let x = node.num("x", 0.0);
        let y = node.num("y", 0.0);
        let transform = transform.mul(Affine::translate(x, y));
        if target.name == "symbol" || target.name == "svg" {
            let w = node
                .attr("width")
                .and_then(parse_svg_len)
                .unwrap_or_else(|| svg_natural_size(target).0);
            let h = node
                .attr("height")
                .and_then(parse_svg_len)
                .unwrap_or_else(|| svg_natural_size(target).1);
            let inner = transform.mul(svg_view_transform(target, w, h));
            let target_style = self.style_for(target, style);
            self.render_children(target, pixmap, inner, &target_style, clip, depth + 1);
        } else {
            self.render_node(target, pixmap, transform, style, clip, depth + 1);
        }
    }

    /// Build a clip mask from a `<clipPath>`: union of its shape
    /// children (in the referencing element's user space), intersected
    /// with any inherited clip.
    fn build_clip_mask(
        &mut self,
        clip_id: &str,
        transform: Affine,
        inherited: Option<&tiny_skia::Mask>,
    ) -> Option<Rc<tiny_skia::Mask>> {
        let clip_node = *self.ids.get(clip_id)?;
        if clip_node.name != "clippath" {
            return None;
        }
        // Cache: the same clip at the same transform (3000 sibling
        // groups referencing one clip) builds its full-canvas mask
        // once. Masks combined with an inherited clip are not
        // cached (identity of the inherited mask is not stable).
        let cache_key = if inherited.is_none() {
            Some((
                clip_id.to_string(),
                [
                    transform.a.to_bits(),
                    transform.b.to_bits(),
                    transform.c.to_bits(),
                    transform.d.to_bits(),
                    transform.e.to_bits(),
                    transform.f.to_bits(),
                ],
            ))
        } else {
            None
        };
        if let Some(key) = &cache_key {
            if let Some(mask) = self.clip_cache.get(key) {
                return Some(Rc::clone(mask));
            }
        }
        // Allocating + filling + intersecting a full-canvas mask
        // costs O(pw*ph) regardless of the clipped shape's size.
        if !self.work.charge(self.pw as u64 * self.ph as u64) {
            return None;
        }
        let mut mask = tiny_skia::Mask::new(self.pw, self.ph)?;
        // objectBoundingBox units need the clipped element's bbox,
        // which is not tracked here; userSpaceOnUse (the default and
        // what tools emit) is exact.
        let clip_children: &'a [SvgNode] = &clip_node.children;
        for child in clip_children {
            let mut t = transform;
            if let Some(tr) = child.attr("transform") {
                t = t.mul(parse_transform_list(tr));
            }
            if child.name == "use" {
                let href = child.attr("href").or_else(|| child.attr("xlink:href"));
                if let Some(target) = href
                    .and_then(|h| h.trim().strip_prefix('#'))
                    .and_then(|id| self.ids.get(id).copied())
                {
                    if let Some(shape) = self.shape_path_cached(target) {
                        mask.fill_path(
                            &shape.0,
                            tiny_skia::FillRule::Winding,
                            true,
                            t.to_skia(),
                        );
                    }
                }
                continue;
            }
            if let Some(shape) = self.shape_path_cached(child) {
                mask.fill_path(&shape.0, tiny_skia::FillRule::Winding, true, t.to_skia());
            }
        }
        if let Some(parent) = inherited {
            for (dst, src) in mask.data_mut().iter_mut().zip(parent.data()) {
                *dst = ((*dst as u32 * *src as u32) / 255) as u8;
            }
        }
        let mask = Rc::new(mask);
        if let Some(key) = cache_key {
            self.clip_cache.insert(key, Rc::clone(&mask));
        }
        Some(mask)
    }

    /// `shape_path` with a per-node cache: `<use>` / clip references
    /// to the same path element parse its `d` once. The parse itself
    /// charges the budget in proportion to the attribute size.
    fn shape_path_cached(
        &mut self,
        node: &'a SvgNode,
    ) -> Option<Rc<(tiny_skia::Path, Vec<(f32, f32)>)>> {
        let key = node as *const SvgNode as usize;
        if let Some(shape) = self.path_cache.get(&key) {
            return Some(Rc::clone(shape));
        }
        let attr_bytes = node
            .attr("d")
            .map(|d| d.len())
            .unwrap_or_else(|| node.attr("points").map(|p| p.len()).unwrap_or(0));
        if !self.work.charge(1024 + attr_bytes as u64 * 2) {
            return None;
        }
        let shape = Rc::new(shape_path(node)?);
        self.path_cache.insert(key, Rc::clone(&shape));
        Some(shape)
    }

    /// Resolve a paint to a tiny-skia paint. `bbox` is the shape's
    /// bounds in user space (for objectBoundingBox gradients);
    /// `transform` maps user space to device space.
    fn make_paint(
        &self,
        paint: &SvgPaint,
        alpha: f32,
        bbox: (f32, f32, f32, f32),
        transform: Affine,
    ) -> Option<tiny_skia::Paint<'static>> {
        let mut out = tiny_skia::Paint::default();
        out.anti_alias = true;
        match paint {
            SvgPaint::None => None,
            SvgPaint::Color(c) => {
                out.set_color_rgba8(
                    (c.0 * 255.0).round() as u8,
                    (c.1 * 255.0).round() as u8,
                    (c.2 * 255.0).round() as u8,
                    (c.3 * alpha * 255.0).round().clamp(0.0, 255.0) as u8,
                );
                Some(out)
            }
            SvgPaint::Ref(id, fallback) => {
                match self.gradient_shader(id, alpha, bbox, transform, 0) {
                    Some(shader) => {
                        out.shader = shader;
                        Some(out)
                    }
                    // Pattern fills (and dangling references) used to
                    // paint nothing at all when no fallback colour was
                    // written: fall back to the pattern's first solid
                    // colour (or a mid grey) so the shape stays
                    // visible instead of silently disappearing.
                    None => {
                        let color = fallback
                            .or_else(|| self.pattern_fallback_color(id, 0))
                            .unwrap_or((0.5, 0.5, 0.5, 1.0));
                        self.make_paint(&SvgPaint::Color(color), alpha, bbox, transform)
                    }
                }
            }
        }
    }

    /// First solid fill colour inside a `<pattern>` (following
    /// `href` chains), for the visible pattern fallback above.
    fn pattern_fallback_color(&self, id: &str, depth: usize) -> Option<Rgba> {
        if depth > 4 {
            return None;
        }
        let node = *self.ids.get(id)?;
        if node.name != "pattern" {
            return None;
        }
        fn first_fill(node: &SvgNode) -> Option<Rgba> {
            for child in &node.children {
                let fill = child.attr("fill").or_else(|| {
                    child.attr("style").and_then(|style| {
                        style.split(';').find_map(|d| {
                            let (prop, value) = d.split_once(':')?;
                            (prop.trim() == "fill").then(|| value.trim())
                        })
                    })
                });
                if let Some(fill) = fill {
                    if let Some(SvgPaint::Color(c)) =
                        parse_paint(fill, (0.0, 0.0, 0.0, 1.0))
                    {
                        if c.3 > 0.0 {
                            return Some(c);
                        }
                    }
                }
                if let Some(c) = first_fill(child) {
                    return Some(c);
                }
            }
            None
        }
        first_fill(node).or_else(|| {
            let href = node.attr("href").or_else(|| node.attr("xlink:href"))?;
            let next = href.trim().strip_prefix('#')?;
            self.pattern_fallback_color(next, depth + 1)
        })
    }

    fn gradient_shader(
        &self,
        id: &str,
        alpha: f32,
        bbox: (f32, f32, f32, f32),
        transform: Affine,
        depth: usize,
    ) -> Option<tiny_skia::Shader<'static>> {
        if depth > 8 {
            return None;
        }
        let node = *self.ids.get(id)?;
        match node.name.as_str() {
            "lineargradient" | "radialgradient" => {}
            _ => return None, // pattern etc.: caller uses fallback
        }
        // Stops: own children, else inherited through href.
        let mut stops: Vec<(f32, Rgba)> = Vec::new();
        for child in &node.children {
            if child.name != "stop" {
                continue;
            }
            let offset = child
                .attr("offset")
                .map(|o| {
                    let o = o.trim();
                    if let Some(p) = o.strip_suffix('%') {
                        p.trim().parse::<f32>().unwrap_or(0.0) / 100.0
                    } else {
                        o.parse::<f32>().unwrap_or(0.0)
                    }
                })
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            let mut color: Rgba = (0.0, 0.0, 0.0, 1.0);
            let mut stop_opacity = 1.0f32;
            let apply_stop = |prop: &str, value: &str, color: &mut Rgba, op: &mut f32| {
                match prop {
                    "stop-color" => {
                        if let Some(c) = parse_css_color(value) {
                            *color = c;
                        }
                    }
                    "stop-opacity" => *op = parse_opacity(value),
                    _ => {}
                }
            };
            for (name, value) in &child.attrs {
                apply_stop(name, value, &mut color, &mut stop_opacity);
            }
            if let Some(inline) = child.attr("style") {
                for (prop, value) in parse_decls(inline) {
                    apply_stop(&prop, &value, &mut color, &mut stop_opacity);
                }
            }
            color.3 *= stop_opacity;
            stops.push((offset, color));
        }
        if stops.is_empty() {
            let href = node.attr("href").or_else(|| node.attr("xlink:href"));
            if let Some(next) = href.and_then(|h| h.trim().strip_prefix('#')) {
                // Inherit stops (and only stops) from the referenced
                // gradient by re-entering with this node's geometry:
                // simplest correct-enough route is to use the other
                // gradient wholesale when this one has no stops and
                // no geometry of its own.
                let has_geom = ["x1", "y1", "x2", "y2", "cx", "cy", "r"]
                    .iter()
                    .any(|a| node.attr(a).is_some());
                if !has_geom {
                    return self.gradient_shader(next, alpha, bbox, transform, depth + 1);
                }
                if let Some(other) = self.ids.get(next) {
                    let mut borrowed = SvgNode {
                        name: node.name.clone(),
                        attrs: node.attrs.clone(),
                        children: Vec::new(),
                        text: String::new(),
                    };
                    for child in &other.children {
                        if child.name == "stop" {
                            borrowed.children.push(SvgNode {
                                name: child.name.clone(),
                                attrs: child.attrs.clone(),
                                children: Vec::new(),
                                text: String::new(),
                            });
                        }
                    }
                    // Recurse through a one-off renderer view: build
                    // stops from the borrowed node by temporarily
                    // treating it as the gradient node.
                    return self.gradient_shader_node(&borrowed, alpha, bbox, transform);
                }
            }
            return None;
        }
        self.gradient_shader_node(node, alpha, bbox, transform)
    }

    fn gradient_shader_node(
        &self,
        node: &SvgNode,
        alpha: f32,
        bbox: (f32, f32, f32, f32),
        transform: Affine,
    ) -> Option<tiny_skia::Shader<'static>> {
        let linear = node.name == "lineargradient";
        let mut stops: Vec<(f32, Rgba)> = Vec::new();
        for child in &node.children {
            if child.name != "stop" {
                continue;
            }
            let offset = child
                .attr("offset")
                .map(|o| {
                    let o = o.trim();
                    if let Some(p) = o.strip_suffix('%') {
                        p.trim().parse::<f32>().unwrap_or(0.0) / 100.0
                    } else {
                        o.parse::<f32>().unwrap_or(0.0)
                    }
                })
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            let mut color: Rgba = (0.0, 0.0, 0.0, 1.0);
            let mut stop_opacity = 1.0f32;
            let mut apply_stop = |prop: &str, value: &str| match prop {
                "stop-color" => {
                    if let Some(c) = parse_css_color(value) {
                        color = c;
                    }
                }
                "stop-opacity" => stop_opacity = parse_opacity(value),
                _ => {}
            };
            for (name, value) in &child.attrs {
                apply_stop(name, value);
            }
            if let Some(inline) = child.attr("style") {
                for (prop, value) in parse_decls(inline) {
                    apply_stop(&prop, &value);
                }
            }
            color.3 *= stop_opacity;
            stops.push((offset, color));
        }
        if stops.is_empty() {
            return None;
        }
        stops.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        // Offsets must be non-decreasing; enforce.
        let mut last = 0.0f32;
        for (offset, _) in &mut stops {
            *offset = offset.max(last);
            last = *offset;
        }
        if stops.len() == 1 {
            stops.push(stops[0]);
        }
        let skia_stops: Vec<tiny_skia::GradientStop> = stops
            .iter()
            .map(|(offset, c)| {
                tiny_skia::GradientStop::new(
                    *offset,
                    tiny_skia::Color::from_rgba(c.0, c.1, c.2, (c.3 * alpha).clamp(0.0, 1.0))
                        .unwrap_or(tiny_skia::Color::BLACK),
                )
            })
            .collect();
        let user_space = node.attr("gradientUnits") == Some("userSpaceOnUse");
        let spread = match node.attr("spreadMethod") {
            Some("reflect") => tiny_skia::SpreadMode::Reflect,
            Some("repeat") => tiny_skia::SpreadMode::Repeat,
            _ => tiny_skia::SpreadMode::Pad,
        };
        // Geometry in gradient space; objectBoundingBox coordinates
        // are fractions of the shape bbox.
        let coord = |name: &str, default: f32, is_y: bool| -> f32 {
            let raw = node.attr(name);
            let v = raw
                .map(|r| {
                    let r = r.trim();
                    if let Some(p) = r.strip_suffix('%') {
                        p.trim().parse::<f32>().unwrap_or(default * 100.0) / 100.0
                    } else {
                        parse_svg_len(r).unwrap_or(default)
                    }
                })
                .unwrap_or(default);
            if user_space {
                v
            } else if is_y {
                bbox.1 + v * bbox.3
            } else {
                bbox.0 + v * bbox.2
            }
        };
        let grad_transform = node
            .attr("gradientTransform")
            .map(parse_transform_list)
            .unwrap_or(Affine::IDENTITY);
        // Shader space -> device: element transform ∘ gradientTransform
        // (gradient geometry above is already in user space; for
        // objectBoundingBox the bbox mapping is baked into coords, and
        // gradientTransform applies in bbox space — approximated by
        // applying it around the bbox origin).
        let shader_transform = if user_space {
            transform.mul(grad_transform)
        } else {
            transform
                .mul(Affine::translate(bbox.0, bbox.1))
                .mul(Affine::scale(bbox.2.max(1e-6), bbox.3.max(1e-6)))
                .mul(grad_transform)
                .mul(Affine::scale(
                    1.0 / bbox.2.max(1e-6),
                    1.0 / bbox.3.max(1e-6),
                ))
                .mul(Affine::translate(-bbox.0, -bbox.1))
        };
        if linear {
            let (x1, y1) = (coord("x1", 0.0, false), coord("y1", 0.0, true));
            let (x2, y2) = (coord("x2", 1.0, false), coord("y2", 0.0, true));
            tiny_skia::LinearGradient::new(
                tiny_skia::Point::from_xy(x1, y1),
                tiny_skia::Point::from_xy(x2, y2),
                skia_stops,
                spread,
                shader_transform.to_skia(),
            )
        } else {
            let (cx, cy) = (coord("cx", 0.5, false), coord("cy", 0.5, true));
            let r_raw = node
                .attr("r")
                .map(|r| {
                    let r = r.trim();
                    if let Some(p) = r.strip_suffix('%') {
                        p.trim().parse::<f32>().unwrap_or(50.0) / 100.0
                    } else {
                        parse_svg_len(r).unwrap_or(0.5)
                    }
                })
                .unwrap_or(0.5);
            let r = if user_space {
                r_raw
            } else {
                // objectBoundingBox radius is in the normalised space;
                // tiny-skia wants user-space units (non-uniform bbox
                // scaling is approximated by the mean axis).
                r_raw * ((bbox.2 + bbox.3) / 2.0)
            };
            let (fx, fy) = (
                node.attr("fx").map(|_| coord("fx", 0.5, false)).unwrap_or(cx),
                node.attr("fy").map(|_| coord("fy", 0.5, true)).unwrap_or(cy),
            );
            tiny_skia::RadialGradient::new(
                tiny_skia::Point::from_xy(fx, fy),
                tiny_skia::Point::from_xy(cx, cy),
                r.max(0.01),
                skia_stops,
                spread,
                shader_transform.to_skia(),
            )
        }
    }

    /// Apply a `<filter>` primitive chain to a temp pixmap.
    fn apply_filter(
        &mut self,
        filter: &'a SvgNode,
        source: tiny_skia::Pixmap,
        transform: Affine,
    ) -> tiny_skia::Pixmap {
        let (pw, ph) = (self.pw, self.ph);
        let scale = ((transform.a * transform.d - transform.b * transform.c).abs()).sqrt().max(0.01);
        let mut results: HashMap<String, tiny_skia::Pixmap> = HashMap::new();
        let mut last: Option<tiny_skia::Pixmap> = None;
        let get_input = |name: Option<&str>,
                         results: &HashMap<String, tiny_skia::Pixmap>,
                         last: &Option<tiny_skia::Pixmap>,
                         source: &tiny_skia::Pixmap|
         -> tiny_skia::Pixmap {
            match name {
                None => last.clone().unwrap_or_else(|| source.clone()),
                Some("SourceGraphic") => source.clone(),
                Some("SourceAlpha") => {
                    let mut out = source.clone();
                    for px in out.data_mut().chunks_exact_mut(4) {
                        px[0] = 0;
                        px[1] = 0;
                        px[2] = 0;
                    }
                    out
                }
                Some(other) => results
                    .get(other)
                    .cloned()
                    .unwrap_or_else(|| tiny_skia::Pixmap::new(pw, ph).unwrap_or_else(|| source.clone())),
            }
        };
        for prim in &filter.children {
            // Charge by real complexity, not 1x pixels: blur /
            // morphology grow with radius, turbulence with
            // octaves x channels, feMerge with child count (each
            // node is a full-canvas clone+draw). The algorithms
            // below are O(pixels) regardless of radius (sliding
            // window / separable deque), and the charge grows with
            // radius on top, so stacked large-radius prims exhaust
            // the budget and truncate instead of freezing the UI.
            let px = pw as u64 * ph as u64;
            let radius_factor = |r: f32, cap: f32, div: f32| -> u64 {
                6 + (r.abs().min(cap) / div) as u64
            };
            let cost = match prim.name.as_str() {
                "fegaussianblur" => {
                    let nums = parse_num_list(prim.attr("stddeviation").unwrap_or("0"));
                    let sigma = nums.iter().copied().fold(0.0f32, f32::max) * scale;
                    px.saturating_mul(radius_factor(sigma, 256.0, 2.0) + 4)
                }
                "fedropshadow" => {
                    let sigma = prim.num("stddeviation", 0.0) * scale;
                    px.saturating_mul(radius_factor(sigma, 256.0, 2.0) + 6)
                }
                "femorphology" => {
                    let nums = parse_num_list(prim.attr("radius").unwrap_or("0"));
                    let r = nums.iter().copied().fold(0.0f32, f32::max) * scale;
                    px.saturating_mul(radius_factor(r, 128.0, 1.0) + 2)
                }
                "femerge" => {
                    let nodes = prim
                        .children
                        .iter()
                        .filter(|c| c.name == "femergenode")
                        .count() as u64;
                    px.saturating_mul(2 + nodes.saturating_mul(2))
                }
                "feturbulence" => {
                    let octaves = prim.num("numoctaves", 1.0).clamp(1.0, 8.0) as u64;
                    px.saturating_mul(octaves.saturating_mul(8))
                }
                "feimage" => px.saturating_mul(16),
                "fediffuselighting" | "fespecularlighting" => px.saturating_mul(8),
                "fecolormatrix" | "fecomposite" | "fecomponenttransfer"
                | "fedisplacementmap" => px.saturating_mul(4),
                _ => px.saturating_mul(2),
            };
            if !self.work.charge(cost) {
                break;
            }
            let input = get_input(prim.attr("in"), &results, &last, &source);
            let mut out = match prim.name.as_str() {
                "fegaussianblur" => {
                    let nums = parse_num_list(prim.attr("stddeviation").unwrap_or("0"));
                    let sx = nums.first().copied().unwrap_or(0.0) * scale;
                    let sy = nums.get(1).copied().unwrap_or(nums.first().copied().unwrap_or(0.0)) * scale;
                    box_blur(&input, sx, sy)
                }
                "fecolormatrix" => color_matrix(&input, prim),
                "feoffset" => {
                    let dx = prim.num("dx", 0.0);
                    let dy = prim.num("dy", 0.0);
                    let dev_x = transform.a * dx + transform.c * dy;
                    let dev_y = transform.b * dx + transform.d * dy;
                    offset_pixmap(&input, dev_x.round() as i32, dev_y.round() as i32)
                }
                "feflood" => {
                    let mut out = tiny_skia::Pixmap::new(pw, ph).unwrap_or_else(|| input.clone());
                    let color = prim
                        .attr("flood-color")
                        .and_then(parse_css_color)
                        .unwrap_or((0.0, 0.0, 0.0, 1.0));
                    let opacity = prim.attr("flood-opacity").map(parse_opacity).unwrap_or(1.0);
                    fill_pixmap(&mut out, color, opacity);
                    out
                }
                "fecomposite" => {
                    let in2 = get_input(prim.attr("in2"), &results, &last, &source);
                    composite_pixmaps(&input, &in2, prim)
                }
                "femerge" => {
                    let mut out = tiny_skia::Pixmap::new(pw, ph).unwrap_or_else(|| input.clone());
                    for node in prim.children.iter().take(256) {
                        if node.name == "femergenode" {
                            let layer = get_input(node.attr("in"), &results, &last, &source);
                            out.draw_pixmap(0, 0, layer.as_ref(), &tiny_skia::PixmapPaint::default(), tiny_skia::Transform::identity(), None);
                        }
                    }
                    out
                }
                "fedropshadow" => {
                    let dx = prim.num("dx", 0.0);
                    let dy = prim.num("dy", 0.0);
                    let dev_x = (transform.a * dx + transform.c * dy).round() as i32;
                    let dev_y = (transform.b * dx + transform.d * dy).round() as i32;
                    let sigma = prim.num("stddeviation", 0.0) * scale;
                    let color = prim
                        .attr("flood-color")
                        .and_then(parse_css_color)
                        .unwrap_or((0.0, 0.0, 0.0, 1.0));
                    let opacity = prim.attr("flood-opacity").map(parse_opacity).unwrap_or(1.0);
                    let mut shadow = input.clone();
                    for px in shadow.data_mut().chunks_exact_mut(4) {
                        let a = px[3] as f32 / 255.0 * opacity * color.3;
                        px[0] = (color.0 * a * 255.0) as u8;
                        px[1] = (color.1 * a * 255.0) as u8;
                        px[2] = (color.2 * a * 255.0) as u8;
                        px[3] = (a * 255.0) as u8;
                    }
                    let shadow = box_blur(&shadow, sigma, sigma);
                    let shadow = offset_pixmap(&shadow, dev_x, dev_y);
                    let mut out = shadow;
                    out.draw_pixmap(0, 0, input.as_ref(), &tiny_skia::PixmapPaint::default(), tiny_skia::Transform::identity(), None);
                    out
                }
                "fecomponenttransfer" => component_transfer(&input, prim),
                "femorphology" => {
                    let nums = parse_num_list(prim.attr("radius").unwrap_or("0"));
                    let rx = (nums.first().copied().unwrap_or(0.0) * scale).round() as i32;
                    let ry = (nums.get(1).copied().unwrap_or(nums.first().copied().unwrap_or(0.0)) * scale).round() as i32;
                    morphology(&input, rx, ry, prim.attr("operator") == Some("dilate"))
                }
                "feturbulence" => turbulence(prim, pw, ph, scale, &input),
                "fedisplacementmap" => {
                    let in2 = get_input(prim.attr("in2"), &results, &last, &source);
                    displacement(&input, &in2, prim.num("scale", 0.0) * scale, prim)
                }
                "fetile" => tile_pixmap(&input),
                "feimage" => {
                    let href = prim.attr("href").or_else(|| prim.attr("xlink:href")).unwrap_or("");
                    let mut out = tiny_skia::Pixmap::new(pw, ph).unwrap_or_else(|| input.clone());
                    if href.starts_with("data:") {
                        if let Some(bytes) = decode_data_url(href) {
                            if let Some(color) = decode_image_bytes(&bytes) {
                                if let Some(mut sub) = tiny_skia::Pixmap::new(color.width() as u32, color.height() as u32) {
                                    for (dst, src) in sub.data_mut().chunks_exact_mut(4).zip(color.pixels.iter()) {
                                        let a = src.a() as u32;
                                        dst[0] = (src.r() as u32 * a / 255) as u8;
                                        dst[1] = (src.g() as u32 * a / 255) as u8;
                                        dst[2] = (src.b() as u32 * a / 255) as u8;
                                        dst[3] = src.a();
                                    }
                                    let x = prim.num("x", 0.0) * scale;
                                    let y = prim.num("y", 0.0) * scale;
                                    out.draw_pixmap(0, 0, sub.as_ref(), &tiny_skia::PixmapPaint::default(), tiny_skia::Transform::from_translate(x, y), None);
                                }
                            }
                        }
                    }
                    out
                }
                "fediffuselighting" | "fespecularlighting" => lighting(&input, prim, scale),
                _ => input.clone(),
            };
            // Primitive subregion (percentages of the canvas).
            clip_subregion(&mut out, prim);
            if let Some(name) = prim.attr("result") {
                results.insert(name.to_string(), out.clone());
            }
            last = Some(out);
        }
        let mut out = last.unwrap_or(source);
        // Filter region: default objectBoundingBox -10%..120% of the
        // content bbox; userSpaceOnUse in user units.
        clip_filter_region(&mut out, filter, transform);
        out
    }

    /// Apply a `<mask>`: render mask content, multiply alpha by its
    /// luminance (default) or alpha (`mask-type: alpha`).
    fn apply_mask(
        &mut self,
        mask: &'a SvgNode,
        temp: &mut tiny_skia::Pixmap,
        transform: Affine,
        style: &SvgStyle,
        depth: usize,
    ) {
        if !self.work.charge(self.pw as u64 * self.ph as u64 * 2) {
            return;
        }
        let Some(mut mask_pixmap) = tiny_skia::Pixmap::new(self.pw, self.ph) else {
            return;
        };
        let content_transform = if mask.attr("maskcontentunits") == Some("objectBoundingBox") {
            // Content bbox from the painted temp (device -> user).
            let bbox = alpha_bbox(temp).unwrap_or((0.0, 0.0, self.pw as f32, self.ph as f32));
            let inv = inverse_affine(transform);
            let corners = [
                inv.apply(bbox.0, bbox.1),
                inv.apply(bbox.0 + bbox.2, bbox.1),
                inv.apply(bbox.0, bbox.1 + bbox.3),
                inv.apply(bbox.0 + bbox.2, bbox.1 + bbox.3),
            ];
            let min_x = corners.iter().map(|c| c.0).fold(f32::INFINITY, f32::min);
            let min_y = corners.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
            let max_x = corners.iter().map(|c| c.0).fold(f32::NEG_INFINITY, f32::max);
            let max_y = corners.iter().map(|c| c.1).fold(f32::NEG_INFINITY, f32::max);
            transform
                .mul(Affine::translate(min_x, min_y))
                .mul(Affine::scale((max_x - min_x).max(1e-6), (max_y - min_y).max(1e-6)))
        } else {
            transform
        };
        let mask_style = self.style_for(mask, style);
        self.render_children(mask, &mut mask_pixmap, content_transform, &mask_style, None, depth + 1);
        let alpha_type = mask.attr("mask-type") == Some("alpha")
            || mask.attr("style").is_some_and(|s| s.contains("mask-type: alpha") || s.contains("mask-type:alpha"));
        // Mask region clip.
        let region = mask_region(mask, temp, transform, self.pw, self.ph);
        let (pw, ph) = (self.pw as i32, self.ph as i32);
        for y in 0..ph {
            for x in 0..pw {
                let idx = ((y * pw + x) * 4) as usize;
                let inside = region.map(|(rx, ry, rw, rh)| {
                    (x as f32) >= rx && (x as f32) < rx + rw && (y as f32) >= ry && (y as f32) < ry + rh
                }).unwrap_or(true);
                let m = if inside {
                    let mp = &mask_pixmap.data()[idx..idx + 4];
                    if alpha_type {
                        mp[3] as f32 / 255.0
                    } else {
                        // Luminance of premultiplied colour.
                        (0.2126 * mp[0] as f32 + 0.7152 * mp[1] as f32 + 0.0722 * mp[2] as f32) / 255.0
                    }
                } else {
                    0.0
                };
                let data = temp.data_mut();
                for ch in 0..4 {
                    data[idx + ch] = (data[idx + ch] as f32 * m).round() as u8;
                }
            }
        }
    }

    fn is_pattern(&self, id: &str) -> bool {
        self.ids.get(id).is_some_and(|n| n.name == "pattern")
    }

    /// Render a `<pattern>` tile pixmap + shader transform (tile
    /// space -> device). True tiling via tiny-skia Pattern shader.
    fn pattern_tile(
        &mut self,
        id: &str,
        bbox: (f32, f32, f32, f32),
        transform: Affine,
        style: &SvgStyle,
    ) -> Option<(tiny_skia::Pixmap, Affine)> {
        if self.pattern_depth > 4 {
            return None;
        }
        // Resolve href chain: attrs/children inherit from referenced.
        let mut chain: Vec<&'a SvgNode> = Vec::new();
        let mut cur = *self.ids.get(id)?;
        loop {
            if cur.name != "pattern" || chain.len() > 8 {
                return None;
            }
            chain.push(cur);
            let href = cur.attr("href").or_else(|| cur.attr("xlink:href"));
            match href.and_then(|h| h.trim().strip_prefix('#')).and_then(|next| self.ids.get(next).copied()) {
                Some(next) if !chain.iter().any(|n| std::ptr::eq(*n, next)) => cur = next,
                _ => break,
            }
        }
        let attr = |name: &str| chain.iter().find_map(|n| n.attr(name));
        let content_node = chain.iter().find(|n| !n.children.is_empty()).copied().unwrap_or(chain[0]);
        let user_space = attr("patternUnits") == Some("userSpaceOnUse");
        let len = |name: &str, bbox_dim: f32, default: f32| -> f32 {
            match attr(name) {
                Some(v) => {
                    let v = v.trim();
                    if let Some(p) = v.strip_suffix('%') {
                        p.trim().parse::<f32>().unwrap_or(default * 100.0) / 100.0 * bbox_dim
                    } else {
                        let n = parse_svg_len(v).unwrap_or(default);
                        if user_space { n } else { n * bbox_dim }
                    }
                }
                None => default * if user_space { 1.0 } else { bbox_dim },
            }
        };
        let tile_w = len("width", bbox.2, 0.0);
        let tile_h = len("height", bbox.3, 0.0);
        if tile_w <= 0.0 || tile_h <= 0.0 {
            return None;
        }
        let tile_x = if user_space {
            len("x", bbox.2, 0.0)
        } else {
            bbox.0 + len("x", bbox.2, 0.0)
        };
        let tile_y = if user_space {
            len("y", bbox.3, 0.0)
        } else {
            bbox.1 + len("y", bbox.3, 0.0)
        };
        // Tile raster at device scale, capped.
        let det = (transform.a * transform.d - transform.b * transform.c).abs();
        let scale = det.sqrt().clamp(0.05, 8.0);
        let px_w = (tile_w * scale).round().clamp(1.0, 1024.0) as u32;
        let px_h = (tile_h * scale).round().clamp(1.0, 1024.0) as u32;
        if !self.work.charge(px_w as u64 * px_h as u64 * 4 + 8192) {
            return None;
        }
        let mut tile = tiny_skia::Pixmap::new(px_w, px_h)?;
        let content_transform = if content_node.attr("viewBox").is_some() || attr("viewBox").is_some() {
            // viewBox maps into the tile rect.
            let vb_node = if content_node.attr("viewBox").is_some() { content_node } else { chain[0] };
            Affine::scale(px_w as f32 / tile_w, px_h as f32 / tile_h)
                .mul(svg_view_transform(vb_node, tile_w, tile_h))
        } else if attr("patternContentUnits") == Some("objectBoundingBox") {
            Affine::scale(px_w as f32 / tile_w, px_h as f32 / tile_h)
                .mul(Affine::translate(bbox.0 - tile_x, bbox.1 - tile_y))
                .mul(Affine::scale(bbox.2, bbox.3))
        } else {
            Affine::scale(px_w as f32 / tile_w, px_h as f32 / tile_h)
                .mul(Affine::translate(-tile_x, -tile_y))
        };
        let mut tile_style = SvgStyle::default();
        tile_style.color = style.color;
        tile_style.font_size = style.font_size;
        let tile_style = self.style_for(chain[0], &tile_style);
        self.pattern_depth += 1;
        self.render_children(content_node, &mut tile, content_transform, &tile_style, None, 1);
        self.pattern_depth -= 1;
        let pattern_transform = attr("patternTransform")
            .map(parse_transform_list)
            .unwrap_or(Affine::IDENTITY);
        let base = if user_space {
            transform.mul(pattern_transform)
        } else {
            transform
                .mul(Affine::translate(bbox.0, bbox.1))
                .mul(Affine::scale(bbox.2.max(1e-6), bbox.3.max(1e-6)))
                .mul(pattern_transform)
                .mul(Affine::scale(1.0 / bbox.2.max(1e-6), 1.0 / bbox.3.max(1e-6)))
                .mul(Affine::translate(-bbox.0, -bbox.1))
        };
        let shader_transform = base
            .mul(Affine::translate(tile_x, tile_y))
            .mul(Affine::scale(tile_w / px_w as f32, tile_h / px_h as f32));
        Some((tile, shader_transform))
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_fill_path(
        &mut self,
        pixmap: &mut tiny_skia::Pixmap,
        path: &tiny_skia::Path,
        paint_ref: &SvgPaint,
        alpha: f32,
        bbox: (f32, f32, f32, f32),
        transform: Affine,
        fill_rule: tiny_skia::FillRule,
        clip: Option<&tiny_skia::Mask>,
        style: &SvgStyle,
    ) {
        if let SvgPaint::Ref(id, _) = paint_ref {
            if self.is_pattern(id) {
                if let Some((tile, shader_transform)) = self.pattern_tile(id, bbox, transform, style) {
                    let mut paint = tiny_skia::Paint::default();
                    paint.anti_alias = true;
                    paint.shader = tiny_skia::Pattern::new(
                        tile.as_ref(),
                        tiny_skia::SpreadMode::Repeat,
                        tiny_skia::FilterQuality::Bilinear,
                        alpha.clamp(0.0, 1.0),
                        shader_transform.to_skia(),
                    );
                    pixmap.fill_path(path, &paint, fill_rule, transform.to_skia(), clip);
                    return;
                }
            }
        }
        if let Some(paint) = self.make_paint(paint_ref, alpha, bbox, transform) {
            pixmap.fill_path(path, &paint, fill_rule, transform.to_skia(), clip);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_stroke_path(
        &mut self,
        pixmap: &mut tiny_skia::Pixmap,
        path: &tiny_skia::Path,
        paint_ref: &SvgPaint,
        alpha: f32,
        bbox: (f32, f32, f32, f32),
        transform: Affine,
        stroke: &tiny_skia::Stroke,
        clip: Option<&tiny_skia::Mask>,
        style: &SvgStyle,
    ) {
        if let SvgPaint::Ref(id, _) = paint_ref {
            if self.is_pattern(id) {
                if let Some((tile, shader_transform)) = self.pattern_tile(id, bbox, transform, style) {
                    let mut paint = tiny_skia::Paint::default();
                    paint.anti_alias = true;
                    paint.shader = tiny_skia::Pattern::new(
                        tile.as_ref(),
                        tiny_skia::SpreadMode::Repeat,
                        tiny_skia::FilterQuality::Bilinear,
                        alpha.clamp(0.0, 1.0),
                        shader_transform.to_skia(),
                    );
                    pixmap.stroke_path(path, &paint, stroke, transform.to_skia(), clip);
                    return;
                }
            }
        }
        if let Some(paint) = self.make_paint(paint_ref, alpha, bbox, transform) {
            pixmap.stroke_path(path, &paint, stroke, transform.to_skia(), clip);
        }
    }

    fn draw_shape(
        &mut self,
        node: &'a SvgNode,
        pixmap: &mut tiny_skia::Pixmap,
        transform: Affine,
        style: &SvgStyle,
        clip: Option<&tiny_skia::Mask>,
    ) {
        let Some(shape) = self.shape_path_cached(node) else {
            return;
        };
        let (path, vertices) = (&shape.0, &shape.1);
        // Painting charges segments (stroke/fill edge walking) plus
        // the device-space bbox area (scan conversion). A `<use>` of
        // a 20k-segment path therefore costs 20k segments *every*
        // time it paints, even though parsing is cached.
        let bounds0 = path.bounds();
        let det = (transform.a * transform.d - transform.b * transform.c).abs();
        let device_area = (bounds0.width() * bounds0.height() * det)
            .min(self.pw as f32 * self.ph as f32);
        let mut units = vertices.len() as u64 * 256;
        if node.name != "line" && style.fill != SvgPaint::None {
            units += (device_area / 2.0) as u64;
        }
        if style.stroke != SvgPaint::None && style.stroke_width > 0.0 {
            // Stroke cost also grows with the device stroke width.
            let dev_w = style.stroke_width * det.sqrt();
            units += (vertices.len() as f32 * dev_w.min(64.0) * 8.0) as u64;
        }
        if matches!(style.fill, SvgPaint::Ref(..))
            || matches!(style.stroke, SvgPaint::Ref(..))
        {
            units += 8192; // gradient shader construction
        }
        if !self.work.charge(units) {
            return; // truncated: skip this shape, keep rendering
        }
        self.shapes += 1;
        let bounds = path.bounds();
        let bbox = (bounds.left(), bounds.top(), bounds.width(), bounds.height());
        let fill_rule = if style.fill_rule_evenodd {
            tiny_skia::FillRule::EvenOdd
        } else {
            tiny_skia::FillRule::Winding
        };
        if node.name != "line" {
            self.paint_fill_path(
                pixmap, path, &style.fill,
                style.opacity * style.fill_opacity, bbox, transform, fill_rule, clip, style,
            );
        }
        if style.stroke != SvgPaint::None && style.stroke_width > 0.0 {
            let dash = style.dash.as_ref().and_then(|vals| {
                let mut vals = vals.clone();
                if vals.len() % 2 == 1 {
                    let doubled = vals.clone();
                    vals.extend(doubled);
                }
                if vals.iter().all(|v| *v == 0.0) {
                    None
                } else {
                    tiny_skia::StrokeDash::new(vals, style.dash_offset)
                }
            });
            let stroke = tiny_skia::Stroke {
                width: style.stroke_width,
                miter_limit: style.miter_limit,
                line_cap: style.line_cap,
                line_join: style.line_join,
                dash,
            };
            self.paint_stroke_path(
                pixmap, path, &style.stroke,
                style.opacity * style.stroke_opacity, bbox, transform, &stroke, clip, style,
            );
        }
        self.draw_markers(node, vertices, pixmap, transform, style, clip);
    }

    /// `marker-start/mid/end` (and the `marker` shorthand): paint the
    /// referenced `<marker>` at path vertices, oriented along the path.
    fn draw_markers(
        &mut self,
        node: &'a SvgNode,
        vertices: &[(f32, f32)],
        pixmap: &mut tiny_skia::Pixmap,
        transform: Affine,
        style: &SvgStyle,
        clip: Option<&tiny_skia::Mask>,
    ) {
        if vertices.len() < 2 {
            return;
        }
        // No marker reference at all: do not walk 200k vertices
        // doing attribute lookups for nothing.
        if node.attr("marker").is_none()
            && node.attr("marker-start").is_none()
            && node.attr("marker-mid").is_none()
            && node.attr("marker-end").is_none()
        {
            return;
        }
        if !self.work.charge(vertices.len() as u64 * 512) {
            return;
        }
        let marker_ref = |name: &str| -> Option<String> {
            node.attr(name)
                .or_else(|| node.attr("marker"))
                .and_then(|v| {
                    let v = v.trim();
                    v.strip_prefix("url(")
                        .and_then(|r| r.strip_suffix(')'))
                        .map(|r| r.trim().trim_matches(['"', '\'']).to_string())
                })
                .and_then(|r| r.strip_prefix('#').map(|id| id.to_string()))
        };
        let closed = node.name == "polygon"
            || node
                .attr("d")
                .map(|d| d.trim_end().ends_with(['Z', 'z']))
                .unwrap_or(false);
        let n = vertices.len();
        for i in 0..n {
            let which = if i == 0 {
                "marker-start"
            } else if i == n - 1 && !closed {
                "marker-end"
            } else {
                "marker-mid"
            };
            let Some(id) = marker_ref(which) else {
                continue;
            };
            let Some(&marker) = self.ids.get(&id) else {
                continue;
            };
            if marker.name != "marker" {
                continue;
            }
            // Direction at this vertex.
            let (px, py) = vertices[i];
            let prev = if i == 0 {
                if closed { vertices[n - 1] } else { vertices[0] }
            } else {
                vertices[i - 1]
            };
            let next = if i == n - 1 {
                if closed { vertices[0] } else { vertices[n - 1] }
            } else {
                vertices[i + 1]
            };
            let (dx, dy) = (next.0 - prev.0, next.1 - prev.1);
            let angle = if marker.attr("orient") == Some("auto-start-reverse") && i == 0 {
                dy.atan2(dx).to_degrees() + 180.0
            } else if marker
                .attr("orient")
                .map(|o| o.starts_with("auto"))
                .unwrap_or(false)
            {
                dy.atan2(dx).to_degrees()
            } else {
                marker.num("orient", 0.0)
            };
            let stroke_units = marker.attr("markerUnits") != Some("userSpaceOnUse");
            let unit = if stroke_units {
                style.stroke_width.max(1.0)
            } else {
                1.0
            };
            let mw = marker.num("markerWidth", 3.0) * unit;
            let mh = marker.num("markerHeight", 3.0) * unit;
            let ref_x = marker.num("refX", 0.0);
            let ref_y = marker.num("refY", 0.0);
            // viewBox maps onto markerWidth x markerHeight (in stroke
            // units); without a viewBox the marker content is already
            // in those units.
            let view = if marker.attr("viewBox").is_some() {
                svg_view_transform(marker, mw, mh)
            } else {
                Affine::scale(unit, unit)
            };
            let (vb_ref_x, vb_ref_y) = if marker.attr("viewBox").is_some() {
                let p = view.apply(ref_x, ref_y);
                (p.0, p.1)
            } else {
                (ref_x * unit, ref_y * unit)
            };
            let m_transform = transform
                .mul(Affine::translate(px, py))
                .mul(Affine::rotate(angle))
                .mul(Affine::translate(-vb_ref_x, -vb_ref_y))
                .mul(view);
            // Markers inherit the referencing element's style (so
            // fill="context-stroke" approximations and currentColor
            // work); the marker element's own attrs layer on top.
            let marker_style = self.style_for(marker, style);
            self.render_children(marker, pixmap, m_transform, &marker_style, clip, 1);
        }
    }

    fn draw_image(
        &mut self,
        node: &'a SvgNode,
        pixmap: &mut tiny_skia::Pixmap,
        transform: Affine,
        style: &SvgStyle,
        clip: Option<&tiny_skia::Mask>,
        depth: usize,
    ) {
        let href = node.attr("href").or_else(|| node.attr("xlink:href"));
        let Some(href) = href else { return };
        // Only embedded data: images; external references are refused
        // (rendering must not fetch the network or read other files).
        if !href.starts_with("data:") || depth > 4 {
            return;
        }
        let w = node.num("width", 0.0);
        let h = node.num("height", 0.0);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        // Decoded once per distinct href: 500 copies of one embedded
        // PNG decode once, not 500 times. A fresh decode charges the
        // budget by source pixels *before* decoding (dimensions are
        // probed from the header), so distinct-image bombs truncate
        // instead of freezing.
        let sub = match self.image_cache.get(href) {
            Some(cached) => Rc::clone(cached),
            None => {
                let Some(bytes) = decode_data_url(href) else {
                    return;
                };
                let (iw, ih, rgba) = if is_svg_bytes(&bytes) {
                    let target = (w * 2.0).clamp(1.0, 2048.0) as u32;
                    if !self.work.charge(target as u64 * target as u64 * 2) {
                        return;
                    }
                    match rasterize_svg(&bytes, Some(target)) {
                        Some(r) => (r.width, r.height, r.rgba),
                        None => return,
                    }
                } else {
                    // Probe dimensions from the header first so the
                    // decode charge is known before paying it.
                    let dims = image::ImageReader::new(std::io::Cursor::new(&bytes))
                        .with_guessed_format()
                        .ok()
                        .and_then(|r| r.into_dimensions().ok());
                    let Some((dw, dh)) = dims else { return };
                    if dw == 0 || dh == 0 || dw > MAX_DIMENSION || dh > MAX_DIMENSION {
                        return;
                    }
                    if !self.work.charge(dw as u64 * dh as u64 * 8) {
                        return;
                    }
                    match decode_image_bytes(&bytes) {
                        Some(color) => {
                            let (iw, ih) = (color.width() as u32, color.height() as u32);
                            (iw, ih, color.pixels.iter().flat_map(|p| p.to_array()).collect())
                        }
                        None => return,
                    }
                };
                let Some(mut sub) = tiny_skia::Pixmap::new(iw, ih) else {
                    return;
                };
                // Straight -> premultiplied for tiny-skia.
                {
                    let data = sub.data_mut();
                    for (dst, src) in data.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
                        let a = src[3] as u32;
                        dst[0] = (src[0] as u32 * a / 255) as u8;
                        dst[1] = (src[1] as u32 * a / 255) as u8;
                        dst[2] = (src[2] as u32 * a / 255) as u8;
                        dst[3] = src[3];
                    }
                }
                let sub = Rc::new(sub);
                self.image_cache.insert(href.to_string(), Rc::clone(&sub));
                sub
            }
        };
        let (iw, ih) = (sub.width(), sub.height());
        let x = node.num("x", 0.0);
        let y = node.num("y", 0.0);
        // preserveAspectRatio meet inside the w x h box.
        let s = (w / iw as f32).min(h / ih as f32);
        let ox = x + (w - iw as f32 * s) / 2.0;
        let oy = y + (h - ih as f32 * s) / 2.0;
        let t = transform
            .mul(Affine::translate(ox, oy))
            .mul(Affine::scale(s, s));
        // Compositing charges the device-space destination area.
        let det = (t.a * t.d - t.b * t.c).abs();
        let dest_area = (iw as f32 * ih as f32 * det).min(self.pw as f32 * self.ph as f32);
        if !self.work.charge(1024 + dest_area as u64 * 2) {
            return;
        }
        let paint = tiny_skia::PixmapPaint {
            opacity: style.opacity.clamp(0.0, 1.0),
            ..tiny_skia::PixmapPaint::default()
        };
        pixmap.draw_pixmap(0, 0, tiny_skia::Pixmap::as_ref(&sub), &paint, t.to_skia(), clip);
        self.shapes += 1;
    }



    fn draw_text(
        &mut self,
        node: &'a SvgNode,
        pixmap: &mut tiny_skia::Pixmap,
        transform: Affine,
        style: &SvgStyle,
        clip: Option<&tiny_skia::Mask>,
    ) {
        use ab_glyph::{Font, ScaleFont};
        if svg_fallback_fonts().is_empty() {
            return;
        }
        // Flatten text + tspans into runs with their own styles.
        struct Run {
            text: String,
            style: SvgStyle,
            x: Option<f32>,
            y: Option<f32>,
            dx: f32,
            dy: f32,
            rotate: f32,
            /// textPath: (path id, startOffset, startOffset is %).
            path: Option<(String, f32, bool)>,
        }
        fn collect(
            renderer: &mut SvgRenderer,
            node: &SvgNode,
            style: &SvgStyle,
            runs: &mut Vec<Run>,
        ) {
            let text = collapse_ws(&node.text);
            if !text.trim().is_empty() {
                runs.push(Run {
                    text,
                    style: style.clone(),
                    x: None,
                    y: None,
                    dx: 0.0,
                    dy: 0.0,
                    rotate: 0.0,
                    path: None,
                });
            }
            for child in &node.children {
                if child.name == "tspan" || child.name == "textpath" || child.name == "a" {
                    let child_style = renderer.style_for(child, style);
                    if child_style.display_none {
                        continue;
                    }
                    let before = runs.len();
                    collect(renderer, child, &child_style, runs);
                    if child.name == "textpath" {
                        let href = child.attr("href").or_else(|| child.attr("xlink:href"));
                        if let Some(id) = href.and_then(|h| h.trim().strip_prefix('#')) {
                            let raw = child.attr("startOffset").unwrap_or("0").trim();
                            let (offset, is_pct) = if let Some(p) = raw.strip_suffix('%') {
                                (p.trim().parse::<f32>().unwrap_or(0.0), true)
                            } else {
                                (parse_svg_len(raw).unwrap_or(0.0), false)
                            };
                            for run in &mut runs[before..] {
                                run.path = Some((id.to_string(), offset, is_pct));
                            }
                        }
                    }
                    if runs.len() > before {
                        let first = &mut runs[before];
                        first.x = child.attr("x").and_then(|v| parse_num_list(v).first().copied());
                        first.y = child.attr("y").and_then(|v| parse_num_list(v).first().copied());
                        first.dx = child.num("dx", 0.0);
                        first.dy = child.num("dy", 0.0);
                        first.rotate = child
                            .attr("rotate")
                            .and_then(|v| parse_num_list(v).first().copied())
                            .unwrap_or(0.0);
                    }
                }
            }
        }
        let mut runs: Vec<Run> = Vec::new();
        collect(self, node, style, &mut runs);
        if runs.is_empty() {
            return;
        }
        // Glyphs charge the budget: measuring + outlining + stamping
        // is per-character work, and `<use>` re-pays it every time
        // (200 uses of a 2000-char text). Over budget: skip the text.
        let glyphs: u64 = runs.iter().map(|r| r.text.chars().count() as u64).sum();
        if !self.work.charge(glyphs * 1024) {
            return;
        }
        let letter_spacing = node.num("letter-spacing", 0.0);
        // textPath: expand path runs into per-glyph runs positioned
        // and rotated along the referenced path.
        if runs.iter().any(|r| r.path.is_some()) {
            let mut expanded: Vec<Run> = Vec::new();
            for run in runs {
                let Some((path_id, offset, is_pct)) = &run.path else {
                    expanded.push(run);
                    continue;
                };
                let Some(&path_node) = self.ids.get(path_id.as_str()) else {
                    continue;
                };
                let Some(shape) = self.shape_path_cached(path_node) else {
                    continue;
                };
                // Path's own transform applies to its geometry.
                let mut pts = flatten_path(&shape.0);
                if let Some(t) = path_node.attr("transform") {
                    let t = parse_transform_list(t);
                    pts = pts.iter().map(|&(x, y)| t.apply(x, y)).collect();
                }
                if !self.work.charge(pts.len() as u64 * 16) {
                    continue;
                }
                let arc = ArcLength::new(&pts);
                let total_len = arc.total;
                if total_len <= 0.0 {
                    continue;
                }
                let advance = |c: char| -> f32 {
                    let (_, font, id) = svg_glyph_for(c, &run.style.font_family);
                    font.as_scaled(ab_glyph::PxScale::from(run.style.font_size))
                        .h_advance(id)
                        + letter_spacing
                };
                let text_w: f32 = run.text.chars().map(&advance).sum();
                let mut dist = if *is_pct {
                    total_len * offset / 100.0
                } else {
                    *offset
                };
                dist += match run.style.text_anchor.as_str() {
                    "middle" => -text_w / 2.0,
                    "end" => -text_w,
                    _ => 0.0,
                };
                for c in run.text.chars() {
                    let adv = advance(c);
                    if dist + adv >= 0.0 && dist <= total_len && !c.is_whitespace() {
                        if let Some((x, y, angle)) =
                            arc.point_at_fraction(&pts, (dist + adv / 2.0) / total_len)
                        {
                            // Glyph centre on path: back off half advance
                            // along the tangent for the run origin.
                            let rad = angle.to_radians();
                            let mut glyph_style = run.style.clone();
                            glyph_style.text_anchor = "start".to_string();
                            expanded.push(Run {
                                text: c.to_string(),
                                style: glyph_style,
                                x: Some(x - rad.cos() * adv / 2.0),
                                y: Some(y - rad.sin() * adv / 2.0),
                                dx: 0.0,
                                dy: 0.0,
                                rotate: angle,
                                path: None,
                            });
                        }
                    }
                    dist += adv;
                }
            }
            runs = expanded;
            if runs.is_empty() {
                return;
            }
        }
        let measure = |run: &Run| -> f32 {
            let mut w = 0.0f32;
            let mut prev: Option<(usize, ab_glyph::GlyphId)> = None;
            for c in run.text.chars() {
                let (fidx, font, id) = svg_glyph_for(c, &run.style.font_family);
                let scaled =
                    font.as_scaled(ab_glyph::PxScale::from(run.style.font_size));
                if let Some((pfidx, pid)) = prev {
                    if pfidx == fidx {
                        w += scaled.kern(pid, id);
                    }
                }
                w += scaled.h_advance(id) + letter_spacing;
                prev = Some((fidx, id));
            }
            w
        };
        let start_x = node
            .attr("x")
            .and_then(|v| parse_num_list(v).first().copied())
            .unwrap_or(0.0);
        let start_y = node
            .attr("y")
            .and_then(|v| parse_num_list(v).first().copied())
            .unwrap_or(0.0);
        // Measure each run once (this used to re-measure per use of
        // the width: anchor, bbox, stamp, advance).
        let widths: Vec<f32> = runs.iter().map(&measure).collect();
        // text-anchor applies to the whole chunk when no run resets x.
        let total: f32 = widths.iter().sum();
        let mut cursor_x = start_x
            + match style.text_anchor.as_str() {
                "middle" => -total / 2.0,
                "end" => -total,
                _ => 0.0,
            };
        let mut cursor_y = start_y;
        // dominant-baseline approximations.
        let baseline_shift = match node
            .attr("dominant-baseline")
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "middle" | "central" => style.font_size * 0.35,
            "hanging" => style.font_size * 0.8,
            "text-before-edge" | "before-edge" => style.font_size * 0.8,
            "text-after-edge" | "after-edge" => -style.font_size * 0.2,
            _ => 0.0,
        };
        cursor_y += baseline_shift;
        for (run, &run_w) in runs.iter().zip(&widths) {
            if let Some(x) = run.x {
                cursor_x = x
                    + match run.style.text_anchor.as_str() {
                        "middle" => -run_w / 2.0,
                        "end" => -run_w,
                        _ => 0.0,
                    };
            }
            if let Some(y) = run.y {
                cursor_y = y + baseline_shift;
            }
            cursor_x += run.dx;
            cursor_y += run.dy;
            let size = run.style.font_size;
            let scaled = svg_fallback_fonts()[0]
                .font
                .as_scaled(ab_glyph::PxScale::from(size));
            let bbox = (cursor_x, cursor_y - size, run_w, size);
            let fill_paint = self.make_paint(
                &run.style.fill,
                run.style.opacity * run.style.fill_opacity,
                bbox,
                transform,
            );
            let run_start = cursor_x;
            // Glyphs are stamped into an offscreen pixmap at device
            // resolution and composited with the element transform.
            // (The embedded font is CFF-flavoured OTF: ab_glyph gives
            // coverage via `outline_glyph`, but no outline curves.)
            let solid = |paint: &SvgPaint| -> Option<Rgba> {
                match paint {
                    SvgPaint::Color(c) => Some(*c),
                    SvgPaint::Ref(_, fallback) => *fallback,
                    SvgPaint::None => None,
                }
            };
            let fill_color = solid(&run.style.fill).map(|mut c| {
                c.3 *= run.style.opacity * run.style.fill_opacity;
                c
            });
            let stroke_color = solid(&run.style.stroke).map(|mut c| {
                c.3 *= run.style.opacity * run.style.stroke_opacity;
                c
            });
            let text_w = run_w;
            if (fill_color.is_some() || stroke_color.is_some()) && text_w > 0.0 {
                let det = (transform.a * transform.d - transform.b * transform.c).abs();
                let ss = det.sqrt().clamp(0.25, 8.0); // temp px per user unit
                let ascent = scaled.ascent();
                let descent = scaled.descent();
                let tw = ((text_w * ss).ceil() as u32 + 4).max(1);
                let th = (((ascent - descent) * ss).ceil() as u32 + 4).max(1);
                if tw <= 8192 && th <= 2048 && self.work.charge(tw as u64 * th as u64 / 2) {
                    if let Some(mut temp) = tiny_skia::Pixmap::new(tw, th) {
                        let baseline = ascent * ss + 2.0;
                        let mut tx = 2.0f32;
                        let mut prev: Option<(usize, ab_glyph::GlyphId)> = None;
                        // Halo radius for explicit stroke / faux-bold.
                        let halo = if stroke_color.is_some() {
                            ((run.style.stroke_width * ss) / 2.0).ceil() as i32
                        } else if run.style.font_bold {
                            (size * ss * 0.02).ceil() as i32
                        } else {
                            0
                        };
                        let halo_color = stroke_color.or(fill_color);
                        for c in run.text.chars() {
                            let (fidx, font, id) =
                                svg_glyph_for(c, &run.style.font_family);
                            let tscaled =
                                font.as_scaled(ab_glyph::PxScale::from(size * ss));
                            if let Some((pfidx, pid)) = prev {
                                if pfidx == fidx {
                                    tx += tscaled.kern(pid, id);
                                }
                            }
                            let glyph = ab_glyph::Glyph {
                                id,
                                scale: ab_glyph::PxScale::from(size * ss),
                                position: ab_glyph::point(tx, baseline),
                            };
                            if let Some(outlined) = font.outline_glyph(glyph) {
                                let bounds = outlined.px_bounds();
                                let (bx, by) = (bounds.min.x as i32, bounds.min.y as i32);
                                let (tw_i, th_i) = (tw as i32, th as i32);
                                let data = temp.data_mut();
                                let mut stamp = |color: Rgba, ox: i32, oy: i32| {
                                    outlined.draw(|gx, gy, cov| {
                                        if cov <= 0.0 {
                                            return;
                                        }
                                        let px = bx + gx as i32 + ox;
                                        let py = by + gy as i32 + oy;
                                        if px < 0 || py < 0 || px >= tw_i || py >= th_i {
                                            return;
                                        }
                                        let idx = ((py * tw_i + px) * 4) as usize;
                                        let a = cov * color.3;
                                        // Premultiplied src-over.
                                        for (ch, src) in
                                            [color.0, color.1, color.2].iter().enumerate()
                                        {
                                            let dst = data[idx + ch] as f32 / 255.0;
                                            data[idx + ch] =
                                                ((src * a + dst * (1.0 - a)) * 255.0)
                                                    .round()
                                                    .clamp(0.0, 255.0)
                                                    as u8;
                                        }
                                        let dst_a = data[idx + 3] as f32 / 255.0;
                                        data[idx + 3] =
                                            ((a + dst_a * (1.0 - a)) * 255.0)
                                                .round()
                                                .clamp(0.0, 255.0)
                                                as u8;
                                    });
                                };
                                if halo > 0 {
                                    if let Some(color) = halo_color {
                                        for oy in -halo..=halo {
                                            for ox in -halo..=halo {
                                                if ox * ox + oy * oy <= halo * halo
                                                    && (ox != 0 || oy != 0)
                                                {
                                                    stamp(color, ox, oy);
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some(color) = fill_color {
                                    stamp(color, 0, 0);
                                } else if let Some(color) = stroke_color {
                                    stamp(color, 0, 0);
                                }
                            }
                            tx += tscaled.h_advance(id) + letter_spacing * ss;
                            prev = Some((fidx, id));
                        }
                        let t = transform
                            .mul(Affine::translate(run_start, cursor_y))
                            .mul(Affine::rotate(run.rotate))
                            .mul(Affine::translate(-2.0 / ss, -(ascent + 2.0 / ss)))
                            .mul(Affine::scale(1.0 / ss, 1.0 / ss));
                        pixmap.draw_pixmap(
                            0,
                            0,
                            temp.as_ref(),
                            &tiny_skia::PixmapPaint::default(),
                            t.to_skia(),
                            clip,
                        );
                    }
                }
            }
            cursor_x = run_start + text_w;
            // Underline.
            let deco = node
                .attr("text-decoration")
                .unwrap_or("")
                .to_ascii_lowercase();
            if deco.contains("underline") {
                if let Some(paint) = &fill_paint {
                    let mut pb = tiny_skia::PathBuilder::new();
                    let uy = cursor_y + size * 0.12;
                    pb.move_to(run_start, uy);
                    pb.line_to(cursor_x, uy);
                    if let Some(path) = pb.finish() {
                        let stroke = tiny_skia::Stroke {
                            width: (size * 0.06).max(0.5),
                            ..tiny_skia::Stroke::default()
                        };
                        pixmap.stroke_path(&path, paint, &stroke, transform.to_skia(), clip);
                    }
                }
            }
            self.shapes += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// Filter/mask pixel helpers (premultiplied RGBA)
// ---------------------------------------------------------------------------

fn inverse_affine(t: Affine) -> Affine {
    let det = t.a * t.d - t.b * t.c;
    if det.abs() < 1e-12 {
        return Affine::IDENTITY;
    }
    Affine {
        a: t.d / det,
        b: -t.b / det,
        c: -t.c / det,
        d: t.a / det,
        e: (t.c * t.f - t.d * t.e) / det,
        f: (t.b * t.e - t.a * t.f) / det,
    }
}

fn alpha_bbox(pixmap: &tiny_skia::Pixmap) -> Option<(f32, f32, f32, f32)> {
    let (w, h) = (pixmap.width() as i32, pixmap.height() as i32);
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (w, h, -1, -1);
    for y in 0..h {
        for x in 0..w {
            if pixmap.data()[((y * w + x) * 4 + 3) as usize] > 0 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    (max_x >= 0).then_some((
        min_x as f32,
        min_y as f32,
        (max_x - min_x + 1) as f32,
        (max_y - min_y + 1) as f32,
    ))
}

/// Device-space mask region rect, when the mask declares one that
/// differs from the whole canvas.
fn mask_region(
    mask: &SvgNode,
    temp: &tiny_skia::Pixmap,
    transform: Affine,
    pw: u32,
    ph: u32,
) -> Option<(f32, f32, f32, f32)> {
    if mask.attr("maskunits") == Some("userSpaceOnUse") {
        let x = mask.num("x", 0.0);
        let y = mask.num("y", 0.0);
        let w = mask.num("width", 0.0);
        let h = mask.num("height", 0.0);
        if w <= 0.0 || h <= 0.0 {
            return Some((0.0, 0.0, 0.0, 0.0));
        }
        let corners = [
            transform.apply(x, y),
            transform.apply(x + w, y),
            transform.apply(x, y + h),
            transform.apply(x + w, y + h),
        ];
        let min_x = corners.iter().map(|c| c.0).fold(f32::INFINITY, f32::min);
        let min_y = corners.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
        let max_x = corners.iter().map(|c| c.0).fold(f32::NEG_INFINITY, f32::max);
        let max_y = corners.iter().map(|c| c.1).fold(f32::NEG_INFINITY, f32::max);
        Some((min_x, min_y, max_x - min_x, max_y - min_y))
    } else {
        // objectBoundingBox (default -10%,-10%,120%,120%).
        let bbox = alpha_bbox(temp)?;
        let frac = |name: &str, default: f32| -> f32 {
            match mask.attr(name) {
                Some(v) => {
                    let v = v.trim();
                    if let Some(p) = v.strip_suffix('%') {
                        p.trim().parse::<f32>().unwrap_or(default * 100.0) / 100.0
                    } else {
                        v.parse().unwrap_or(default)
                    }
                }
                None => default,
            }
        };
        let _ = (pw, ph);
        Some((
            bbox.0 + frac("x", -0.1) * bbox.2,
            bbox.1 + frac("y", -0.1) * bbox.3,
            frac("width", 1.2) * bbox.2,
            frac("height", 1.2) * bbox.3,
        ))
    }
}

fn clip_filter_region(out: &mut tiny_skia::Pixmap, filter: &SvgNode, transform: Affine) {
    let (pw, ph) = (out.width() as i32, out.height() as i32);
    let region = if filter.attr("filterunits") == Some("userSpaceOnUse") {
        let x = filter.num("x", 0.0);
        let y = filter.num("y", 0.0);
        let w = filter.num("width", 0.0);
        let h = filter.num("height", 0.0);
        if w <= 0.0 || h <= 0.0 {
            None
        } else {
            let corners = [
                transform.apply(x, y),
                transform.apply(x + w, y),
                transform.apply(x, y + h),
                transform.apply(x + w, y + h),
            ];
            let min_x = corners.iter().map(|c| c.0).fold(f32::INFINITY, f32::min);
            let min_y = corners.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
            let max_x = corners.iter().map(|c| c.0).fold(f32::NEG_INFINITY, f32::max);
            let max_y = corners.iter().map(|c| c.1).fold(f32::NEG_INFINITY, f32::max);
            Some((min_x, min_y, max_x - min_x, max_y - min_y))
        }
    } else {
        // Default region is generous (-10%..120% of bbox); only clip
        // when explicitly declared, since blur legitimately spills.
        if filter.attr("x").is_none() && filter.attr("width").is_none() {
            None
        } else {
            alpha_bbox(out).map(|bbox| {
                let frac = |name: &str, default: f32| -> f32 {
                    match filter.attr(name) {
                        Some(v) => {
                            let v = v.trim();
                            if let Some(p) = v.strip_suffix('%') {
                                p.trim().parse::<f32>().unwrap_or(default * 100.0) / 100.0
                            } else {
                                v.parse().unwrap_or(default)
                            }
                        }
                        None => default,
                    }
                };
                (
                    bbox.0 + frac("x", -0.1) * bbox.2,
                    bbox.1 + frac("y", -0.1) * bbox.3,
                    frac("width", 1.2) * bbox.2,
                    frac("height", 1.2) * bbox.3,
                )
            })
        }
    };
    if let Some((rx, ry, rw, rh)) = region {
        for y in 0..ph {
            for x in 0..pw {
                if (x as f32) < rx || (x as f32) >= rx + rw || (y as f32) < ry || (y as f32) >= ry + rh {
                    let idx = ((y * pw + x) * 4) as usize;
                    out.data_mut()[idx..idx + 4].fill(0);
                }
            }
        }
    }
}

fn clip_subregion(out: &mut tiny_skia::Pixmap, prim: &SvgNode) {
    // Primitive subregion percentages (of canvas) when declared.
    let pct = |name: &str| -> Option<f32> {
        prim.attr(name).and_then(|v| {
            let v = v.trim();
            v.strip_suffix('%').and_then(|p| p.trim().parse::<f32>().ok()).map(|p| p / 100.0)
        })
    };
    let (Some(x), Some(y), Some(w), Some(h)) = (pct("x"), pct("y"), pct("width"), pct("height")) else {
        return;
    };
    let (pw, ph) = (out.width() as f32, out.height() as f32);
    let (rx, ry, rw, rh) = (x * pw, y * ph, w * pw, h * ph);
    for yy in 0..out.height() as i32 {
        for xx in 0..out.width() as i32 {
            if (xx as f32) < rx || (xx as f32) >= rx + rw || (yy as f32) < ry || (yy as f32) >= ry + rh {
                let idx = ((yy * out.width() as i32 + xx) * 4) as usize;
                out.data_mut()[idx..idx + 4].fill(0);
            }
        }
    }
}

fn fill_pixmap(out: &mut tiny_skia::Pixmap, color: Rgba, opacity: f32) {
    let a = (color.3 * opacity).clamp(0.0, 1.0);
    let px = [
        (color.0 * a * 255.0) as u8,
        (color.1 * a * 255.0) as u8,
        (color.2 * a * 255.0) as u8,
        (a * 255.0) as u8,
    ];
    for chunk in out.data_mut().chunks_exact_mut(4) {
        chunk.copy_from_slice(&px);
    }
}

/// Separable box blur (3 passes ≈ Gaussian), premultiplied.
fn box_blur(input: &tiny_skia::Pixmap, sigma_x: f32, sigma_y: f32) -> tiny_skia::Pixmap {
    let mut cur = input.clone();
    for _ in 0..3 {
        cur = box_blur_axis(&cur, (sigma_x.round() as i32).max(0), true);
        cur = box_blur_axis(&cur, (sigma_y.round() as i32).max(0), false);
    }
    cur
}

fn box_blur_axis(input: &tiny_skia::Pixmap, radius: i32, horizontal: bool) -> tiny_skia::Pixmap {
    if radius <= 0 {
        return input.clone();
    }
    // Sliding-window sum: O(pixels) for any radius. The naive
    // O(pixels * (2r+1)) form took seconds at r=256 on a 512x512
    // canvas while charging only 1x pixels of work budget.
    let (w, h) = (input.width() as i32, input.height() as i32);
    let radius = radius.min(w.max(h)).max(1);
    let mut out = tiny_skia::Pixmap::new(input.width(), input.height())
        .unwrap_or_else(|| input.clone());
    let src = input.data();
    let dst = out.data_mut();
    let window = (2 * radius + 1) as u32;
    let (lines, len) = if horizontal { (h, w) } else { (w, h) };
    let idx = |line: i32, pos: i32| -> usize {
        if horizontal {
            ((line * w + pos) * 4) as usize
        } else {
            ((pos * w + line) * 4) as usize
        }
    };
    for line in 0..lines {
        // Initial window for pos 0: k in -r..=r over clamped indices
        // = (r+1) copies of a[0] + a[1..=min(r, len-1)] (+ tail
        // copies of a[len-1] when r >= len).
        let mut sum = [0u32; 4];
        let first = idx(line, 0);
        for ch in 0..4 {
            sum[ch] += src[first + ch] as u32 * (radius as u32 + 1);
        }
        for k in 1..=radius {
            let i = idx(line, k.min(len - 1));
            for ch in 0..4 {
                sum[ch] += src[i + ch] as u32;
            }
        }
        for pos in 0..len {
            let i = idx(line, pos);
            for ch in 0..4 {
                dst[i + ch] = (sum[ch] / window) as u8;
            }
            // Slide: drop clamp(pos - r), add clamp(pos + 1 + r).
            let drop_i = idx(line, (pos - radius).clamp(0, len - 1));
            let add_i = idx(line, (pos + 1 + radius).clamp(0, len - 1));
            for ch in 0..4 {
                sum[ch] = sum[ch] - src[drop_i + ch] as u32 + src[add_i + ch] as u32;
            }
        }
    }
    out
}

fn offset_pixmap(input: &tiny_skia::Pixmap, dx: i32, dy: i32) -> tiny_skia::Pixmap {
    let mut out = tiny_skia::Pixmap::new(input.width(), input.height())
        .unwrap_or_else(|| input.clone());
    out.draw_pixmap(
        dx, dy, input.as_ref(),
        &tiny_skia::PixmapPaint::default(),
        tiny_skia::Transform::identity(),
        None,
    );
    out
}

fn unpremultiply(px: &[u8]) -> [f32; 4] {
    let a = px[3] as f32 / 255.0;
    if a <= 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    [
        (px[0] as f32 / 255.0 / a).min(1.0),
        (px[1] as f32 / 255.0 / a).min(1.0),
        (px[2] as f32 / 255.0 / a).min(1.0),
        a,
    ]
}

fn premultiply(c: [f32; 4]) -> [u8; 4] {
    let a = c[3].clamp(0.0, 1.0);
    [
        (c[0].clamp(0.0, 1.0) * a * 255.0).round() as u8,
        (c[1].clamp(0.0, 1.0) * a * 255.0).round() as u8,
        (c[2].clamp(0.0, 1.0) * a * 255.0).round() as u8,
        (a * 255.0).round() as u8,
    ]
}

fn color_matrix(input: &tiny_skia::Pixmap, prim: &SvgNode) -> tiny_skia::Pixmap {
    let kind = prim.attr("type").unwrap_or("matrix");
    let values = parse_num_list(prim.attr("values").unwrap_or(""));
    let m: [f32; 20] = match kind {
        "saturate" => {
            let s = values.first().copied().unwrap_or(1.0);
            [
                0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s, 0.0, 0.0,
                0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s, 0.0, 0.0,
                0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s, 0.0, 0.0,
                0.0, 0.0, 0.0, 1.0, 0.0,
            ]
        }
        "huerotate" => {
            let deg = values.first().copied().unwrap_or(0.0).to_radians();
            let (sin, cos) = deg.sin_cos();
            [
                0.213 + cos * 0.787 - sin * 0.213, 0.715 - cos * 0.715 - sin * 0.715, 0.072 - cos * 0.072 + sin * 0.928, 0.0, 0.0,
                0.213 - cos * 0.213 + sin * 0.143, 0.715 + cos * 0.285 + sin * 0.140, 0.072 - cos * 0.072 - sin * 0.283, 0.0, 0.0,
                0.213 - cos * 0.213 - sin * 0.787, 0.715 - cos * 0.715 + sin * 0.715, 0.072 + cos * 0.928 + sin * 0.072, 0.0, 0.0,
                0.0, 0.0, 0.0, 1.0, 0.0,
            ]
        }
        "luminancetoalpha" => [
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.2126, 0.7152, 0.0722, 0.0, 0.0,
        ],
        _ => {
            let mut m = [0.0f32; 20];
            for (i, v) in values.iter().take(20).enumerate() {
                m[i] = *v;
            }
            if values.len() < 20 {
                return input.clone();
            }
            m
        }
    };
    let mut out = input.clone();
    for px in out.data_mut().chunks_exact_mut(4) {
        let c = unpremultiply(px);
        let mut r = [0.0f32; 4];
        for row in 0..4 {
            r[row] = m[row * 5] * c[0] + m[row * 5 + 1] * c[1] + m[row * 5 + 2] * c[2]
                + m[row * 5 + 3] * c[3] + m[row * 5 + 4];
        }
        px.copy_from_slice(&premultiply(r));
    }
    out
}

fn composite_pixmaps(a: &tiny_skia::Pixmap, b: &tiny_skia::Pixmap, prim: &SvgNode) -> tiny_skia::Pixmap {
    let op = prim.attr("operator").unwrap_or("over");
    if op == "over" {
        let mut out = b.clone();
        out.draw_pixmap(0, 0, a.as_ref(), &tiny_skia::PixmapPaint::default(), tiny_skia::Transform::identity(), None);
        return out;
    }
    let mut out = a.clone();
    let (k1, k2, k3, k4) = (
        prim.num("k1", 0.0), prim.num("k2", 0.0), prim.num("k3", 0.0), prim.num("k4", 0.0),
    );
    for (px, pb) in out.data_mut().chunks_exact_mut(4).zip(b.data().chunks_exact(4)) {
        let ca = unpremultiply(px);
        let cb = unpremultiply(pb);
        let (aa, ab) = (ca[3], cb[3]);
        let mut r = [0.0f32; 4];
        for ch in 0..4 {
            r[ch] = match op {
                "in" => ca[ch] * ab,
                "out" => ca[ch] * (1.0 - ab),
                "atop" => ca[ch] * ab + cb[ch] * (1.0 - aa),
                "xor" => ca[ch] * (1.0 - ab) + cb[ch] * (1.0 - aa),
                "arithmetic" => k1 * ca[ch] * cb[ch] + k2 * ca[ch] + k3 * cb[ch] + k4,
                _ => ca[ch],
            };
        }
        if op != "arithmetic" {
            r[3] = match op {
                "in" => aa * ab,
                "out" => aa * (1.0 - ab),
                "atop" => ab,
                "xor" => aa + ab - 2.0 * aa * ab,
                _ => aa,
            };
            // r[ch] above already alpha-scaled for colour channels
            // in in/out/xor; atop needs unpremultiply fix:
            if op == "atop" && r[3] > 0.0 {
                // values are premultiplied sums; convert back
                for ch in 0..3 {
                    r[ch] = (r[ch] / r[3]).min(1.0);
                }
            }
        }
        px.copy_from_slice(&premultiply(r));
    }
    out
}

fn component_transfer(input: &tiny_skia::Pixmap, prim: &SvgNode) -> tiny_skia::Pixmap {
    let funcs: [Option<&SvgNode>; 4] = [
        prim.children.iter().find(|c| c.name == "fefuncr"),
        prim.children.iter().find(|c| c.name == "fefuncg"),
        prim.children.iter().find(|c| c.name == "fefuncb"),
        prim.children.iter().find(|c| c.name == "fefunca"),
    ];
    let apply = |node: Option<&SvgNode>, v: f32| -> f32 {
        let Some(node) = node else { return v };
        match node.attr("type").unwrap_or("identity") {
            "table" => {
                let table = parse_num_list(node.attr("tablevalues").unwrap_or(""));
                if table.len() < 2 {
                    return v;
                }
                let scaled = v.clamp(0.0, 1.0) * (table.len() - 1) as f32;
                let i = (scaled.floor() as usize).min(table.len() - 2);
                table[i] + (table[i + 1] - table[i]) * (scaled - i as f32)
            }
            "discrete" => {
                let table = parse_num_list(node.attr("tablevalues").unwrap_or(""));
                if table.is_empty() {
                    return v;
                }
                let i = ((v.clamp(0.0, 1.0) * table.len() as f32) as usize).min(table.len() - 1);
                table[i]
            }
            "linear" => node.num("slope", 1.0) * v + node.num("intercept", 0.0),
            "gamma" => {
                node.num("amplitude", 1.0) * v.max(0.0).powf(node.num("exponent", 1.0))
                    + node.num("offset", 0.0)
            }
            _ => v,
        }
    };
    let mut out = input.clone();
    for px in out.data_mut().chunks_exact_mut(4) {
        let c = unpremultiply(px);
        let r = [
            apply(funcs[0], c[0]),
            apply(funcs[1], c[1]),
            apply(funcs[2], c[2]),
            apply(funcs[3], c[3]),
        ];
        px.copy_from_slice(&premultiply(r));
    }
    out
}

fn morphology(input: &tiny_skia::Pixmap, rx: i32, ry: i32, dilate: bool) -> tiny_skia::Pixmap {
    if rx <= 0 && ry <= 0 {
        return input.clone();
    }
    // Rectangular structuring element is separable: horizontal
    // then vertical sliding min/max (deque per channel), O(pixels)
    // for any radius. The naive O(pixels * (2rx+1)(2ry+1)) form
    // took ~9 s at r=64 on 512x512. Edge clamping does not change
    // an extremum, so windows are plain index intervals.
    let (w, h) = (input.width() as i32, input.height() as i32);
    let rx = rx.clamp(0, w.max(1));
    let ry = ry.clamp(0, h.max(1));
    let mut cur = input.clone();
    if rx > 0 {
        cur = morphology_axis(&cur, rx, true, dilate);
    }
    if ry > 0 {
        cur = morphology_axis(&cur, ry, false, dilate);
    }
    cur
}

fn morphology_axis(
    input: &tiny_skia::Pixmap,
    radius: i32,
    horizontal: bool,
    dilate: bool,
) -> tiny_skia::Pixmap {
    use std::collections::VecDeque;
    let (w, h) = (input.width() as i32, input.height() as i32);
    let mut out = tiny_skia::Pixmap::new(input.width(), input.height())
        .unwrap_or_else(|| input.clone());
    let src = input.data();
    let dst = out.data_mut();
    let (lines, len) = if horizontal { (h, w) } else { (w, h) };
    let idx = |line: i32, pos: i32| -> usize {
        if horizontal {
            ((line * w + pos) * 4) as usize
        } else {
            ((pos * w + line) * 4) as usize
        }
    };
    for line in 0..lines {
        // One monotonic deque of positions per channel.
        let mut deques: [VecDeque<i32>; 4] = Default::default();
        let mut added = -1i32; // rightmost position pushed so far
        for pos in 0..len {
            let hi = (pos + radius).min(len - 1);
            while added < hi {
                added += 1;
                let i = idx(line, added);
                for ch in 0..4 {
                    let v = src[i + ch];
                    while let Some(&back) = deques[ch].back() {
                        let bv = src[idx(line, back) + ch];
                        if (dilate && bv <= v) || (!dilate && bv >= v) {
                            deques[ch].pop_back();
                        } else {
                            break;
                        }
                    }
                    deques[ch].push_back(added);
                }
            }
            let lo = pos - radius;
            let i = idx(line, pos);
            for ch in 0..4 {
                while deques[ch].front().is_some_and(|&f| f < lo) {
                    deques[ch].pop_front();
                }
                let best = deques[ch].front().copied().unwrap_or(pos);
                dst[i + ch] = src[idx(line, best) + ch];
            }
        }
    }
    out
}

fn turbulence(
    prim: &SvgNode,
    pw: u32,
    ph: u32,
    scale: f32,
    input: &tiny_skia::Pixmap,
) -> tiny_skia::Pixmap {
    // Allocation failure (huge filter region under memory
    // pressure) degrades to the unfiltered input instead of
    // panicking the render thread (v15; same fallback as the
    // feImage arm above).
    let Some(mut out) = tiny_skia::Pixmap::new(pw, ph) else {
        return input.clone();
    };
    let freq = parse_num_list(prim.attr("basefrequency").unwrap_or("0"));
    let fx = freq.first().copied().unwrap_or(0.0) * scale;
    let fy = freq.get(1).copied().unwrap_or(freq.first().copied().unwrap_or(0.0)) * scale;
    let octaves = prim.num("numoctaves", 1.0).clamp(1.0, 8.0) as u32;
    let seed = prim.num("seed", 0.0) as i64;
    let fractal = prim.attr("type") != Some("turbulence");
    // Deterministic value noise per channel.
    let hash = |ix: i64, iy: i64, ch: i64| -> f32 {
        let mut h = (ix.wrapping_mul(374761393))
            .wrapping_add(iy.wrapping_mul(668265263))
            .wrapping_add(ch.wrapping_mul(2246822519))
            .wrapping_add(seed.wrapping_mul(3266489917));
        h = (h ^ (h >> 13)).wrapping_mul(1274126177);
        ((h ^ (h >> 16)) & 0xFFFF) as f32 / 65535.0
    };
    let noise = |x: f32, y: f32, ch: i64| -> f32 {
        let mut amp = 1.0f32;
        let mut total = 0.0f32;
        let mut norm = 0.0f32;
        let (mut fx, mut fy) = (fx, fy);
        for _ in 0..octaves {
            let (gx, gy) = (x * fx, y * fy);
            let (ix, iy) = (gx.floor() as i64, gy.floor() as i64);
            let (tx, ty) = (gx - ix as f32, gy - iy as f32);
            let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
            let (sx, sy) = (smooth(tx), smooth(ty));
            let v = hash(ix, iy, ch) * (1.0 - sx) * (1.0 - sy)
                + hash(ix + 1, iy, ch) * sx * (1.0 - sy)
                + hash(ix, iy + 1, ch) * (1.0 - sx) * sy
                + hash(ix + 1, iy + 1, ch) * sx * sy;
            total += amp * if fractal { v } else { (v * 2.0 - 1.0).abs() };
            norm += amp;
            amp *= 0.5;
            fx *= 2.0;
            fy *= 2.0;
        }
        (total / norm.max(1e-6)).clamp(0.0, 1.0)
    };
    for y in 0..ph {
        for x in 0..pw {
            let idx = ((y * pw + x) * 4) as usize;
            let r = noise(x as f32, y as f32, 0);
            let g = noise(x as f32, y as f32, 1);
            let b = noise(x as f32, y as f32, 2);
            let a = noise(x as f32, y as f32, 3);
            out.data_mut()[idx..idx + 4].copy_from_slice(&premultiply([r, g, b, a]));
        }
    }
    out
}

fn displacement(
    input: &tiny_skia::Pixmap,
    map: &tiny_skia::Pixmap,
    scale: f32,
    prim: &SvgNode,
) -> tiny_skia::Pixmap {
    let channel = |name: &str| -> usize {
        match prim.attr(name).unwrap_or("A") {
            "R" => 0,
            "G" => 1,
            "B" => 2,
            _ => 3,
        }
    };
    let (xc, yc) = (channel("xchannelselector"), channel("ychannelselector"));
    let (w, h) = (input.width() as i32, input.height() as i32);
    let mut out = tiny_skia::Pixmap::new(input.width(), input.height())
        .unwrap_or_else(|| input.clone());
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let dx = scale * (map.data()[idx + xc] as f32 / 255.0 - 0.5);
            let dy = scale * (map.data()[idx + yc] as f32 / 255.0 - 0.5);
            let sx = (x as f32 + dx).round() as i32;
            let sy = (y as f32 + dy).round() as i32;
            if sx >= 0 && sx < w && sy >= 0 && sy < h {
                let sidx = ((sy * w + sx) * 4) as usize;
                let px: [u8; 4] = input.data()[sidx..sidx + 4].try_into().unwrap();
                out.data_mut()[idx..idx + 4].copy_from_slice(&px);
            }
        }
    }
    out
}

fn tile_pixmap(input: &tiny_skia::Pixmap) -> tiny_skia::Pixmap {
    let Some(bbox) = alpha_bbox(input) else {
        return input.clone();
    };
    let (tw, th) = (bbox.2.max(1.0) as i32, bbox.3.max(1.0) as i32);
    let (w, h) = (input.width() as i32, input.height() as i32);
    let mut out = tiny_skia::Pixmap::new(input.width(), input.height())
        .unwrap_or_else(|| input.clone());
    for y in 0..h {
        for x in 0..w {
            let sx = bbox.0 as i32 + x.rem_euclid(tw);
            let sy = bbox.1 as i32 + y.rem_euclid(th);
            let sidx = ((sy * w + sx) * 4) as usize;
            let idx = ((y * w + x) * 4) as usize;
            let px: [u8; 4] = input.data()[sidx..sidx + 4].try_into().unwrap();
            out.data_mut()[idx..idx + 4].copy_from_slice(&px);
        }
    }
    out
}

/// feDiffuseLighting / feSpecularLighting approximation: alpha as
/// height field, distant/point light direction, lighting colour.
fn lighting(input: &tiny_skia::Pixmap, prim: &SvgNode, _scale: f32) -> tiny_skia::Pixmap {
    let specular = prim.name == "fespecularlighting";
    let surface_scale = prim.num("surfacescale", 1.0);
    let constant = if specular {
        prim.num("specularconstant", 1.0)
    } else {
        prim.num("diffuseconstant", 1.0)
    };
    let exponent = prim.num("specularexponent", 1.0);
    let color = prim
        .attr("lighting-color")
        .and_then(parse_css_color)
        .unwrap_or((1.0, 1.0, 1.0, 1.0));
    // Light direction.
    let (lx, ly, lz) = if let Some(light) = prim.children.iter().find(|c| c.name == "fedistantlight") {
        let az = light.num("azimuth", 0.0).to_radians();
        let el = light.num("elevation", 0.0).to_radians();
        (el.cos() * az.cos(), el.cos() * az.sin(), el.sin())
    } else {
        (0.0, 0.0, 1.0)
    };
    let (w, h) = (input.width() as i32, input.height() as i32);
    let alpha_at = |x: i32, y: i32| -> f32 {
        let (x, y) = (x.clamp(0, w - 1), y.clamp(0, h - 1));
        input.data()[((y * w + x) * 4 + 3) as usize] as f32 / 255.0
    };
    let mut out = tiny_skia::Pixmap::new(input.width(), input.height())
        .unwrap_or_else(|| input.clone());
    for y in 0..h {
        for x in 0..w {
            let dzdx = surface_scale * (alpha_at(x + 1, y) - alpha_at(x - 1, y));
            let dzdy = surface_scale * (alpha_at(x, y + 1) - alpha_at(x, y - 1));
            let inv = 1.0 / (dzdx * dzdx + dzdy * dzdy + 1.0).sqrt();
            let (nx, ny, nz) = (-dzdx * inv, -dzdy * inv, inv);
            let dot = (nx * lx + ny * ly + nz * lz).max(0.0);
            let intensity = if specular {
                // Half-vector with view direction (0,0,1).
                let (hx, hy, hz) = (lx, ly, lz + 1.0);
                let hl = (hx * hx + hy * hy + hz * hz).sqrt().max(1e-6);
                let d = ((nx * hx + ny * hy + nz * hz) / hl).max(0.0);
                constant * d.powf(exponent)
            } else {
                constant * dot
            };
            let a = alpha_at(x, y);
            let idx = ((y * w + x) * 4) as usize;
            out.data_mut()[idx..idx + 4].copy_from_slice(&premultiply([
                color.0 * intensity,
                color.1 * intensity,
                color.2 * intensity,
                a,
            ]));
        }
    }
    out
}

fn collapse_ws(s: &str) -> String {
    // Collapse whitespace runs to one space. Pretty-printed XML puts
    // newlines/indentation around text — that trims away; a plain
    // space at a run boundary (`Hello <tspan>world</tspan>`) is real
    // content and is kept.
    let mut out = String::with_capacity(s.len());
    let mut last_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(c);
            last_space = false;
        }
    }
    if s.contains('\n') {
        out.trim().to_string()
    } else {
        out
    }
}

/// Build the tiny-skia path for a shape element, plus its vertices
/// (for markers). `None` for degenerate geometry.
fn shape_path(node: &SvgNode) -> Option<(tiny_skia::Path, Vec<(f32, f32)>)> {
    let mut pb = tiny_skia::PathBuilder::new();
    let mut vertices: Vec<(f32, f32)> = Vec::new();
    match node.name.as_str() {
        "rect" => {
            let (x, y) = (node.num("x", 0.0), node.num("y", 0.0));
            let (w, h) = (node.num("width", 0.0), node.num("height", 0.0));
            if w <= 0.0 || h <= 0.0 {
                return None;
            }
            let mut rx = node.attr("rx").and_then(parse_svg_len);
            let mut ry = node.attr("ry").and_then(parse_svg_len);
            if rx.is_none() && ry.is_some() {
                rx = ry;
            }
            if ry.is_none() && rx.is_some() {
                ry = rx;
            }
            let rx = rx.unwrap_or(0.0).clamp(0.0, w / 2.0);
            let ry = ry.unwrap_or(0.0).clamp(0.0, h / 2.0);
            if rx <= 0.0 || ry <= 0.0 {
                pb.move_to(x, y);
                pb.line_to(x + w, y);
                pb.line_to(x + w, y + h);
                pb.line_to(x, y + h);
                pb.close();
            } else {
                // Rounded corners via cubic approximation.
                let k = 0.552_284_8;
                pb.move_to(x + rx, y);
                pb.line_to(x + w - rx, y);
                pb.cubic_to(x + w - rx + rx * k, y, x + w, y + ry - ry * k, x + w, y + ry);
                pb.line_to(x + w, y + h - ry);
                pb.cubic_to(
                    x + w,
                    y + h - ry + ry * k,
                    x + w - rx + rx * k,
                    y + h,
                    x + w - rx,
                    y + h,
                );
                pb.line_to(x + rx, y + h);
                pb.cubic_to(x + rx - rx * k, y + h, x, y + h - ry + ry * k, x, y + h - ry);
                pb.line_to(x, y + ry);
                pb.cubic_to(x, y + ry - ry * k, x + rx - rx * k, y, x + rx, y);
                pb.close();
            }
            vertices = vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
        }
        "circle" => {
            let (cx, cy, r) = (node.num("cx", 0.0), node.num("cy", 0.0), node.num("r", 0.0));
            if r <= 0.0 {
                return None;
            }
            ellipse_path(&mut pb, cx, cy, r, r);
            vertices = vec![(cx + r, cy)];
        }
        "ellipse" => {
            let (cx, cy) = (node.num("cx", 0.0), node.num("cy", 0.0));
            let (rx, ry) = (node.num("rx", 0.0), node.num("ry", 0.0));
            if rx <= 0.0 || ry <= 0.0 {
                return None;
            }
            ellipse_path(&mut pb, cx, cy, rx, ry);
            vertices = vec![(cx + rx, cy)];
        }
        "line" => {
            let (x1, y1) = (node.num("x1", 0.0), node.num("y1", 0.0));
            let (x2, y2) = (node.num("x2", 0.0), node.num("y2", 0.0));
            pb.move_to(x1, y1);
            pb.line_to(x2, y2);
            vertices = vec![(x1, y1), (x2, y2)];
        }
        "polyline" | "polygon" => {
            let nums = parse_num_list(node.attr("points").unwrap_or(""));
            if nums.len() < 4 {
                return None;
            }
            for pair in nums.chunks_exact(2) {
                vertices.push((pair[0], pair[1]));
            }
            pb.move_to(vertices[0].0, vertices[0].1);
            for v in &vertices[1..] {
                pb.line_to(v.0, v.1);
            }
            if node.name == "polygon" {
                pb.close();
            }
        }
        "path" => {
            let d = node.attr("d")?;
            vertices = parse_path_data(d, &mut pb);
            if vertices.is_empty() {
                return None;
            }
        }
        _ => return None,
    }
    pb.finish().map(|p| (p, vertices))
}

fn ellipse_path(pb: &mut tiny_skia::PathBuilder, cx: f32, cy: f32, rx: f32, ry: f32) {
    let k = 0.552_284_8;
    pb.move_to(cx + rx, cy);
    pb.cubic_to(cx + rx, cy + ry * k, cx + rx * k, cy + ry, cx, cy + ry);
    pb.cubic_to(cx - rx * k, cy + ry, cx - rx, cy + ry * k, cx - rx, cy);
    pb.cubic_to(cx - rx, cy - ry * k, cx - rx * k, cy - ry, cx, cy - ry);
    pb.cubic_to(cx + rx * k, cy - ry, cx + rx, cy - ry * k, cx + rx, cy);
    pb.close();
}

/// Parse SVG path data (all commands, absolute + relative, implicit
/// repeats, smooth-curve reflection, elliptical arcs). Returns the
/// vertices visited (segment endpoints, for markers).
fn parse_path_data(d: &str, pb: &mut tiny_skia::PathBuilder) -> Vec<(f32, f32)> {
    let mut sc = NumScanner::new(d);
    let mut vertices = Vec::new();
    let mut cmd = b'M';
    let mut cur = (0.0f32, 0.0f32);
    let mut start = (0.0f32, 0.0f32);
    let mut prev_cubic_ctrl: Option<(f32, f32)> = None;
    let mut prev_quad_ctrl: Option<(f32, f32)> = None;
    let mut segments = 0usize;
    loop {
        segments += 1;
        if segments > 200_000 {
            break;
        }
        match sc.peek() {
            None => break,
            Some(c) if c.is_ascii_alphabetic() => {
                cmd = c;
                sc.pos += 1;
                if cmd == b'Z' || cmd == b'z' {
                    pb.close();
                    cur = start;
                    prev_cubic_ctrl = None;
                    prev_quad_ctrl = None;
                    continue;
                }
            }
            Some(_) => {
                // Implicit repeat: M/m become L/l after the first pair.
                if cmd == b'M' {
                    cmd = b'L';
                } else if cmd == b'm' {
                    cmd = b'l';
                }
            }
        }
        let rel = cmd.is_ascii_lowercase();
        let base = if rel { cur } else { (0.0, 0.0) };
        let pt = |sc: &mut NumScanner| -> Option<(f32, f32)> {
            let x = sc.next_num()?;
            let y = sc.next_num()?;
            Some((base.0 + x, base.1 + y))
        };
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let Some(p) = pt(&mut sc) else { break };
                pb.move_to(p.0, p.1);
                cur = p;
                start = p;
                vertices.push(p);
                prev_cubic_ctrl = None;
                prev_quad_ctrl = None;
            }
            b'L' => {
                let Some(p) = pt(&mut sc) else { break };
                pb.line_to(p.0, p.1);
                cur = p;
                vertices.push(p);
                prev_cubic_ctrl = None;
                prev_quad_ctrl = None;
            }
            b'H' => {
                let Some(x) = sc.next_num() else { break };
                cur.0 = base.0 + x;
                pb.line_to(cur.0, cur.1);
                vertices.push(cur);
                prev_cubic_ctrl = None;
                prev_quad_ctrl = None;
            }
            b'V' => {
                let Some(y) = sc.next_num() else { break };
                cur.1 = base.1 + y;
                pb.line_to(cur.0, cur.1);
                vertices.push(cur);
                prev_cubic_ctrl = None;
                prev_quad_ctrl = None;
            }
            b'C' => {
                let (Some(c1), Some(c2), Some(p)) = (pt(&mut sc), pt(&mut sc), pt(&mut sc))
                else {
                    break;
                };
                pb.cubic_to(c1.0, c1.1, c2.0, c2.1, p.0, p.1);
                prev_cubic_ctrl = Some(c2);
                prev_quad_ctrl = None;
                cur = p;
                vertices.push(p);
            }
            b'S' => {
                let (Some(c2), Some(p)) = (pt(&mut sc), pt(&mut sc)) else {
                    break;
                };
                let c1 = prev_cubic_ctrl
                    .map(|pc| (2.0 * cur.0 - pc.0, 2.0 * cur.1 - pc.1))
                    .unwrap_or(cur);
                pb.cubic_to(c1.0, c1.1, c2.0, c2.1, p.0, p.1);
                prev_cubic_ctrl = Some(c2);
                prev_quad_ctrl = None;
                cur = p;
                vertices.push(p);
            }
            b'Q' => {
                let (Some(c), Some(p)) = (pt(&mut sc), pt(&mut sc)) else {
                    break;
                };
                pb.quad_to(c.0, c.1, p.0, p.1);
                prev_quad_ctrl = Some(c);
                prev_cubic_ctrl = None;
                cur = p;
                vertices.push(p);
            }
            b'T' => {
                let Some(p) = pt(&mut sc) else { break };
                let c = prev_quad_ctrl
                    .map(|pc| (2.0 * cur.0 - pc.0, 2.0 * cur.1 - pc.1))
                    .unwrap_or(cur);
                pb.quad_to(c.0, c.1, p.0, p.1);
                prev_quad_ctrl = Some(c);
                prev_cubic_ctrl = None;
                cur = p;
                vertices.push(p);
            }
            b'A' => {
                let (Some(rx), Some(ry), Some(rot)) =
                    (sc.next_num(), sc.next_num(), sc.next_num())
                else {
                    break;
                };
                let (Some(large), Some(sweep)) = (sc.next_flag(), sc.next_flag()) else {
                    break;
                };
                let Some(p) = pt(&mut sc) else { break };
                arc_to_cubics(pb, cur, rx.abs(), ry.abs(), rot, large, sweep, p);
                prev_cubic_ctrl = None;
                prev_quad_ctrl = None;
                cur = p;
                vertices.push(p);
            }
            _ => break,
        }
    }
    vertices
}

/// Elliptical arc (endpoint parametrisation) as cubic segments,
/// following the SVG implementation notes.
fn arc_to_cubics(
    pb: &mut tiny_skia::PathBuilder,
    from: (f32, f32),
    mut rx: f32,
    mut ry: f32,
    x_axis_rotation: f32,
    large_arc: bool,
    sweep: bool,
    to: (f32, f32),
) {
    if rx == 0.0 || ry == 0.0 || from == to {
        pb.line_to(to.0, to.1);
        return;
    }
    let phi = x_axis_rotation.to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();
    let dx = (from.0 - to.0) / 2.0;
    let dy = (from.1 - to.1) / 2.0;
    let x1p = cos_phi * dx + sin_phi * dy;
    let y1p = -sin_phi * dx + cos_phi * dy;
    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let num = (rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p).max(0.0);
    let den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
    let mut co = if den == 0.0 { 0.0 } else { (num / den).sqrt() };
    if large_arc == sweep {
        co = -co;
    }
    let cxp = co * rx * y1p / ry;
    let cyp = -co * ry * x1p / rx;
    let cx = cos_phi * cxp - sin_phi * cyp + (from.0 + to.0) / 2.0;
    let cy = sin_phi * cxp + cos_phi * cyp + (from.1 + to.1) / 2.0;
    let angle = |ux: f32, uy: f32, vx: f32, vy: f32| -> f32 {
        let dot = ux * vx + uy * vy;
        let len = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).sqrt();
        let mut a = (dot / len.max(1e-12)).clamp(-1.0, 1.0).acos();
        if ux * vy - uy * vx < 0.0 {
            a = -a;
        }
        a
    };
    let theta1 = angle(1.0, 0.0, (x1p - cxp) / rx, (y1p - cyp) / ry);
    let mut d_theta = angle(
        (x1p - cxp) / rx,
        (y1p - cyp) / ry,
        (-x1p - cxp) / rx,
        (-y1p - cyp) / ry,
    );
    if !sweep && d_theta > 0.0 {
        d_theta -= 2.0 * std::f32::consts::PI;
    } else if sweep && d_theta < 0.0 {
        d_theta += 2.0 * std::f32::consts::PI;
    }
    let segments = ((d_theta.abs() / (std::f32::consts::PI / 2.0)).ceil() as usize).max(1);
    let delta = d_theta / segments as f32;
    let kappa = 4.0 / 3.0 * (delta / 4.0).tan();
    let point = |theta: f32| -> (f32, f32) {
        let (s, c) = theta.sin_cos();
        (
            cx + rx * c * cos_phi - ry * s * sin_phi,
            cy + rx * c * sin_phi + ry * s * cos_phi,
        )
    };
    let deriv = |theta: f32| -> (f32, f32) {
        let (s, c) = theta.sin_cos();
        (
            -rx * s * cos_phi - ry * c * sin_phi,
            -rx * s * sin_phi + ry * c * cos_phi,
        )
    };
    let mut theta = theta1;
    for _ in 0..segments {
        let p0 = point(theta);
        let d0 = deriv(theta);
        theta += delta;
        let p3 = point(theta);
        let d3 = deriv(theta);
        pb.cubic_to(
            p0.0 + kappa * d0.0,
            p0.1 + kappa * d0.1,
            p3.0 - kappa * d3.0,
            p3.1 - kappa * d3.1,
            p3.0,
            p3.1,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::net::TcpListener;

    /// A 1x1 red PNG (68 bytes), the standard minimal test image.
    const RED_1X1_PNG_B64: &str =
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    fn red_png_bytes() -> Vec<u8> {
        BASE64.decode(RED_1X1_PNG_B64).unwrap()
    }

    #[test]
    fn decode_data_url_valid_png() {
        let url = format!("data:image/png;base64,{RED_1X1_PNG_B64}");
        let bytes = decode_data_url(&url).expect("valid data URL decodes");
        assert_eq!(bytes, red_png_bytes());
        let img = decode_image_bytes(&bytes).expect("PNG decodes");
        assert_eq!((img.width(), img.height()), (1, 1));
    }

    #[test]
    fn decode_data_url_rejects_non_image_and_non_base64() {
        assert!(decode_data_url("data:text/plain;base64,aGVsbG8=").is_none());
        // Percent-encoded payloads are accepted now (see below), but
        // undecodable bytes still fail at the image decoder.
        assert!(decode_data_url("data:image/png,not-base64").is_some());
        assert!(decode_data_url("data:image/png;base64,!!!not-base64!!!").is_none());
        assert!(decode_data_url("data:image/png;base64,").is_none());
        assert!(decode_data_url("https://example.com/x.png").is_none());
        // No media type at all is fine as long as it is base64.
        let url = format!("data:;base64,{RED_1X1_PNG_B64}");
        assert!(decode_data_url(&url).is_some());
    }

    #[test]
    fn decode_data_url_percent_encoded() {
        // Inline SVG, percent-encoded (the common non-base64 form).
        let url = "data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%3E%3C%2Fsvg%3E";
        let bytes = decode_data_url(url).expect("percent-encoded data URL decodes");
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"
        );
        // charset parameter is allowed; `+` stays a literal plus.
        let url = "data:image/svg+xml;charset=utf-8,%3Csvg%3Ea+b%3C%2Fsvg%3E";
        let bytes = decode_data_url(url).unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), "<svg>a+b</svg>");
        // Bad escapes and non-image media are rejected.
        assert!(decode_data_url("data:image/png,%zz").is_none());
        assert!(decode_data_url("data:image/png,%3").is_none());
        assert!(decode_data_url("data:text/plain,hello%20world").is_none());
    }

    #[test]
    fn prune_cache_dir_age_and_size() {
        let dir = std::env::temp_dir().join(format!(
            "openmd-prune-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, size: usize, age: Duration| {
            let path = dir.join(name);
            std::fs::write(&path, vec![b'x'; size]).unwrap();
            let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            f.set_modified(SystemTime::now() - age).unwrap();
        };
        write("old", 100, Duration::from_secs(40 * 24 * 3600));
        write("a", 300, Duration::from_secs(3600));
        write("b", 300, Duration::from_secs(60));
        write("c", 300, Duration::from_secs(10));
        // Age cap drops "old"; size cap 600 then evicts oldest ("a").
        let freed = prune_cache_dir(&dir, 600, DISK_CACHE_MAX_AGE);
        assert_eq!(freed, 400);
        assert!(!dir.join("old").exists());
        assert!(!dir.join("a").exists());
        assert!(dir.join("b").exists());
        assert!(dir.join("c").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retry_backoff_grows() {
        assert_eq!(retry_backoff(1), Duration::from_secs(1));
        assert!(retry_backoff(2) > retry_backoff(1));
        assert_eq!(MAX_REMOTE_ATTEMPTS, 3);
    }

    #[test]
    fn decode_image_bytes_rejects_garbage() {
        assert!(decode_image_bytes(b"this is not an image").is_none());
        assert!(decode_image_bytes(&[]).is_none());
    }

    #[test]
    fn clamp_and_dragged_width() {
        assert_eq!(clamp_image_width(0), 40);
        assert_eq!(clamp_image_width(39), 40);
        assert_eq!(clamp_image_width(1201), 1200);
        assert_eq!(clamp_image_width(300), 300);
        // Right handle: pointer +50 widens by 50.
        assert_eq!(dragged_width(300, 500.0, 550.0, false), 350);
        assert_eq!(dragged_width(300, 500.0, 450.0, false), 250);
        // Left handle: pointer +50 narrows by 50.
        assert_eq!(dragged_width(300, 500.0, 550.0, true), 250);
        assert_eq!(dragged_width(300, 500.0, 450.0, true), 350);
        // Clamped at both ends.
        assert_eq!(dragged_width(300, 500.0, 2000.0, false), 1200);
        assert_eq!(dragged_width(300, 500.0, 2000.0, true), 40);
    }

    #[test]
    fn parse_px_input_for_width_box() {
        // F-42: the px box accepts what a user types and
        // clamps like the slider/drag; junk reverts.
        assert_eq!(parse_image_px_input("250"), Some(250));
        assert_eq!(parse_image_px_input(" 250px "), Some(250));
        assert_eq!(parse_image_px_input("250 px"), Some(250));
        assert_eq!(parse_image_px_input("10"), Some(MIN_IMAGE_WIDTH));
        assert_eq!(parse_image_px_input("9999"), Some(MAX_IMAGE_WIDTH));
        assert_eq!(parse_image_px_input(""), None);
        assert_eq!(parse_image_px_input("abc"), None);
        assert_eq!(parse_image_px_input("-50"), None);
        assert_eq!(parse_image_px_input("12.5"), None);
        assert_eq!(parse_image_px_input("50%"), None);
    }

    #[test]
    fn selection_and_resize_flow() {
        let mut cache = ImageCache::default();
        assert!(!cache.is_selected(0, "a.png", 0));
        cache.select(2, "a.png", 10);
        assert!(cache.is_selected(2, "a.png", 10));
        assert!(!cache.is_selected(2, "b.png", 10));
        assert!(!cache.is_selected(3, "a.png", 10));
        assert!(!cache.resizing());
        cache.begin_resize(500.0, 300, false);
        assert!(cache.resizing());
        assert_eq!(cache.resize_to_pointer(560.0), Some(360));
        assert_eq!(cache.live_width(), Some(360));
        assert_eq!(cache.end_resize(), Some(360));
        assert!(!cache.resizing());
        // Live width is kept until the parsed width catches up (no
        // one-frame lag back to the pre-drag width on release).
        assert_eq!(cache.live_width(), Some(360));
        cache.clear_live_width_if(Some(300));
        assert_eq!(cache.live_width(), Some(360));
        cache.clear_live_width_if(Some(360));
        assert_eq!(cache.live_width(), None);
        // Second end_resize without a drag: nothing to commit.
        assert_eq!(cache.end_resize(), None);
        cache.clear_selection();
        assert!(!cache.is_selected(2, "a.png", 10));
        // Resize with no selection is a no-op.
        assert_eq!(cache.resize_to_pointer(600.0), None);
    }

    #[test]
    fn frame_rect_routing() {
        let mut cache = ImageCache::default();
        let rect = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(100.0, 50.0));
        cache.record_image_rect(2, "a.png", 7, rect);
        assert_eq!(
            cache.image_at(2, egui::pos2(50.0, 40.0)),
            Some(("a.png".to_string(), 7))
        );
        // Same URL, second occurrence: distinct rect + selection.
        let rect2 = egui::Rect::from_min_size(egui::pos2(200.0, 20.0), egui::vec2(100.0, 50.0));
        cache.record_image_rect(2, "a.png", 99, rect2);
        assert_eq!(cache.image_at(2, egui::pos2(50.0, 40.0)), Some(("a.png".to_string(), 7)));
        assert_eq!(cache.image_at(2, egui::pos2(250.0, 40.0)), Some(("a.png".to_string(), 99)));
        cache.select(2, "a.png", 99);
        cache.begin_resize(500.0, 300, false);
        cache.resize_to_pointer(560.0);
        assert_eq!(cache.live_width_for(2, "a.png", 99), Some(360));
        assert_eq!(cache.live_width_for(2, "a.png", 7), None, "drag must not follow other images");
        assert_eq!(cache.image_at(2, egui::pos2(500.0, 40.0)), None);
        assert_eq!(cache.image_at(3, egui::pos2(50.0, 40.0)), None);
        let ctrl = egui::Rect::from_min_size(egui::pos2(10.0, 80.0), egui::vec2(200.0, 24.0));
        cache.record_controls_rect(2, ctrl);
        assert!(cache.controls_hit(2, egui::pos2(50.0, 90.0)));
        assert!(!cache.controls_hit(2, egui::pos2(50.0, 40.0)));
        cache.record_handle_rect(
            2,
            egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(10.0, 10.0)),
        );
        assert!(cache.handle_hit(2, egui::pos2(15.0, 25.0)));
        assert!(!cache.handle_hit(2, egui::pos2(50.0, 40.0)));
        cache.clear_frame_rects();
        assert_eq!(cache.image_at(2, egui::pos2(50.0, 40.0)), None);
        assert!(!cache.controls_hit(2, egui::pos2(50.0, 90.0)));
        assert!(!cache.handle_hit(2, egui::pos2(15.0, 25.0)));
    }

    #[test]
    fn exif_orientation_applied_to_jpeg() {
        // 4x2 JPEG + EXIF orientation 6 (rotate 90 CW) -> 2x4.
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            4, 2, image::Rgb([200, 30, 30]),
        ));
        let mut jpeg = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut jpeg), image::ImageFormat::Jpeg).unwrap();
        // TIFF: II, 42, IFD at 8, 1 entry: tag 0x0112 SHORT 1 value 6.
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&6u16.to_le_bytes());
        tiff.extend_from_slice(&[0, 0]);
        tiff.extend_from_slice(&0u32.to_le_bytes());
        let mut app1 = Vec::new();
        app1.extend_from_slice(b"Exif\0\0");
        app1.extend_from_slice(&tiff);
        let mut with_exif = Vec::new();
        with_exif.extend_from_slice(&jpeg[..2]);
        with_exif.extend_from_slice(&[0xFF, 0xE1]);
        with_exif.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        with_exif.extend_from_slice(&app1);
        with_exif.extend_from_slice(&jpeg[2..]);
        assert_eq!(exif_orientation(&with_exif), Some(6));
        let decoded = decode_raster_bytes(&with_exif).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2, 4));
        let frames = decode_image_frames(&with_exif).unwrap();
        assert_eq!(frames[0].natural, (2.0, 4.0));
    }

    #[test]
    fn svg_filter_large_radius_fast_and_charged() {
        // Review probe: 512x512 morphology r=64 took 8.9 s and
        // blur sigma>=256 took 5.3 s with naive algorithms while
        // charging only 1x pixels. Sliding-window / separable
        // deque forms must finish far inside the budget.
        for prim in [
            r#"<feMorphology radius="64"/>"#,
            r#"<feGaussianBlur stdDeviation="256"/>"#,
            r#"<feTurbulence baseFrequency="0.01" numOctaves="8"/>"#,
        ] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512"><filter id="f">{prim}</filter><rect width="512" height="512" fill="red" filter="url(#f)"/></svg>"#
            );
            let started = Instant::now();
            let raster = rasterize_svg(svg.as_bytes(), Some(512)).expect("rasterises");
            assert_eq!((raster.width, raster.height), (512, 512));
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "{prim} took {:?}",
                started.elapsed()
            );
        }
        // Stacked prims + a huge feMerge exhaust the charged
        // budget and truncate instead of freezing.
        let mut prims = String::new();
        for _ in 0..60 {
            prims.push_str(r#"<feMorphology radius="64"/>"#);
        }
        prims.push_str("<feMerge>");
        for _ in 0..5000 {
            prims.push_str(r#"<feMergeNode in="SourceGraphic"/>"#);
        }
        prims.push_str("</feMerge>");
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512"><filter id="f">{prims}</filter><rect width="512" height="512" fill="red" filter="url(#f)"/></svg>"#
        );
        let started = Instant::now();
        assert!(rasterize_svg(svg.as_bytes(), Some(512)).is_some());
        assert!(started.elapsed() < Duration::from_secs(10), "stacked {:?}", started.elapsed());
    }

    #[test]
    fn box_blur_and_morphology_match_naive() {
        // Sliding implementations must match the naive definitions
        // (edge-clamped blur, rectangular min/max) exactly.
        let mut pm = tiny_skia::Pixmap::new(9, 7).unwrap();
        for (i, px) in pm.data_mut().chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(&[(i * 37 % 256) as u8, (i * 91 % 256) as u8, (i * 53 % 256) as u8, 255]);
        }
        let blurred = box_blur_axis(&pm, 3, true);
        let (w, h, r) = (9i32, 7i32, 3i32);
        for y in 0..h {
            for x in 0..w {
                let mut sum = [0u32; 4];
                for k in -r..=r {
                    let idx = ((y * w + (x + k).clamp(0, w - 1)) * 4) as usize;
                    for ch in 0..4 {
                        sum[ch] += pm.data()[idx + ch] as u32;
                    }
                }
                let idx = ((y * w + x) * 4) as usize;
                for ch in 0..4 {
                    assert_eq!(blurred.data()[idx + ch], (sum[ch] / 7) as u8);
                }
            }
        }
        for dilate in [true, false] {
            let out = morphology(&pm, 2, 1, dilate);
            for y in 0..h {
                for x in 0..w {
                    let mut best = if dilate { [0u8; 4] } else { [255u8; 4] };
                    for yy in (y - 1)..=(y + 1) {
                        for xx in (x - 2)..=(x + 2) {
                            let idx = ((yy.clamp(0, h - 1) * w + xx.clamp(0, w - 1)) * 4) as usize;
                            for ch in 0..4 {
                                best[ch] = if dilate {
                                    best[ch].max(pm.data()[idx + ch])
                                } else {
                                    best[ch].min(pm.data()[idx + ch])
                                };
                            }
                        }
                    }
                    let idx = ((y * w + x) * 4) as usize;
                    assert_eq!(&out.data()[idx..idx + 4], &best);
                }
            }
        }
    }

    #[test]
    fn anim_total_pixel_cap_checked_before_collecting() {
        assert_eq!(anim_frame_cap(64_000_001), 0);
        assert_eq!(anim_frame_cap(64_000_000), 1);
        assert_eq!(anim_frame_cap(1_000_000), 64);
        assert_eq!(anim_frame_cap(100), MAX_ANIM_FRAMES);
        // Header claims 8000x8000: rejected from the header alone,
        // before any frame allocation (static fallback then runs).
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&8000u16.to_le_bytes());
        gif.extend_from_slice(&8000u16.to_le_bytes());
        gif.extend_from_slice(&[0x70, 0, 0, 0x3B]);
        assert!(decode_animated_frames(&gif).is_none());
        // Animated SVG: sampled frames respect the same total cap
        // (the cap formula itself is unit-tested above; a full
        // 64M-pixel sampling would be slow in a debug test).
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200"><rect width="200" height="200" fill="red"><animate attributeName="opacity" values="1;0.5;1" dur="1s" repeatCount="indefinite"/></rect></svg>"#;
        let frames = decode_image_frames(svg.as_bytes()).unwrap();
        let total_px: u64 = frames
            .iter()
            .map(|f| f.color.width() as u64 * f.color.height() as u64)
            .sum();
        assert!(frames.len() > 1 && frames.len() <= 100, "sampling: {}", frames.len());
        assert!(total_px <= MAX_ANIM_PIXELS, "{total_px}");
    }

    #[test]
    fn exif_malformed_type_count_value_rejected() {
        let jpeg_with = |ty: u16, count: u32, value: u16| -> Vec<u8> {
            let mut tiff = Vec::new();
            tiff.extend_from_slice(b"II");
            tiff.extend_from_slice(&42u16.to_le_bytes());
            tiff.extend_from_slice(&8u32.to_le_bytes());
            tiff.extend_from_slice(&1u16.to_le_bytes());
            tiff.extend_from_slice(&0x0112u16.to_le_bytes());
            tiff.extend_from_slice(&ty.to_le_bytes());
            tiff.extend_from_slice(&count.to_le_bytes());
            tiff.extend_from_slice(&value.to_le_bytes());
            tiff.extend_from_slice(&[0, 0]);
            tiff.extend_from_slice(&0u32.to_le_bytes());
            let mut app1 = b"Exif\0\0".to_vec();
            app1.extend_from_slice(&tiff);
            let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
            out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(&app1);
            out
        };
        assert_eq!(exif_orientation(&jpeg_with(3, 1, 6)), Some(6));
        // 262 truncated to 6 / 257 to 1 before the fix.
        assert_eq!(exif_orientation(&jpeg_with(3, 1, 262)), None);
        assert_eq!(exif_orientation(&jpeg_with(3, 1, 257)), None);
        // LONG type / count 99 are malformed for orientation.
        assert_eq!(exif_orientation(&jpeg_with(4, 1, 6)), None);
        assert_eq!(exif_orientation(&jpeg_with(3, 99, 6)), None);
    }

    #[test]
    fn animated_gif_and_webp_frames_decode() {
        // GIF: red frame then blue frame.
        let mut gif = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut gif);
            let red = image::Frame::from_parts(
                image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])),
                0, 0, image::Delay::from_numer_denom_ms(100, 1),
            );
            let blue = image::Frame::from_parts(
                image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 255, 255])),
                0, 0, image::Delay::from_numer_denom_ms(200, 1),
            );
            enc.encode_frames([red, blue]).unwrap();
        }
        let frames = decode_image_frames(&gif).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].color.pixels[0], egui::Color32::from_rgb(255, 0, 0));
        assert_eq!(frames[1].color.pixels[0], egui::Color32::from_rgb(0, 0, 255));
        assert_eq!(frames[0].delay, Duration::from_millis(100));
        assert_eq!(frames[1].delay, Duration::from_millis(200));
        // Animated WebP fixture (8x8 red -> blue, 100/200 ms).
        let webp = BASE64.decode("UklGRsQAAABXRUJQVlA4WAoAAAACAAAABwAABwAAQU5JTQYAAAAAAAAAAABBTk1GSgAAAAAAAAAAAAcAAAcAAGQAAAJWUDggMgAAADABAJ0BKggACAABQCYloAADcAD+8ut///mwP/bz/wR6Af//0uD//pcH//S4P/SkAAAAQU5NRkYAAAAAAAAAAAAHAAAHAADIAAAAVlA4IC4AAAA0AQCdASoIAAgAAAAmJaAAA3AA/vtV4///S4P/+lwf/9Lg/9Lg//rV5Vesq6AA").unwrap();
        let frames = decode_image_frames(&webp).unwrap();
        assert_eq!(frames.len(), 2, "webp animation frames");
        assert!(frames[0].color.pixels[0].r() > 150);
        assert!(frames[1].color.pixels[0].b() > 150);
    }

    #[test]
    fn svgz_and_hidpi_2x_raster() {
        use std::io::Write as _;
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="red"/></svg>"#;
        // HiDPI: texture is 2x, natural stays 40x20.
        let frames = decode_image_frames(svg.as_bytes()).unwrap();
        assert_eq!(frames[0].natural, (40.0, 20.0));
        assert_eq!((frames[0].color.width(), frames[0].color.height()), (80, 40));
        // .svgz (gzip) decodes the same.
        let mut gz = Vec::new();
        {
            let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::default());
            enc.write_all(svg.as_bytes()).unwrap();
            enc.finish().unwrap();
        }
        assert!(is_svg_bytes(&gz));
        assert_eq!(svg_natural_size_bytes(&gz), Some((40.0, 20.0)));
        let frames = decode_image_frames(&gz).unwrap();
        assert_eq!(frames[0].natural, (40.0, 20.0));
        assert_eq!(frames[0].color.pixels[0], egui::Color32::from_rgb(255, 0, 0));
        // Corrupt gzip is refused, not a panic.
        assert!(decode_image_frames(&[0x1F, 0x8B, 1, 2, 3]).is_none());
    }

    #[test]
    fn relative_path_computes_parent_segments() {
        let rel = |from: &str, to: &str| relative_path(Path::new(from), Path::new(to));
        assert_eq!(rel("/a/b", "/a/b/pic.png"), Some(PathBuf::from("pic.png")));
        assert_eq!(rel("/a/b", "/a/b/sub/pic.png"), Some(PathBuf::from("sub/pic.png")));
        assert_eq!(rel("/a/b/c", "/a/pic.png"), Some(PathBuf::from("../../pic.png")));
        assert_eq!(rel("/a/b", "/x/y.png"), Some(PathBuf::from("../../x/y.png")));
        assert_eq!(rel("/a/b/", "/a/b/../pic.png"), Some(PathBuf::from("../pic.png")));
        assert_eq!(rel("/", "/pic.png"), Some(PathBuf::from("pic.png")));
        assert_eq!(rel("/a", "/a"), Some(PathBuf::from(".")));
        assert_eq!(rel("docs", "/a/pic.png"), None);
        assert_eq!(rel("docs/sub", "docs/pic.png"), Some(PathBuf::from("../pic.png")));
    }

    #[test]
    fn disk_cache_path_uses_env_override() {
        // Env is process-global: serialize against other
        // env-mutating tests (see util::ENV_TEST_LOCK), and
        // restore whatever was there before.
        let _env_guard = crate::util::ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let saved = std::env::var_os("OPENMD_IMAGE_CACHE_DIR");
        std::env::set_var("OPENMD_IMAGE_CACHE_DIR", "/tmp/openmd-test-cache-xyz");
        let p = disk_cache_path("https://example.com/a.png");
        assert_eq!(
            p.parent().unwrap().to_str().unwrap(),
            "/tmp/openmd-test-cache-xyz"
        );
        assert_eq!(
            p,
            disk_cache_path("https://example.com/a.png"),
            "same URL maps to the same file"
        );
        assert_ne!(
            p,
            disk_cache_path("https://example.com/b.png"),
            "different URLs map to different files"
        );
        match saved {
            Some(v) => std::env::set_var("OPENMD_IMAGE_CACHE_DIR", v),
            None => std::env::remove_var("OPENMD_IMAGE_CACHE_DIR"),
        }
    }

    // -- tiny local HTTP server for fetch tests (no external network) ----

    /// Serve one response per connection on a thread; returns the base URL.
    /// `respond` gets the request path and returns (status line, body).
    /// Binds port 0 (OS-assigned ephemeral): a fixed port range
    /// collides with parallel test binaries / leftover processes.
    fn serve<F>(respond: F) -> String
    where
        F: Fn(&str) -> (u16, Vec<u8>) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let respond = std::sync::Arc::new(respond);
        std::thread::spawn(move || {
            for stream in listener.incoming().take(8) {
                let Ok(mut s) = stream else { continue };
                let respond = respond.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    use std::io::Read as _;
                    let _ = s.read(&mut buf);
                    let req = String::from_utf8_lossy(&buf);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    let (status, body) = respond(&path);
                    let reason = if status == 200 { "OK" } else { "Not Found" };
                    let _ = s.write_all(
                        format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes(),
                    );
                    let _ = s.write_all(&body);
                });
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    #[test]
    fn fetch_remote_bytes_ok_and_404() {
        let png = red_png_bytes();
        let base = serve(move |path| {
            if path == "/img.png" {
                (200, png.clone())
            } else {
                (404, b"nope".to_vec())
            }
        });
        let got = fetch_remote_bytes(&format!("{base}/img.png"), Duration::from_secs(5))
            .expect("200 fetches");
        assert_eq!(got, red_png_bytes());
        let err = fetch_remote_bytes(&format!("{base}/missing.png"), Duration::from_secs(5))
            .expect_err("404 fails");
        assert!(err.contains("404"), "error mentions 404: {err}");
    }

    #[test]
    fn fetch_remote_bytes_enforces_size_cap() {
        let big = vec![b'x'; (MAX_REMOTE_BYTES + 1024) as usize];
        let base = serve(move |_| (200, big.clone()));
        let err = fetch_remote_bytes(&format!("{base}/big.bin"), Duration::from_secs(10))
            .expect_err("oversize body fails");
        assert!(err.contains("exceeds"), "error mentions the cap: {err}");
    }

    #[test]
    fn fetch_remote_bytes_times_out() {
        // A server that accepts and then never answers.
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(1) {
                if let Ok(s) = stream {
                    // Hold the connection open without responding.
                    std::thread::sleep(Duration::from_secs(30));
                    drop(s);
                }
            }
        });
        let err = fetch_remote_bytes(
            &format!("http://127.0.0.1:{port}/slow"),
            Duration::from_millis(300),
        )
        .expect_err("stalled server times out");
        assert!(
            err.to_lowercase().contains("timed out") || err.to_lowercase().contains("timeout"),
            "error mentions timeout: {err}"
        );
    }
    // -- v11 track C: SVG, path generation, percent-decoding ---------

    fn px(r: &SvgRaster, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * r.width + x) * 4) as usize;
        [r.rgba[i], r.rgba[i + 1], r.rgba[i + 2], r.rgba[i + 3]]
    }

    #[test]
    fn image_markdown_round_trips_through_parser() {
        // (alt, dest) pairs as insertion produces them; the generated
        // Markdown must parse back to exactly the same alt + dest.
        let cases: &[(&str, &str)] = &[
            ("red", "red.png"),
            ("my pic (1)", "my pic (1).png"),
            ("a]b[c", "a]b.png"),
            ("back\\slash", "dir with space/pic (2).png"),
            ("abs", "/home/user/My Pictures/photo (1).jpg"),
            ("pct", "100%20sure #1?.png"),
            ("中文 图", "中文 图 (1).png"),
            ("remote", "https://example.com/img (1).png?w=100&h=50"),
            ("remote2", "https://example.com/a%20b.png"),
            ("data", "data:image/svg+xml,%3Csvg%3E%3C/svg%3E"),
            ("", "empty-alt.png"),
            ("unbalanced", "pic).png"),
            ("angle", "a<b>c.png"),
        ];
        for (alt, dest) in cases {
            let md = image_markdown(alt, dest);
            let doc = openmd_markdown::parse(
                &format!("{md}\n"),
                &openmd_markdown::Extensions::default(),
            );
            let img = doc.blocks[0]
                .spans
                .iter()
                .find(|s| s.image.is_some())
                .unwrap_or_else(|| panic!("no image span for {md:?}"));
            let img = img.image.as_ref().unwrap();
            assert_eq!(&img.alt, alt, "alt round-trip via {md:?}");
            // Local dests with %/#/? come back percent-encoded; the
            // resolver decodes them (tested below).
            if is_http_url(dest) || is_data_url(dest) {
                assert_eq!(&img.url, dest, "dest round-trip via {md:?}");
            } else {
                let decoded = percent_decode_path(&img.url);
                assert_eq!(&decoded, dest, "dest round-trip via {md:?}");
            }
        }
        // Plain paths stay byte-identical to the old bare form.
        assert_eq!(image_markdown("red", "red.png"), "![red](red.png)");
        assert_eq!(
            image_markdown("my pic (1)", "my pic (1).png"),
            "![my pic (1)](<my pic (1).png>)"
        );
    }

    #[test]
    fn resolve_percent_decodes_and_keeps_literal_fallback() {
        let dir = std::env::temp_dir().join(format!(
            "openmd-resolve-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("my pic (1).png"), b"x").unwrap();
        std::fs::write(dir.join("中文 图.png"), b"x").unwrap();
        std::fs::write(dir.join("100%20.png"), b"x").unwrap();
        let resolve = |url: &str| ImageCache::resolve(Some(&dir), None, url).unwrap();
        assert_eq!(resolve("my%20pic%20%281%29.png"), dir.join("my pic (1).png"));
        assert_eq!(resolve("my pic (1).png"), dir.join("my pic (1).png"));
        assert_eq!(
            resolve("%E4%B8%AD%E6%96%87%20%E5%9B%BE.png"),
            dir.join("中文 图.png")
        );
        // Literal %-named file still resolves when no decoded twin exists.
        assert_eq!(resolve("100%20.png"), dir.join("100%20.png"));
        // Invalid escapes are left alone; `+` is a literal plus.
        assert_eq!(percent_decode_path("a+b%zz%2"), "a+b%zz%2");
        assert_eq!(percent_decode_path("plain.png"), "plain.png");
        // root-url semantics unchanged, and root may be encoded too.
        let rooted = ImageCache::resolve(Some(&dir), Some("my%20assets"), "a%20b.png").unwrap();
        assert_eq!(rooted, dir.join("my assets").join("a b.png"));
        let abs = ImageCache::resolve(None, None, "/tmp/my%20pic.png").unwrap();
        assert_eq!(abs, PathBuf::from("/tmp/my pic.png"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    const SAMPLE_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" viewBox="0 0 100 50">
<defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="0">
<stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/>
</linearGradient></defs>
<rect width="100" height="50" fill="url(#g)"/>
<circle cx="50" cy="25" r="10" fill="#00ff00"/>
</svg>"##;

    #[test]
    fn svg_rasterizes_shapes_and_gradient() {
        assert!(is_svg_bytes(SAMPLE_SVG.as_bytes()));
        assert!(is_svg_bytes(
            b"<?xml version=\"1.0\"?>\n<!-- c --><svg width=\"1\" height=\"1\"></svg>"
        ));
        assert!(!is_svg_bytes(b"\x89PNG\r\n"));
        assert!(!is_svg_bytes(b"<html></html>"));
        let r = rasterize_svg(SAMPLE_SVG.as_bytes(), None).expect("svg rasterises");
        assert_eq!((r.natural_w, r.natural_h), (100.0, 50.0));
        assert_eq!((r.width, r.height), (100, 50));
        // Gradient: red at left edge, blue at right edge.
        let left = px(&r, 2, 25);
        let right = px(&r, 97, 25);
        assert!(left[0] > 200 && left[2] < 80, "left {left:?}");
        assert!(right[2] > 200 && right[0] < 80, "right {right:?}");
        // Green circle in the middle.
        let mid = px(&r, 50, 25);
        assert!(mid[1] > 200 && mid[0] < 80, "mid {mid:?}");
        // Target width scales the raster, natural size is preserved.
        let big = rasterize_svg(SAMPLE_SVG.as_bytes(), Some(400)).unwrap();
        assert_eq!((big.width, big.height), (400, 200));
        assert_eq!(big.natural_w, 100.0);
        let left = px(&big, 8, 100);
        assert!(left[0] > 200, "scaled gradient left {left:?}");
        // decode_image_bytes (the GUI/remote/data entry point) accepts it.
        let color = decode_image_bytes(SAMPLE_SVG.as_bytes()).expect("decode svg");
        assert_eq!((color.width(), color.height()), (200, 100), "HiDPI 2x raster");
    }

    #[test]
    fn svg_natural_size_variants() {
        let size = |svg: &str| {
            let r = rasterize_svg(svg.as_bytes(), None).expect("rasterise");
            (r.natural_w, r.natural_h)
        };
        // viewBox only.
        assert_eq!(
            size(r#"<svg viewBox="0 0 24 24"><rect width="24" height="24" fill="red"/></svg>"#),
            (24.0, 24.0)
        );
        // width only + viewBox ratio.
        assert_eq!(
            size(r#"<svg width="200" viewBox="0 0 100 50"><rect width="100" height="50"/></svg>"#),
            (200.0, 100.0)
        );
        // Physical units: 25.4mm = 96px.
        assert_eq!(
            size(r#"<svg width="25.4mm" height="12.7mm"><rect width="10" height="10"/></svg>"#),
            (96.0, 48.0)
        );
        // No size at all: CSS default replaced size.
        assert_eq!(size(r#"<svg><rect width="10" height="10"/></svg>"#), (300.0, 150.0));
    }

    #[test]
    fn svg_paths_transforms_use_and_style() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40">
<style>.hot { fill: #ff8000; } rect { stroke: none; }</style>
<defs><path id="tri" d="M0 40 L20 0 L40 40 Z"/></defs>
<g transform="translate(40 0)"><use href="#tri" class="hot"/></g>
<path d="M0 40 A20 20 0 0 1 40 40 Z" fill="rgb(0,0,255)"/>
<rect x="60" y="10" width="10" height="10" style="fill: purple" transform="rotate(45 65 15)"/>
</svg>"##;
        let r = rasterize_svg(svg.as_bytes(), None).expect("rasterise");
        // Orange triangle (via use + CSS class) right of centre.
        let tri = px(&r, 60, 30);
        assert!(tri[0] > 200 && tri[1] > 80 && tri[1] < 180, "tri {tri:?}");
        // Blue arc shape on the left.
        let arc = px(&r, 20, 35);
        assert!(arc[2] > 200 && arc[0] < 80, "arc {arc:?}");
        // Purple rotated rect.
        let rect = px(&r, 65, 15);
        assert!(rect[0] > 80 && rect[2] > 80 && rect[1] < 80, "rect {rect:?}");
    }

    #[test]
    fn svg_text_renders() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="40">
<rect width="120" height="40" fill="white"/>
<text x="60" y="28" font-size="24" text-anchor="middle" fill="black">Hi 中文</text>
</svg>"#;
        let r = rasterize_svg(svg.as_bytes(), None).expect("rasterise");
        let dark = r
            .rgba
            .chunks_exact(4)
            .filter(|p| p[0] < 80 && p[1] < 80 && p[2] < 80)
            .count();
        assert!(dark > 50, "expected glyph pixels, got {dark}");
    }

    #[test]
    fn svg_script_and_external_refs_are_inert() {
        // Script, external image/use and a DOCTYPE entity must neither
        // execute, fetch, nor break rendering of the real shapes.
        let svg = r##"<?xml version="1.0"?>
<!DOCTYPE svg [ <!ENTITY xxe SYSTEM "file:///etc/passwd"> ]>
<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="40" height="40">
<script>alert(1)</script>
<rect width="40" height="40" fill="#123456" onclick="alert(2)"/>
<image href="http://127.0.0.1:9/evil.png" width="40" height="40"/>
<use href="https://example.invalid/x.svg#y"/>
<foreignObject width="40" height="40"><div xmlns="http://www.w3.org/1999/xhtml">x</div></foreignObject>
<text x="2" y="12" font-size="10" fill="white">&xxe;</text>
</svg>"##;
        let r = rasterize_svg(svg.as_bytes(), None).expect("rasterise");
        let corner = px(&r, 38, 38);
        assert_eq!(corner, [0x12, 0x34, 0x56, 255]);
    }

    #[test]
    fn svg_data_url_and_remote_bytes_decode() {
        // data: percent-encoded and base64 forms.
        let url = "data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20width%3D%2210%22%20height%3D%2210%22%3E%3Crect%20width%3D%2210%22%20height%3D%2210%22%20fill%3D%22red%22%2F%3E%3C%2Fsvg%3E";
        let bytes = decode_data_url(url).expect("data svg");
        let color = decode_image_bytes(&bytes).expect("decode data svg");
        assert_eq!((color.width(), color.height()), (20, 20), "HiDPI 2x raster");
        assert_eq!(color.pixels[0].to_array(), [255, 0, 0, 255]);
        let b64 = BASE64.encode(SAMPLE_SVG.as_bytes());
        let bytes = decode_data_url(&format!("data:image/svg+xml;base64,{b64}")).unwrap();
        assert!(decode_image_bytes(&bytes).is_some());
        // Remote fetch path: bytes from HTTP decode as SVG too.
        let svg_bytes = SAMPLE_SVG.as_bytes().to_vec();
        let base = serve(move |path| {
            if path == "/img.svg" {
                (200, svg_bytes.clone())
            } else {
                (404, b"nope".to_vec())
            }
        });
        let got = fetch_remote_bytes(&format!("{base}/img.svg"), Duration::from_secs(5)).unwrap();
        assert!(decode_image_bytes(&got).is_some());
    }

    #[test]
    fn svg_clip_radial_marker_and_currentcolor() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60" color="#0000ff">
<defs>
<clipPath id="half"><rect x="0" y="0" width="30" height="60"/></clipPath>
<radialGradient id="rg"><stop offset="0" stop-color="white"/><stop offset="1" stop-color="black"/></radialGradient>
<marker id="arr" markerWidth="10" markerHeight="10" refX="5" refY="5" orient="auto">
<path d="M0 0 L10 5 L0 10 Z" fill="#ff0000"/></marker>
<symbol id="dot" viewBox="0 0 10 10"><circle cx="5" cy="5" r="5" fill="currentColor"/></symbol>
</defs>
<rect width="60" height="60" fill="#00ff00" clip-path="url(#half)"/>
<circle cx="90" cy="30" r="25" fill="url(#rg)"/>
<line x1="70" y1="55" x2="110" y2="55" stroke="black" stroke-width="2" marker-end="url(#arr)"/>
<use href="#dot" x="35" y="5" width="20" height="20"/>
</svg>"##;
        let r = rasterize_svg(svg.as_bytes(), None).expect("rasterise");
        // Clipped green only in left half.
        assert_eq!(px(&r, 10, 30), [0, 255, 0, 255]);
        assert_eq!(px(&r, 45, 50)[3], 0, "clip leaked: {:?}", px(&r, 45, 50));
        // Radial gradient: bright centre, dark rim.
        assert!(px(&r, 90, 30)[0] > 200, "centre {:?}", px(&r, 90, 30));
        assert!(px(&r, 90, 52)[0] < 80, "rim {:?}", px(&r, 90, 52));
        // Red marker arrowhead at line end.
        let tip = px(&r, 112, 55);
        assert!(tip[0] > 150 && tip[1] < 100, "marker {tip:?}");
        // currentColor symbol via use: blue dot.
        let dot = px(&r, 45, 15);
        assert!(dot[2] > 200 && dot[0] < 80, "dot {dot:?}");
    }

    #[test]
    fn svg_work_budget_charges_and_truncates() {
        let mut work = SvgWork::with_budget(100);
        assert!(work.charge(60));
        assert!(!work.charge(41), "over-budget work is refused");
        assert_eq!(work.remaining, 40, "refused charge does not deduct");
        assert!(work.charge(40), "cheaper following work still fits");
        assert!(!work.charge(1));
    }

    #[test]
    fn svg_amplification_probes_stay_fast() {
        // The three review probes that each took >45 s (debug PDF):
        // 3000 clipped groups, 500 copies of one data: PNG, 200
        // <use>s of a 20k-segment path. Cached resources + the work
        // budget must bring each to seconds, with content visible.
        let start = std::time::Instant::now();
        let mut clip = String::from(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"800\" height=\"600\">\
             <defs><clipPath id=\"c\"><rect width=\"400\" height=\"300\"/></clipPath></defs>",
        );
        for i in 0..3000 {
            clip.push_str(&format!(
                "<g clip-path=\"url(#c)\"><rect x=\"{}\" y=\"0\" width=\"2\" height=\"2\" fill=\"red\"/></g>",
                i % 200
            ));
        }
        clip.push_str("</svg>");
        let r = rasterize_svg(clip.as_bytes(), Some(1920)).expect("clipbomb rasterises");
        assert_eq!(px(&r, 10, 2), [255, 0, 0, 255], "clipped content visible");

        let png_b64 = BASE64.encode(red_png_bytes());
        let mut data = String::from(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"800\" height=\"600\">",
        );
        for i in 0..500 {
            data.push_str(&format!(
                "<image href=\"data:image/png;base64,{png_b64}\" width=\"10\" height=\"10\" x=\"{}\" y=\"{}\"/>",
                (i % 20) * 10,
                (i / 20) * 10
            ));
        }
        data.push_str("</svg>");
        let r = rasterize_svg(data.as_bytes(), Some(1920)).expect("databomb rasterises");
        assert!(px(&r, 12, 12)[0] > 100 && px(&r, 12, 12)[1] < 50, "data image visible: {:?}", px(&r, 12, 12));

        let mut d = String::from("M0 0");
        for i in 1..20_000 {
            d.push_str(&format!(" L{} {}", i % 800, i % 600));
        }
        let mut usepath = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"800\" height=\"600\">\
             <defs><path id=\"p\" d=\"{d}\" fill=\"none\" stroke=\"black\"/></defs>"
        );
        for _ in 0..200 {
            usepath.push_str("<use href=\"#p\"/>");
        }
        usepath.push_str("</svg>");
        let r = rasterize_svg(usepath.as_bytes(), Some(1920)).expect("usepath rasterises");
        assert!(r.rgba.iter().any(|&b| b != 0), "usepath content visible");
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "amplification probes took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn svg_deep_nesting_pattern_and_huge_viewbox() {
        // 100 nested <g> (renderer used to stop at 64).
        let deep = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"100\">{}\
             <rect width=\"100\" height=\"100\" fill=\"red\"/>{}</svg>",
            "<g>".repeat(100),
            "</g>".repeat(100)
        );
        let r = rasterize_svg(deep.as_bytes(), None).expect("deep g rasterises");
        assert_eq!(px(&r, 50, 50), [255, 0, 0, 255], "100-deep content visible");

        // Pattern fill without a written fallback: visible colour
        // from the pattern instead of nothing.
        let pattern = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"100\">\
            <defs><pattern id=\"p\" width=\"10\" height=\"10\" patternUnits=\"userSpaceOnUse\">\
            <rect width=\"10\" height=\"10\" fill=\"yellow\"/>\
            <circle cx=\"5\" cy=\"5\" r=\"3\" fill=\"red\"/></pattern></defs>\
            <rect width=\"100\" height=\"100\" fill=\"url(#p)\"/></svg>";
        let r = rasterize_svg(pattern.as_bytes(), None).expect("pattern rasterises");
        assert_eq!(px(&r, 50, 50), [255, 255, 0, 255], "pattern fallback visible");

        // Huge natural size / viewBox: clamped raster, not refused.
        let huge = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100000\" height=\"100000\">\
            <rect width=\"100000\" height=\"100000\" fill=\"teal\"/></svg>";
        assert_eq!(svg_natural_size_bytes(huge.as_bytes()), Some((100000.0, 100000.0)));
        let r = rasterize_svg(huge.as_bytes(), Some(1920)).expect("huge rasterises");
        assert!(r.width <= 1920 && r.height <= 1920);
        assert_eq!(px(&r, 960, 960), [0, 128, 128, 255]);
        let bigvb = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 200000 100000\">\
            <rect width=\"200000\" height=\"100000\" fill=\"red\"/></svg>";
        let r = rasterize_svg(bigvb.as_bytes(), Some(800)).expect("big viewBox rasterises");
        assert_eq!((r.width, r.height), (800, 400));
        assert_eq!(px(&r, 400, 200), [255, 0, 0, 255]);
    }

    // -- v12 track E: remote wake/retry, mtime cache, root-url,
    //    copy-to-folder safety, large-image downsampling ---------------

    #[test]
    fn svg_pattern_tiles_for_real() {
        // 10px tile: yellow bg + red circle centre. True tiling:
        // tile centres red, corners yellow, repeating every 10px.
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"100\">\
            <defs><pattern id=\"p\" width=\"10\" height=\"10\" patternUnits=\"userSpaceOnUse\">\
            <rect width=\"10\" height=\"10\" fill=\"yellow\"/>\
            <circle cx=\"5\" cy=\"5\" r=\"3\" fill=\"red\"/></pattern></defs>\
            <rect width=\"100\" height=\"100\" fill=\"url(#p)\"/></svg>";
        let r = rasterize_svg(svg.as_bytes(), None).unwrap();
        assert_eq!(px(&r, 5, 5), [255, 0, 0, 255], "tile centre");
        assert_eq!(px(&r, 15, 25), [255, 0, 0, 255], "tiled centre");
        assert_eq!(px(&r, 0, 0), [255, 255, 0, 255], "tile corner");
        assert_eq!(px(&r, 50, 50), [255, 255, 0, 255], "corner repeats, not solid fallback");
        // objectBoundingBox pattern + patternTransform rotate.
        let svg2 = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"100\">\
            <defs><pattern id=\"p\" width=\"0.2\" height=\"0.2\">\
            <rect width=\"20\" height=\"20\" fill=\"white\"/>\
            <rect width=\"10\" height=\"20\" fill=\"black\"/></pattern></defs>\
            <rect width=\"100\" height=\"100\" fill=\"url(#p)\"/></svg>";
        let r = rasterize_svg(svg2.as_bytes(), None).unwrap();
        assert_eq!(px(&r, 5, 50)[0], 0, "bbox pattern left half black");
        assert_eq!(px(&r, 15, 50)[0], 255, "bbox pattern right half white");
        assert_eq!(px(&r, 25, 50)[0], 0, "bbox pattern repeats");
    }

    #[test]
    fn svg_filter_and_mask_render() {
        // Gaussian blur: hard edge softens.
        let blur = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"40\">\
            <defs><filter id=\"b\" x=\"-50%\" y=\"-50%\" width=\"200%\" height=\"200%\">\
            <feGaussianBlur stdDeviation=\"3\"/></filter></defs>\
            <rect x=\"20\" y=\"10\" width=\"20\" height=\"20\" fill=\"red\" filter=\"url(#b)\"/></svg>";
        let r = rasterize_svg(blur.as_bytes(), None).unwrap();
        assert!(px(&r, 30, 20)[3] > 200, "centre stays solid: {:?}", px(&r, 30, 20));
        let edge = px(&r, 17, 20)[3];
        assert!(edge > 10 && edge < 240, "blurred edge partial alpha: {edge}");
        // feColorMatrix saturate 0 -> grey; feOffset shifts.
        let grey = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"60\" height=\"20\">\
            <defs><filter id=\"g\"><feColorMatrix type=\"saturate\" values=\"0\"/></filter>\
            <filter id=\"o\"><feOffset dx=\"10\" dy=\"0\"/></filter></defs>\
            <rect width=\"20\" height=\"20\" fill=\"red\" filter=\"url(#g)\"/>\
            <rect x=\"30\" width=\"10\" height=\"20\" fill=\"blue\" filter=\"url(#o)\"/></svg>";
        let r = rasterize_svg(grey.as_bytes(), None).unwrap();
        let g = px(&r, 10, 10);
        assert!((g[0] as i32 - g[1] as i32).abs() < 3 && g[0] > 30, "desaturated: {g:?}");
        assert_eq!(px(&r, 45, 10), [0, 0, 255, 255], "offset lands at +10");
        assert_eq!(px(&r, 35, 10)[3], 0, "offset vacates origin");
        // Drop shadow.
        let shadow = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"80\" height=\"60\">\
            <defs><filter id=\"s\" x=\"-50%\" y=\"-50%\" width=\"200%\" height=\"200%\">\
            <feDropShadow dx=\"6\" dy=\"6\" stdDeviation=\"1\" flood-color=\"black\"/></filter></defs>\
            <rect x=\"10\" y=\"10\" width=\"30\" height=\"30\" fill=\"white\" filter=\"url(#s)\"/></svg>";
        let r = rasterize_svg(shadow.as_bytes(), None).unwrap();
        assert_eq!(px(&r, 25, 25), [255, 255, 255, 255]);
        assert!(px(&r, 44, 44)[3] > 100, "shadow visible: {:?}", px(&r, 44, 44));
        // Mask: white half visible, black half hidden (luminance).
        let mask = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"40\">\
            <defs><mask id=\"m\"><rect width=\"50\" height=\"40\" fill=\"white\"/></mask></defs>\
            <rect width=\"100\" height=\"40\" fill=\"red\" mask=\"url(#m)\"/></svg>";
        let r = rasterize_svg(mask.as_bytes(), None).unwrap();
        assert_eq!(px(&r, 25, 20), [255, 0, 0, 255], "masked-in half");
        assert_eq!(px(&r, 75, 20)[3], 0, "masked-out half");
    }

    #[test]
    fn svg_textpath_and_animation() {
        // textPath along a horizontal line at y=30: glyphs land there,
        // not at the text element's x/y (0,0).
        let tp = "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"200\" height=\"60\">\
            <defs><path id=\"line\" d=\"M10,30 L190,30\"/></defs>\
            <text font-size=\"20\" fill=\"black\"><textPath xlink:href=\"#line\">HELLO</textPath></text></svg>";
        let r = rasterize_svg(tp.as_bytes(), None).unwrap();
        let dark_near = |y0: u32, y1: u32| -> usize {
            (y0..y1).flat_map(|y| (0..200).map(move |x| (x, y)))
                .filter(|&(x, y)| px(&r, x, y)[3] > 100).count()
        };
        assert!(dark_near(12, 32) > 50, "glyphs along path");
        assert_eq!(dark_near(40, 60), 0, "nothing below path");
        // SMIL animate cx + animateTransform + set opacity.
        let anim = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"40\">\
            <circle cx=\"10\" cy=\"20\" r=\"8\" fill=\"red\">\
            <animate attributeName=\"cx\" from=\"10\" to=\"90\" dur=\"2s\" repeatCount=\"indefinite\"/></circle></svg>";
        let at0 = rasterize_svg_at(anim.as_bytes(), None, 0.0).unwrap();
        let at1 = rasterize_svg_at(anim.as_bytes(), None, 1.0).unwrap();
        assert_eq!(px(&at0, 10, 20), [255, 0, 0, 255]);
        assert_eq!(px(&at0, 50, 20)[3], 0);
        assert_eq!(px(&at1, 50, 20), [255, 0, 0, 255], "mid-animation cx=50");
        assert_eq!(svg_animation_total(anim.as_bytes()), Some(2.0));
        // Animated SVG samples into multiple frames for playback.
        let frames = decode_image_frames(anim.as_bytes()).unwrap();
        assert!(frames.len() > 5, "sampled frames: {}", frames.len());
        // CSS keyframes opacity.
        let css = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"40\">\
            <style>@keyframes fade { from { opacity: 0; } to { opacity: 1; } }\
            .box { animation: fade 2s linear infinite; }</style>\
            <rect class=\"box\" width=\"40\" height=\"40\" fill=\"red\"/></svg>";
        let at0 = rasterize_svg_at(css.as_bytes(), None, 0.0).unwrap();
        let at1 = rasterize_svg_at(css.as_bytes(), None, 1.0).unwrap();
        assert!(px(&at0, 20, 20)[3] < 30, "css fade start: {:?}", px(&at0, 20, 20));
        let mid = px(&at1, 20, 20)[3];
        assert!(mid > 90 && mid < 170, "css fade mid: {mid}");
        // animateMotion along path.
        let motion = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"40\">\
            <circle cx=\"0\" cy=\"0\" r=\"6\" fill=\"blue\">\
            <animateMotion dur=\"2s\" repeatCount=\"indefinite\" path=\"M10,20 L90,20\"/></circle></svg>";
        let at1 = rasterize_svg_at(motion.as_bytes(), None, 1.0).unwrap();
        assert_eq!(px(&at1, 50, 20), [0, 0, 255, 255], "motion midpoint");
    }

    fn test_temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openmd-v12e-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolve_root_url_semantics() {
        let dir = test_temp_dir("root-url");
        let assets = dir.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(dir.join("pic.png"), b"doc").unwrap();
        std::fs::write(assets.join("pic.png"), b"root").unwrap();
        std::fs::write(assets.join("only.png"), b"root-only").unwrap();
        let resolve = |url: &str| {
            ImageCache::resolve(Some(&dir), Some("assets"), url).unwrap()
        };
        // Ordinary relative: document-relative file wins, root must
        // not hijack it even though assets/pic.png also exists.
        assert_eq!(resolve("pic.png"), dir.join("pic.png"));
        // Ordinary relative only under the root: fallback keeps
        // old root-for-everything documents working.
        assert_eq!(resolve("only.png"), assets.join("only.png"));
        // Root-relative: resolved against the root.
        assert_eq!(resolve("/only.png"), assets.join("only.png"));
        assert_eq!(resolve("/pic.png"), assets.join("pic.png"));
        // Root-relative that exists literally but not under the root:
        // the literal absolute file still resolves.
        let literal = dir.join("pic.png");
        assert_eq!(
            resolve(&literal.to_string_lossy()),
            literal,
            "literal absolute path beats a missing root candidate"
        );
        // Neither exists: placeholder tracks the root candidate
        // (compat), and a file appearing document-relative later is
        // picked up because resolution re-runs every frame.
        assert_eq!(resolve("later.png"), assets.join("later.png"));
        std::fs::write(dir.join("later.png"), b"now").unwrap();
        assert_eq!(resolve("later.png"), dir.join("later.png"));
        // No root: /abs is absolute, relative is document-relative.
        assert_eq!(
            ImageCache::resolve(Some(&dir), None, "/x/y.png").unwrap(),
            PathBuf::from("/x/y.png")
        );
        assert_eq!(
            ImageCache::resolve(Some(&dir), None, "pic.png").unwrap(),
            dir.join("pic.png")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_image_to_folder_never_destroys() {
        let dir = test_temp_dir("copy");
        let assets = dir.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        // Self-copy: inserting an image already in the target folder
        // must not truncate it to 0 bytes.
        let inside = assets.join("pic.png");
        std::fs::write(&inside, b"original-bytes").unwrap();
        let dest = copy_image_to_folder(&inside, &assets).unwrap();
        assert_eq!(dest, inside);
        assert_eq!(std::fs::read(&inside).unwrap(), b"original-bytes");
        // Same name, different bytes: renamed, existing file intact.
        let outside = dir.join("pic.png");
        std::fs::write(&outside, b"different-bytes!").unwrap();
        let dest = copy_image_to_folder(&outside, &assets).unwrap();
        assert_eq!(dest, assets.join("pic-1.png"));
        assert_eq!(std::fs::read(&inside).unwrap(), b"original-bytes");
        assert_eq!(std::fs::read(&dest).unwrap(), b"different-bytes!");
        // Same name, identical bytes: reused, no pic-2 litter.
        let twin = dir.join("sub").join("pic.png");
        std::fs::create_dir_all(twin.parent().unwrap()).unwrap();
        std::fs::write(&twin, b"original-bytes").unwrap();
        let dest = copy_image_to_folder(&twin, &assets).unwrap();
        assert_eq!(dest, inside);
        assert!(!assets.join("pic-2.png").exists());
        // ${filename} expansion.
        assert_eq!(expand_filename_var("./${filename}.assets", "notes"), "./notes.assets");
        assert_eq!(expand_filename_var("assets", "notes"), "assets");
        assert_eq!(expand_filename_var("${unknown}", "notes"), "${unknown}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dyn11c_drag_low_image_quarter_res() {
        // D-216: large frames get a quarter-res drag
        // twin; small frames do not.
        let big = ColorImage {
            size: [1200, 675],
            source_size: egui::vec2(1200.0, 675.0),
            pixels: vec![egui::Color32::from_rgba_unmultiplied(16, 32, 48, 255); 1200 * 675],
        };
        let low = super::drag_low_image(&big).expect("large frame gets a twin");
        assert_eq!(low.size, [300, 168]);
        assert_eq!(low.pixels.len(), 300 * 168);
        assert_eq!(
            low.pixels[0],
            egui::Color32::from_rgba_unmultiplied(16, 32, 48, 255)
        );
        let small = ColorImage {
            size: [200, 400],
            source_size: egui::vec2(200.0, 400.0),
            pixels: vec![egui::Color32::WHITE; 200 * 400],
        };
        assert!(super::drag_low_image(&small).is_none());
    }

    #[test]
    fn decode_downsamples_large_images_instead_of_rejecting() {
        // 5000px-wide screenshot: previously "[image unavailable]".
        let img = image::RgbImage::from_fn(5000, 1200, |x, y| {
            image::Rgb([(x % 251) as u8, (y % 241) as u8, 128])
        });
        let mut png: Vec<u8> = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        assert_eq!(probe_image_dimensions(&png), Some((5000, 1200)));
        let decoded = decode_image_bytes(&png).expect("5000px image decodes");
        assert_eq!(decoded.width(), MAX_TEXTURE_DIMENSION as usize);
        assert!(decoded.height() <= MAX_TEXTURE_DIMENSION as usize);
        // Aspect preserved (5000x1200 -> 2560x614).
        assert!((decoded.height() as i64 - 614).abs() <= 1, "h={}", decoded.height());
    }

    #[test]
    fn decode_rejects_dimension_bomb_from_header() {
        // Minimal PNG whose IHDR claims 40000x40000: refused from the
        // header, without attempting a 6.4 GB decode.
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in bytes {
                crc ^= b as u32;
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }
        let mut png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr: Vec<u8> = Vec::new();
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&40000u32.to_be_bytes());
        ihdr.extend_from_slice(&40000u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(&ihdr);
        png.extend_from_slice(&crc32(&ihdr).to_be_bytes());
        // Minimal IDAT + IEND so the header probe can complete; the
        // payload is far too small for the claimed dimensions, which
        // is exactly the bomb shape.
        let idat: &[u8] = b"IDATx\x9c\x63\x00\x00\x00\x02\x00\x01";
        png.extend_from_slice(&((idat.len() - 4) as u32).to_be_bytes());
        png.extend_from_slice(idat);
        png.extend_from_slice(&crc32(idat).to_be_bytes());
        png.extend_from_slice(&0u32.to_be_bytes());
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&crc32(b"IEND").to_be_bytes());
        assert_eq!(probe_image_dimensions(&png), Some((40000, 40000)));
        assert!(decode_image_bytes(&png).is_none());
        assert!(decode_raster_bytes(&png).is_none());
    }

    #[test]
    fn local_texture_refreshes_on_external_change() {
        let dir = test_temp_dir("mtime");
        let path = dir.join("pic.png");
        let ctx = Context::default();
        let mut cache = ImageCache::default();
        // Missing file: failure is not cached permanently.
        assert!(cache.texture(&ctx, &path, false).is_none());
        std::fs::write(&path, red_png_bytes()).unwrap();
        let (tex, _) = cache.texture(&ctx, &path, false).expect("created file loads");
        assert_eq!(tex.size(), [1, 1]);
        // External replacement (different size) refreshes.
        let bigger = image::RgbaImage::from_fn(4, 2, |_, _| image::Rgba([0, 255, 0, 255]));
        bigger.save(&path).unwrap();
        let (tex, _) = cache.texture(&ctx, &path, false).expect("replaced file reloads");
        assert_eq!(tex.size(), [4, 2]);
        // Corruption shows failure; fixing the file recovers.
        std::fs::write(&path, b"not an image at all........").unwrap();
        assert!(cache.texture(&ctx, &path, false).is_none());
        std::fs::write(&path, red_png_bytes()).unwrap();
        assert!(cache.texture(&ctx, &path, false).is_some());
        // Deletion also refreshes to failure.
        std::fs::remove_file(&path).unwrap();
        assert!(cache.texture(&ctx, &path, false).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn texture_cache_evicts_lru_over_entry_cap() {
        let mut cache = ImageCache::default();
        // Fill past the entry cap with failed remote slots
        // (0 bytes, so only the entry cap binds), touching each
        // in insertion order so the first ones are coldest.
        for i in 0..MAX_TEXTURE_CACHE_ENTRIES + 20 {
            let url = format!("http://example.invalid/{i}.png");
            cache.touch(CacheKey::Remote(url.clone()));
            cache.remote.insert(
                url,
                RemoteSlot::Failed {
                    attempts: MAX_REMOTE_ATTEMPTS,
                    retry_at: Instant::now(),
                    reason: None,
                },
            );
            cache.evict_over_cap();
        }
        assert_eq!(cache.remote.len(), MAX_TEXTURE_CACHE_ENTRIES);
        // The 20 coldest are gone, the newest stays.
        assert!(!cache
            .remote
            .contains_key("http://example.invalid/0.png"));
        assert!(cache.remote.contains_key(&format!(
            "http://example.invalid/{}.png",
            MAX_TEXTURE_CACHE_ENTRIES + 19
        )));
        // A Loading slot is never evicted even when coldest.
        let loading = "http://example.invalid/loading.png".to_string();
        cache.touch(CacheKey::Remote(loading.clone()));
        cache.remote.insert(
            loading.clone(),
            RemoteSlot::Loading {
                attempt: 1,
                generation: cache.generation,
            },
        );
        // Make it the coldest, then force eviction rounds.
        cache.lru.retain(|k| *k != CacheKey::Remote(loading.clone()));
        cache.lru.push_front(CacheKey::Remote(loading.clone()));
        for i in 0..10 {
            let url = format!("http://example.invalid/new{i}.png");
            cache.touch(CacheKey::Remote(url.clone()));
            cache.remote.insert(
                url,
                RemoteSlot::Failed {
                    attempts: MAX_REMOTE_ATTEMPTS,
                    retry_at: Instant::now(),
                    reason: None,
                },
            );
            cache.evict_over_cap();
        }
        assert!(matches!(
            cache.remote.get(&loading),
            Some(RemoteSlot::Loading { .. })
        ));
    }

    #[test]
    fn remote_download_wakes_ui_and_retry_states_are_honest() {
        // Slow-ish server: 300 ms, then the PNG.
        let png = red_png_bytes();
        let base = serve(move |_| {
            std::thread::sleep(Duration::from_millis(300));
            (200, png.clone())
        });
        // Unique path per run: the disk cache is keyed by URL and a
        // reused ephemeral port would serve the previous run's bytes
        // instantly instead of exercising the download.
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let url = format!("{base}/slow-{}-{uniq}.png", std::process::id());
        let ctx = Context::default();
        let mut cache = ImageCache::default();
        assert!(matches!(
            cache.texture_for(&ctx, None, None, &url, false),
            ImageState::Loading
        ));
        // No frame runs while we wait: the download thread itself
        // must request the repaint that shows the finished image
        // (previously this waited for input / the 20 s heartbeat).
        // Poll instead of a fixed sleep: under parallel test load
        // the 300 ms server delay can stretch well past any fixed
        // budget, which made this flaky.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ctx.has_requested_repaint() {
            assert!(
                Instant::now() < deadline,
                "download completion never requested a repaint"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match cache.texture_for(&ctx, None, None, &url, false) {
                ImageState::Ready { .. } => break,
                _ => {
                    assert!(Instant::now() < deadline, "image never became Ready");
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }

        // Backoff reports Retrying (not Loading); final failure
        // reports Failed with the reason; manual retry clears it.
        let mut cache = ImageCache::default();
        let url2 = "http://127.0.0.1:9/never.png".to_string();
        cache.remote.insert(
            url2.clone(),
            RemoteSlot::Failed {
                attempts: 1,
                retry_at: Instant::now() + Duration::from_secs(60),
                reason: Some("boom".to_string()),
            },
        );
        assert!(matches!(
            cache.texture_for(&ctx, None, None, &url2, false),
            ImageState::Retrying { attempts: 1 }
        ));
        cache.remote.insert(
            url2.clone(),
            RemoteSlot::Failed {
                attempts: MAX_REMOTE_ATTEMPTS,
                retry_at: Instant::now(),
                reason: Some("remote image exceeds the 16 MiB download cap".to_string()),
            },
        );
        match cache.texture_for(&ctx, None, None, &url2, false) {
            ImageState::Failed { reason } => {
                assert!(reason.unwrap().contains("16 MiB"));
            }
            _ => panic!("final failure must report Failed"),
        }
        cache.retry_image(None, None, &url2);
        assert!(
            !cache.remote.contains_key(&url2),
            "manual retry clears the cached failure"
        );
    }

    #[test]
    fn remote_failure_flips_to_retrying_without_heartbeat() {
        // Server always 500s: after the first attempt lands, the very
        // next frame must show Retrying, not Loading for ~45 s.
        let base = serve(|_| (500, b"nope".to_vec()));
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let url = format!("{base}/fail-{}-{uniq}.png", std::process::id());
        let ctx = Context::default();
        let mut cache = ImageCache::default();
        assert!(matches!(
            cache.texture_for(&ctx, None, None, &url, false),
            ImageState::Loading
        ));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match cache.texture_for(&ctx, None, None, &url, false) {
                ImageState::Retrying { attempts: 1 } => break,
                ImageState::Loading => {
                    assert!(Instant::now() < deadline, "stuck in Loading");
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => panic!("unexpected state"),
            }
        }
    }


    #[test]
    fn resolve_directory_does_not_shadow_root_file() {
        let dir = test_temp_dir("dir-shadow");
        std::fs::create_dir_all(dir.join("pic.png")).unwrap(); // directory!
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("assets/pic.png"), b"root").unwrap();
        let got = ImageCache::resolve(Some(&dir), Some("assets"), "pic.png").unwrap();
        assert_eq!(got, dir.join("assets/pic.png"), "directory shadowed root file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_remote_root_url() {
        let root = Some("https://example.com/docs/assets/");
        assert_eq!(
            ImageCache::resolve_remote_url(root, "pic.png").as_deref(),
            Some("https://example.com/docs/assets/pic.png")
        );
        assert_eq!(
            ImageCache::resolve_remote_url(root, "/pic.png").as_deref(),
            Some("https://example.com/pic.png")
        );
        assert_eq!(
            ImageCache::resolve_remote_url(root, "https://cdn.example.com/x.png"),
            None
        );
        assert_eq!(ImageCache::resolve_remote_url(Some("./assets"), "pic.png"), None);
        // An http root is never treated as a filesystem path.
        let dir = test_temp_dir("http-root");
        let got = ImageCache::resolve(Some(&dir), root, "pic.png").unwrap();
        assert_eq!(got, dir.join("pic.png"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_clear_race_stale_result_not_accepted() {
        // 1st request: returns 1x1 red after 400 ms. clear() (doc
        // switch) then re-request the same URL: the fresh download
        // returns 4x2 green after 900 ms. The stale pre-clear 1x1
        // must not win, and must not poison the disk cache.
        let red = red_png_bytes();
        let green = {
            let img = image::RgbaImage::from_fn(4, 2, |_, _| image::Rgba([0, 255, 0, 255]));
            let mut v = Vec::new();
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut std::io::Cursor::new(&mut v), image::ImageFormat::Png)
                .unwrap();
            v
        };
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c2 = counter.clone();
        let first_seen = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let first_seen2 = first_seen.clone();
        let base = serve(move |_| {
            let n = c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                first_seen2.store(true, std::sync::atomic::Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(400));
                (200, red.clone())
            } else {
                std::thread::sleep(Duration::from_millis(900));
                (200, green.clone())
            }
        });
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let url = format!("{base}/race-{}-{uniq}.png", std::process::id());
        let ctx = Context::default();
        let mut cache = ImageCache::default();
        assert!(matches!(
            cache.texture_for(&ctx, None, None, &url, false),
            ImageState::Loading
        ));
        // Wait until the first request actually reached the server,
        // so handler order (stale=red, fresh=green) is deterministic
        // even under parallel test load.
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while !first_seen.load(std::sync::atomic::Ordering::SeqCst) {
            assert!(Instant::now() < wait_deadline, "first request never arrived");
            std::thread::sleep(Duration::from_millis(10));
        }
        cache.clear();
        assert!(matches!(
            cache.texture_for(&ctx, None, None, &url, false),
            ImageState::Loading
        ));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match cache.texture_for(&ctx, None, None, &url, false) {
                ImageState::Ready { tex, .. } => {
                    assert_eq!(tex.size(), [4, 2], "stale pre-clear download won");
                    break;
                }
                _ => {
                    assert!(Instant::now() < deadline, "never ready");
                    std::thread::sleep(Duration::from_millis(30));
                }
            }
        }
        // Disk cache holds the fresh bytes, not the stale ones.
        let cached = std::fs::read(disk_cache_path(&url)).unwrap();
        assert_eq!(decode_image_bytes(&cached).unwrap().size, [4, 2]);
    }
}

#[cfg(test)]
mod v13f_svg_font_tests {
    use super::*;

    #[test]
    fn svg_text_font_fallback_covers_rare_char() {
        // 龘 was outside the old 3500-char subset (the v13 expanded
        // subset may cover it directly); either way the glyph chain
        // must render real glyph pixels, not a .notdef box only.
        if svg_fallback_fonts().len() < 2 {
            return;
        }
        let (_idx, _font, id) = svg_glyph_for('龘', "sans-serif");
        assert!(id.0 != 0, "glyph for 龘");
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="60"><rect width="60" height="60" fill="white"/><text x="5" y="45" font-size="40" fill="black">龘</text></svg>"#;
        let r = rasterize_svg(svg.as_bytes(), None).expect("rasterize");
        let dark = r
            .rgba
            .chunks_exact(4)
            .filter(|p| p[0] < 100 && p[1] < 100 && p[2] < 100)
            .count();
        assert!(dark > 100, "rare char glyph pixels: {dark}");
    }
}
