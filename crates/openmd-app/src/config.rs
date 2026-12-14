//! App configuration: `config.json` in the platform config directory
//! (see [`config_dir`]).
//!
//! Own file, written by the app crate only. Extension switches mirror
//! `openmd_markdown::Extensions`.
//!
//! Defaults have two layers (v18): `Config::default()` is the
//! new-install default (no config file at all — extensions on,
//! font size 14, code line numbers off, welcome document not yet
//! shown), while the `#[serde(default = …)]` fallbacks used when
//! an *existing* config file omits a field keep the pre-v18 values
//! (extensions off, font size 15, line numbers on, welcome already
//! seen). Changing the new-install defaults therefore never
//! rewrites or overrides a setting an existing user already has —
//! a field they never touched in a partial/hand-edited file also
//! keeps its old value instead of silently flipping.

use openmd_markdown::Extensions;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// User configuration, persisted as JSON.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Theme name: "Github" or "Night".
    #[serde(default = "default_theme")]
    pub theme: String,
    /// Base editor font size in points. New installs start at 14;
    /// an existing config without the field keeps the old 15.
    #[serde(default = "legacy_font_size")]
    pub font_size: f32,
    /// Autosave interval in minutes; 0 disables timed autosave.
    #[serde(default = "default_autosave_minutes")]
    pub autosave_minutes: u64,
    /// Markdown extension switches. New installs start with all
    /// six on; an existing config that omits a switch keeps it off
    /// (the pre-v18 default it was written under).
    #[serde(default, deserialize_with = "deserialize_extensions")]
    pub extensions: Extensions,
    /// Show line numbers in fenced code blocks. New installs start
    /// with them off (Typora); an existing config without the
    /// field keeps the old on.
    #[serde(default = "default_true")]
    pub code_line_numbers: bool,
    /// The first-run welcome document has been shown. New installs
    /// start `false`; an existing config without the field counts
    /// as already seen, so upgrading users are never greeted.
    #[serde(default = "default_true")]
    pub welcome_shown: bool,
    /// Use a relative path when inserting a local image (Typora setting).
    #[serde(default)]
    pub image_use_relative_path: bool,
    /// Copy inserted images into this folder (relative to the document
    /// folder) when set; also written to YAML as `typora-copy-images-to`.
    #[serde(default)]
    pub image_copy_to_folder: Option<String>,
    /// Upload inserted images via PicGo (http://127.0.0.1:36677/upload)
    /// when set. PicGo must be running; otherwise insertion falls back
    /// to the local path with a status message.
    #[serde(default)]
    pub image_upload_on_insert: bool,
    // -- v4: settings-panel fields (all #[serde(default)] so v1–v3
    // config files keep loading) --------------------------------------
    /// UI language code ("en" or "zh-CN"). The default follows the
    /// system locale (Chinese locale → zh-CN, anything else → en);
    /// see `crate::i18n::detect_system_lang`.
    #[serde(default = "default_language")]
    pub language: String,
    /// Reopen the last document at startup.
    #[serde(default = "default_true")]
    pub restore_session: bool,
    /// Last opened document (for session restore).
    #[serde(default)]
    pub last_file: Option<String>,
    /// Recently opened documents, most recent first (File → Recent
    /// Files). Capped at `RECENT_FILES_CAP`; entries whose file has
    /// disappeared are pruned when the menu is shown.
    #[serde(default)]
    pub recent_files: Vec<String>,
    /// Hide the menu bar automatically; it reappears when the pointer
    /// touches the top edge of the window.
    #[serde(default)]
    pub auto_hide_menu_bar: bool,
    /// Confirm before quitting with unsaved changes (Save / Don't
    /// save / Cancel dialog).
    #[serde(default)]
    pub confirm_on_exit: bool,
    /// Default font family: "standard" | "serif" | "sansSerif" |
    /// "monospace" (Typora `defaultFontFamily`). Applies to document
    /// body text.
    #[serde(default = "default_font_family")]
    pub default_font_family: String,
    /// Line height multiplier for document text.
    #[serde(default = "default_line_height")]
    pub line_height: f32,
    /// Tab width in spaces: Tab key inserts this many spaces in the
    /// editors, and tabs in code blocks render at this width.
    #[serde(default = "default_tab_width")]
    pub tab_width: u8,
    /// Auto-pair brackets/quotes while typing.
    #[serde(default = "default_true")]
    pub auto_pair_brackets: bool,
    /// Smart punctuation: --/---/... and curly quotes while typing.
    #[serde(default)]
    pub smart_punctuation: bool,
    /// Spell checking (Hunspell; built-in en_US plus any system /
    /// user dictionaries discovered by `crate::spell`).
    #[serde(default)]
    pub spellcheck: bool,
    /// Spellcheck dictionary language (Hunspell stem, e.g. "en_US",
    /// "de_DE"). Old config files without this field load as en_US.
    #[serde(default = "default_spell_language")]
    pub spell_language: String,
    /// First-line indent (2 em) for paragraphs.
    #[serde(default)]
    pub first_line_indent: bool,
    /// Default folder for HTML/PDF exports; document folder when unset.
    #[serde(default)]
    pub export_folder: Option<String>,
    /// Include theme styles in PDF export; off renders plain
    /// black-on-white.
    #[serde(default = "default_true")]
    pub pdf_include_styles: bool,
    /// Show the floating format toolbar when text is selected.
    #[serde(default = "default_true")]
    pub floating_toolbar: bool,
    /// Editor zoom factor (0.5–3.0), persisted across restarts.
    #[serde(default = "default_zoom")]
    pub zoom: f32,
    /// Show hidden (dot-prefixed) files in the sidebar file tree.
    #[serde(default)]
    pub show_hidden_files: bool,
    /// HTML export local images: "embed" (data: URI, default),
    /// "copy" (into `<stem>_assets/` beside the HTML), or "keep"
    /// (src verbatim, root-url still rewritten when resolvable).
    #[serde(default = "default_html_image_mode")]
    pub html_image_mode: String,
    /// Sanitise raw HTML / dangerous URLs in HTML & Pandoc export.
    /// Off is explicit verbatim passthrough (XSS surface in the
    /// exported file); default on.
    #[serde(default = "default_true")]
    pub html_sanitize: bool,
    /// PDF page size: "A4" | "A5" | "Letter" | "Legal".
    #[serde(default = "default_pdf_page_size")]
    pub pdf_page_size: String,
    /// PDF margin in millimetres (clamped 5..=50 at export).
    #[serde(default = "default_pdf_margin_mm")]
    pub pdf_margin_mm: f32,
    /// PDF page numbers in the footer.
    #[serde(default)]
    pub pdf_page_numbers: bool,
    /// PDF header template ({title} {page} {pages}); empty = none.
    #[serde(default)]
    pub pdf_header: String,
    /// PDF footer template ({title} {page} {pages}); empty = none
    /// (page numbers still print when enabled).
    #[serde(default)]
    pub pdf_footer: String,
    /// Image uploader: "picgo" or "custom".
    #[serde(default = "default_image_uploader")]
    pub image_uploader: String,
    /// Custom uploader command; `{path}` is replaced by the image
    /// path (appended when absent). Stdout's first http(s) URL wins.
    #[serde(default)]
    pub image_uploader_command: String,
    /// Export with Previous: last export kind
    /// ("html"|"html-plain"|"pdf"|"png"|"pandoc"), writer and path.
    #[serde(default)]
    pub last_export_kind: Option<String>,
    #[serde(default)]
    pub last_export_writer: Option<String>,
    #[serde(default)]
    pub last_export_path: Option<String>,
    // -- v19-c: window / sidebar restore -------------------------
    /// Last window inner size in points (`None` = default
    /// 1100x750). Sanitised on load: absurd values from a
    /// hand-edited file or a vanished monitor cannot strand the
    /// window off-screen or at a useless size.
    #[serde(default)]
    pub window_width: Option<f32>,
    #[serde(default)]
    pub window_height: Option<f32>,
    /// Last window outer position in points. Negative values are
    /// legitimate (monitor left of / above the primary).
    #[serde(default)]
    pub window_x: Option<f32>,
    #[serde(default)]
    pub window_y: Option<f32>,
    #[serde(default)]
    pub window_maximized: bool,
    /// Sidebar open state + width, restored at startup.
    #[serde(default)]
    pub sidebar_open: bool,
    #[serde(default)]
    pub sidebar_width: Option<f32>,
}

fn default_theme() -> String {
    "Github".to_string()
}

/// New-install base font size (v18, user-chosen 14).
pub const DEFAULT_FONT_SIZE: f32 = 14.0;

/// Font size an existing config without the field keeps (pre-v18).
fn legacy_font_size() -> f32 {
    15.0
}

fn default_autosave_minutes() -> u64 {
    5
}

/// A partial `extensions` object (`{"highlight": true}`) keeps the
/// switches it names and defaults the rest to off — the pre-v18
/// default an existing file was written under — instead of failing
/// the whole config parse or flipping unnamed switches on.
fn deserialize_extensions<'de, D>(deserializer: D) -> Result<Extensions, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize, Default)]
    struct Partial {
        #[serde(default)]
        inline_math: Option<bool>,
        #[serde(default)]
        subscript: Option<bool>,
        #[serde(default)]
        superscript: Option<bool>,
        #[serde(default)]
        highlight: Option<bool>,
        #[serde(default)]
        diagrams: Option<bool>,
        #[serde(default)]
        callouts: Option<bool>,
    }
    // `null` for the whole object or one switch (hand-edited
    // config) means "not set", i.e. the legacy off — not a
    // corrupt config that discards every other setting.
    let p = Option::<Partial>::deserialize(deserializer)?.unwrap_or_default();
    Ok(Extensions {
        inline_math: p.inline_math.unwrap_or(false),
        subscript: p.subscript.unwrap_or(false),
        superscript: p.superscript.unwrap_or(false),
        highlight: p.highlight.unwrap_or(false),
        diagrams: p.diagrams.unwrap_or(false),
        callouts: p.callouts.unwrap_or(false),
    })
}

fn default_language() -> String {
    crate::i18n::detect_system_lang().code().to_string()
}

fn default_spell_language() -> String {
    crate::spell::DEFAULT_SPELL_LANGUAGE.to_string()
}

fn default_html_image_mode() -> String { "embed".to_string() }
fn default_pdf_page_size() -> String { "A4".to_string() }
fn default_pdf_margin_mm() -> f32 { 20.0 }
fn default_image_uploader() -> String { "picgo".to_string() }

fn default_true() -> bool {
    true
}

fn default_font_family() -> String {
    "standard".to_string()
}

fn default_line_height() -> f32 {
    1.6
}

fn default_zoom() -> f32 {
    1.0
}

fn default_tab_width() -> u8 {
    4
}

impl Config {
    /// Clamp hand-edited / damaged numeric values into the ranges the
    /// UI can actually render. A `font_size` of 1e30 in config.json
    /// used to hang startup with ~1 GiB of galley allocations and no
    /// window ever appearing (v17-c); non-finite values fall back to
    /// the defaults. Called on every load, so a bad file can never
    /// wedge the app — the user's other settings survive.
    pub fn sanitize(&mut self) {
        fn clamp_finite(v: f32, lo: f32, hi: f32, default: f32) -> f32 {
            if v.is_finite() { v.clamp(lo, hi) } else { default }
        }
        // Non-finite falls back to the legacy size, not the
        // new-install 14: sanitize only ever runs on a config
        // read from an existing file (or merged from one), so
        // the serde-fallback layer is the right one (v18 review).
        self.font_size = clamp_finite(self.font_size, 8.0, 32.0, legacy_font_size());
        self.line_height = clamp_finite(self.line_height, 1.0, 2.5, default_line_height());
        self.zoom = clamp_finite(self.zoom, 0.5, 3.0, default_zoom());
        self.pdf_margin_mm = clamp_finite(self.pdf_margin_mm, 5.0, 50.0, default_pdf_margin_mm());
        self.tab_width = self.tab_width.clamp(1, 16);
        // An absurd autosave interval overflowed `minutes * 60`.
        self.autosave_minutes = self.autosave_minutes.min(60 * 24 * 30);
        self.recent_files.truncate(RECENT_FILES_CAP);
        // Window geometry (v19-c): finite + plausible, else drop
        // the value and fall back to defaults. A position far
        // outside any monitor arrangement is discarded rather
        // than clamped, so the window opens visibly.
        let sane = |v: Option<f32>, lo: f32, hi: f32| -> Option<f32> {
            v.filter(|x| x.is_finite() && *x >= lo && *x <= hi)
        };
        self.window_width = sane(self.window_width, 480.0, 7680.0);
        self.window_height = sane(self.window_height, 320.0, 4320.0);
        self.window_x = sane(self.window_x, -20000.0, 20000.0);
        self.window_y = sane(self.window_y, -20000.0, 20000.0);
        self.sidebar_width = sane(self.sidebar_width, 180.0, 360.0);
    }
}

/// Three-way merge for multi-window config persistence (v17-c): each
/// window holds its own `Config` copy, so persisting the whole file
/// from a stale window used to revert settings changed in another
/// window (theme, zoom, …). Fields this window changed since `base`
/// (its last persisted snapshot) win; fields it did not touch take
/// the on-disk value, which may carry another window's change.
pub fn merge_config(base: &Config, current: &Config, disk: &Config) -> Config {
    let base_v = serde_json::to_value(base).unwrap_or_default();
    let current_v = serde_json::to_value(current).unwrap_or_default();
    let disk_v = serde_json::to_value(disk).unwrap_or_default();
    let merged = merge_value(&base_v, &current_v, &disk_v);
    let mut cfg: Config =
        serde_json::from_value(merged).unwrap_or_else(|_| current.clone());
    // recent_files is a shared append-mostly list, not a scalar:
    // when both windows recorded opens, whole-list winner-takes-all
    // (v17 review I6) dropped the other window's entries. Union
    // instead: this window's new entries first (newest), then the
    // disk order, then any remaining current entries. A one-sided
    // change (including a deliberate clear) already merged above.
    if current.recent_files != base.recent_files
        && disk.recent_files != base.recent_files
        && current.recent_files != disk.recent_files
    {
        let mut union: Vec<String> = Vec::new();
        for entry in current
            .recent_files
            .iter()
            .filter(|e| !base.recent_files.contains(e))
            .chain(disk.recent_files.iter())
            .chain(current.recent_files.iter())
        {
            if !union.contains(entry) {
                union.push(entry.clone());
            }
        }
        cfg.recent_files = union;
    }
    cfg.sanitize();
    cfg
}

/// Recursive three-way merge of one JSON value: unchanged-on-this-
/// side takes disk, unchanged-on-disk takes current, nested
/// objects (e.g. `extensions`) merge field by field instead of
/// whole-object overwrite, and a scalar both sides changed goes
/// to this window (the writer).
fn merge_value(
    base: &serde_json::Value,
    current: &serde_json::Value,
    disk: &serde_json::Value,
) -> serde_json::Value {
    if current == base {
        return disk.clone();
    }
    if disk == base {
        return current.clone();
    }
    if let (
        serde_json::Value::Object(base),
        serde_json::Value::Object(current),
        serde_json::Value::Object(disk),
    ) = (base, current, disk)
    {
        let null = serde_json::Value::Null;
        let mut merged = disk.clone();
        for (key, value) in current {
            merged.insert(
                key.clone(),
                merge_value(
                    base.get(key).unwrap_or(&null),
                    value,
                    disk.get(key).unwrap_or(&null),
                ),
            );
        }
        return serde_json::Value::Object(merged);
    }
    current.clone()
}

impl Config {
    /// Pre-v18 defaults, for an existing user whose config file
    /// could not be read at all. Identical to what an empty
    /// (all-fields-omitted) config file deserializes to, so the
    /// corrupt-file path and the partial-file serde fallbacks
    /// can never drift apart.
    pub fn legacy_default() -> Self {
        serde_json::from_str("{}").unwrap_or_default()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: "Github".to_string(),
            font_size: DEFAULT_FONT_SIZE,
            autosave_minutes: 5,
            extensions: Extensions::all_enabled(),
            code_line_numbers: false,
            welcome_shown: false,
            image_use_relative_path: false,
            image_copy_to_folder: None,
            image_upload_on_insert: false,
            language: default_language(),
            restore_session: true,
            last_file: None,
            recent_files: Vec::new(),
            auto_hide_menu_bar: false,
            confirm_on_exit: false,
            default_font_family: default_font_family(),
            line_height: default_line_height(),
            tab_width: default_tab_width(),
            auto_pair_brackets: true,
            smart_punctuation: false,
            spellcheck: false,
            spell_language: default_spell_language(),
            first_line_indent: false,
            export_folder: None,
            pdf_include_styles: true,
            floating_toolbar: true,
            zoom: default_zoom(),
            show_hidden_files: false,
            html_image_mode: default_html_image_mode(),
            html_sanitize: true,
            pdf_page_size: default_pdf_page_size(),
            pdf_margin_mm: default_pdf_margin_mm(),
            pdf_page_numbers: false,
            pdf_header: String::new(),
            pdf_footer: String::new(),
            image_uploader: default_image_uploader(),
            image_uploader_command: String::new(),
            last_export_kind: None,
            last_export_writer: None,
            last_export_path: None,
            window_width: None,
            window_height: None,
            window_x: None,
            window_y: None,
            window_maximized: false,
            sidebar_open: false,
            sidebar_width: None,
        }
    }
}

// -- platform config directory -------------------------------------------
//
// One directory holds everything user-owned: config.json,
// conf.user.json (keybindings), themes/, dictionaries/ and untitled
// drafts. It must follow each platform's convention and must never
// depend on the current working directory (v11 fell back to relative
// paths when $HOME was unset, so on Windows — where HOME normally is
// unset — settings drifted with the launch directory):
//
// * Windows: `%APPDATA%\openmd` (fallback `%USERPROFILE%\AppData\Roaming\openmd`)
// * macOS:   `~/Library/Application Support/openmd`
// * Linux:   `$XDG_CONFIG_HOME/openmd`, else `~/.config/openmd`
//
// Pre-v12 builds used `$HOME/.config/openmd` everywhere. That legacy
// directory is migrated (copied, never moved or overwritten) into the
// platform directory on first use, and read as a fallback when the
// copy could not happen, so existing users keep their settings,
// themes, dictionaries and drafts.

/// The three desktop platforms OpenMD ships for. Passed explicitly to
/// the path logic so all three can be unit-tested on any host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    MacOs,
    Linux,
}

impl Platform {
    pub fn current() -> Platform {
        if cfg!(target_os = "windows") {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            Platform::Linux
        }
    }
}

/// How many entries File → Recent Files keeps.
pub const RECENT_FILES_CAP: usize = 12;

/// Record `path` at the front of a recent-files list: duplicates are
/// moved (not repeated) and the list is capped. Pure, so the menu /
/// persistence behaviour is unit-testable without touching disk.
pub fn push_recent(list: &mut Vec<String>, path: &str) {
    list.retain(|p| p != path);
    list.insert(0, path.to_string());
    list.truncate(RECENT_FILES_CAP);
}

/// Drop recent entries that no longer exist (deleted / moved files),
/// keeping order. Returns true when anything was removed.
pub fn prune_recent(list: &mut Vec<String>) -> bool {
    let before = list.len();
    list.retain(|p| std::path::Path::new(p).is_file());
    list.len() != before
}

/// The environment variables the path logic consults. Injected so the
/// pure functions below are testable without touching the real env.
#[derive(Debug, Clone, Default)]
pub struct PathEnv {
    pub appdata: Option<String>,
    pub local_appdata: Option<String>,
    pub userprofile: Option<String>,
    pub home: Option<String>,
    pub xdg_config_home: Option<String>,
    pub xdg_cache_home: Option<String>,
}

impl PathEnv {
    pub fn from_env() -> PathEnv {
        let get = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        PathEnv {
            appdata: get("APPDATA"),
            local_appdata: get("LOCALAPPDATA"),
            userprofile: get("USERPROFILE"),
            home: get("HOME"),
            xdg_config_home: get("XDG_CONFIG_HOME"),
            xdg_cache_home: get("XDG_CACHE_HOME"),
        }
    }
}

/// Is `value` an absolute path *on `platform`*? Checked textually so
/// Windows paths can be validated in tests on a Unix host (where
/// `Path::is_absolute` would reject `C:\…`). A relative value from
/// the environment (relative HOME/APPDATA/XDG_*) is unusable: it
/// would silently reintroduce launch-directory dependence.
fn is_absolute_for(platform: Platform, value: &str) -> bool {
    match platform {
        Platform::Windows => {
            let b = value.as_bytes();
            // Drive-letter absolute (C:\ or C:/) or UNC (\\server\…).
            (b.len() >= 3
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && (b[2] == b'\\' || b[2] == b'/'))
                || value.starts_with("\\\\")
        }
        Platform::MacOs | Platform::Linux => value.starts_with('/'),
    }
}

/// `value` as a path when present and absolute on `platform`.
fn absolute(platform: Platform, value: &Option<String>) -> Option<PathBuf> {
    value
        .as_ref()
        .filter(|v| is_absolute_for(platform, v))
        .map(PathBuf::from)
}

/// Platform config directory for `platform` under `env`, or `None`
/// when the environment names no usable home at all. Pure: no I/O,
/// never relative, never the current directory.
pub fn config_dir_for(platform: Platform, env: &PathEnv) -> Option<PathBuf> {
    match platform {
        Platform::Windows => {
            if let Some(appdata) = absolute(platform, &env.appdata) {
                return Some(appdata.join("openmd"));
            }
            // APPDATA is set for every interactive Windows session;
            // these fallbacks only cover stripped-down environments.
            let profile = absolute(platform, &env.userprofile)
                .or_else(|| absolute(platform, &env.home))?;
            Some(
                profile
                    .join("AppData")
                    .join("Roaming")
                    .join("openmd"),
            )
        }
        Platform::MacOs => absolute(platform, &env.home).map(|home| {
            home.join("Library")
                .join("Application Support")
                .join("openmd")
        }),
        Platform::Linux => {
            // XDG spec: a relative XDG_CONFIG_HOME is invalid, ignore it.
            if let Some(xdg) = absolute(platform, &env.xdg_config_home) {
                return Some(xdg.join("openmd"));
            }
            absolute(platform, &env.home)
                .map(|home| home.join(".config").join("openmd"))
        }
    }
}

/// Platform cache directory (remote-image disk cache) for
/// `platform` under `env`: `%LOCALAPPDATA%\openmd\cache` (Windows),
/// `~/Library/Caches/openmd` (macOS), `$XDG_CACHE_HOME/openmd` else
/// `~/.cache/openmd` (Linux). Same never-relative rule as
/// [`config_dir_for`]; the cache is disposable, so no legacy
/// migration — pre-v12 `$HOME/.cache/openmd` is simply abandoned.
pub fn cache_dir_for(platform: Platform, env: &PathEnv) -> Option<PathBuf> {
    match platform {
        Platform::Windows => {
            if let Some(local) = absolute(platform, &env.local_appdata) {
                return Some(local.join("openmd").join("cache"));
            }
            let profile = absolute(platform, &env.userprofile)
                .or_else(|| absolute(platform, &env.home))?;
            Some(
                profile
                    .join("AppData")
                    .join("Local")
                    .join("openmd")
                    .join("cache"),
            )
        }
        Platform::MacOs => absolute(platform, &env.home)
            .map(|home| home.join("Library").join("Caches").join("openmd")),
        Platform::Linux => {
            if let Some(xdg) = absolute(platform, &env.xdg_cache_home) {
                return Some(xdg.join("openmd"));
            }
            absolute(platform, &env.home)
                .map(|home| home.join(".cache").join("openmd"))
        }
    }
}

/// Our own uid, learned from a probe file we create in the temp
/// dir (std has no getuid). Cached; `None` off Unix / on failure.
#[cfg(unix)]
fn own_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    static UID: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *UID.get_or_init(|| {
        let probe = std::env::temp_dir().join(format!(
            ".openmd-uid-probe-{}",
            crate::util::random_suffix()
        ));
        let uid = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
            .ok()
            .and_then(|_| std::fs::metadata(&probe).ok())
            .map(|m| m.uid());
        let _ = std::fs::remove_file(&probe);
        uid
    })
}

/// Ensure `candidate` is a private directory we own: not a
/// symlink, owned by us, mode 0700 on Unix. A pre-planted symlink
/// or another user's directory at the predictable temp path is
/// never used — an unpredictable private sibling is created
/// instead. Returns the directory to use.
fn ensure_private_dir(candidate: &std::path::Path) -> PathBuf {
    fn try_claim(dir: &std::path::Path) -> bool {
        match std::fs::symlink_metadata(dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return false;
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::{MetadataExt, PermissionsExt};
                    if let Some(uid) = own_uid() {
                        if meta.uid() != uid {
                            return false;
                        }
                    }
                    if meta.permissions().mode() & 0o077 != 0
                        && std::fs::set_permissions(
                            dir,
                            std::fs::Permissions::from_mode(0o700),
                        )
                        .is_err()
                    {
                        return false;
                    }
                }
                true
            }
            Err(_) => {
                let mut builder = std::fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                match builder.create(dir) {
                    Ok(()) => true,
                    // Lost a creation race: re-validate whoever won.
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        try_claim(dir)
                    }
                    Err(_) => false,
                }
            }
        }
    }
    if try_claim(candidate) {
        return candidate.to_path_buf();
    }
    // Predictable path is unsafe (planted symlink / foreign dir):
    // fall back to an unpredictable private directory.
    let parent = candidate
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(std::env::temp_dir);
    let stem = candidate
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "openmd".to_string());
    for _ in 0..16 {
        let dir = parent.join(format!("{stem}-{}", crate::util::random_suffix()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if builder.create(&dir).is_ok() {
            return dir;
        }
    }
    candidate.to_path_buf()
}

/// Private fallback directory under the system temp dir, for when
/// the environment names no home at all. Cached per name so every
/// consumer in this process agrees on the same directory (the
/// unpredictable variant must not change between calls).
pub(crate) fn private_temp_dir(name: &str) -> PathBuf {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, PathBuf>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(map) = cache.lock() {
        if let Some(dir) = map.get(name) {
            return dir.clone();
        }
    }
    let dir = ensure_private_dir(&std::env::temp_dir().join(name));
    if let Ok(mut map) = cache.lock() {
        map.entry(name.to_string()).or_insert_with(|| dir.clone());
        if let Some(cached) = map.get(name) {
            return cached.clone();
        }
    }
    dir
}

/// The platform cache directory for this process (a private temp
/// directory when the environment names no home at all).
pub fn cache_dir() -> PathBuf {
    cache_dir_for(Platform::current(), &PathEnv::from_env())
        .unwrap_or_else(|| private_temp_dir("openmd-cache"))
}

/// Pre-v12 location (`$HOME/.config/openmd` on every platform), when
/// it differs from the platform directory — the migration source.
pub fn legacy_config_dir_for(platform: Platform, env: &PathEnv) -> Option<PathBuf> {
    let legacy = absolute(platform, &env.home)?.join(".config").join("openmd");
    if config_dir_for(platform, env).as_ref() == Some(&legacy) {
        None
    } else {
        Some(legacy)
    }
}

/// The platform config directory for this process. When the
/// environment names no home at all this is a private directory
/// under the system temp dir — still absolute and
/// launch-directory-independent, unlike the old relative-path
/// fallback, and never a pre-planted symlink at a predictable
/// shared-temp path.
pub fn config_dir() -> PathBuf {
    config_dir_for(Platform::current(), &PathEnv::from_env())
        .unwrap_or_else(|| private_temp_dir("openmd"))
}

/// The legacy config directory for this process, if it differs from
/// [`config_dir`] (see [`legacy_config_dir_for`]).
pub fn legacy_config_dir() -> Option<PathBuf> {
    legacy_config_dir_for(Platform::current(), &PathEnv::from_env())
}

/// Copy every file under `legacy` that does not yet exist under
/// `dir` (config, keybindings, themes/, dictionaries/, drafts).
/// Existing files in `dir` always win and `legacy` is left intact,
/// so this is safe to run repeatedly and cannot lose settings.
/// Returns how many files were copied. Pure I/O core, unit-tested
/// against temp directories.
///
/// Hardening: symlink loops and dangling links in `legacy` are
/// skipped (canonical targets must stay inside the legacy tree,
/// directories are visited once, depth/entry budgets apply); a
/// destination that exists in any form — including a dangling
/// symlink — is never followed or overwritten, and each file is
/// created with `create_new` (O_EXCL) so a concurrent migration
/// or another process creating the same file cannot be clobbered
/// between the existence check and the copy.
pub fn migrate_legacy_dir(legacy: &std::path::Path, dir: &std::path::Path) -> usize {
    use std::collections::HashSet;
    const MAX_DEPTH: usize = 32;
    const MAX_ENTRIES: usize = 100_000;

    fn copy_new_file(src: &std::path::Path, dst: &std::path::Path) -> bool {
        use std::io::{Read, Write};
        let Ok(mut input) = std::fs::File::open(src) else {
            return false;
        };
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let Ok(mut output) = opts.open(dst) else {
            return false; // exists (concurrent creator) or unwritable
        };
        // Permissions from the source, applied before content.
        if let Ok(meta) = std::fs::metadata(src) {
            let _ = output.set_permissions(meta.permissions());
        }
        let mut buf = [0u8; 64 * 1024];
        let copied = loop {
            match input.read(&mut buf) {
                Ok(0) => break true,
                Ok(n) => {
                    if output.write_all(&buf[..n]).is_err() {
                        break false;
                    }
                }
                Err(_) => break false,
            }
        };
        if !copied || output.sync_all().is_err() {
            drop(output);
            let _ = std::fs::remove_file(dst);
            return false;
        }
        true
    }

    fn copy_missing(
        src: &std::path::Path,
        dst: &std::path::Path,
        root: &std::path::Path,
        visited: &mut HashSet<std::path::PathBuf>,
        budget: &mut usize,
        depth: usize,
    ) -> usize {
        if depth > MAX_DEPTH || *budget == 0 {
            return 0;
        }
        // Destination directory: never follow a symlink planted
        // (or left) where a migrated directory should go.
        match std::fs::symlink_metadata(dst) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return 0;
                }
            }
            Err(_) => {
                if std::fs::create_dir_all(dst).is_err() {
                    return 0;
                }
                if std::fs::symlink_metadata(dst)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(true)
                {
                    return 0;
                }
            }
        }
        let Ok(entries) = std::fs::read_dir(src) else {
            return 0;
        };
        let mut copied = 0;
        for entry in entries.flatten() {
            if *budget == 0 {
                break;
            }
            *budget -= 1;
            let from = entry.path();
            let to = dst.join(entry.file_name());
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                // Dangling links and loops fail canonicalisation;
                // links escaping the legacy tree are not followed.
                let Ok(target) = from.canonicalize() else {
                    continue;
                };
                if !target.starts_with(root) {
                    continue;
                }
                if target.is_dir() {
                    if visited.insert(target.clone()) {
                        copied += copy_missing(
                            &target,
                            &to,
                            root,
                            visited,
                            budget,
                            depth + 1,
                        );
                    }
                } else if target.is_file() && copy_new_file(&target, &to) {
                    copied += 1;
                }
            } else if file_type.is_dir() {
                if let Ok(canon) = from.canonicalize() {
                    if visited.insert(canon) {
                        copied +=
                            copy_missing(&from, &to, root, visited, budget, depth + 1);
                    }
                }
            } else if file_type.is_file() && copy_new_file(&from, &to) {
                copied += 1;
            }
        }
        copied
    }

    if legacy == dir {
        return 0;
    }
    let Ok(root) = legacy.canonicalize() else {
        return 0;
    };
    if !root.is_dir() {
        return 0;
    }
    // A symlinked destination root is never migrated into.
    if std::fs::symlink_metadata(dir)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return 0;
    }
    let mut visited = HashSet::new();
    visited.insert(root.clone());
    let mut budget = MAX_ENTRIES;
    copy_missing(&root, dir, &root, &mut visited, &mut budget, 0)
}

/// Run the legacy migration once per process. Called by every
/// config-dir consumer (config / keybindings / themes /
/// dictionaries) before reading, so whichever loads first performs
/// it and later calls are free.
pub fn migrate_legacy_config() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Some(legacy) = legacy_config_dir() {
            migrate_legacy_dir(&legacy, &config_dir());
        }
    });
}

/// Path of the config file: `<config_dir>/config.json`.
pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

/// A config file that existed but could not be parsed. The original
/// bytes were copied aside (`backup`, when the copy succeeded) before
/// defaults took over, so the next save cannot silently destroy the
/// user's settings; the app surfaces this in the status bar.
#[derive(Debug, Clone)]
pub struct ConfigLoadIssue {
    pub path: PathBuf,
    pub backup: Option<PathBuf>,
    /// Parse/read error detail (diagnostics; the status bar shows
    /// the backup path instead).
    #[allow(dead_code)]
    pub error: String,
}

/// Copy `path` to the first free `config.json.bak` / `.bak.1` / …
/// sibling (never overwriting an earlier backup). `None` when the
/// copy failed.
fn backup_corrupt_config(path: &std::path::Path) -> Option<PathBuf> {
    // Every new window loads the config; while the corrupt file is
    // still on disk that must not mint a fresh backup each time.
    let original = std::fs::read(path).ok();
    for n in 0..100 {
        let name = if n == 0 {
            "config.json.bak".to_string()
        } else {
            format!("config.json.bak.{n}")
        };
        let dest = path.with_file_name(name);
        // create_new via copy to a temp name is overkill here; the
        // existence check + copy is fine for a same-user config dir,
        // and a lost race just retries the next suffix.
        if dest.exists() {
            if original.is_some()
                && std::fs::read(&dest).ok().as_ref() == original.as_ref()
            {
                return Some(dest);
            }
            continue;
        }
        match std::fs::copy(path, &dest) {
            Ok(_) => return Some(dest),
            Err(_) => return None,
        }
    }
    None
}

/// Load one config file: `Ok(None)` = absent, `Err(issue)` = present
/// but unparsable (already backed up).
fn load_config_file(
    path: &std::path::Path,
) -> Result<Option<Config>, ConfigLoadIssue> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(ConfigLoadIssue {
                path: path.to_path_buf(),
                backup: backup_corrupt_config(path),
                error: e.to_string(),
            });
        }
    };
    // A UTF-8 BOM (Windows editors add one) or an empty file
    // is not corruption: parse what is there instead of
    // backing the file up and dropping every setting to the
    // legacy layer with a warning (v19-a).
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let text = if text.trim().is_empty() { "{}" } else { text };
    match serde_json::from_str::<Config>(text) {
        Ok(mut cfg) => {
            cfg.sanitize();
            Ok(Some(cfg))
        }
        Err(e) => Err(ConfigLoadIssue {
            path: path.to_path_buf(),
            backup: backup_corrupt_config(path),
            error: e.to_string(),
        }),
    }
}

/// Load config from disk, reporting a corrupt file (backed up, see
/// [`ConfigLoadIssue`]) instead of silently falling back to defaults.
/// Falls back to the legacy location when the platform file is absent
/// or corrupt (e.g. the migration copy was not possible), so settings
/// survive; the issue is still reported in that case.
pub fn load_config_report() -> (Config, Option<ConfigLoadIssue>) {
    let (cfg, issue) = load_config_opt();
    (resolve_loaded_config(cfg, issue.is_some()), issue)
}

/// The config to run with when nothing readable was loaded.
/// A missing file is a new install and gets the new-install
/// defaults; a file that exists but is corrupt/unreadable
/// belongs to an existing user, so it gets the legacy layer —
/// the same values a partial file's omitted fields fall back
/// to — instead of silently flipping their extensions on,
/// shrinking the font, hiding line numbers and re-showing the
/// welcome document (v18 review).
fn resolve_loaded_config(cfg: Option<Config>, had_issue: bool) -> Config {
    match cfg {
        Some(cfg) => cfg,
        None if had_issue => Config::legacy_default(),
        None => Config::default(),
    }
}

/// Like [`load_config_report`], but `None` when no readable config
/// exists (file missing or corrupt, no legacy fallback) instead of
/// a defaulted `Config`. The multi-window merge must tell "another
/// window wrote defaults" apart from "nothing readable on disk":
/// merging against synthesized defaults reverted every setting
/// this window had not touched (v17 review B2).
pub fn load_config_opt() -> (Option<Config>, Option<ConfigLoadIssue>) {
    // The first corrupt-file issue is cached for the process: the
    // startup prep thread reads config early (large-file check)
    // via `load_config`, which backs the corrupt file up then;
    // without the cache the UI's later report call would find a
    // clean slate and the user would never see the warning.
    static FIRST_ISSUE: std::sync::OnceLock<Option<ConfigLoadIssue>> =
        std::sync::OnceLock::new();
    let (cfg, issue) = load_config_report_uncached();
    let issue = FIRST_ISSUE.get_or_init(|| issue.clone()).clone().or(issue);
    (cfg, issue)
}

fn load_config_report_uncached() -> (Option<Config>, Option<ConfigLoadIssue>) {
    migrate_legacy_config();
    let mut issue = None;
    match load_config_file(&config_path()) {
        Ok(Some(cfg)) => return (Some(cfg), None),
        Ok(None) => {}
        Err(e) => issue = Some(e),
    }
    if let Some(legacy) = legacy_config_dir() {
        match load_config_file(&legacy.join("config.json")) {
            Ok(Some(cfg)) => return (Some(cfg), issue),
            Ok(None) => {}
            Err(e) => {
                if issue.is_none() {
                    issue = Some(e);
                }
            }
        }
    }
    (None, issue)
}

/// Load config from disk; returns the default when missing or invalid
/// (a corrupt file is backed up first — see [`load_config_report`],
/// which callers that can show a status message should prefer).
pub fn load_config() -> Config {
    load_config_report().0
}

/// Save config to disk (creates the parent directory as needed).
pub fn save_config(config: &Config) -> std::io::Result<()> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(config)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    // Atomic replace (O_EXCL temp file + rename, symlink-safe) so
    // a crash mid-save cannot truncate the config and a planted
    // temp symlink is never followed.
    crate::util::write_atomic_private(&path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_json() {
        let mut cfg = Config::default();
        cfg.theme = "Night".to_string();
        cfg.font_size = 17.5;
        cfg.autosave_minutes = 10;
        cfg.extensions.highlight = true;
        cfg.extensions.diagrams = true;
        cfg.extensions.inline_math = false;
        let json = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.theme, "Night");
        assert_eq!(back.font_size, 17.5);
        assert_eq!(back.autosave_minutes, 10);
        assert!(back.extensions.highlight);
        assert!(back.extensions.diagrams);
        assert!(!back.extensions.inline_math);
    }

    #[test]
    fn config_sanitize_clamps_extreme_values() {
        // v17-c: font_size 1e30 hung startup (~1 GiB, no window).
        let mut cfg: Config =
            serde_json::from_str(r#"{"font_size":1e30,"zoom":0,"line_height":-5,"tab_width":255,"autosave_minutes":18446744073709551615}"#)
                .unwrap();
        cfg.sanitize();
        assert_eq!(cfg.font_size, 32.0);
        assert_eq!(cfg.zoom, 0.5);
        assert_eq!(cfg.line_height, 1.0);
        assert_eq!(cfg.tab_width, 16);
        assert!(cfg.autosave_minutes <= 60 * 24 * 30);
        cfg.font_size = f32::NAN;
        cfg.sanitize();
        // Existing-file layer: legacy 15, not new-install 14.
        assert_eq!(cfg.font_size, legacy_font_size());
        cfg.font_size = f32::INFINITY;
        cfg.sanitize();
        assert_eq!(cfg.font_size, legacy_font_size());
    }

    #[test]
    fn config_merge_keeps_other_window_changes() {
        // Window B loaded `base`; window A changed the theme on disk;
        // B then persists an unrelated zoom change. The theme change
        // must survive, and B's zoom must land.
        let base = Config::default();
        let mut disk = base.clone();
        disk.theme = "Night".to_string();
        let mut current = base.clone();
        current.zoom = 1.5;
        let merged = merge_config(&base, &current, &disk);
        assert_eq!(merged.theme, "Night");
        assert_eq!(merged.zoom, 1.5);
        // A field both windows changed: this window (the writer) wins.
        let mut current2 = base.clone();
        current2.theme = "Github".to_string();
        current2.font_size = 18.0;
        let merged2 = merge_config(&base, &current2, &disk);
        assert_eq!(merged2.font_size, 18.0);
    }

    #[test]
    fn config_merge_recent_files_union_and_deep_extensions() {
        // I6: both windows opened files; neither list may lose
        // entries. This window's new file leads, disk order kept.
        let mut base = Config::default();
        base.recent_files = vec!["/a.md".into(), "/b.md".into()];
        let mut current = base.clone();
        current.recent_files = vec!["/mine.md".into(), "/a.md".into(), "/b.md".into()];
        let mut disk = base.clone();
        disk.recent_files = vec!["/theirs.md".into(), "/a.md".into(), "/b.md".into()];
        let merged = merge_config(&base, &current, &disk);
        assert_eq!(
            merged.recent_files,
            vec!["/mine.md", "/theirs.md", "/a.md", "/b.md"]
        );
        // One-sided clear stays a clear (no resurrection).
        let mut cleared = base.clone();
        cleared.recent_files.clear();
        let merged = merge_config(&base, &cleared, &base);
        assert!(merged.recent_files.is_empty());
        // Nested object: each window toggled a different extension;
        // both toggles survive (no whole-object overwrite).
        let base = Config::default();
        let mut current = base.clone();
        current.extensions.highlight = false;
        let mut disk = base.clone();
        disk.extensions.diagrams = false;
        let merged = merge_config(&base, &current, &disk);
        assert!(!merged.extensions.highlight, "current toggle kept");
        assert!(!merged.extensions.diagrams, "disk toggle kept");
        assert!(merged.extensions.inline_math, "untouched switch kept");
    }

    #[test]
    fn config_load_distinguishes_missing_and_corrupt_from_defaults() {
        // B2: persist merges only against a config that was
        // actually read; missing/corrupt must be distinguishable
        // from a real file full of default values.
        let dir = std::env::temp_dir().join(format!(
            "openmd-config-load-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        // Missing -> Ok(None), not defaults.
        assert!(matches!(load_config_file(&path), Ok(None)));
        // Corrupt -> Err (backed up), not defaults.
        std::fs::write(&path, "{not json").unwrap();
        assert!(load_config_file(&path).is_err());
        assert!(dir.join("config.json.bak").exists(), "corrupt backed up");
        // A real file whose values equal the defaults -> Some.
        std::fs::write(
            &path,
            serde_json::to_string(&Config::default()).unwrap(),
        )
        .unwrap();
        let loaded = load_config_file(&path).unwrap().expect("real config");
        assert_eq!(loaded.theme, Config::default().theme);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_defaults_match_typora() {
        // New-install defaults (v18): extensions on, font 14,
        // code line numbers off, welcome not yet shown.
        let cfg = Config::default();
        assert_eq!(cfg.theme, "Github");
        assert_eq!(cfg.autosave_minutes, 5);
        assert_eq!(cfg.extensions, Extensions::all_enabled());
        assert_eq!(cfg.font_size, 14.0);
        assert!(!cfg.code_line_numbers);
        assert!(!cfg.welcome_shown);
    }

    #[test]
    fn existing_config_keeps_pre_v18_values_for_omitted_fields() {
        // An existing (partial / hand-edited) config file must not
        // have its untouched settings flipped by the v18 default
        // change: omitted fields keep the values they had before.
        let cfg: Config = serde_json::from_str(r#"{"theme":"Night"}"#).unwrap();
        assert_eq!(cfg.font_size, 15.0, "old font size kept");
        assert_eq!(cfg.extensions, Extensions::default(), "extensions stay off");
        assert!(cfg.code_line_numbers, "line numbers stay on");
        assert!(cfg.welcome_shown, "no welcome for existing users");
        // Explicit values in an existing file always win, both ways.
        let cfg: Config = serde_json::from_str(
            r#"{"font_size":14.0,"code_line_numbers":false,"welcome_shown":false,"extensions":{"inline_math":true,"subscript":true,"superscript":true,"highlight":true,"diagrams":true,"callouts":true}}"#,
        )
        .unwrap();
        assert_eq!(cfg.font_size, 14.0);
        assert!(!cfg.code_line_numbers);
        assert!(!cfg.welcome_shown);
        assert_eq!(cfg.extensions, Extensions::all_enabled());
    }

    #[test]
    fn corrupt_config_falls_back_to_legacy_not_new_install() {
        // v18 review: load_config_report used unwrap_or_default,
        // so a corrupt config (existing user) silently got the
        // new-install defaults. Missing file = new install;
        // corrupt/unreadable = legacy layer, aligned with the
        // partial-file serde fallbacks.
        let missing = resolve_loaded_config(None, false);
        assert_eq!(missing.font_size, 14.0);
        assert_eq!(missing.extensions, Extensions::all_enabled());
        assert!(!missing.code_line_numbers);
        assert!(!missing.welcome_shown);

        let corrupt = resolve_loaded_config(None, true);
        assert_eq!(corrupt.font_size, 15.0, "legacy font size");
        assert_eq!(corrupt.extensions, Extensions::default(), "extensions off");
        assert!(corrupt.code_line_numbers, "line numbers on");
        assert!(corrupt.welcome_shown, "no welcome re-show");
        // Exactly the all-omitted-fields deserialization.
        let partial: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(corrupt.font_size, partial.font_size);
        assert_eq!(corrupt.extensions, partial.extensions);
        assert_eq!(corrupt.code_line_numbers, partial.code_line_numbers);
        assert_eq!(corrupt.welcome_shown, partial.welcome_shown);

        // A readable config always wins, issue or not (legacy
        // fallback file read after a corrupt platform file).
        let mut real = Config::default();
        real.font_size = 17.5;
        assert_eq!(resolve_loaded_config(Some(real), true).font_size, 17.5);
    }

    #[test]
    fn config_tolerates_bom_empty_and_null_extensions() {
        // BOM / empty file: same legacy layer as `{}`, no
        // corrupt-config path.
        let dir = std::env::temp_dir().join(format!(
            "openmd-config-bom-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, "\u{feff}{\"theme\":\"Night\",\"font_size\":17.0}").unwrap();
        let cfg = load_config_file(&path).unwrap().expect("BOM config loads");
        assert_eq!(cfg.theme, "Night");
        assert_eq!(cfg.font_size, 17.0);
        std::fs::write(&path, "").unwrap();
        let cfg = load_config_file(&path).unwrap().expect("empty config loads");
        assert_eq!(cfg.font_size, 15.0, "legacy layer");
        assert!(cfg.welcome_shown);
        let _ = std::fs::remove_dir_all(&dir);
        // Null extensions object / switch: legacy off, other
        // settings survive.
        let cfg: Config =
            serde_json::from_str(r#"{"theme":"Night","extensions":null}"#).unwrap();
        assert_eq!(cfg.theme, "Night");
        assert_eq!(cfg.extensions, Extensions::default());
        let cfg: Config = serde_json::from_str(
            r#"{"extensions":{"highlight":true,"diagrams":null}}"#,
        )
        .unwrap();
        assert!(cfg.extensions.highlight);
        assert!(!cfg.extensions.diagrams);
    }

    #[test]
    fn config_tolerates_unknown_fields() {
        let json = r#"{"theme":"Night","font_size":14.0,"autosave_minutes":3,"extensions":{"inline_math":false,"subscript":false,"superscript":false,"highlight":false,"diagrams":false,"callouts":false},"code_line_numbers":false,"future_field":123}"#;
        let cfg: Config = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.theme, "Night");
        assert!(!cfg.code_line_numbers);
        // Pre-v10 config (no spell_language) defaults to en_US.
        assert_eq!(cfg.spell_language, "en_US");
    }

    #[test]
    fn config_spell_language_roundtrip() {
        let mut cfg = Config::default();
        assert_eq!(cfg.spell_language, "en_US");
        cfg.spell_language = "de_DE".to_string();
        let json = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.spell_language, "de_DE");
    }
    fn env(appdata: Option<&str>, userprofile: Option<&str>, home: Option<&str>, xdg: Option<&str>) -> PathEnv {
        PathEnv {
            appdata: appdata.map(str::to_string),
            local_appdata: None,
            userprofile: userprofile.map(str::to_string),
            home: home.map(str::to_string),
            xdg_config_home: xdg.map(str::to_string),
            xdg_cache_home: None,
        }
    }

    #[test]
    fn config_dir_windows_uses_appdata_not_cwd() {
        // The reported bug: Windows normally has no HOME.
        let e = env(Some(r"C:\Users\u\AppData\Roaming"), None, None, None);
        assert_eq!(
            config_dir_for(Platform::Windows, &e),
            Some(PathBuf::from(r"C:\Users\u\AppData\Roaming").join("openmd"))
        );
        // APPDATA missing: derive from USERPROFILE, then HOME.
        let e = env(None, Some(r"C:\Users\u"), None, None);
        assert_eq!(
            config_dir_for(Platform::Windows, &e),
            Some(PathBuf::from(r"C:\Users\u").join("AppData").join("Roaming").join("openmd"))
        );
        let e = env(None, None, Some(r"C:\Users\u"), None);
        assert!(config_dir_for(Platform::Windows, &e).is_some());
        // No home anywhere: None (caller uses temp), never relative.
        assert_eq!(config_dir_for(Platform::Windows, &env(None, None, None, None)), None);
    }

    #[test]
    fn config_dir_macos_uses_application_support() {
        let e = env(None, None, Some("/Users/u"), None);
        assert_eq!(
            config_dir_for(Platform::MacOs, &e),
            Some(PathBuf::from("/Users/u/Library/Application Support/openmd"))
        );
        assert_eq!(config_dir_for(Platform::MacOs, &env(None, None, None, None)), None);
    }

    #[test]
    fn config_dir_linux_xdg_then_home() {
        let e = env(None, None, Some("/home/u"), Some("/home/u/xdg"));
        assert_eq!(config_dir_for(Platform::Linux, &e), Some(PathBuf::from("/home/u/xdg/openmd")));
        // Relative XDG_CONFIG_HOME is invalid per spec: ignored.
        let e = env(None, None, Some("/home/u"), Some("relative/xdg"));
        assert_eq!(
            config_dir_for(Platform::Linux, &e),
            Some(PathBuf::from("/home/u/.config/openmd"))
        );
        let e = env(None, None, Some("/home/u"), None);
        assert_eq!(
            config_dir_for(Platform::Linux, &e),
            Some(PathBuf::from("/home/u/.config/openmd"))
        );
        assert_eq!(config_dir_for(Platform::Linux, &env(None, None, None, None)), None);
    }

    #[test]
    fn legacy_dir_only_when_it_differs() {
        // Linux default: legacy == platform dir, nothing to migrate.
        let e = env(None, None, Some("/home/u"), None);
        assert_eq!(legacy_config_dir_for(Platform::Linux, &e), None);
        // Linux with XDG elsewhere / macOS / Windows-with-HOME: legacy
        // is the old ~/.config/openmd.
        let e = env(None, None, Some("/home/u"), Some("/xdg"));
        assert_eq!(
            legacy_config_dir_for(Platform::Linux, &e),
            Some(PathBuf::from("/home/u/.config/openmd"))
        );
        let e = env(None, None, Some("/Users/u"), None);
        assert_eq!(
            legacy_config_dir_for(Platform::MacOs, &e),
            Some(PathBuf::from("/Users/u/.config/openmd"))
        );
        let e = env(Some(r"C:\Users\u\AppData\Roaming"), None, Some(r"C:\Users\u"), None);
        assert_eq!(
            legacy_config_dir_for(Platform::Windows, &e),
            Some(PathBuf::from(r"C:\Users\u").join(".config").join("openmd"))
        );
    }

    #[test]
    fn migrate_copies_missing_never_overwrites() {
        let base = std::env::temp_dir().join(format!("openmd-migrate-test-{}", std::process::id()));
        let legacy = base.join("legacy");
        let dir = base.join("new");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(legacy.join("themes")).unwrap();
        std::fs::create_dir_all(legacy.join("dictionaries")).unwrap();
        std::fs::write(legacy.join("config.json"), "old").unwrap();
        std::fs::write(legacy.join("themes/A.css"), "css").unwrap();
        std::fs::write(legacy.join("dictionaries/user.dic"), "word").unwrap();
        std::fs::write(legacy.join("untitled-draft-1.md"), "draft").unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), "new").unwrap();

        assert_eq!(migrate_legacy_dir(&legacy, &dir), 3);
        // Existing platform file wins; the rest arrived; legacy intact.
        assert_eq!(std::fs::read_to_string(dir.join("config.json")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(dir.join("themes/A.css")).unwrap(), "css");
        assert_eq!(std::fs::read_to_string(dir.join("dictionaries/user.dic")).unwrap(), "word");
        assert_eq!(std::fs::read_to_string(dir.join("untitled-draft-1.md")).unwrap(), "draft");
        assert!(legacy.join("config.json").exists());
        // Idempotent.
        assert_eq!(migrate_legacy_dir(&legacy, &dir), 0);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn relative_env_values_never_yield_relative_dirs() {
        // A relative HOME/APPDATA would silently reintroduce the
        // launch-directory dependence this module exists to kill.
        for platform in [Platform::Windows, Platform::MacOs, Platform::Linux] {
            let e = env(Some("relative"), Some("relative"), Some("relative"), Some("relative"));
            assert_eq!(config_dir_for(platform, &e), None, "{platform:?}");
            assert_eq!(cache_dir_for(platform, &e), None, "{platform:?}");
            assert_eq!(legacy_config_dir_for(platform, &e), None, "{platform:?}");
        }
        // Windows drive-relative (C:foo) and root-relative (\foo)
        // are not absolute either; UNC is.
        let e = env(Some(r"C:Users\u"), None, None, None);
        assert_eq!(config_dir_for(Platform::Windows, &e), None);
        let e = env(Some(r"\\server\share\AppData\Roaming"), None, None, None);
        assert!(config_dir_for(Platform::Windows, &e).is_some());
    }

    #[test]
    fn cache_dir_per_platform() {
        let mut e = env(None, Some(r"C:\Users\u"), None, None);
        e.local_appdata = Some(r"C:\Users\u\AppData\Local".to_string());
        assert_eq!(
            cache_dir_for(Platform::Windows, &e),
            Some(
                PathBuf::from(r"C:\Users\u\AppData\Local")
                    .join("openmd")
                    .join("cache")
            )
        );
        e.local_appdata = None;
        assert_eq!(
            cache_dir_for(Platform::Windows, &e),
            Some(
                PathBuf::from(r"C:\Users\u")
                    .join("AppData")
                    .join("Local")
                    .join("openmd")
                    .join("cache")
            )
        );
        let e = env(None, None, Some("/Users/u"), None);
        assert_eq!(
            cache_dir_for(Platform::MacOs, &e),
            Some(PathBuf::from("/Users/u/Library/Caches/openmd"))
        );
        let mut e = env(None, None, Some("/home/u"), None);
        assert_eq!(
            cache_dir_for(Platform::Linux, &e),
            Some(PathBuf::from("/home/u/.cache/openmd"))
        );
        e.xdg_cache_home = Some("/home/u/xcache".to_string());
        assert_eq!(
            cache_dir_for(Platform::Linux, &e),
            Some(PathBuf::from("/home/u/xcache/openmd"))
        );
    }

    #[test]
    fn recent_files_push_dedupes_caps_and_prunes() {
        let mut list: Vec<String> = Vec::new();
        for i in 0..20 {
            push_recent(&mut list, &format!("/tmp/f{i}.md"));
        }
        assert_eq!(list.len(), RECENT_FILES_CAP);
        assert_eq!(list[0], "/tmp/f19.md");
        // Re-opening an existing entry moves it to the front.
        push_recent(&mut list, "/tmp/f15.md");
        assert_eq!(list[0], "/tmp/f15.md");
        assert_eq!(list.iter().filter(|p| *p == "/tmp/f15.md").count(), 1);
        // Missing files are pruned, existing ones kept in order.
        let real = std::env::temp_dir().join(format!("openmd-recent-{}.md", std::process::id()));
        std::fs::write(&real, "x").unwrap();
        let mut list = vec![
            "/tmp/definitely-missing-openmd.md".to_string(),
            real.display().to_string(),
        ];
        assert!(prune_recent(&mut list));
        assert_eq!(list, vec![real.display().to_string()]);
        assert!(!prune_recent(&mut list));
        let _ = std::fs::remove_file(&real);
        // Old configs without the field load with an empty list.
        let cfg: Config = serde_json::from_str(
            r#"{"theme":"Github","font_size":15.0,"autosave_minutes":5,"extensions":{"inline_math":false,"subscript":false,"superscript":false,"highlight":false,"diagrams":false,"callouts":false},"code_line_numbers":true}"#,
        )
        .unwrap();
        assert!(cfg.recent_files.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn migrate_symlink_loop_dangling_and_escape_skipped() {
        let base = std::env::temp_dir().join(format!(
            "openmd-migrate-link-{}-{}",
            std::process::id(),
            crate::util::random_suffix()
        ));
        let legacy = base.join("legacy");
        let dir = base.join("new");
        std::fs::create_dir_all(legacy.join("themes")).unwrap();
        std::fs::write(legacy.join("config.json"), "old").unwrap();
        std::fs::write(legacy.join("themes/A.css"), "css").unwrap();
        // Symlink loop, dangling link, link escaping the tree.
        std::os::unix::fs::symlink(&legacy, legacy.join("loop")).unwrap();
        std::os::unix::fs::symlink(
            legacy.join("missing"),
            legacy.join("dangling.json"),
        )
        .unwrap();
        std::fs::write(base.join("outside.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(base.join("outside.txt"), legacy.join("escape.txt"))
            .unwrap();
        // Link inside the tree pointing inside: copied.
        std::os::unix::fs::symlink(
            legacy.join("themes/A.css"),
            legacy.join("themes/B.css"),
        )
        .unwrap();
        // Destination dangling symlink must not be followed.
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(base.join("victim.txt"), dir.join("config.json"))
            .unwrap();
        let copied = migrate_legacy_dir(&legacy, &dir);
        assert_eq!(copied, 2, "only A.css + B.css copied");
        assert!(!base.join("victim.txt").exists(), "dst symlink followed");
        assert_eq!(
            std::fs::read_to_string(dir.join("themes/B.css")).unwrap(),
            "css"
        );
        assert!(!dir.join("escape.txt").exists());
        assert!(!dir.join("dangling.json").exists());
        assert!(!dir.join("loop").exists());
        // Idempotent and concurrent-safe shape: second run copies 0
        // and never overwrites.
        std::fs::write(dir.join("themes/A.css"), "mine").unwrap();
        assert_eq!(migrate_legacy_dir(&legacy, &dir), 0);
        assert_eq!(
            std::fs::read_to_string(dir.join("themes/A.css")).unwrap(),
            "mine"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn private_temp_dir_rejects_planted_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!(
            "openmd-private-{}-{}",
            std::process::id(),
            crate::util::random_suffix()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let victim = base.join("victim");
        std::fs::create_dir_all(&victim).unwrap();
        let candidate = base.join("openmd");
        std::os::unix::fs::symlink(&victim, &candidate).unwrap();
        let chosen = ensure_private_dir(&candidate);
        assert_ne!(chosen, candidate, "planted symlink must not be used");
        assert!(chosen.is_dir());
        assert_eq!(
            std::fs::metadata(&chosen).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // A world-readable owned dir is tightened to 0700.
        let loose = base.join("loose");
        std::fs::create_dir_all(&loose).unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755))
            .unwrap();
        assert_eq!(ensure_private_dir(&loose), loose);
        assert_eq!(
            std::fs::metadata(&loose).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn config_partial_extensions_only_keeps_item_rest_defaults() {
        // Only `extensions` written (and only one switch inside it):
        // that switch survives; omitted fields keep their pre-v18
        // values (an existing file is never flipped by a default
        // change) — previously the missing first fields failed the
        // whole parse and the file was silently reset on next save.
        let cfg: Config =
            serde_json::from_str(r#"{"extensions":{"highlight":true}}"#).unwrap();
        assert!(cfg.extensions.highlight);
        assert!(!cfg.extensions.inline_math);
        let d = Config::default();
        assert_eq!(cfg.theme, d.theme);
        assert_eq!(cfg.font_size, 15.0, "existing file keeps old font size");
        assert_eq!(cfg.autosave_minutes, d.autosave_minutes);
        assert!(cfg.code_line_numbers, "existing file keeps line numbers on");
        // Empty object is a valid config too (all legacy fallbacks).
        let cfg: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg.theme, d.theme);
        assert!(cfg.code_line_numbers);
        assert!(cfg.welcome_shown);
    }

    #[test]
    fn corrupt_config_is_backed_up_not_silently_dropped() {
        let base = std::env::temp_dir().join(format!(
            "openmd-config-corrupt-{}-{}",
            std::process::id(),
            crate::util::random_suffix()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join("config.json");
        std::fs::write(&path, "{not json").unwrap();
        let issue = load_config_file(&path).unwrap_err();
        let backup = issue.backup.expect("backup path");
        assert_eq!(backup, base.join("config.json.bak"));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "{not json");
        // A second corruption keeps the first backup and takes .bak.1.
        std::fs::write(&path, "{also bad").unwrap();
        let issue2 = load_config_file(&path).unwrap_err();
        assert_eq!(issue2.backup, Some(base.join("config.json.bak.1")));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "{not json");
        // Reloading the same corrupt file reuses its backup instead
        // of minting .bak.2 (every new window loads the config).
        let issue3 = load_config_file(&path).unwrap_err();
        assert_eq!(issue3.backup, Some(base.join("config.json.bak.1")));
        assert!(!base.join("config.json.bak.2").exists());
        // Missing file is not an issue; a partial file loads.
        assert!(load_config_file(&base.join("nope.json")).unwrap().is_none());
        std::fs::write(&path, r#"{"extensions":{"diagrams":true}}"#).unwrap();
        let cfg = load_config_file(&path).unwrap().unwrap();
        assert!(cfg.extensions.diagrams);
        let _ = std::fs::remove_dir_all(&base);
    }
    #[test]
    fn window_geometry_sanitizes_absurd_values() {
        let mut cfg: Config = serde_json::from_str(
            r#"{"window_width":900,"window_height":600,"window_x":-1200,"window_y":90,"sidebar_width":300}"#,
        )
        .unwrap();
        cfg.sanitize();
        assert_eq!(cfg.window_width, Some(900.0));
        assert_eq!(cfg.window_x, Some(-1200.0)); // second monitor
        assert_eq!(cfg.sidebar_width, Some(300.0));
        let mut bad: Config = serde_json::from_str(
            r#"{"window_width":1e30,"window_height":-5,"window_x":999999,"window_y":0,"sidebar_width":10}"#,
        )
        .unwrap();
        bad.sanitize();
        assert_eq!(bad.window_width, None);
        assert_eq!(bad.window_height, None);
        assert_eq!(bad.window_x, None);
        assert_eq!(bad.window_y, Some(0.0));
        assert_eq!(bad.sidebar_width, None);
        // Old config files without the fields still load.
        let old: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(old.window_width, None);
        assert!(!old.sidebar_open);
    }

}