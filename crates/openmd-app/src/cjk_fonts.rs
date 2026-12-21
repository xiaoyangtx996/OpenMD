//! CJK font registration (v8: memory-mapped, installed before the
//! first frame; v11: cross-distro / Windows / macOS discovery plus
//! an embedded subset as the last-resort fallback).
//!
//! History: v2 read the Noto CJK `.ttc` files (about 92 MB) into
//! memory synchronously before the first frame (~200-400 ms). v3
//! moved the reads to a background thread and installed the fonts
//! when they arrived — but that meant the first frame of a Chinese
//! document rendered with fallback glyphs and then visibly swapped
//! to CJK a few hundred ms later, which is exactly what kept the
//! big-file "stable frame" metric above 1 s.
//!
//! v8 memory-maps the font files instead of reading them: mapping
//! is a few syscalls, the OS pages in only the tables and glyphs
//! actually used, and the fonts can be installed synchronously in
//! the eframe creation callback, before the first frame. The maps
//! are intentionally leaked (fonts live for the whole process).
//! If mapping fails for a file, it is read into memory as before.
//!
//! v14: the scan itself (`scan_fonts`) runs on the startup-prep
//! thread, overlapped with window/GL creation, and walks the
//! font directories once for both the CJK and bold/script
//! sub-scans; only registration (`install_scanned`) happens in
//! the creation callback, still before the first frame.
//!
//! v11 discovery: the old scan only looked in the Debian/Ubuntu
//! `/usr/share/fonts/{opentype,truetype}/noto` directories, so on
//! Arch (`noto-cjk/`), Fedora (`google-noto-cjk/`), systems with
//! only Source Han / WenQuanYi, user font folders, Windows and
//! macOS, Chinese rendered as tofu boxes. The scan now covers the
//! common distro layouts, user font directories, and the standard
//! Windows/macOS CJK faces, matching by file-name pattern. Every
//! candidate is validated (parses, and actually has a CJK glyph)
//! before registration; `.ttc` collections are supported by
//! egui/epaint via `FontData::index` (ab_glyph), and the
//! Simplified-Chinese face is selected when the collection has one.
//!
//! As the final fallback in every family, the embedded Noto Sans
//! CJK SC subset (the same bytes the PDF exporter embeds — ASCII,
//! punctuation and ~6900 Hanzi (GB2312 + name characters); see
//! `fonts/README.md`)
//! is registered from static memory: no file IO, no copy, parsed
//! lazily by ab_glyph only for glyphs actually drawn. That
//! guarantees Chinese never renders as tofu on any platform, even
//! with no system CJK font at all.
//!
//! Test hooks: `OPENMD_NO_SYSTEM_CJK=1` skips the system scan
//! (simulates a machine with no CJK font, leaving only the
//! embedded subset); `OPENMD_CJK_FONT_DIRS` adds extra directories
//! to scan (`:`-separated, `;` on Windows).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// One scanned CJK font file.
struct CjkFont {
    /// egui font key, e.g. `cjk-NotoSansCJK-Regular.ttc`.
    key: String,
    /// Source file (for the scan cache record).
    path: PathBuf,
    data: egui::FontData,
    is_mono: bool,
    is_serif: bool,
}

static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Embedded serif fallback (v10): DejaVu Serif subset (Latin,
/// Latin-1, Latin Extended-A, Greek, common punctuation/math —
/// 59,976 bytes; see `fonts/README.md`), used only when no system
/// serif face exists. `include_bytes!` + `FontData::from_static`
/// means no file IO and no copy at startup; the bytes are only
/// parsed if the `serif` family is actually rendered.
const EMBEDDED_SERIF: &[u8] = include_bytes!("../fonts/DejaVuSerif-subset.ttf");

/// egui key of the embedded CJK subset fallback.
const EMBEDDED_CJK_KEY: &str = "cjk-embedded-subset";

/// Hard budget for the whole synchronous font scan: one shared
/// deadline plus a cap on directory entries examined, threaded
/// through every sub-scan (CJK, serif, bold/script). Previously
/// each sub-scan had its own budget — and directory collection
/// had none — so a huge or slow font tree could stall the first
/// frame far past any single cap. Embedded subsets guarantee
/// rendering when the budget runs out.
struct ScanBudget {
    deadline: std::time::Instant,
    entries_left: usize,
}

impl ScanBudget {
    fn new(total: std::time::Duration) -> Self {
        Self {
            deadline: std::time::Instant::now() + total,
            entries_left: 30_000,
        }
    }
    fn expired(&self) -> bool {
        std::time::Instant::now() > self.deadline || self.entries_left == 0
    }
    /// Account one directory entry; false when the budget is out.
    /// The clock is only consulted periodically (every 256
    /// entries) so the check itself stays cheap.
    fn tick(&mut self) -> bool {
        if self.entries_left == 0 {
            return false;
        }
        self.entries_left -= 1;
        if self.entries_left % 256 == 0 && std::time::Instant::now() > self.deadline {
            self.entries_left = 0;
            return false;
        }
        true
    }
}

/// Largest font file considered (real collections are < 100 MB).
const MAX_FONT_BYTES: u64 = 256 * 1024 * 1024;

/// Everything the synchronous font scan found, ready to register.
/// Produced by [`scan_fonts`], which needs no egui context and no
/// window: `main` runs it on the startup-prep thread while eframe
/// creates the window and GL context on the main thread, then
/// [`install_scanned`] registers the result in the creation
/// callback, still before the first frame. The scan used to run
/// serially after GL init, adding its full duration (~20 ms on a
/// typical Linux font tree, up to the 500 ms budget on a slow or
/// huge one) to cold start.
pub struct ScannedFonts {
    fonts: Vec<CjkFont>,
    serif: Option<egui::FontData>,
    extra: ExtraFonts,
}

impl ScannedFonts {
    /// No system faces at all: [`install_scanned`] then registers
    /// only the embedded subsets. The degradation target when the
    /// scan itself fails — a broken font tree must not abort
    /// startup when embedded coverage exists.
    pub fn empty() -> Self {
        ScannedFonts {
            fonts: Vec::new(),
            serif: None,
            extra: ExtraFonts::default(),
        }
    }
}

/// Scan the system font directories once and pick every face the
/// first frame needs (CJK regular/serif/mono, system serif, bold
/// faces, script fallbacks). One directory walk feeds both the
/// CJK candidate list and the bold/script scan — previously each
/// sub-scan walked the same trees again.
pub fn scan_fonts() -> ScannedFonts {
    let t = std::time::Instant::now();
    let mut budget = ScanBudget::new(std::time::Duration::from_millis(500));
    let no_system = std::env::var_os("OPENMD_NO_SYSTEM_CJK").is_some();
    // Scan cache: on a font-heavy machine the walk + validation
    // is 38-90 ms of the startup critical path. The record is
    // keyed by every visited directory's mtime plus the selected
    // files' size/mtime, so installing/removing/replacing a font
    // invalidates it; any mismatch or load failure rescans.
    if !no_system && std::env::var_os("OPENMD_NO_FONT_CACHE").is_none() {
        if let Some(cached) = load_font_cache() {
            crate::startup_prof::mark(&format!(
                "cjk_scan cache hit {} files {:.1}ms",
                cached.fonts.len(),
                t.elapsed().as_secs_f64() * 1000.0
            ));
            return cached;
        }
    }
    let mut visited_dirs: Vec<PathBuf> = Vec::new();
    let mut explicit_files: Vec<PathBuf> = Vec::new();
    let mut collect_complete = false;
    let collected = if no_system {
        Vec::new()
    } else {
        // The single walk now runs before CJK validation (it used
        // to run after, as the extra scan). Cap the walk at
        // 350 ms of the shared 500 ms budget so a huge/slow font
        // tree cannot starve validation: CJK-specific dirs come
        // first in the walk order, so their candidates are
        // already collected when the cap bites, and the bold/
        // script faces the walk might miss are the lowest
        // priority (embedded subsets cover the worst case).
        let mut collect_budget = ScanBudget {
            deadline: (t + std::time::Duration::from_millis(350)).min(budget.deadline),
            entries_left: budget.entries_left,
        };
        let (collected, visited, explicit) = collect_font_paths(&mut collect_budget);
        collect_complete = !collect_budget.expired();
        visited_dirs = visited;
        explicit_files = explicit;
        budget.entries_left = collect_budget.entries_left;
        collected
    };
    crate::startup_prof::mark(&format!(
        "extra_font_collect {} files {:.1}ms",
        collected.len(),
        t.elapsed().as_secs_f64() * 1000.0
    ));
    let fonts = if no_system {
        Vec::new()
    } else {
        validate_cjk_candidates_budgeted(cjk_candidates_from(&collected), &budget)
    };
    let serif = scan_serif_font(&budget);
    let extra = if no_system {
        ExtraFonts::default()
    } else {
        extra_fonts_from(&budget, &collected)
    };
    crate::startup_prof::mark(&format!(
        "cjk_scan {} files +{} script faces {:.1}ms",
        fonts.len(),
        extra.scripts.len(),
        t.elapsed().as_secs_f64() * 1000.0
    ));
    // Only cache a scan that ran to completion: a budget-truncated
    // result depends on machine load and must not freeze.
    if !no_system
        && collect_complete
        && !budget.expired()
        && std::env::var_os("OPENMD_NO_FONT_CACHE").is_none()
    {
        store_font_cache(&visited_dirs, &explicit_files, &fonts, &serif, &extra);
    }
    ScannedFonts {
        fonts,
        serif: serif.map(|(_, data)| data),
        extra,
    }
}

// ---------------------------------------------------------------------
// Font scan cache
// ---------------------------------------------------------------------

fn mtime_key(path: &Path) -> Option<String> {
    let md = std::fs::metadata(path).ok()?;
    let modified = md.modified().ok()?;
    let dur = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(format!("{}.{:09}", dur.as_secs(), dur.subsec_nanos()))
}

fn file_stamp(path: &Path) -> Option<(u64, String)> {
    let md = std::fs::metadata(path).ok()?;
    Some((md.len(), mtime_key(path)?))
}

fn font_cache_path() -> PathBuf {
    crate::config::cache_dir().join("font-scan-v1.json")
}

fn face_record(key: &str, path: &Path, index: u32) -> Option<serde_json::Value> {
    let (len, mtime) = file_stamp(path)?;
    Some(serde_json::json!({
        "key": key,
        "path": path.to_string_lossy(),
        "index": index,
        "len": len,
        "mtime": mtime,
    }))
}

fn extra_record(face: &Option<ExtraFont>) -> serde_json::Value {
    match face {
        Some(f) => face_record(&f.key, &f.path, f.data.index)
            .unwrap_or(serde_json::Value::Null),
        None => serde_json::Value::Null,
    }
}

fn store_font_cache(
    visited_dirs: &[PathBuf],
    explicit_files: &[PathBuf],
    fonts: &[CjkFont],
    serif: &Option<(PathBuf, egui::FontData)>,
    extra: &ExtraFonts,
) {
    let dirs: Vec<serde_json::Value> = visited_dirs
        .iter()
        .map(|d| {
            serde_json::json!({
                "path": d.to_string_lossy(),
                "mtime": mtime_key(d),
            })
        })
        .collect();
    let explicit: Vec<serde_json::Value> = explicit_files
        .iter()
        .map(|f| {
            let stamp = file_stamp(f);
            serde_json::json!({
                "path": f.to_string_lossy(),
                "len": stamp.as_ref().map(|s| s.0),
                "mtime": stamp.map(|s| s.1),
            })
        })
        .collect();
    let fonts_json: Vec<serde_json::Value> = fonts
        .iter()
        .filter_map(|f| {
            let mut rec = face_record(&f.key, &f.path, f.data.index)?;
            rec["mono"] = serde_json::json!(f.is_mono);
            rec["serif"] = serde_json::json!(f.is_serif);
            Some(rec)
        })
        .collect();
    if fonts_json.len() != fonts.len() {
        return; // a selected file vanished mid-scan; do not cache
    }
    // Same guard for serif / extra / script faces (v17 fix2):
    // a face whose record failed used to be cached as absent,
    // silently freezing that fallback off until a font
    // directory changed. Any present-but-unrecordable face
    // aborts the cache write; the next launch rescans.
    if serif.is_some()
        && serif
            .as_ref()
            .and_then(|(path, data)| face_record("serif", path, data.index))
            .is_none()
    {
        return;
    }
    let extra_faces = [
        &extra.cjk_bold,
        &extra.cjk_serif_bold,
        &extra.cjk_mono_bold,
        &extra.latin_bold,
        &extra.serif_bold,
        &extra.mono_bold,
        &extra.emoji,
        &extra.symbols,
        &extra.dejavu,
    ];
    if extra_faces
        .iter()
        .any(|f| f.is_some() && extra_record(f).is_null())
    {
        return;
    }
    for faces in [&extra.scripts, &extra.scripts_bold] {
        let recorded = faces
            .iter()
            .filter_map(|f| face_record(&f.key, &f.path, f.data.index))
            .count();
        if recorded != faces.len() {
            return;
        }
    }
    let record = serde_json::json!({
        "version": 2,
        "env_dirs": std::env::var("OPENMD_CJK_FONT_DIRS").unwrap_or_default(),
        "home": font_home().map(|h| h.to_string_lossy().into_owned()),
        "dirs": dirs,
        "explicit": explicit,
        "fonts": fonts_json,
        "serif": serif.as_ref().and_then(|(path, data)| {
            face_record("serif", path, data.index)
        }),
        "extra": {
            "cjk_bold": extra_record(&extra.cjk_bold),
            "cjk_serif_bold": extra_record(&extra.cjk_serif_bold),
            "cjk_mono_bold": extra_record(&extra.cjk_mono_bold),
            "latin_bold": extra_record(&extra.latin_bold),
            "serif_bold": extra_record(&extra.serif_bold),
            "mono_bold": extra_record(&extra.mono_bold),
            "emoji": extra_record(&extra.emoji),
            "symbols": extra_record(&extra.symbols),
            "dejavu": extra_record(&extra.dejavu),
            "scripts": extra.scripts.iter()
                .filter_map(|f| face_record(&f.key, &f.path, f.data.index))
                .collect::<Vec<_>>(),
            "scripts_bold": extra.scripts_bold.iter()
                .filter_map(|f| face_record(&f.key, &f.path, f.data.index))
                .collect::<Vec<_>>(),
        },
    });
    let path = font_cache_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, record.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Load one cached face, verifying size/mtime and header sanity.
fn load_cached_face(rec: &serde_json::Value) -> Option<(String, PathBuf, egui::FontData)> {
    let key = rec.get("key")?.as_str()?.to_string();
    let path = PathBuf::from(rec.get("path")?.as_str()?);
    let index = rec.get("index")?.as_u64()? as u32;
    let len = rec.get("len")?.as_u64()?;
    let mtime = rec.get("mtime")?.as_str()?;
    let (now_len, now_mtime) = file_stamp(&path)?;
    if now_len != len || now_mtime != mtime {
        return None;
    }
    let mut data = load_font_data(&path)?;
    if !font_header_plausible(&data.font) {
        return None;
    }
    data.index = index;
    Some((key, path, data))
}

fn load_cached_extra(rec: &serde_json::Value) -> Option<Option<ExtraFont>> {
    if rec.is_null() {
        return Some(None);
    }
    let (key, path, data) = load_cached_face(rec)?;
    Some(Some(ExtraFont { key, path, data }))
}

fn load_font_cache() -> Option<ScannedFonts> {
    let text = std::fs::read_to_string(font_cache_path()).ok()?;
    let rec: serde_json::Value = serde_json::from_str(&text).ok()?;
    load_font_cache_record(&rec)
}

fn load_font_cache_record(rec: &serde_json::Value) -> Option<ScannedFonts> {
    if rec.get("version")?.as_u64()? != 2 {
        return None;
    }
    if rec.get("env_dirs")?.as_str()?
        != std::env::var("OPENMD_CJK_FONT_DIRS").unwrap_or_default()
    {
        return None;
    }
    let home = font_home().map(|h| h.to_string_lossy().into_owned());
    if rec.get("home")?.as_str().map(str::to_string) != home {
        return None;
    }
    // Every visited directory must be unchanged (a font install,
    // removal or new subdirectory bumps a directory mtime).
    for dir in rec.get("dirs")?.as_array()? {
        let path = PathBuf::from(dir.get("path")?.as_str()?);
        let recorded = dir.get("mtime")?.as_str().map(str::to_string);
        if mtime_key(&path) != recorded {
            return None;
        }
    }
    for file in rec.get("explicit")?.as_array()? {
        let path = PathBuf::from(file.get("path")?.as_str()?);
        let recorded = match (file.get("len")?.as_u64(), file.get("mtime")?.as_str()) {
            (Some(len), Some(mtime)) => Some((len, mtime.to_string())),
            _ => None,
        };
        if file_stamp(&path) != recorded {
            return None;
        }
    }
    let mut fonts = Vec::new();
    for f in rec.get("fonts")?.as_array()? {
        let (key, path, data) = load_cached_face(f)?;
        fonts.push(CjkFont {
            key,
            path,
            data,
            is_mono: f.get("mono")?.as_bool()?,
            is_serif: f.get("serif")?.as_bool()?,
        });
    }
    let serif = match rec.get("serif")? {
        v if v.is_null() => None,
        v => Some(load_cached_face(v)?.2),
    };
    let extra_rec = rec.get("extra")?;
    let scripts = extra_rec
        .get("scripts")?
        .as_array()?
        .iter()
        .map(|f| {
            load_cached_face(f).map(|(key, path, data)| ExtraFont { key, path, data })
        })
        .collect::<Option<Vec<_>>>()?;
    let scripts_bold = extra_rec
        .get("scripts_bold")?
        .as_array()?
        .iter()
        .map(|f| {
            load_cached_face(f).map(|(key, path, data)| ExtraFont { key, path, data })
        })
        .collect::<Option<Vec<_>>>()?;
    let extra = ExtraFonts {
        cjk_bold: load_cached_extra(extra_rec.get("cjk_bold")?)?,
        cjk_serif_bold: load_cached_extra(extra_rec.get("cjk_serif_bold")?)?,
        cjk_mono_bold: load_cached_extra(extra_rec.get("cjk_mono_bold")?)?,
        latin_bold: load_cached_extra(extra_rec.get("latin_bold")?)?,
        serif_bold: load_cached_extra(extra_rec.get("serif_bold")?)?,
        mono_bold: load_cached_extra(extra_rec.get("mono_bold")?)?,
        scripts,
        scripts_bold,
        emoji: load_cached_extra(extra_rec.get("emoji")?)?,
        symbols: load_cached_extra(extra_rec.get("symbols")?)?,
        dejavu: load_cached_extra(extra_rec.get("dejavu")?)?,
    };
    Some(ScannedFonts {
        fonts,
        serif,
        extra,
    })
}

/// Register a completed [`scan_fonts`] result with egui. No-op
/// after the first call.
pub fn install_scanned(ctx: &egui::Context, scanned: ScannedFonts) {
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    apply_cjk_fonts(ctx, scanned.fonts, scanned.serif, scanned.extra);
    crate::startup_prof::mark("cjk_installed");
}

/// Kept for the per-window update path: fonts are installed before
/// the first frame now, so this only reports completion.
pub fn poll_install(_ctx: &egui::Context) -> bool {
    INSTALLED.load(Ordering::SeqCst)
}

/// Load a font file as egui `FontData`, memory-mapped when possible.
///
/// Windows exception (v13): a memory-mapped file cannot be deleted
/// or replaced while the map lives, and our maps are leaked for
/// the process lifetime — so on Windows the font file stayed
/// locked until OpenMD exited, blocking font updates/reinstalls.
/// There the file is read into owned memory instead (a one-time
/// read of a few MB per face at startup; the file handle closes
/// immediately and the file stays replaceable). Unix keeps mmap:
/// unlink/replace works fine under a live map there.
fn load_font_data(path: &Path) -> Option<egui::FontData> {
    if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) > MAX_FONT_BYTES {
        return None;
    }
    #[cfg(windows)]
    {
        return std::fs::read(path).ok().map(egui::FontData::from_owned);
    }
    #[cfg(not(windows))]
    if let Ok(file) = std::fs::File::open(path) {
        // SAFETY: font files are read-only system files; the map is
        // leaked for the process lifetime and never mutated. If the
        // file were truncated under us, glyph reads could fault —
        // the same trade-off every mmap-font loader makes, and the
        // reason for the read fallback below on any map error.
        if let Ok(map) = unsafe { memmap2::Mmap::map(&file) } {
            let leaked: &'static memmap2::Mmap = Box::leak(Box::new(map));
            return Some(egui::FontData::from_static(leaked));
        }
    }
    std::fs::read(path).ok().map(egui::FontData::from_owned)
}

// ---------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------

/// Does this file name look like a CJK font we can use? Matching is
/// by well-known family names, case/space/separator-insensitive, so
/// distro packaging differences (`NotoSansCJK-Regular.ttc`,
/// `NotoSansMonoCJKsc-Regular.otf`, `wqy-microhei.ttc`,
/// `SourceHanSansSC-Regular.otf`, `msyh.ttc`, `PingFang.ttc`, …)
/// all match while Latin-only faces (`NotoSans-Regular.ttf`,
/// `DejaVuSans.ttf`) do not.
pub(crate) fn is_cjk_font_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if !(lower.ends_with(".ttf") || lower.ends_with(".otf") || lower.ends_with(".ttc")) {
        return false;
    }
    // Normalised form: drop separators so "Source Han Sans",
    // "SourceHanSans" and "source-han-sans" compare alike.
    let norm: String = lower
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
        .collect();
    is_cjk_norm(&norm)
}

/// [`is_cjk_font_filename`] on an already-normalised name.
fn is_cjk_norm(norm: &str) -> bool {
    const PATTERNS: &[&str] = &[
        "cjk", // Noto Sans/Serif/Mono CJK, any packaging
        "sourcehan", // Adobe Source Han Sans/Serif
        "notosanssc",
        "notosanstc",
        "notosansjp",
        "notosanskr",
        "notosanshk",
        "notoserifsc",
        "notoseriftc",
        "notoserifjp",
        "notoserifkr",
        "notoserifhk",
        "wqy", // WenQuanYi: wqy-microhei, wqy-zenhei
        "wenquanyi",
        "uming",
        "ukai", // Arphic UMing / UKai
        "msyh", // Microsoft YaHei
        "msjh", // Microsoft JhengHei
        "simsun",
        "simhei",
        "simfang",
        "simkai",
        "dengxian",
        "deng.ttf",
        "dengb.ttf",
        "dengl.ttf",
        "pingfang", // macOS PingFang
        "hiragino", // macOS Hiragino Sans GB / Kaku Gothic
        "stheiti",
        "stsong",
        "stfangsong",
        "stkaiti",
        "songti",
        "heiti",
        "kaiti",
        "yahei",
        "jhenghei",
        "malgun", // Windows Korean
        "yugoth",
        "meiryo",
        "msgothic",
        "msmincho", // Windows Japanese
        "arialunicode", // Arial Unicode MS (full CJK coverage)
        "droidsansfallback",
    ];
    PATTERNS.iter().any(|p| norm.contains(p))
}

/// Preference score for a candidate file name; lower is better.
/// Sans Regular faces first (the UI/document default), then other
/// weights, serif faces last among system fonts.
pub(crate) fn cjk_font_score(name: &str) -> i32 {
    let lower = name.to_ascii_lowercase();
    let norm: String = lower
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
        .collect();
    let mut score = 0;
    // Serif / Song faces are a fallback, not the default UI face.
    if is_serif_filename(name) {
        score += 40;
    }
    // Weight: Regular (or unmarked) first.
    if norm.contains("bold") || norm.contains("black") || norm.contains("heavy") {
        score += 20;
    } else if norm.contains("light") || norm.contains("thin") || norm.contains("extralight") {
        score += 15;
    } else if norm.contains("medium") || norm.contains("semibold") || norm.contains("demibold") {
        score += 5;
    }
    if norm.contains("italic") || norm.contains("oblique") {
        score += 25;
    }
    // Simplified-Chinese variant preferred; other regional variants
    // still cover Hanzi but with different glyph forms.
    if norm.contains("cjksc")
        || norm.contains("sanssc")
        || norm.contains("serifsc")
        || norm.contains("pingfang")
        || norm.contains("msyh")
        || norm.contains("hiraginosansgb")
    {
        score -= 5;
    } else if norm.contains("cjktc")
        || norm.contains("cjkjp")
        || norm.contains("cjkkr")
        || norm.contains("cjkhk")
        || norm.contains("sanstc")
        || norm.contains("sansjp")
        || norm.contains("sanskr")
        || norm.contains("sanshk")
    {
        score += 5;
    }
    // The plain multi-region Noto/Source Han collections are the
    // best-tested faces; WenQuanYi/Arphic are older fallbacks.
    if norm.contains("wqy")
        || norm.contains("wenquanyi")
        || norm.contains("uming")
        || norm.contains("ukai")
        || norm.contains("droidsansfallback")
    {
        score += 10;
    }
    score
}

/// Serif/Song-style face (as opposed to Sans/Hei/Gothic).
pub(crate) fn is_serif_filename(name: &str) -> bool {
    let norm: String = name
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
        .collect();
    is_serif_norm(&norm)
}

fn is_serif_norm(norm: &str) -> bool {
    norm.contains("serif")
        || norm.contains("simsun")
        || norm.contains("stsong")
        || norm.contains("songti")
        || norm.contains("mincho")
        || norm.contains("simfang")
        || norm.contains("simkai")
        || norm.contains("kaiti")
}

fn is_mono_filename(name: &str) -> bool {
    name.to_ascii_lowercase().contains("mono")
}

/// Directories scanned for CJK fonts, given the user's home dir.
/// Covers the Debian/Ubuntu, Arch, Fedora/RHEL, openSUSE and
/// generic layouts, user font folders, and the macOS font folders.
/// (Windows has no scan directory — its faces are explicit file
/// candidates below, since `C:\Windows\Fonts` holds thousands of
/// files and the CJK names are fixed.)
pub(crate) fn cjk_search_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [
        // Debian / Ubuntu
        "/usr/share/fonts/opentype/noto",
        "/usr/share/fonts/truetype/noto",
        "/usr/share/fonts/truetype/wqy",
        "/usr/share/fonts/truetype/arphic",
        // Arch
        "/usr/share/fonts/noto-cjk",
        "/usr/share/fonts/wenquanyi",
        "/usr/share/fonts/adobe-source-han-sans",
        "/usr/share/fonts/adobe-source-han-serif",
        // Fedora / RHEL
        "/usr/share/fonts/google-noto-cjk",
        "/usr/share/fonts/google-noto",
        "/usr/share/fonts/wqy-microhei",
        "/usr/share/fonts/wqy-zenhei",
        // Generic / openSUSE / source builds
        "/usr/share/fonts/noto",
        "/usr/share/fonts/source-han-sans",
        "/usr/share/fonts/source-han-serif",
        "/usr/share/fonts/opentype/source-han-sans",
        "/usr/share/fonts/truetype/source-han-sans",
        "/usr/local/share/fonts",
        // macOS
        "/System/Library/Fonts",
        "/System/Library/Fonts/Supplemental",
        "/Library/Fonts",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    if let Some(home) = home {
        // User fonts: fontconfig (Linux), legacy ~/.fonts, macOS.
        dirs.push(home.join(".local/share/fonts"));
        dirs.push(home.join(".fonts"));
        dirs.push(home.join("Library/Fonts"));
    }
    dirs
}

/// Well-known CJK font files at fixed paths (Windows and macOS,
/// where the file names are stable). Missing files are skipped.
pub(crate) fn cjk_explicit_files() -> Vec<PathBuf> {
    [
        // Windows (C:\Windows\Fonts)
        r"C:\Windows\Fonts\msyh.ttc",    // Microsoft YaHei
        r"C:\Windows\Fonts\msyhl.ttc",   // YaHei Light
        r"C:\Windows\Fonts\msyhbd.ttc",  // YaHei Bold
        r"C:\Windows\Fonts\msjh.ttc",    // Microsoft JhengHei
        r"C:\Windows\Fonts\simsun.ttc",  // SimSun / NSimSun
        r"C:\Windows\Fonts\simhei.ttf",  // SimHei
        r"C:\Windows\Fonts\simfang.ttf", // FangSong
        r"C:\Windows\Fonts\simkai.ttf",  // KaiTi
        r"C:\Windows\Fonts\Deng.ttf",    // DengXian
        r"C:\Windows\Fonts\Dengb.ttf",
        r"C:\Windows\Fonts\malgun.ttf",  // Malgun Gothic (Korean)
        r"C:\Windows\Fonts\YuGothM.ttc", // Yu Gothic (Japanese)
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
        // macOS
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        "/System/Library/Fonts/STHeiti Light.ttc",
        "/System/Library/Fonts/Supplemental/Songti.ttc",
        "/Library/Fonts/Arial Unicode.ttf",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

/// Collect candidate font paths from `dirs` (recursing two levels,
/// which covers e.g. `~/.local/share/fonts/noto/…` and
/// `google-noto-cjk/…`) plus the explicit fixed-path files.
/// Sorted best-first, de-duplicated by file name. Pure path
/// collection — files are loaded/validated afterwards.
#[cfg(test)]
pub(crate) fn collect_cjk_candidates(dirs: &[PathBuf], explicit: &[PathBuf]) -> Vec<PathBuf> {
    collect_cjk_candidates_budgeted(
        dirs,
        explicit,
        &mut ScanBudget::new(std::time::Duration::from_secs(10)),
    )
}

#[cfg(test)]
fn collect_cjk_candidates_budgeted(
    dirs: &[PathBuf],
    explicit: &[PathBuf],
    budget: &mut ScanBudget,
) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>, budget: &mut ScanBudget) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            if !budget.tick() {
                return;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            match entry.file_type() {
                Ok(ft) if ft.is_dir() => {
                    if depth > 0 {
                        walk(&path, depth - 1, out, budget);
                    }
                }
                _ => {
                    if is_cjk_font_filename(&name) {
                        out.push(path);
                    }
                }
            }
        }
    }
    for dir in dirs {
        if budget.expired() {
            break;
        }
        walk(dir, 2, &mut found, budget);
    }
    for path in explicit {
        if path.is_file() {
            found.push(path.clone());
        }
    }
    // Best first; file name as a stable tiebreak.
    found.sort_by(|a, b| {
        let (an, bn) = (file_name(a), file_name(b));
        cjk_font_score(&an)
            .cmp(&cjk_font_score(&bn))
            .then_with(|| an.to_ascii_lowercase().cmp(&bn.to_ascii_lowercase()))
    });
    // Same font installed in two places: keep the first copy.
    let mut seen = std::collections::HashSet::new();
    found.retain(|p| seen.insert(file_name(p).to_ascii_lowercase()));
    found
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Pick the face index to use inside a font file: for `.ttc`
/// collections prefer the Simplified-Chinese face (family name
/// contains "SC" / "GB" / "Simplified"), otherwise face 0.
/// Returns `None` when the file does not parse or has no CJK
/// glyph at all (corrupt file, or a name-pattern false positive) —
/// such candidates are skipped so egui never sees a broken font.
/// egui/epaint supports collections through `FontData::index`
/// (ab_glyph `FontRef::try_from_slice_and_index`).
pub(crate) fn pick_face_index(data: &[u8]) -> Option<u32> {
    fn covers_cjk(data: &[u8], index: u32) -> bool {
        let Ok(face) = ttf_parser::Face::parse(data, index) else {
            return false;
        };
        // Must actually cover CJK (Han, kana or Hangul).
        ['中', 'あ', '한']
            .iter()
            .any(|&ch| face.glyph_index(ch).is_some())
    }
    let count = ttf_parser::fonts_in_collection(data).unwrap_or(1).max(1);
    if count == 1 {
        return covers_cjk(data, 0).then_some(0);
    }
    // Fast path: the multi-region Noto/Source Han collections
    // (5 faces: JP, KR, SC, TC, HK) put SC at index 2. Verify
    // that one face instead of parsing every face's tables —
    // in a debug build the full scan of four 90 MB collections
    // costs ~20 ms of cold start.
    if count == 5 || count == 10 {
        if let Ok(face) = ttf_parser::Face::parse(data, 2) {
            let is_sc = face
                .names()
                .into_iter()
                .filter(|n| n.name_id == ttf_parser::name_id::FAMILY)
                .filter_map(|n| n.to_string())
                .any(|f| f.to_ascii_lowercase().ends_with("sc"));
            if is_sc && covers_cjk(data, 2) {
                return Some(2);
            }
        }
    }
    // Collection: pick by family name first (cheap name-table
    // reads), then validate only the chosen face's cmap — parsing
    // every face's cmap of a 90 MB collection is the slow path.
    let mut sc_index: Option<u32> = None;
    for index in 0..count {
        let Ok(face) = ttf_parser::Face::parse(data, index) else {
            continue;
        };
        let is_sc = face
            .names()
            .into_iter()
            .filter(|n| n.name_id == ttf_parser::name_id::FAMILY)
            .filter_map(|n| n.to_string())
            .any(|family| {
                let fam = family.to_ascii_lowercase();
                fam.contains(" sc")
                    || fam.ends_with("sc")
                    || fam.contains("simplified")
                    || fam.contains(" gb")
                    || fam.ends_with("gb")
            });
        if is_sc {
            sc_index = Some(index);
            break;
        }
    }
    if let Some(index) = sc_index {
        if covers_cjk(data, index) {
            return Some(index);
        }
    }
    // No SC face (or it does not cover CJK): first usable face.
    (0..count).find(|&index| covers_cjk(data, index))
}

/// Cheap structural check of a font file's headers, before the
/// full parse in `pick_face_index`: magic bytes, face count, and
/// every table record of every face must lie inside the file.
/// Truncated/corrupt candidates (a user folder full of partial
/// `.ttc` downloads) are rejected by reading only the header
/// pages of the mmap instead of faulting in megabytes per file
/// during a doomed parse — 200 such fakes used to cost ~212 ms
/// of cold start. A real font always passes; a candidate that
/// fails could never have parsed anyway.
pub(crate) fn font_header_plausible(data: &[u8]) -> bool {
    fn be_u16(data: &[u8], off: usize) -> Option<u16> {
        data.get(off..off + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]))
    }
    fn be_u32(data: &[u8], off: usize) -> Option<u32> {
        data.get(off..off + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    // One face's offset table: sfnt version + table records all
    // within the file.
    fn face_plausible(data: &[u8], off: usize) -> bool {
        let Some(version) = be_u32(data, off) else {
            return false;
        };
        // TrueType 1.0, 'true', 'typ1', OpenType/CFF 'OTTO'.
        if !matches!(version, 0x0001_0000 | 0x7472_7565 | 0x7479_7031 | 0x4F54_544F) {
            return false;
        }
        let Some(num_tables) = be_u16(data, off + 4) else {
            return false;
        };
        if num_tables == 0 || num_tables > 256 {
            return false;
        }
        for i in 0..num_tables as usize {
            let rec = off + 12 + i * 16;
            let (Some(table_off), Some(table_len)) =
                (be_u32(data, rec + 8), be_u32(data, rec + 12))
            else {
                return false;
            };
            if table_off as u64 + table_len as u64 > data.len() as u64 {
                return false;
            }
        }
        true
    }
    if data.len() < 12 {
        return false;
    }
    if &data[..4] == b"ttcf" {
        let Some(num_fonts) = be_u32(data, 8) else {
            return false;
        };
        if num_fonts == 0 || num_fonts > 64 {
            return false;
        }
        (0..num_fonts as usize).all(|i| {
            be_u32(data, 12 + i * 4)
                .is_some_and(|off| face_plausible(data, off as usize))
        })
    } else {
        face_plausible(data, 0)
    }
}

/// Bounds on candidate validation during the scan. Header
/// checks reject corrupt files cheaply, but a folder of
/// structurally valid non-CJK fonts (name-pattern false hits)
/// would still each cost a full parse. Cap full validations per
/// class and the total validation time; candidates are
/// best-first, and the embedded subset guarantees Chinese
/// renders even if the budget runs out before a real system
/// font is reached.
const MAX_VALIDATE_PER_CLASS: usize = 24;
const VALIDATE_BUDGET: std::time::Duration = std::time::Duration::from_millis(80);

/// Validate candidates (best-first) into at most one face per
/// class (sans / serif / mono), under the caps above.
#[cfg(test)]
fn validate_cjk_candidates(candidates: Vec<PathBuf>) -> Vec<CjkFont> {
    validate_cjk_candidates_budgeted(
        candidates,
        &ScanBudget::new(std::time::Duration::from_secs(10)),
    )
}

fn validate_cjk_candidates_budgeted(
    candidates: Vec<PathBuf>,
    budget: &ScanBudget,
) -> Vec<CjkFont> {
    let start = std::time::Instant::now();
    let deadline = (start + VALIDATE_BUDGET).min(budget.deadline);
    let mut out: Vec<CjkFont> = Vec::new();
    let mut seen_classes = std::collections::HashSet::new();
    let mut validated_per_class: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::new();
    for path in candidates {
        if seen_classes.len() == 3 {
            break;
        }
        let name = file_name(&path);
        let is_mono = is_mono_filename(&name);
        let class = if is_mono {
            "mono"
        } else if is_serif_filename(&name) {
            "serif"
        } else {
            "sans"
        };
        if seen_classes.contains(class) {
            continue;
        }
        if validated_per_class.get(class).copied().unwrap_or(0) >= MAX_VALIDATE_PER_CLASS {
            continue;
        }
        if std::time::Instant::now() > deadline {
            break;
        }
        let Some(mut data) = load_font_data(&path) else {
            continue;
        };
        if !font_header_plausible(&data.font) {
            // Corrupt/truncated: rejected on headers alone, does
            // not consume the full-validation budget, so a real
            // font behind any number of fakes is still reached.
            continue;
        }
        *validated_per_class.entry(class).or_default() += 1;
        let Some(index) = pick_face_index(&data.font) else {
            continue;
        };
        data.index = index;
        seen_classes.insert(class);
        out.push(CjkFont {
            key: format!("cjk-{name}"),
            path: path.clone(),
            data,
            is_mono,
            is_serif: is_serif_filename(&name),
        });
    }
    out
}

/// Scan the system for CJK fonts, best first, capped so a machine
/// with a huge font collection does not register dozens of faces
/// (each registration is cheap — mmap + lazy parse — but the
/// family list is walked per glyph fallback).
/// The user's home dir for font discovery (`HOME`, or
/// `USERPROFILE` on Windows).
fn font_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Extra scan directories from `OPENMD_CJK_FONT_DIRS`.
fn env_font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(extra) = std::env::var_os("OPENMD_CJK_FONT_DIRS") {
        let sep = if cfg!(windows) { ';' } else { ':' };
        for part in extra.to_string_lossy().split(sep) {
            if !part.is_empty() {
                dirs.push(PathBuf::from(part));
            }
        }
    }
    dirs
}

/// One walk over every font directory either sub-scan needs
/// (the bold/script dirs are a superset of the CJK dirs), plus
/// both explicit fixed-path lists. Name-relevant files only;
/// CJK candidates and bold/script faces are both derived from
/// this single listing.
/// (files, directories the walk visited, explicit fixed paths) —
/// the latter two fingerprint the scan cache.
fn collect_font_paths(
    budget: &mut ScanBudget,
) -> (Vec<PathBuf>, Vec<PathBuf>, Vec<PathBuf>) {
    let home = font_home();
    let mut dirs = extra_search_dirs(home.as_deref());
    dirs.extend(env_font_dirs());
    let mut explicit = cjk_explicit_files();
    explicit.extend(extra_explicit_files());
    let (files, visited) = collect_all_font_files(&dirs, &explicit, budget);
    (files, visited, explicit)
}

/// CJK candidates from the shared listing: name-pattern matches,
/// best first, de-duplicated by file name. (Validation then
/// keeps one face per class — sans / serif / mono: egui's
/// fallback picks the first face covering a glyph and never
/// selects by weight, so registering Bold/Light siblings only
/// costs cold start for faces that never render.)
fn cjk_candidates_from(collected: &[PathBuf]) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = collected
        .iter()
        .filter(|p| is_cjk_font_filename(&file_name(p)))
        .cloned()
        .collect();
    found.sort_by(|a, b| {
        let (an, bn) = (file_name(a), file_name(b));
        cjk_font_score(&an)
            .cmp(&cjk_font_score(&bn))
            .then_with(|| an.to_ascii_lowercase().cmp(&bn.to_ascii_lowercase()))
    });
    let mut seen = std::collections::HashSet::new();
    found.retain(|p| seen.insert(file_name(p).to_ascii_lowercase()));
    found
}

/// First readable system serif face, for the `serif` font family.
fn scan_serif_font(budget: &ScanBudget) -> Option<(PathBuf, egui::FontData)> {
    if budget.expired() {
        return None;
    }
    // Order matters for look: Typora's serif themes use
    // PT Serif / Merriweather / Vollkorn-class faces.
    // Liberation Serif's narrower advances match Typora's
    // heading ink widths far better than Noto Serif (R4
    // D-71: Whitey H1 572px vs Typora 483px with Noto);
    // DejaVu Serif is the wide, heavy last fallback.
    const CANDIDATES: &[&str] = &[
        "/usr/share/fonts/truetype/liberation/LiberationSerif-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSerif-Regular.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf",
        "/usr/share/fonts/opentype/noto/NotoSerifCJK-Regular.ttc",
        "/System/Library/Fonts/Supplemental/Georgia.ttf",
        "C:\\Windows\\Fonts\\georgia.ttf",
    ];
    for path in CANDIDATES {
        if let Some(data) = load_font_data(Path::new(path)) {
            return Some((PathBuf::from(path), data));
        }
    }
    None
}

/// Bold-family fallback order: bold script faces, then regular
/// script faces not already present (appended fallback for
/// scripts without a bold face).
fn merge_bold_fallback(bold: &[String], regular: &[String]) -> Vec<String> {
    let mut out: Vec<String> = bold.to_vec();
    for key in regular {
        if !out.contains(key) {
            out.push(key.clone());
        }
    }
    out
}

/// Register scanned fonts with egui.
///
/// Regular families keep the v11 shape (CJK faces first in
/// Proportional, mono CJK first in Monospace, embedded subset
/// last) with script/emoji/symbol fallbacks inserted before the
/// egui defaults. The bold families (`bold`, `serif-bold`,
/// `mono-bold`) mirror them with real bold faces first and the
/// embedded bold subsets as the guarantee, so `**bold**` and
/// headings are truly bold for Latin and CJK alike. Every family
/// is bound here, before the first frame, so referencing one
/// never panics in epaint.
fn apply_cjk_fonts(
    ctx: &egui::Context,
    fonts: Vec<CjkFont>,
    serif: Option<egui::FontData>,
    extra: ExtraFonts,
) {
    let mut defs = egui::FontDefinitions::default();
    let mut prop_keys: Vec<String> = Vec::new();
    let mut mono_keys: Vec<String> = Vec::new();
    let mut cjk_serif_key: Option<String> = None;
    for font in fonts {
        if font.is_serif && !font.is_mono && cjk_serif_key.is_none() {
            cjk_serif_key = Some(font.key.clone());
        }
        defs.font_data.insert(font.key.clone(), font.data.into());
        if font.is_mono {
            mono_keys.push(font.key);
        } else {
            prop_keys.push(font.key);
        }
    }
    // Embedded subsets: static bytes, no IO, parsed lazily by
    // ab_glyph only for glyphs that fall through to them.
    defs.font_data.insert(
        EMBEDDED_CJK_KEY.to_string(),
        egui::FontData::from_static(crate::export::EMBEDDED_CJK_FONT).into(),
    );
    defs.font_data.insert(
        "cjk-embedded-bold-subset".to_string(),
        egui::FontData::from_static(EMBEDDED_CJK_BOLD).into(),
    );
    defs.font_data.insert(
        "serif-embedded-bold".to_string(),
        egui::FontData::from_static(EMBEDDED_SERIF_BOLD).into(),
    );

    // Register extra faces, collecting their keys by role.
    let register = |defs: &mut egui::FontDefinitions, face: Option<ExtraFont>| {
        face.map(|f| {
            let key = f.key.clone();
            defs.font_data.insert(f.key, f.data.into());
            key
        })
    };
    let cjk_bold_key = register(&mut defs, extra.cjk_bold);
    let cjk_serif_bold_key = register(&mut defs, extra.cjk_serif_bold);
    let cjk_mono_bold_key = register(&mut defs, extra.cjk_mono_bold);
    let latin_bold_key = register(&mut defs, extra.latin_bold);
    let serif_bold_key = register(&mut defs, extra.serif_bold);
    let mono_bold_key = register(&mut defs, extra.mono_bold);
    let emoji_key = register(&mut defs, extra.emoji);
    let symbols_key = register(&mut defs, extra.symbols);
    let dejavu_key = register(&mut defs, extra.dejavu);
    let script_keys: Vec<String> = extra
        .scripts
        .into_iter()
        .filter_map(|f| register(&mut defs, Some(f)))
        .collect();
    let script_bold_keys: Vec<String> = extra
        .scripts_bold
        .into_iter()
        .filter_map(|f| register(&mut defs, Some(f)))
        .collect();
    // Fallback tail shared by the regular families.
    let mut fallback_keys: Vec<String> = script_keys.clone();
    for key in [&symbols_key, &emoji_key, &dejavu_key] {
        if let Some(key) = key {
            fallback_keys.push(key.clone());
        }
    }
    // Bold script faces first, then the regular script faces
    // appended as fallback: scripts with no bold face on this
    // system must still render in bold text (regular weight)
    // instead of tofu — previously any one bold script face
    // displaced every regular one.
    let mut bold_fallback_keys: Vec<String> =
        merge_bold_fallback(&script_bold_keys, &script_keys);
    for key in [&symbols_key, &emoji_key, &dejavu_key] {
        if let Some(key) = key {
            bold_fallback_keys.push(key.clone());
        }
    }

    let default_prop = defs
        .families
        .get(&egui::FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let default_mono = defs
        .families
        .get(&egui::FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();

    // Proportional: CJK first (as before), script fallbacks, egui
    // defaults (Latin/emoji), embedded CJK subset last.
    let mut prop_family = prop_keys.clone();
    prop_family.extend(fallback_keys.iter().cloned());
    prop_family.extend(default_prop.iter().cloned());
    prop_family.push(EMBEDDED_CJK_KEY.to_string());
    defs.families
        .insert(egui::FontFamily::Proportional, prop_family);

    // Monospace: mono CJK first, defaults, proportional CJK +
    // scripts for glyphs code faces lack, embedded subset last.
    let mut mono_family = mono_keys.clone();
    mono_family.extend(default_mono.iter().cloned());
    if let Some(key) = prop_keys.first() {
        mono_family.push(key.clone());
    }
    mono_family.extend(fallback_keys.iter().cloned());
    mono_family.push(EMBEDDED_CJK_KEY.to_string());
    defs.families
        .insert(egui::FontFamily::Monospace, mono_family);

    // `serif` family: system serif (or embedded subset), CJK
    // serif face when present, script fallbacks, embedded CJK.
    let (serif_key, serif_data) = match serif {
        Some(data) => ("serif-system", data),
        None => (
            "serif-embedded",
            egui::FontData::from_static(EMBEDDED_SERIF),
        ),
    };
    defs.font_data.insert(serif_key.to_string(), serif_data.into());
    let mut serif_family = vec![serif_key.to_string()];
    if let Some(key) = cjk_serif_key.clone().or_else(|| prop_keys.first().cloned()) {
        serif_family.push(key);
    }
    serif_family.extend(fallback_keys.iter().cloned());
    serif_family.push(EMBEDDED_CJK_KEY.to_string());
    defs.families
        .insert(egui::FontFamily::Name("serif".into()), serif_family);

    // Bold families. System bold faces first; the embedded bold
    // subsets guarantee true bold (CJK + Latin) with no system
    // fonts, and cover glyphs a system bold face lacks.
    let mut bold_family: Vec<String> = Vec::new();
    if let Some(key) = &cjk_bold_key {
        bold_family.push(key.clone());
    }
    if let Some(key) = &latin_bold_key {
        bold_family.push(key.clone());
    }
    bold_family.extend(bold_fallback_keys.iter().cloned());
    bold_family.push("cjk-embedded-bold-subset".to_string());
    // Rare characters outside the bold subset fall back to the
    // (wider, v13) regular embedded subset at regular weight
    // instead of tofu.
    bold_family.push(EMBEDDED_CJK_KEY.to_string());
    bold_family.extend(default_prop.iter().cloned());
    defs.families
        .insert(egui::FontFamily::Name(BOLD_FAMILY.into()), bold_family);

    let mut serif_bold_family: Vec<String> = Vec::new();
    if let Some(key) = &serif_bold_key {
        serif_bold_family.push(key.clone());
    } else {
        serif_bold_family.push("serif-embedded-bold".to_string());
    }
    if let Some(key) = cjk_serif_bold_key.clone().or_else(|| cjk_bold_key.clone()) {
        serif_bold_family.push(key);
    }
    serif_bold_family.extend(bold_fallback_keys.iter().cloned());
    serif_bold_family.push("cjk-embedded-bold-subset".to_string());
    serif_bold_family.push(EMBEDDED_CJK_KEY.to_string());
    serif_bold_family.extend(default_prop.iter().cloned());
    defs.families.insert(
        egui::FontFamily::Name(SERIF_BOLD_FAMILY.into()),
        serif_bold_family,
    );

    let mut mono_bold_family: Vec<String> = Vec::new();
    if let Some(key) = &mono_bold_key {
        mono_bold_family.push(key.clone());
    }
    if let Some(key) = cjk_mono_bold_key.clone().or_else(|| cjk_bold_key.clone()) {
        mono_bold_family.push(key);
    }
    mono_bold_family.extend(bold_fallback_keys.iter().cloned());
    mono_bold_family.push("cjk-embedded-bold-subset".to_string());
    mono_bold_family.push(EMBEDDED_CJK_KEY.to_string());
    mono_bold_family.extend(default_mono.iter().cloned());
    defs.families.insert(
        egui::FontFamily::Name(MONO_BOLD_FAMILY.into()),
        mono_bold_family,
    );

    let t = std::time::Instant::now();
    ctx.set_fonts(defs);
    crate::startup_prof::mark(&format!(
        "cjk_set_fonts {:.1}ms",
        t.elapsed().as_secs_f64() * 1000.0
    ));
}


// ---------------------------------------------------------------------
// Bold faces + non-CJK script fallback (v12)
// ---------------------------------------------------------------------
//
// egui has no synthetic bold and no weight selection: `RichText::
// strong()` only changes colour. True bold therefore needs real
// bold faces registered as their own families (`bold`,
// `serif-bold`, `mono-bold`), which the renderer selects for
// `**bold**` spans and headings. System bold faces are scanned
// (CJK sans/serif/mono bold, Latin sans/serif/mono bold); the
// embedded subsets (Noto Sans CJK SC Bold + DejaVu Serif Bold,
// same coverage as the regular subsets) guarantee bold CJK/Latin
// even with no system fonts at all.
//
// The same scan registers fallback faces for non-CJK scripts
// (Arabic, Hebrew, Devanagari, Thai, …) that used to render as
// tofu despite the system having fonts: candidates are matched by
// file-name pattern and validated against a probe glyph per
// script, then appended to every family. egui/epaint has no bidi
// or OpenType shaping, so Arabic joining, Indic reordering and
// Thai combining marks still render in logical order with
// isolated forms — glyphs are visible and readable letter by
// letter, but not correctly shaped (known egui limitation).

/// egui family name for proportional bold text.
pub const BOLD_FAMILY: &str = "bold";
/// egui family name for serif bold text.
pub const SERIF_BOLD_FAMILY: &str = "serif-bold";
/// egui family name for monospace bold text.
pub const MONO_BOLD_FAMILY: &str = "mono-bold";

/// The bold counterpart of a body font family.
pub fn bold_family_of(family: &egui::FontFamily) -> egui::FontFamily {
    match family {
        egui::FontFamily::Monospace => egui::FontFamily::Name(MONO_BOLD_FAMILY.into()),
        egui::FontFamily::Name(name) if &**name == "serif" => {
            egui::FontFamily::Name(SERIF_BOLD_FAMILY.into())
        }
        _ => egui::FontFamily::Name(BOLD_FAMILY.into()),
    }
}

/// Embedded bold subsets (see `fonts/README.md`): Noto Sans CJK SC
/// Bold (3500-Hanzi coverage; rarer characters fall back to the
/// wider regular embedded subset appended after it) and
/// DejaVu Serif Bold (same coverage as the regular serif subset).
pub(crate) const EMBEDDED_CJK_BOLD: &[u8] = include_bytes!("../fonts/NotoSansCJKsc-Bold-subset.otf");
const EMBEDDED_SERIF_BOLD: &[u8] = include_bytes!("../fonts/DejaVuSerif-Bold-subset.ttf");

/// One validated extra face ready to register.
struct ExtraFont {
    key: String,
    /// Source file (for the scan cache record).
    path: PathBuf,
    data: egui::FontData,
}

/// Everything the bold/script scan found.
#[derive(Default)]
struct ExtraFonts {
    cjk_bold: Option<ExtraFont>,
    cjk_serif_bold: Option<ExtraFont>,
    cjk_mono_bold: Option<ExtraFont>,
    latin_bold: Option<ExtraFont>,
    serif_bold: Option<ExtraFont>,
    mono_bold: Option<ExtraFont>,
    /// Script fallback faces (regular weight), one per script.
    scripts: Vec<ExtraFont>,
    /// Script faces for the bold families (bold weight when the
    /// system has one, otherwise the regular face is reused).
    scripts_bold: Vec<ExtraFont>,
    /// Monochrome emoji + symbol faces (colour emoji fonts have
    /// no outlines ab_glyph can draw, so they are not registered).
    emoji: Option<ExtraFont>,
    symbols: Option<ExtraFont>,
    /// DejaVu Sans: broad symbol/Hebrew/Armenian/Georgian cover.
    dejavu: Option<ExtraFont>,
}

/// Normalised file name for pattern matching (lower-case,
/// separators dropped, extension kept).
fn norm_name(name: &str) -> String {
    name.to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
        .collect()
}

fn is_bold_filename(name: &str) -> bool {
    is_bold_norm(&norm_name(name))
}

fn is_bold_norm(norm: &str) -> bool {
    norm.contains("bold")
        || norm.contains("black")
        || norm.contains("heavy")
        || norm.contains("semibold")
        || norm.contains("demibold")
        || norm.contains("msyhbd")
        || norm.contains("dengb.")
        || norm.contains("malgunbd")
        || norm.contains("yugothb")
        || norm.contains("arialbd")
        || norm.contains("segoeuib")
        || norm.contains("georgiab")
        || norm.contains("timesbd")
        || norm.contains("cambriab")
        || norm.contains("consolab")
        || norm.contains("courbd")
        || norm.ends_with("b.ttf")
            && (norm.contains("arial") || norm.contains("times") || norm.contains("georgia"))
}

/// Scripts with fallback faces: (id, file-name patterns, probe
/// glyph that a usable face must cover). Patterns match the
/// normalised file name; the probe glyph is the real gate, so a
/// generic family (Tahoma, Segoe UI, Nirmala UI…) can serve
/// several scripts when it actually covers them.
const SCRIPTS: &[(&str, &[&str], char)] = &[
    ("arabic", &["arabic", "amiri", "scheherazade", "lateef", "harmattan", "geeza", "naskh", "kufi", "tahoma", "segoeui"], '\u{0627}'),
    ("hebrew", &["hebrew", "david", "frankruehl", "tahoma", "segoeui"], '\u{05d0}'),
    ("devanagari", &["devanagari", "mangal", "nirmala", "kokila", "aparajita"], '\u{0905}'),
    ("bengali", &["bengali", "vrinda", "nirmala"], '\u{0985}'),
    ("tamil", &["tamil", "latha", "vijaya", "nirmala"], '\u{0b85}'),
    ("telugu", &["telugu", "gautami", "vani", "nirmala"], '\u{0c05}'),
    ("kannada", &["kannada", "tunga", "nirmala"], '\u{0c85}'),
    ("malayalam", &["malayalam", "kartika", "nirmala"], '\u{0d05}'),
    ("gujarati", &["gujarati", "shruti", "nirmala"], '\u{0a85}'),
    ("gurmukhi", &["gurmukhi", "raavi", "nirmala"], '\u{0a05}'),
    ("oriya", &["oriya", "kalinga", "nirmala"], '\u{0b05}'),
    ("thai", &["thai", "leelawad", "thonburi", "tahoma", "angsana", "cordia"], '\u{0e01}'),
    ("lao", &["lao", "dokchampa", "leelawad"], '\u{0e81}'),
    ("khmer", &["khmer", "daunpenh", "leelawad"], '\u{1780}'),
    ("myanmar", &["myanmar", "padauk"], '\u{1000}'),
    ("ethiopic", &["ethiopic", "ebrima", "nyala"], '\u{1200}'),
    ("georgian", &["georgian", "sylfaen"], '\u{10d0}'),
    ("armenian", &["armenian", "sylfaen"], '\u{0531}'),
    ("tibetan", &["tibetan", "kailasa", "himalaya"], '\u{0f40}'),
    ("sinhala", &["sinhala", "iskoola", "nirmala"], '\u{0d85}'),
    ("mongolian", &["mongolian"], '\u{1820}'),
    ("syriac", &["syriac", "estrangelo"], '\u{0710}'),
    ("thaana", &["thaana", "mvboli"], '\u{0780}'),
    ("cherokee", &["cherokee", "plantagenet"], '\u{13a0}'),
    ("canadian", &["canadianaboriginal", "euphemia"], '\u{1401}'),
];

fn is_script_filename(norm: &str) -> bool {
    SCRIPTS
        .iter()
        .any(|(_, patterns, _)| patterns.iter().any(|p| norm.contains(p)))
}

/// Preference score for an extra-face candidate; lower is better.
/// `want_bold` flips the weight preference.
#[cfg(test)]
fn extra_font_score(name: &str, want_bold: bool) -> i32 {
    extra_font_score_norm(&norm_name(name), want_bold)
}

fn extra_font_score_norm(norm: &str, want_bold: bool) -> i32 {
    let mut score = 0;
    if is_serif_norm(norm) {
        score += 30;
    }
    let bold = is_bold_norm(norm);
    if want_bold {
        if norm.contains("bold") {
            score -= 10;
        } else if bold {
            score -= 5;
        } else {
            score += 20;
        }
        if norm.contains("black") || norm.contains("heavy") {
            score += 8;
        }
    } else if bold {
        score += 20;
    }
    if norm.contains("light") || norm.contains("thin") {
        score += 15;
    }
    if !want_bold && (norm.contains("medium") || norm.contains("semibold")) {
        score += 6;
    }
    if norm.contains("regular") {
        score -= if want_bold { 0 } else { 6 };
    }
    if norm.contains("italic") || norm.contains("oblique") {
        score += 25;
    }
    if norm.contains("condensed") || norm.contains("narrow") {
        score += 10;
    }
    if norm.contains("notosans") || norm.contains("dejavu") || norm.contains("liberation") {
        score -= 5;
    }
    score
}

/// Directories scanned for bold/script faces: the CJK dirs plus
/// the generic font roots (script faces live in `truetype/noto`
/// on Debian/Ubuntu, `google-noto` on Fedora, …).
fn extra_search_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = cjk_search_dirs(home);
    for d in [
        "/usr/share/fonts/truetype",
        "/usr/share/fonts/opentype",
        "/usr/share/fonts/truetype/noto",
        "/usr/share/fonts/truetype/dejavu",
        "/usr/share/fonts/truetype/liberation",
        "/usr/share/fonts/google-noto",
        "/usr/share/fonts/noto",
    ] {
        let p = PathBuf::from(d);
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

/// Well-known bold/script font files at fixed paths (Windows /
/// macOS, where the names are stable).
fn extra_explicit_files() -> Vec<PathBuf> {
    [
        // Windows bold faces
        r"C:\Windows\Fonts\msyhbd.ttc",
        r"C:\Windows\Fonts\Dengb.ttf",
        r"C:\Windows\Fonts\malgunbd.ttf",
        r"C:\Windows\Fonts\YuGothB.ttc",
        r"C:\Windows\Fonts\arialbd.ttf",
        r"C:\Windows\Fonts\segoeuib.ttf",
        r"C:\Windows\Fonts\georgiab.ttf",
        r"C:\Windows\Fonts\timesbd.ttf",
        r"C:\Windows\Fonts\cambriab.ttf",
        r"C:\Windows\Fonts\consolab.ttf",
        r"C:\Windows\Fonts\courbd.ttf",
        // Windows script faces
        r"C:\Windows\Fonts\tahoma.ttf",
        r"C:\Windows\Fonts\tahomabd.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\ebrima.ttf",
        r"C:\Windows\Fonts\sylfaen.ttf",
        r"C:\Windows\Fonts\david.ttf",
        r"C:\Windows\Fonts\leelawad.ttf",
        r"C:\Windows\Fonts\mangal.ttf",
        r"C:\Windows\Fonts\Nirmala.ttf",
        r"C:\Windows\Fonts\vrinda.ttf",
        r"C:\Windows\Fonts\latha.ttf",
        r"C:\Windows\Fonts\gautami.ttf",
        r"C:\Windows\Fonts\tunga.ttf",
        r"C:\Windows\Fonts\kartika.ttf",
        r"C:\Windows\Fonts\shruti.ttf",
        r"C:\Windows\Fonts\raavi.ttf",
        r"C:\Windows\Fonts\kalinga.ttf",
        r"C:\Windows\Fonts\daunpenh.ttf",
        r"C:\Windows\Fonts\dokchampa.ttf",
        r"C:\Windows\Fonts\nyala.ttf",
        r"C:\Windows\Fonts\himalaya.ttf",
        r"C:\Windows\Fonts\iskoola.ttf",
        r"C:\Windows\Fonts\mongolianbaiti.ttf",
        r"C:\Windows\Fonts\plantagenet.ttf",
        r"C:\Windows\Fonts\euphemia.ttf",
        r"C:\Windows\Fonts\estrangelo.ttf",
        r"C:\Windows\Fonts\mvboli.ttf",
        // macOS
        "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
        "/System/Library/Fonts/Supplemental/Georgia Bold.ttf",
        "/System/Library/Fonts/Supplemental/Times New Roman Bold.ttf",
        "/System/Library/Fonts/Supplemental/Courier New Bold.ttf",
        "/System/Library/Fonts/GeezaPro.ttc",
        "/System/Library/Fonts/Supplemental/DevanagariMT.ttc",
        "/System/Library/Fonts/Supplemental/Thonburi.ttc",
        "/System/Library/Fonts/Supplemental/NotoSansArabic.ttc",
        "/System/Library/Fonts/Supplemental/NotoSansHebrew.ttc",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

/// Could this file name match any bold/script/emoji class? Cheap
/// substring gate so the scan only precomputes flags for the
/// ~third of a big font collection that can possibly match.
fn extra_name_relevant(norm: &str) -> bool {
    is_bold_norm(norm)
        || is_script_filename(norm)
        || is_cjk_norm(norm)
        || [
            "dejavu",
            "liberation",
            "notoemoji",
            "symbols",
            "arial",
            "georgia",
            "times",
            "segoe",
            "ubuntu",
            "roboto",
            "tahoma",
            "helvetica",
            "cambria",
            "consola",
            "courier",
            "menlo",
            "garamond",
            "charter",
            "opensans",
            "sourcesans",
            "lato",
            "inter",
        ]
        .iter()
        .any(|p| norm.contains(p))
}

/// Collect every font file under `dirs` (two levels) plus the
/// explicit files, de-duplicated by file name. Name-only pass:
/// files are loaded/validated per class afterwards, so a huge
/// font collection costs only directory listings.
fn collect_all_font_files(
    dirs: &[PathBuf],
    explicit: &[PathBuf],
    budget: &mut ScanBudget,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    fn walk(
        dir: &Path,
        depth: u32,
        visited: &mut std::collections::HashMap<PathBuf, u32>,
        out: &mut Vec<PathBuf>,
        budget: &mut ScanBudget,
    ) {
        // Specific dirs come before generic roots in the list, so
        // a directory already walked at greater-or-equal depth is
        // skipped when a root walk reaches it again (the Noto
        // folder has ~1800 entries; walking it three times is
        // not free). A directory first reached shallow (as a
        // subdir) is walked again if it is also listed directly,
        // so its own subdirectories are not missed.
        match visited.get(dir) {
            Some(&prev) if prev >= depth => return,
            _ => {
                visited.insert(dir.to_path_buf(), depth);
            }
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            if !budget.tick() {
                return;
            }
            let path = entry.path();
            match entry.file_type() {
                Ok(ft) if ft.is_dir() => {
                    if depth > 0 {
                        walk(&path, depth - 1, visited, out, budget);
                    }
                }
                _ => {
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if (name.ends_with(".ttf")
                        || name.ends_with(".otf")
                        || name.ends_with(".ttc"))
                        && extra_name_relevant(&norm_name(&name))
                    {
                        out.push(path);
                    }
                }
            }
        }
    }
    let mut found = Vec::new();
    let mut visited = std::collections::HashMap::new();
    for dir in dirs {
        if budget.expired() {
            break;
        }
        walk(dir, 2, &mut visited, &mut found, budget);
    }
    for path in explicit {
        if path.is_file() {
            found.push(path.clone());
        }
    }
    let mut seen = std::collections::HashSet::new();
    found.retain(|p| seen.insert(file_name(p).to_ascii_lowercase()));
    let mut visited_dirs: Vec<PathBuf> = visited.into_keys().collect();
    visited_dirs.sort();
    (found, visited_dirs)
}

/// Validate the first candidate (best-first) that covers `probe`,
/// returning it ready to register. At most `cap` full validations;
/// corrupt files are rejected on headers without consuming cap.
/// A file whose name `trust_name` accepts (e.g.
/// `NotoSansArabic-Regular.ttf` for Arabic, or the known
/// Noto CJK collection layout with SC at face 2) skips the glyph
/// probe and uses the returned face index: parsing ~50 script
/// faces and two 17 MB CJK collections just to confirm their
/// names would dominate cold start, and the header check already
/// rejects corrupt files. Unknown collections always probe (the
/// right face index must be found).
fn pick_face(
    candidates: &[PathBuf],
    key_prefix: &str,
    probe: char,
    cap: usize,
    deadline: std::time::Instant,
    trust_name: impl Fn(&str) -> Option<u32>,
) -> Option<ExtraFont> {
    let mut validated = 0;
    for path in candidates {
        if validated >= cap || std::time::Instant::now() > deadline {
            break;
        }
        let Some(mut data) = load_font_data(path) else {
            continue;
        };
        if !font_header_plausible(&data.font) {
            continue;
        }
        if let Some(index) = trust_name(&file_name(path)) {
            data.index = index;
            return Some(ExtraFont {
                key: format!("{key_prefix}-{}", file_name(path)),
                path: path.clone(),
                data,
            });
        }
        validated += 1;
        // First face covering the probe (collections: e.g. the SC
        // face of a CJK bold .ttc, via pick_face_index for CJK).
        let count = ttf_parser::fonts_in_collection(&data.font)
            .unwrap_or(1)
            .max(1)
            .min(16);
        let index = if probe == '中' {
            pick_face_index(&data.font)
        } else {
            (0..count).find(|&i| {
                ttf_parser::Face::parse(&data.font, i)
                    .is_ok_and(|face| face.glyph_index(probe).is_some())
            })
        };
        if let Some(index) = index {
            data.index = index;
            return Some(ExtraFont {
                key: format!("{key_prefix}-{}", file_name(path)),
                path: path.clone(),
                data,
            });
        }
    }
    None
}

/// One collected font file with its name precomputed (the scan
/// filters this list ~50 times; recomputing names per filter
/// would dominate the scan).
struct FontFile {
    path: PathBuf,
    name: String,
    norm: String,
    is_cjk: bool,
    is_serif: bool,
    is_mono: bool,
    is_bold: bool,
    is_script: bool,
    score_regular: i32,
    score_bold: i32,
}

/// Candidates from a pre-sorted list whose normalised name
/// satisfies `pred`, best-first. Sorting happens once per weight
/// in `scan_extra_fonts`; re-sorting per class (~50 classes over
/// a big collection) dominated the scan.
fn candidates_for(
    sorted: &[&FontFile],
    pred: impl Fn(&FontFile) -> bool,
) -> Vec<PathBuf> {
    sorted
        .iter()
        .filter(|f| pred(f))
        .map(|f| f.path.clone())
        .collect()
}

/// Scan for bold faces and script fallback faces. Bounded: name
/// matching over directory listings, then at most a few validated
/// faces per class under a total time budget — the embedded bold
/// subsets cover the worst case, so a slow/huge font collection
/// can never stall cold start.
/// Test entry point: collect, then pick (production goes
/// through [`scan_fonts`], which shares one listing).
#[cfg(test)]
fn scan_extra_fonts(budget: &mut ScanBudget) -> ExtraFonts {
    if std::env::var_os("OPENMD_NO_SYSTEM_CJK").is_some() {
        return ExtraFonts::default();
    }
    let (collected, _, _) = collect_font_paths(budget);
    extra_fonts_from(budget, &collected)
}

fn extra_fonts_from(budget: &ScanBudget, collected: &[PathBuf]) -> ExtraFonts {
    let mut extra = ExtraFonts::default();
    let all: Vec<FontFile> = collected
        .iter()
        .map(|path| {
            let path = path.clone();
            let name = file_name(&path);
            let norm = norm_name(&name);
            FontFile {
                is_cjk: is_cjk_norm(&norm),
                is_serif: is_serif_norm(&norm),
                is_mono: norm.contains("mono"),
                is_bold: is_bold_norm(&norm),
                is_script: is_script_filename(&norm),
                score_regular: extra_font_score_norm(&norm, false),
                score_bold: extra_font_score_norm(&norm, true),
                path,
                name,
                norm,
            }
        })
        .collect();
    // Shared hard deadline with the CJK/serif scans.
    let deadline = budget.deadline;
    // Sort once per weight; candidates_for only filters.
    let mut by_bold: Vec<&FontFile> = all.iter().collect();
    by_bold.sort_by(|a, b| {
        a.score_bold
            .cmp(&b.score_bold)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    let mut by_regular: Vec<&FontFile> = all.iter().collect();
    by_regular.sort_by(|a, b| {
        a.score_regular
            .cmp(&b.score_regular)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    // CJK bold faces (sans / serif / mono).
    extra.cjk_bold = pick_face(
        &candidates_for(&by_bold, |f| {
            f.is_cjk && f.is_bold && !f.is_serif && !f.is_mono
        }),
        "cjk-bold",
        '中',
        8,
        deadline,
        |name| {
            let norm = norm_name(name);
            if norm.contains("notosanscjk") || norm.contains("notoserifcjk") {
                Some(2) // Noto CJK collections: SC face at index 2
            } else if norm.contains("msyhbd") || norm.contains("dengb") {
                Some(0)
            } else {
                None
            }
        },
    );
    extra.cjk_serif_bold = pick_face(
        &candidates_for(&by_bold, |f| f.is_cjk && f.is_bold && f.is_serif),
        "cjk-serif-bold",
        '中',
        8,
        deadline,
        |name| {
            let norm = norm_name(name);
            if norm.contains("notosanscjk") || norm.contains("notoserifcjk") {
                Some(2) // Noto CJK collections: SC face at index 2
            } else if norm.contains("msyhbd") || norm.contains("dengb") {
                Some(0)
            } else {
                None
            }
        },
    );
    extra.cjk_mono_bold = pick_face(
        &candidates_for(&by_bold, |f| f.is_cjk && f.is_bold && f.is_mono),
        "cjk-mono-bold",
        '中',
        8,
        deadline,
        |name| {
            let norm = norm_name(name);
            if norm.contains("notosanscjk") || norm.contains("notoserifcjk") {
                Some(2) // Noto CJK collections: SC face at index 2
            } else if norm.contains("msyhbd") || norm.contains("dengb") {
                Some(0)
            } else {
                None
            }
        },
    );
    // Latin bold faces.
    extra.latin_bold = pick_face(
        &candidates_for(&by_bold, |f| {
            f.is_bold
                && !f.is_cjk
                && !f.is_serif
                && !f.is_mono
                && !f.is_script
                && !f.norm.contains("condensed")
                && !f.norm.contains("italic")
                && [
                    "dejavu", "liberation", "notosans", "arial", "helvetica", "segoe",
                    "ubuntu", "roboto", "opensans", "sourcesans", "lato", "inter",
                    "notosansdisplay",
                ]
                .iter()
                .any(|p| f.norm.contains(p))
        }),
        "latin-bold",
        'A',
        8,
        deadline,
        |name| is_bold_filename(name).then_some(0),
    );
    extra.serif_bold = pick_face(
        &candidates_for(&by_bold, |f| {
            // Must actually be a serif face: the old pattern
            // list matched DejaVuSans-Bold ("dejavu") and
            // registered it as the serif bold, so serif-theme
            // headings rendered in sans bold.
            f.is_bold
                && !f.is_cjk
                && !f.is_script
                && !f.norm.contains("italic")
                && !f.norm.contains("condensed")
                && (f.is_serif
                    || [
                        "georgia", "times", "cambria", "garamond", "charter",
                    ]
                    .iter()
                    .any(|p| f.norm.contains(p)))
                && [
                    "dejavuserif", "liberationserif", "notoserif", "georgia",
                    "times", "cambria", "garamond", "charter",
                ]
                .iter()
                .any(|p| f.norm.contains(p))
        }),
        "serif-bold",
        'A',
        8,
        deadline,
        |name| is_bold_filename(name).then_some(0),
    );
    extra.mono_bold = pick_face(
        &candidates_for(&by_bold, |f| {
            f.is_bold && f.is_mono && !f.is_cjk && !f.norm.contains("italic")
        }),
        "mono-bold",
        'A',
        8,
        deadline,
        |name| is_bold_filename(name).then_some(0),
    );
    // Script fallback faces, regular + bold.
    for (id, patterns, probe) in SCRIPTS {
        if std::time::Instant::now() > deadline {
            break;
        }
        let regular = pick_face(
            &candidates_for(&by_regular, |f| {
                patterns.iter().any(|p| f.norm.contains(p))
            }),
            &format!("script-{id}"),
            *probe,
            6,
            deadline,
            |name| norm_name(name).contains(patterns[0]).then_some(0),
        );
        if let Some(face) = regular {
            extra.scripts.push(face);
        }
        let bold = pick_face(
            &candidates_for(&by_bold, |f| {
                f.is_bold && patterns.iter().any(|p| f.norm.contains(p))
            }),
            &format!("script-{id}-bold"),
            *probe,
            4,
            deadline,
            |name| norm_name(name).contains(patterns[0]).then_some(0),
        );
        if let Some(face) = bold {
            extra.scripts_bold.push(face);
        }
    }
    // Emoji (monochrome only) + symbols + DejaVu Sans.
    extra.emoji = pick_face(
        &candidates_for(&by_regular, |f| {
            f.norm.contains("notoemoji") && !f.norm.contains("color")
        }),
        "emoji",
        '😀',
        4,
        deadline,
        |_| None,
    );
    extra.symbols = pick_face(
        &candidates_for(&by_regular, |f| {
            f.norm.contains("notosanssymbols") || f.norm.contains("notosansmath")
        }),
        "symbols",
        '★',
        4,
        deadline,
        |name| norm_name(name).contains("symbols").then_some(0),
    );
    extra.dejavu = pick_face(
        &candidates_for(&by_regular, |f| {
            f.norm.contains("dejavusans") && !f.is_bold && !f.is_mono
        }),
        "dejavu",
        '★',
        4,
        deadline,
        |name| norm_name(name).contains("dejavusans").then_some(0),
    );
    extra
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_scan_cache_roundtrip_and_invalidation() {
        // Build a record over a temp font dir holding a real font
        // (the embedded serif subset bytes), then verify load,
        // directory-change invalidation and file-change
        // invalidation.
        let dir = std::env::temp_dir().join(format!(
            "openmd-fontcache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let font_path = dir.join("FakeCJK-Regular.ttf");
        std::fs::write(&font_path, EMBEDDED_SERIF).unwrap();
        let fonts = vec![CjkFont {
            key: "cjk-FakeCJK-Regular.ttf".to_string(),
            path: font_path.clone(),
            data: load_font_data(&font_path).unwrap(),
            is_mono: false,
            is_serif: false,
        }];
        let record = serde_json::json!({
            "version": 2,
            "env_dirs": std::env::var("OPENMD_CJK_FONT_DIRS").unwrap_or_default(),
            "home": font_home().map(|h| h.to_string_lossy().into_owned()),
            "dirs": [{
                "path": dir.to_string_lossy(),
                "mtime": mtime_key(&dir),
            }],
            "explicit": [],
            "fonts": fonts.iter().map(|f| {
                let mut rec = face_record(&f.key, &f.path, f.data.index).unwrap();
                rec["mono"] = serde_json::json!(f.is_mono);
                rec["serif"] = serde_json::json!(f.is_serif);
                rec
            }).collect::<Vec<_>>(),
            "serif": null,
            "extra": {
                "cjk_bold": null, "cjk_serif_bold": null,
                "cjk_mono_bold": null, "latin_bold": null,
                "serif_bold": null, "mono_bold": null,
                "emoji": null, "symbols": null, "dejavu": null,
                "scripts": [], "scripts_bold": [],
            },
        });
        let loaded = load_font_cache_record(&record).expect("cache hit");
        assert_eq!(loaded.fonts.len(), 1);
        assert_eq!(loaded.fonts[0].key, "cjk-FakeCJK-Regular.ttf");
        // A new file in a visited directory invalidates (mtime).
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("Another.ttf"), EMBEDDED_SERIF).unwrap();
        assert!(
            load_font_cache_record(&record).is_none(),
            "directory change must invalidate"
        );
        // Corrupt / wrong-version records never load.
        assert!(load_font_cache_record(&serde_json::json!({"version": 99})).is_none());
        assert!(load_font_cache_record(&serde_json::json!({})).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn embedded_serif_subset_parses_and_covers() {
        assert!(
            EMBEDDED_SERIF.len() < 120_000,
            "embedded serif is {} bytes",
            EMBEDDED_SERIF.len()
        );
        let face = ttf_parser::Face::parse(EMBEDDED_SERIF, 0)
            .expect("embedded serif subset must parse as a TTF");
        for ch in ['A', 'z', 'é', 'ß', 'α', 'Ω', 'π', '“', '”', '—', '€', '∑', '≤'] {
            assert!(
                face.glyph_index(ch).is_some(),
                "embedded serif missing glyph for {ch:?}"
            );
        }
        // No CJK in the subset by design: the CJK fallback after it
        // in the family covers Chinese.
        assert!(face.glyph_index('中').is_none());
    }

    #[test]
    fn embedded_cjk_subset_covers_common_hanzi_for_gui() {
        // The GUI last-resort fallback: same bytes as the PDF
        // subset. Must parse in ab_glyph (what epaint uses) and
        // produce real outlines for common Hanzi, not .notdef.
        let data = crate::export::EMBEDDED_CJK_FONT;
        assert!(data.len() < 2_000_000, "subset is {} bytes", data.len());
        assert_eq!(pick_face_index(data), Some(0));
        use ab_glyph::{Font, FontRef, ScaleFont};
        let font = FontRef::try_from_slice(data).expect("subset must parse in ab_glyph");
        let scaled = font.as_scaled(24.0);
        // Common Hanzi plus GB2312 rare characters and name
        // characters outside GB2312 (v13 expansion).
        for ch in "中文测试字体显示你好世界学习编辑器丌丕亳喆堃垚玥璟龘".chars() {
            let id = scaled.glyph_id(ch);
            assert_ne!(id.0, 0, "embedded CJK subset missing glyph for {ch}");
            assert!(
                font.outline_glyph(id.with_scale(24.0)).is_some(),
                "embedded CJK subset has no outline for {ch}"
            );
        }
    }

    #[test]
    fn cjk_filename_matching_across_distros_and_platforms() {
        for name in [
            "NotoSansCJK-Regular.ttc",
            "NotoSerifCJK-Bold.ttc",
            "NotoSansMonoCJKsc-Regular.otf",
            "NotoSansCJKsc-Regular.otf",
            "NotoSansSC-Regular.otf",
            "NotoSerifSC-Bold.otf",
            "SourceHanSansSC-Regular.otf",
            "SourceHanSerifCN-Regular.otf",
            "Source Han Sans SC Regular.otf",
            "wqy-microhei.ttc",
            "wqy-zenhei.ttc",
            "uming.ttc",
            "ukai.ttc",
            "msyh.ttc",
            "msyhl.ttc",
            "simsun.ttc",
            "simhei.ttf",
            "Deng.ttf",
            "malgun.ttf",
            "YuGothM.ttc",
            "PingFang.ttc",
            "Hiragino Sans GB.ttc",
            "STHeiti Medium.ttc",
            "Songti.ttc",
        ] {
            assert!(is_cjk_font_filename(name), "should match: {name}");
        }
        for name in [
            "DejaVuSans.ttf",
            "DejaVuSerif.ttf",
            "NotoSans-Regular.ttf",
            "NotoSerif-Regular.ttf",
            "LiberationSans-Regular.ttf",
            "Ubuntu-R.ttf",
            "Roboto-Regular.ttf",
            "NotoSansCJK-Regular.txt",
            "fonts.dir",
        ] {
            assert!(!is_cjk_font_filename(name), "should not match: {name}");
        }
    }

    #[test]
    fn cjk_score_prefers_sans_regular() {
        let regular = cjk_font_score("NotoSansCJK-Regular.ttc");
        assert!(regular < cjk_font_score("NotoSansCJK-Bold.ttc"));
        assert!(regular < cjk_font_score("NotoSansCJK-Light.ttc"));
        assert!(regular < cjk_font_score("NotoSerifCJK-Regular.ttc"));
        assert!(regular < cjk_font_score("wqy-microhei.ttc"));
        assert!(
            cjk_font_score("NotoSansCJKsc-Regular.otf")
                < cjk_font_score("NotoSansCJKjp-Regular.otf")
        );
        assert!(cjk_font_score("msyh.ttc") < cjk_font_score("simsun.ttc"));
    }

    #[test]
    fn search_dirs_cover_distros_and_user_folders() {
        let home = Path::new("/home/tester");
        let dirs = cjk_search_dirs(Some(home));
        for expected in [
            "/usr/share/fonts/opentype/noto",
            "/usr/share/fonts/noto-cjk",
            "/usr/share/fonts/google-noto-cjk",
            "/usr/share/fonts/truetype/wqy",
            "/usr/share/fonts/adobe-source-han-sans",
            "/usr/local/share/fonts",
            "/System/Library/Fonts",
            "/home/tester/.local/share/fonts",
            "/home/tester/.fonts",
            "/home/tester/Library/Fonts",
        ] {
            assert!(
                dirs.iter().any(|d| d == Path::new(expected)),
                "missing search dir {expected}"
            );
        }
        let explicit = cjk_explicit_files();
        for expected in [
            r"C:\Windows\Fonts\msyh.ttc",
            r"C:\Windows\Fonts\simsun.ttc",
            r"C:\Windows\Fonts\simhei.ttf",
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
        ] {
            assert!(
                explicit.iter().any(|p| p == Path::new(expected)),
                "missing explicit candidate {expected}"
            );
        }
    }

    #[test]
    fn collect_candidates_recurses_sorts_and_dedupes() {
        // Simulate an Arch layout + a user folder with a duplicate.
        let base = std::env::temp_dir().join(format!("openmd-cjk-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let arch = base.join("noto-cjk");
        let user = base.join("user/noto");
        std::fs::create_dir_all(&arch).unwrap();
        std::fs::create_dir_all(&user).unwrap();
        for p in [
            arch.join("NotoSansCJK-Bold.ttc"),
            arch.join("NotoSansCJK-Regular.ttc"),
            arch.join("NotoSerifCJK-Regular.ttc"),
            arch.join("DejaVuSans.ttf"),
            user.join("NotoSansCJK-Regular.ttc"),
            user.join("wqy-microhei.ttc"),
        ] {
            std::fs::write(&p, b"dummy").unwrap();
        }
        let found = collect_cjk_candidates(&[base.join("noto-cjk"), base.join("user")], &[]);
        let names: Vec<String> = found.iter().map(|p| file_name(p)).collect();
        assert_eq!(
            names,
            vec![
                "NotoSansCJK-Regular.ttc",
                // Regular-weight WenQuanYi before a Bold face:
                // egui picks the first covering face, so weight
                // order matters more than family prestige.
                "wqy-microhei.ttc",
                "NotoSansCJK-Bold.ttc",
                "NotoSerifCJK-Regular.ttc",
            ]
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cjk_candidates_from_shared_listing_match_collect() {
        // The single-walk production path derives CJK candidates
        // from the shared listing; it must filter, sort and
        // de-duplicate exactly like the dedicated collect.
        let collected: Vec<PathBuf> = [
            "/fonts/noto/NotoSansCJK-Bold.ttc",
            "/fonts/noto/NotoSansCJK-Regular.ttc",
            "/fonts/noto/NotoSerifCJK-Regular.ttc",
            "/fonts/dejavu/DejaVuSans.ttf",
            "/home/u/.fonts/NotoSansCJK-Regular.ttc",
            "/fonts/wqy/wqy-microhei.ttc",
            "/fonts/noto/NotoSansArabic-Regular.ttf",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let names: Vec<String> = cjk_candidates_from(&collected)
            .iter()
            .map(|p| file_name(p))
            .collect();
        assert_eq!(
            names,
            vec![
                "NotoSansCJK-Regular.ttc",
                "wqy-microhei.ttc",
                "NotoSansCJK-Bold.ttc",
                "NotoSerifCJK-Regular.ttc",
            ]
        );
    }

    #[test]
    fn pick_face_index_validates_and_prefers_sc() {
        assert_eq!(pick_face_index(b"not a font at all"), None);
        assert_eq!(pick_face_index(&[]), None);
        // A Latin-only font is rejected (name-pattern false hit).
        assert_eq!(pick_face_index(EMBEDDED_SERIF), None);
        // Real system collection, when present: must pick a usable
        // face, and the SC face when the collection has one.
        let ttc = Path::new("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc");
        if let Ok(data) = std::fs::read(ttc) {
            let index = pick_face_index(&data).expect("system CJK ttc must be usable");
            let face = ttf_parser::Face::parse(&data, index).unwrap();
            assert!(face.glyph_index('中').is_some());
            let family = face
                .names()
                .into_iter()
                .filter(|n| n.name_id == ttf_parser::name_id::FAMILY)
                .filter_map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                family.contains("SC"),
                "expected SC face from collection, got {family:?} (index {index})"
            );
            // ab_glyph (epaint's parser) must accept the collection
            // at that index too — this is the .ttc support check.
            use ab_glyph::{Font, FontRef};
            let font = FontRef::try_from_slice_and_index(&data, index)
                .expect("ab_glyph must parse the .ttc at the picked index");
            assert_ne!(font.glyph_id('中').0, 0);
        }
    }

    #[test]
    fn header_check_rejects_truncated_and_fake_fonts() {
        assert!(!font_header_plausible(b""));
        assert!(!font_header_plausible(b"not a font at all........"));
        assert!(font_header_plausible(EMBEDDED_SERIF));
        assert!(font_header_plausible(crate::export::EMBEDDED_CJK_FONT));
        // Truncated real fonts (partial downloads) are rejected
        // from headers alone, at any truncation point.
        let real = crate::export::EMBEDDED_CJK_FONT;
        for cut in [16, 100, 1000, real.len() / 2] {
            assert!(!font_header_plausible(&real[..cut]), "cut {cut}");
        }
        // A .ttc header pointing outside the file is rejected.
        let mut fake_ttc = b"ttcf".to_vec();
        fake_ttc.extend_from_slice(&[0, 1, 0, 0]); // version
        fake_ttc.extend_from_slice(&1u32.to_be_bytes()); // 1 face
        fake_ttc.extend_from_slice(&4096u32.to_be_bytes()); // bogus offset
        fake_ttc.resize(8192, 0);
        assert!(!font_header_plausible(&fake_ttc));
    }

    #[test]
    fn scan_reaches_real_font_behind_many_fakes() {
        // 200 corrupt candidates sorting before the real font
        // must neither blow the time budget nor hide it: header
        // rejects do not consume the validation cap.
        let base = std::env::temp_dir().join(format!("openmd-cjk-fakes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let truncated = &crate::export::EMBEDDED_CJK_FONT[..4096];
        for i in 0..200 {
            std::fs::write(base.join(format!("NotoSansCJK-Aaa{i:03}.ttc")), truncated).unwrap();
        }
        std::fs::write(
            base.join("NotoSansCJK-Zzz.ttf"),
            crate::export::EMBEDDED_CJK_FONT,
        )
        .unwrap();
        let candidates = collect_cjk_candidates(std::slice::from_ref(&base), &[]);
        assert_eq!(candidates.len(), 201);
        let t = std::time::Instant::now();
        let fonts = validate_cjk_candidates(candidates);
        assert_eq!(fonts.len(), 1, "real font behind fakes is found");
        assert_eq!(fonts[0].key, "cjk-NotoSansCJK-Zzz.ttf");
        assert!(
            t.elapsed() < std::time::Duration::from_secs(2),
            "fake scan took {:?}",
            t.elapsed()
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn embedded_bold_subsets_parse_and_cover() {
        // CJK bold subset: same coverage contract as the regular
        // subset, true bold outlines for common Hanzi + Latin.
        assert!(EMBEDDED_CJK_BOLD.len() < 2_000_000);
        assert_eq!(pick_face_index(EMBEDDED_CJK_BOLD), Some(0));
        use ab_glyph::{Font, FontRef};
        let font = FontRef::try_from_slice(EMBEDDED_CJK_BOLD).expect("bold subset parses");
        for ch in "中文粗体标题测试Abc123".chars() {
            assert_ne!(font.glyph_id(ch).0, 0, "bold subset missing {ch}");
            assert!(
                font.outline_glyph(font.glyph_id(ch).with_scale(24.0)).is_some(),
                "bold subset has no outline for {ch}"
            );
        }
        // Serif bold subset mirrors the regular serif coverage.
        assert!(EMBEDDED_SERIF_BOLD.len() < 120_000);
        let face = ttf_parser::Face::parse(EMBEDDED_SERIF_BOLD, 0).expect("serif bold parses");
        for ch in ['A', 'z', 'é', 'α', 'π', '€'] {
            assert!(face.glyph_index(ch).is_some(), "serif bold missing {ch}");
        }
        assert!(face.glyph_index('中').is_none());
    }

    #[test]
    fn bold_filename_detection() {
        for name in [
            "NotoSansCJK-Bold.ttc",
            "NotoSerifCJK-Bold.ttc",
            "DejaVuSans-Bold.ttf",
            "msyhbd.ttc",
            "Dengb.ttf",
            "arialbd.ttf",
            "segoeuib.ttf",
            "NotoSansArabic-Bold.ttf",
        ] {
            assert!(is_bold_filename(name), "should be bold: {name}");
        }
        for name in [
            "NotoSansCJK-Regular.ttc",
            "DejaVuSans.ttf",
            "msyh.ttc",
            "NotoSansArabic-Regular.ttf",
        ] {
            assert!(!is_bold_filename(name), "should not be bold: {name}");
        }
        // Regular preferred for regular, bold for bold.
        assert!(
            extra_font_score("NotoSansArabic-Regular.ttf", false)
                < extra_font_score("NotoSansArabic-Bold.ttf", false)
        );
        assert!(
            extra_font_score("NotoSansArabic-Bold.ttf", true)
                < extra_font_score("NotoSansArabic-Regular.ttf", true)
        );
    }

    #[test]
    fn script_scan_finds_system_faces() {
        // On a system with the Noto script fonts installed, the
        // scan must find at least Arabic/Hebrew/Devanagari/Thai
        // (the tofu scripts from REMAINING.md) plus CJK/Latin bold.
        if !Path::new("/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf").exists() {
            return;
        }
        let extra = scan_extra_fonts(&mut ScanBudget::new(std::time::Duration::from_secs(10)));
        let keys: Vec<&str> = extra.scripts.iter().map(|f| f.key.as_str()).collect();
        for script in ["arabic", "hebrew", "devanagari", "thai", "bengali", "tamil"] {
            assert!(
                keys.iter().any(|k| k.starts_with(&format!("script-{script}-"))),
                "missing {script} face in {keys:?}"
            );
        }
        assert!(extra.cjk_bold.is_some(), "system CJK bold found");
        assert!(extra.latin_bold.is_some(), "system Latin bold found");
        assert!(extra.serif_bold.is_some(), "system serif bold found");
        assert!(!extra.scripts_bold.is_empty(), "script bold faces found");
    }

    #[test]
    fn bold_family_mapping() {
        assert_eq!(
            bold_family_of(&egui::FontFamily::Proportional),
            egui::FontFamily::Name(BOLD_FAMILY.into())
        );
        assert_eq!(
            bold_family_of(&egui::FontFamily::Name("serif".into())),
            egui::FontFamily::Name(SERIF_BOLD_FAMILY.into())
        );
        assert_eq!(
            bold_family_of(&egui::FontFamily::Monospace),
            egui::FontFamily::Name(MONO_BOLD_FAMILY.into())
        );
    }

    #[test]
    fn bold_fallback_appends_regular_script_faces() {
        // Some scripts have bold faces, others only regular: bold
        // families must keep the regular ones as appended fallback
        // instead of dropping them (tofu in bold text).
        let bold = vec!["script-arabic-bold".to_string()];
        let regular = vec![
            "script-arabic".to_string(),
            "script-hebrew".to_string(),
        ];
        assert_eq!(
            merge_bold_fallback(&bold, &regular),
            vec!["script-arabic-bold", "script-arabic", "script-hebrew"]
        );
        assert_eq!(merge_bold_fallback(&[], &regular), regular);
        assert_eq!(merge_bold_fallback(&bold, &[]), bold);
    }

    #[test]
    fn scan_budget_bounds_collection() {
        // Expired budget: collection stops instead of walking the
        // whole tree.
        let mut budget = ScanBudget {
            deadline: std::time::Instant::now() - std::time::Duration::from_secs(1),
            entries_left: 30_000,
        };
        assert!(budget.expired());
        let found = collect_cjk_candidates_budgeted(
            &[PathBuf::from("/usr/share/fonts")],
            &[],
            &mut budget,
        );
        assert!(found.is_empty());
        // Entry cap ticks down to exhaustion.
        let mut budget = ScanBudget {
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(60),
            entries_left: 3,
        };
        assert!(budget.tick() && budget.tick() && budget.tick());
        assert!(!budget.tick());
        assert!(budget.expired());
    }
}
