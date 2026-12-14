//! App state and the eframe `App` implementation.
//!
//! The document's source of truth is `text: String`. `openmd_core::Document`
//! is mirrored through its public API (`Document::new`, `replace_range`,
//! `replace_text`) so the app follows the documented contract; the app's own
//! text always wins. Undo/redo is an app-level snapshot stack.

use crate::config::{Config, load_config_report, save_config};
use crate::fileindex::FileMatch;
use crate::i18n::{Lang, tr, tr_fmt};
use crate::images::ImageCache;
use crate::keybindings::load_bindings;
use crate::render::{self, HlCache};
use crate::search::SearchState;
use crate::theme::{self, ThemeTokens};
use egui::{Context, FontId, Key, KeyboardShortcut, RichText};
use openmd_core::{Document, Stats};
use openmd_markdown::{Extensions, ParsedDoc};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Messages from the background PDF-export thread.
pub(crate) enum PdfExportMsg {
    Progress(f32),
    /// Ok carries an optional post-processing warning to surface.
    Done(Result<Option<String>, String>),
}

/// A PDF export running on a background thread (the UI stays live;
/// progress + a cancel button show in the status bar).
/// A PicGo upload running on a background thread: the image is
/// inserted with its local path immediately (UI never blocks on a
/// hung PicGo), and the reference is rewritten to the remote URL
/// when the upload lands.
pub(crate) struct PicGoJob {
    rx: std::sync::mpsc::Receiver<Result<String, String>>,
    /// Reference as written in the document (local path).
    reference: String,
    /// Paste-created local file to delete once the URL replaces it.
    cleanup: Option<PathBuf>,
    /// Identity of the document the image was inserted into. If
    /// the user switched documents while the upload ran, the job
    /// is dropped: the new document is never rewritten and the
    /// local file is never deleted on its behalf.
    doc_identity: u64,
}

pub(crate) struct PdfExportJob {
    rx: std::sync::mpsc::Receiver<PdfExportMsg>,
    out: PathBuf,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// What to do after a native file dialog returns (Windows/Linux:
/// dialog runs off the UI thread so egui never shows "Not Responding").
#[derive(Clone)]
enum DialogThen {
    OpenFile,
    OpenFolder,
    SaveAs,
    ExportHtml { styled: bool },
    ExportPng,
    ExportPdf,
    ExportPandoc { writer: String, ext: String },
    ImportPandoc,
    InsertImages,
}

enum DialogReply {
    File(Option<PathBuf>),
    Files(Option<Vec<PathBuf>>),
}

struct NativeDialogJob {
    rx: std::sync::mpsc::Receiver<(DialogReply, Duration)>,
    then: DialogThen,
}

/// A large file (>16 MiB) being read/decoded/parsed on a worker
/// thread (v18, see `bigfile.rs`). The previous document stays
/// in place until the load succeeds; `generation` guards against
/// a superseded load installing over a newer open.
pub struct PendingLoad {
    pub generation: u64,
    pub path: PathBuf,
    pub size: u64,
    pub progress: std::sync::Arc<crate::bigfile::LoadProgress>,
    /// `None` until the UI thread spawns the worker (see
    /// `poll_pending_load`): at startup `start_pending_load`
    /// runs on the deprioritized prep thread, and a worker
    /// spawned there would inherit its nice level and parse
    /// at reduced priority against the spinner's repaints.
    pub rx: Option<std::sync::mpsc::Receiver<(u64, crate::bigfile::LoadOutcome)>>,
}

/// The three view modes (Typora: live preview / source / split).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Preview,
    Source,
    Split,
}

/// Sidebar tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarTab {
    Files,
    Outline,
    Search,
}

/// Settings panel tab (Typora Preference tabs, §12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Editor,
    Markdown,
    Export,
    Image,
    Appearance,
    Advanced,
}

/// Inline formatting operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatKind {
    Bold,
    Italic,
    Code,
    Link,
    Strikethrough,
    Underline,
    /// `==highlight==` (extension switch `highlight`).
    Highlight,
    /// `^superscript^` (extension switch `superscript`).
    Superscript,
    /// `~subscript~` (extension switch `subscript`).
    Subscript,
}

impl FormatKind {
    /// (open, close) source markers for this format.
    pub fn markers(self) -> (&'static str, &'static str) {
        match self {
            FormatKind::Bold => ("**", "**"),
            FormatKind::Italic => ("*", "*"),
            FormatKind::Code => ("`", "`"),
            FormatKind::Link => ("[", "](url)"),
            FormatKind::Strikethrough => ("~~", "~~"),
            FormatKind::Underline => ("<u>", "</u>"),
            FormatKind::Highlight => ("==", "=="),
            FormatKind::Superscript => ("^", "^"),
            FormatKind::Subscript => ("~", "~"),
        }
    }
}

/// Undo/redo snapshot budgets (v16 perf): snapshots are whole
/// document copies, so a count cap alone lets a 5 MB document
/// pin 200 x 5 MB = 1 GB of history. The byte budget binds
/// first on large documents (64 MiB still holds ~12 snapshots
/// of a 5 MB file); the 200-entry cap binds first on small
/// ones, exactly as before. The newest snapshot is always
/// kept, even if it alone exceeds the budget.
pub(crate) const MAX_SNAPSHOT_ENTRIES: usize = 200;
pub(crate) const MAX_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;

pub(crate) fn trim_snapshot_stack(stack: &mut Vec<String>) {
    let mut bytes: usize = stack.iter().map(|s| s.len()).sum();
    while stack.len() > 1
        && (stack.len() > MAX_SNAPSHOT_ENTRIES || bytes > MAX_SNAPSHOT_BYTES)
    {
        bytes -= stack[0].len();
        stack.remove(0);
    }
}

/// Clean a heading into a safe file-name stem for Save As: path
/// separators and other characters illegal on Windows/macOS/Linux
/// (`/ \ : * ? " < > |` and control chars) become `-`, runs of
/// whitespace collapse to one space, leading/trailing dots and
/// spaces are trimmed (hidden-file / trailing-dot traps), and the
/// result is capped at 80 chars. `None` when nothing usable remains.
pub fn sanitize_file_stem(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut last_space = false;
    for c in raw.chars() {
        let c = if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            || c.is_control()
        {
            '-'
        } else {
            c
        };
        if c.is_whitespace() {
            if last_space || out.is_empty() {
                continue;
            }
            out.push(' ');
            last_space = true;
        } else {
            out.push(c);
            last_space = false;
        }
    }
    let trimmed = out.trim().trim_matches('.').trim();
    // Collapse dashes left by adjacent illegal chars ("a:/b" -> "a-b").
    let mut collapsed = String::new();
    let mut last_dash = false;
    for c in trimmed.chars() {
        if c == '-' && last_dash {
            continue;
        }
        last_dash = c == '-';
        collapsed.push(c);
    }
    let capped: String = collapsed.chars().take(80).collect();
    let capped = capped
        .trim()
        .trim_matches(['.', '-', ' '])
        .trim()
        .to_string();
    if capped.is_empty() || capped.chars().all(|c| c == '-') {
        None
    } else {
        Some(capped)
    }
}

/// Block kinds whose own syntax a snippet inserted *inside* them
/// would corrupt (fence / front matter / table grid / raw HTML /
/// callout quote / definition list …). Insert actions landing in
/// one of these — block editor or Source/Split cursor alike —
/// insert after the whole block instead.
pub fn is_structural_block(kind: &openmd_markdown::BlockKind) -> bool {
    use openmd_markdown::BlockKind::*;
    matches!(
        kind,
        CodeBlock { .. }
            | Table
            | Math { .. }
            | Diagram { .. }
            | Yaml
            | Hr
            | Toc
            | Html
            | FootnoteDef { .. }
            | Callout { .. }
            | DefinitionList
    )
}

/// Markdown source for a new table: `rows` total rows including the
/// header row (clamped 2..=50), `cols` columns (clamped 1..=20).
pub fn table_snippet(rows: usize, cols: usize) -> String {
    let rows = rows.clamp(2, 50);
    let cols = cols.clamp(1, 20);
    let header = format!("|{}", " Header |".repeat(cols));
    let sep = format!("|{}", " --- |".repeat(cols));
    let body_row = format!("|{}", "  |".repeat(cols));
    let mut out = format!("{header}\n{sep}");
    for _ in 1..rows {
        out.push('\n');
        out.push_str(&body_row);
    }
    out
}

/// Convert paragraph/list source into a task list: every non-empty
/// line becomes `- [ ] …` (existing bullet/ordered markers and
/// heading hashes are replaced, indent kept). When every non-empty
/// line already is a task item, the checkboxes are removed instead
/// (toggle back to a plain bullet list).
pub fn task_list_source(src: &str) -> String {
    fn split_task(line: &str) -> Option<(usize, bool)> {
        // (byte offset of the checkbox, checked)
        let indent = line.len() - line.trim_start().len();
        let rest = &line[indent..];
        for marker in ["- ", "* ", "+ "] {
            if let Some(after) = rest.strip_prefix(marker) {
                if after.starts_with("[ ] ") || after == "[ ]" {
                    return Some((indent + marker.len(), false));
                }
                // `- [x]` at end of line (no trailing space) is
                // already a checked task item; without this it got
                // a second checkbox prepended.
                if after.starts_with("[x] ")
                    || after.starts_with("[X] ")
                    || after == "[x]"
                    || after == "[X]"
                {
                    return Some((indent + marker.len(), true));
                }
            }
        }
        None
    }
    let lines: Vec<&str> = src.lines().collect();
    let non_empty: Vec<&&str> = lines.iter().filter(|l| !l.trim().is_empty()).collect();
    if non_empty.is_empty() {
        return "- [ ] ".to_string();
    }
    if non_empty.iter().all(|l| split_task(l).is_some()) {
        return lines
            .iter()
            .map(|l| match split_task(l) {
                Some((at, _)) => {
                    let mut out = l[..at].to_string();
                    out.push_str(l[at + 3..].trim_start_matches(' '));
                    // Keep "- " + content (or just "- " when empty).
                    if out.trim_end().ends_with('-') && !out.ends_with(' ') {
                        out.push(' ');
                    }
                    out
                }
                None => l.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    lines
        .iter()
        .map(|l| {
            if l.trim().is_empty() {
                return l.to_string();
            }
            if split_task(l).is_some() {
                return l.to_string();
            }
            let indent_len = l.len() - l.trim_start().len();
            let (indent, rest) = l.split_at(indent_len);
            // Strip an existing list marker or heading hashes.
            let content = if let Some(after) = rest
                .strip_prefix("- ")
                .or_else(|| rest.strip_prefix("* "))
                .or_else(|| rest.strip_prefix("+ "))
            {
                after
            } else if rest.starts_with('#') {
                rest.trim_start_matches('#').trim_start()
            } else {
                let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
                if digits > 0
                    && (rest[digits..].starts_with(". ") || rest[digits..].starts_with(") "))
                {
                    &rest[digits + 2..]
                } else {
                    rest
                }
            };
            format!("{indent}- [ ] {content}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Layout of one rendered table (screen coordinates, this frame),
/// recorded during rendering so drag-reorder drop targets and the
/// right-click menu know which row/column the pointer is over.
#[derive(Debug, Clone)]
pub struct TableLayout {
    /// Rects of the rendered rows (index 0 = header, 1.. = body rows).
    pub row_rects: Vec<egui::Rect>,
    /// Rects of the columns (index = column).
    pub col_rects: Vec<egui::Rect>,
    /// Whole table rect.
    pub table_rect: egui::Rect,
}

impl Default for TableLayout {
    fn default() -> Self {
        Self {
            row_rects: Vec::new(),
            col_rects: Vec::new(),
            table_rect: egui::Rect::NOTHING,
        }
    }
}

/// One button of the hover table toolbar (+Row/−Row/+Col/−Col).
/// The buttons are rendered inside the block, but the block row's
/// interact is created after them and is topmost for clicks, so the
/// buttons' own `clicked()` never fires; their rects are recorded
/// while rendering and the row click route dispatches by coordinate
/// (same mechanism as task checkboxes / links / images).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableToolbarAction {
    AddRow,
    DelRow,
    AddCol,
    DelCol,
}

/// A recorded table-toolbar rect is only trustworthy for the frame
/// it was recorded in and the next one: the toolbar floats over the
/// previous block, whose row click route runs before the table
/// re-renders in the same frame, so last frame's rects must still
/// dispatch. Anything older is stale — e.g. a table scrolled out of
/// the virtualized viewport never refreshes its rects, and its old
/// screen coordinates must not delete rows/columns of an off-screen
/// table when clicked (v19 review B-1).
pub fn table_toolbar_rect_fresh(recorded_frame: u64, now_frame: u64) -> bool {
    now_frame.saturating_sub(recorded_frame) <= 1
}

/// An in-progress row/column drag reorder on a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableDrag {
    Row { key: u64, from: usize },
    Col { key: u64, from: usize },
}

/// A request from a window to the multi-window root (`RootApp` in
/// main.rs): open a new window, or focus the next window. The root
/// drains these after each window's update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowRequest {
    NewWindow,
    FocusNext,
    /// Open a recovered untitled draft in a new window (the current
    /// window's document stays untouched).
    OpenDraft(String),
    /// Open a file in a new window (multi-file drag-and-drop:
    /// first file takes this window, the rest get their own).
    OpenFile(PathBuf),
    /// Import a file (Pandoc) in a new window.
    ImportFile(PathBuf),
}

/// Esc completion popup (Typora): emoji shortcodes after `:`
/// and LaTeX commands after `\`, completed from the partial
/// word before the cursor in the block editor.
#[derive(Debug, Clone)]
pub struct Completion {
    /// (label shown, text inserted replacing `start..end`).
    pub items: Vec<(String, String)>,
    /// Byte offset in `edit_buf` where the partial word starts.
    pub start: usize,
    /// Byte offset of the cursor when the popup opened (the
    /// partial word's end). Applying validates the cursor is
    /// still here and the partial text is unchanged, so a
    /// mouse move / edit in between cannot splice the
    /// completion into the wrong place (B1, v17 fix2).
    pub end: usize,
    /// The partial word as typed (`:smi` / `\alp`).
    pub partial: String,
    pub selected: usize,
}

/// LaTeX commands offered by Esc completion inside math.
pub const MATH_COMMANDS: &[&str] = &[
    "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta",
    "theta", "iota", "kappa", "lambda", "mu", "nu", "xi", "pi",
    "rho", "sigma", "tau", "upsilon", "phi", "chi", "psi", "omega",
    "Gamma", "Delta", "Theta", "Lambda", "Xi", "Pi", "Sigma",
    "Phi", "Psi", "Omega", "infty", "partial", "nabla", "forall",
    "exists", "in", "notin", "subset", "supset", "subseteq",
    "cup", "cap", "emptyset", "leq", "geq", "neq", "approx",
    "equiv", "sim", "propto", "pm", "mp", "times", "cdot", "div",
    "sum", "prod", "int", "oint", "lim", "sup", "inf", "max",
    "min", "sin", "cos", "tan", "log", "ln", "exp", "sqrt",
    "frac", "dfrac", "tfrac", "binom", "left", "right", "begin",
    "end", "text", "mathrm", "mathbf", "mathit", "mathbb",
    "mathcal", "mathfrak", "overline", "underline", "hat",
    "vec", "dot", "ddot", "tilde", "bar", "rightarrow",
    "leftarrow", "Rightarrow", "Leftarrow", "Leftrightarrow",
    "mapsto", "to", "gets", "ldots", "cdots", "vdots", "ddots",
    "angle", "perp", "parallel", "triangle", "square", "circ",
    "bullet", "star", "dagger", "prime", "degree",
];

/// A document-replacing action held back by the unsaved-changes
/// confirmation (confirm_on_exit): New / Close / Open must not
/// silently discard a dirty document any more than closing the
/// window may.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingDocAction {
    New,
    Close,
    Load(PathBuf),
    /// A Pandoc import already converted (so conversion failures are
    /// known before the user discards anything) but not yet written
    /// to its `.md` file: cancelling the confirmation leaves no
    /// orphan document behind. Extracted `assets/` images are the
    /// one residue — they are written during conversion.
    ImportPandoc {
        source: PathBuf,
        md: String,
        warnings: Vec<String>,
    },
}

/// Which editor surface Edit-menu / clipboard commands act on: the
/// Preview block editor (or the Preview document itself when nothing
/// is being edited) versus the Source/Split source editor. Tracked
/// from focus so menu clicks — which steal focus — still act on the
/// surface the user was last editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditSurface {
    Preview,
    Source,
}

/// Which panel owns a non-document text field, so clipboard /
/// shortcut routing can tell whether that field is actually the
/// focused widget (and whether its panel is still open) instead of
/// guessing from panel-open flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFieldOwner {
    Sidebar,
    Search,
    QuickOpen,
    Settings,
    Dialog,
    /// Floating code-block language label input (render.rs).
    CodeLang,
}

/// Ctrl+V release-fallback decision: fire only when this press
/// cycle produced no Paste event. Time-based suppression both
/// double-pasted on a long hold (>0.6s) and dropped rapid second
/// presses; the press-cycle flag has neither failure.
pub fn paste_release_fallback(had_paste_event: bool) -> bool {
    !had_paste_event
}

/// Floating-toolbar position: centred below the selection
/// (above it only when there is no room below — the old
/// above-first placement always covered the previous line),
/// always clamped inside the screen.
pub fn floating_toolbar_pos(sel: egui::Rect, screen: egui::Rect) -> egui::Pos2 {
    let x = (sel.center().x - 110.0)
        .clamp(screen.min.x + 4.0, (screen.max.x - 224.0).max(screen.min.x + 4.0));
    let y = if sel.max.y + 6.0 + 44.0 <= screen.max.y {
        sel.max.y + 6.0
    } else {
        sel.min.y - 40.0
    };
    let y = y.clamp(
        screen.min.y + 4.0,
        (screen.max.y - 44.0).max(screen.min.y + 4.0),
    );
    egui::pos2(x, y)
}

/// Unix inode of a file, for external-rename following.
pub fn file_inode(meta: &std::fs::Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(meta.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// Idle heartbeat interval (v19-c): dirty or focused-titled
/// windows wake every 2 s (draft/autosave/external-change
/// timing); a clean titled window in the background sleeps 15 s
/// and a clean untitled one 20 s, instead of rendering a full
/// frame every 2 s forever.
pub fn heartbeat_interval(modified: bool, titled: bool, focused: bool) -> Duration {
    if modified || (titled && focused) {
        Duration::from_secs(2)
    } else if titled {
        Duration::from_secs(15)
    } else {
        Duration::from_secs(20)
    }
}

/// Fingerprint of the open file as last read/written by this window:
/// mtime + length + content hash. An external rewrite (git pull,
/// sync folder, another editor, a second OpenMD window on the same
/// file) changes at least the hash, which is how silent overwrites
/// are detected before save and while idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskStamp {
    pub mtime: Option<std::time::SystemTime>,
    pub len: u64,
    pub hash: u64,
    /// Unix inode, for following an external rename of the open
    /// file (same directory scan) instead of reporting it
    /// deleted (v19). `None` off Unix / unknown.
    pub ino: Option<u64>,
}

impl DiskStamp {
    pub fn of_bytes(path: &std::path::Path, bytes: &[u8]) -> Self {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut h = DefaultHasher::new();
        bytes.hash(&mut h);
        let meta = std::fs::metadata(path).ok();
        Self {
            mtime: meta.as_ref().and_then(|m| m.modified().ok()),
            len: bytes.len() as u64,
            hash: h.finish(),
            ino: meta.as_ref().and_then(file_inode),
        }
    }

    /// Current on-disk stamp, or `None` when the file is gone /
    /// unreadable.
    pub fn read(path: &std::path::Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        Some(Self::of_bytes(path, &bytes))
    }

    /// Same content (a bare `touch` only moves the mtime).
    pub fn same_content(&self, other: &DiskStamp) -> bool {
        self.len == other.len && self.hash == other.hash
    }
}

/// An external change to the open file that needs a user decision:
/// detected while idle with unsaved edits, or at save time (where
/// overwriting would silently discard the external version).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternalConflict {
    /// Stamp of the file currently on disk.
    pub disk: DiskStamp,
    /// True when the conflict was found by `save()` and a save is
    /// waiting on the decision (Overwrite completes it).
    pub pending_save: bool,
}

/// What a clicked Preview link should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkAction {
    /// `#heading` — jump inside this document.
    Anchor(String),
    /// http/https/ftp/mailto/tel — hand to the system browser/mailer.
    External(String),
    /// Relative path — resolve against the document folder.
    Relative(String),
    /// javascript:/data:/vbscript: etc. — never opened.
    Blocked(String),
}

/// Classify a link destination from the document. Pure, for tests.
pub fn classify_link(url: &str) -> LinkAction {
    let url = url.trim();
    // C0 controls (e.g. a literal \u{1} before `javascript:` from
    // an entity) are never legitimate in a link destination.
    if url.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
        return LinkAction::Blocked(url.to_string());
    }
    if let Some(anchor) = url.strip_prefix('#') {
        return LinkAction::Anchor(anchor.to_string());
    }
    let lower = url.to_ascii_lowercase();
    for scheme in ["http://", "https://", "ftp://", "mailto:", "tel:"] {
        if lower.starts_with(scheme) {
            return LinkAction::External(url.to_string());
        }
    }
    // Any other explicit scheme (javascript:, data:, file:, …) is
    // refused: a Markdown file must not launch arbitrary handlers.
    let has_scheme = lower
        .split(':')
        .next()
        .is_some_and(|s| {
            !s.is_empty()
                && s.bytes().next().is_some_and(|c| c.is_ascii_alphabetic())
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
                && lower[s.len()..].starts_with(':')
                // A Windows drive path (C:\…) is a path, not a scheme.
                && !(s.len() == 1 && (lower[1..].starts_with(":\\") || lower[1..].starts_with(":/")))
        });
    if has_scheme {
        return LinkAction::Blocked(url.to_string());
    }
    LinkAction::Relative(url.to_string())
}

/// Risk of opening a local-file link target with the system
/// handler (or in OpenMD). A Markdown document is untrusted
/// input: a clicked relative link must not silently launch an
/// executable, an HTML file (script in the browser), or a file
/// outside the document's own tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkRisk {
    /// Normal relative Markdown / image / document inside the
    /// document tree: open immediately.
    Safe,
    /// Absolute path, UNC path, outside the document tree, or a
    /// dangerous-but-legitimate type (.html, .svg, macros…):
    /// ask the user first, showing the resolved path.
    Confirm,
    /// Executable / script / installer types: never hand to the
    /// system handler from a document link.
    Blocked,
}

/// Extensions that execute (or install) when opened by the system
/// handler. Blocked outright from document links.
const EXECUTABLE_EXTS: &[&str] = &[
    "exe", "com", "bat", "cmd", "ps1", "psm1", "scr", "msi", "msp", "jar", "jse",
    "vbs", "vbe", "wsf", "wsh", "hta", "cpl", "msc", "reg", "inf", "lnk", "url",
    "scf", "dll", "sys", "drv", "ocx", "gadget", "application", "xap", "xbap",
    "dmg", "pkg", "app", "deb", "rpm", "sh", "bash", "zsh", "fish", "ksh", "csh",
    "command", "workflow", "action", "terminal",
];

/// Extensions that are legitimate to open but can carry active
/// content (HTML/SVG script, macros, script source, disk images):
/// confirmation required.
const CONFIRM_EXTS: &[&str] = &[
    "html", "htm", "xhtml", "shtml", "svg", "xml", "xsl", "xslt", "js", "mjs",
    "py", "pl", "rb", "php", "docm", "xlsm", "pptm", "dotm", "xltm", "potm",
    "iso", "img", "vhd", "vhdx", "chm", "hta",
];

/// Assess opening `target` (resolved from the raw link text
/// `raw`, already percent-decoded and fragment-stripped) for a
/// document in `doc_dir`. Pure apart from filesystem metadata
/// (canonicalisation resolves symlinks, so a link inside the
/// tree pointing outside it is still caught).
pub fn link_open_risk(
    raw: &str,
    target: &std::path::Path,
    doc_dir: Option<&std::path::Path>,
) -> LinkRisk {
    // Extension, tolerant of Windows trailing dot/space tricks
    // (`evil.exe.` / `evil.exe ` still execute there) and of a
    // double extension (`report.pdf.exe` is an exe; `evil.exe.pdf`
    // is suspicious enough to confirm).
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let trimmed_name = file_name.trim_end_matches(['.', ' ']);
    let ext = trimmed_name
        .rsplit('.')
        .next()
        .filter(|e| *e != trimmed_name)
        .unwrap_or("")
        .to_ascii_lowercase();
    if EXECUTABLE_EXTS.contains(&ext.as_str()) {
        return LinkRisk::Blocked;
    }
    let mut risk = LinkRisk::Safe;
    let confirm = |risk: &mut LinkRisk| {
        if *risk == LinkRisk::Safe {
            *risk = LinkRisk::Confirm;
        }
    };
    if CONFIRM_EXTS.contains(&ext.as_str()) {
        confirm(&mut risk);
    }
    // An executable-looking middle segment (evil.exe.pdf).
    let segments: Vec<&str> = trimmed_name.split('.').collect();
    if segments.len() > 2
        && segments[1..segments.len() - 1]
            .iter()
            .any(|seg| EXECUTABLE_EXTS.contains(&seg.to_ascii_lowercase().as_str()))
    {
        confirm(&mut risk);
    }
    // Alternate-data-stream / colon tricks in the final component.
    let raw_norm = raw.replace('\\', "/");
    let last_component = raw_norm.rsplit('/').next().unwrap_or("");
    if last_component.contains(':')
        && !(last_component.len() >= 2
            && last_component.as_bytes()[1] == b':'
            && raw_norm.len() == last_component.len())
    {
        confirm(&mut risk);
    }
    // Absolute / UNC / drive paths are never "just a relative
    // document link", however they were spelled.
    let is_unc = raw_norm.starts_with("//");
    let is_absolute = raw_norm.starts_with('/')
        || (raw_norm.len() >= 3
            && raw_norm.as_bytes()[0].is_ascii_alphabetic()
            && raw_norm.as_bytes()[1] == b':'
            && raw_norm.as_bytes()[2] == b'/');
    if is_unc || is_absolute {
        confirm(&mut risk);
    }
    // Outside the document tree (symlinks resolved). An untitled
    // document has no tree, so any local target confirms.
    let canonical_target = target.canonicalize().ok();
    match (doc_dir, &canonical_target) {
        (Some(dir), Some(target)) => {
            let canonical_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
            if !target.starts_with(&canonical_dir) {
                confirm(&mut risk);
            }
        }
        _ => confirm(&mut risk),
    }
    // A file with the executable bit set and no benign document
    // extension is a program, whatever it is called.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if target.is_file()
            && !matches!(
                ext.as_str(),
                "md" | "markdown" | "mdown" | "txt" | "png" | "jpg" | "jpeg" | "gif"
                    | "webp" | "bmp" | "pdf"
            )
            && std::fs::metadata(target)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        {
            return LinkRisk::Blocked;
        }
    }
    risk
}

/// Heading slugs come from `openmd_markdown::heading_slug` — the
/// same implementation the HTML exporter writes as heading `id`s,
/// so outline/TOC anchor jumps cannot drift from exported anchors.
pub use crate::util::write_atomic;

/// Do two paths name the same file? Exact equality, or equal
/// after canonicalisation (symlink / `.` / `..` spellings of the
/// original file picked again in a Save As dialog). A path that
/// does not exist yet only matches exactly.
pub(crate) fn same_file_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    a == b
        || match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => ca == cb,
            _ => false,
        }
}

/// Identity of a file for single-instance dedupe, computed
/// once per path (v19 review A-1: the launch dedupe used to
/// canonicalize both sides of every pair, O(n²) filesystem
/// walks for a multi-file launch). On Unix the (device, inode)
/// pair also catches hard links — two names for one file must
/// not open two windows that overwrite each other's saves.
/// A path that does not exist yet is identified by its
/// canonical parent + file name, so `./x.md` and `x.md` still
/// dedupe when the first open failed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum FileIdentity {
    #[cfg(unix)]
    Inode(u64, u64),
    Canonical(std::path::PathBuf),
    Lexical(std::path::PathBuf),
}

pub(crate) fn file_identity_key(path: &std::path::Path) -> FileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = std::fs::metadata(path) {
            return FileIdentity::Inode(meta.dev(), meta.ino());
        }
    }
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return FileIdentity::Canonical(canonical);
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if let Ok(parent) = std::fs::canonicalize(parent) {
            return FileIdentity::Canonical(parent.join(name));
        }
    }
    FileIdentity::Lexical(path.to_path_buf())
}

/// Largest char boundary <= `pos` in `s` (cursor restore safety).
fn floor_char_boundary(s: &str, pos: usize) -> usize {
    let mut pos = pos.min(s.len());
    while pos > 0 && !s.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

/// Replace `reference` with `display` only where it is an image
/// destination (`![alt](reference)`, `![alt](<reference>)`,
/// `<img src="reference">`) outside fenced code / inline code
/// spans. Prose mentions, ordinary links and prefix/suffix
/// neighbours (`reference.bak`, `xreference`) are content, not
/// references, and must not be rewritten by PicGo / paste
/// migration. Bare, a display path with spaces/parens gets the
/// angle form. Returns the new text and the replacement count.
fn replace_reference_outside_code(
    text: &str,
    reference: &str,
    display: &str,
) -> (String, usize) {
    fn fence_marker(line: &str) -> Option<(u8, usize, &str)> {
        // Strip blockquote markers / up to 3 spaces of indent.
        let mut t = line;
        loop {
            let trimmed = t.trim_start_matches(' ');
            if t.len() - trimmed.len() > 3 {
                return None;
            }
            t = trimmed;
            if let Some(rest) = t.strip_prefix('>') {
                t = rest.strip_prefix(' ').unwrap_or(rest);
            } else {
                break;
            }
        }
        let bytes = t.as_bytes();
        let ch = *bytes.first()?;
        if ch != b'`' && ch != b'~' {
            return None;
        }
        let len = bytes.iter().take_while(|&&b| b == ch).count();
        if len < 3 {
            return None;
        }
        Some((ch, len, &t[len..]))
    }
    fn replace_in_segment(
        segment: &str,
        reference: &str,
        display: &str,
        out: &mut String,
        count: &mut usize,
    ) {
        // Only an actual image destination is rewritten:
        // `![alt](reference)`, `![alt](<reference> "title")` and
        // `<img src="reference">`. Prose mentions, ordinary links,
        // `reference.bak` and `xreference` (prefix/suffix
        // neighbours) are content, not references, and stay put.
        let bytes = segment.as_bytes();
        let unescape = |raw: &str| -> String {
            let mut out = String::with_capacity(raw.len());
            let mut chars = raw.chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    if let Some(n) = chars.next() {
                        out.push(n);
                        continue;
                    }
                }
                out.push(c);
            }
            out
        };
        let needs_angle = display
            .chars()
            .any(|c| c <= ' ' || matches!(c, '(' | ')' | '<' | '>'));
        let mut i = 0usize;
        let mut copied = 0usize; // segment[..copied] already in out
        while i < bytes.len() {
            // Locate the destination range of the next image.
            let dest_range: Option<(usize, usize, bool)> = if bytes[i] == b'!'
                && bytes.get(i + 1) == Some(&b'[')
            {
                // Balanced-bracket alt (nested [b] inside alt).
                let mut depth = 0i32;
                let mut j = i + 1;
                let mut close = None;
                while j < bytes.len() {
                    match bytes[j] {
                        b'\\' => j += 1,
                        b'[' => depth += 1,
                        b']' => {
                            depth -= 1;
                            if depth == 0 {
                                close = Some(j);
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                match close {
                    Some(close) if bytes.get(close + 1) == Some(&b'(') => {
                        let mut j = close + 2;
                        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        if bytes.get(j) == Some(&b'<') {
                            // Angle destination: ends at unescaped '>'.
                            let start = j + 1;
                            let mut k = start;
                            let mut end = None;
                            while k < bytes.len() {
                                match bytes[k] {
                                    b'\\' => k += 1,
                                    b'>' => {
                                        end = Some(k);
                                        break;
                                    }
                                    b'<' => break,
                                    _ => {}
                                }
                                k += 1;
                            }
                            end.map(|e| (start, e, true))
                        } else {
                            let start = j;
                            let mut depth = 0i32;
                            while j < bytes.len() {
                                match bytes[j] {
                                    b'\\' => j += 1,
                                    b'(' => depth += 1,
                                    b')' if depth == 0 => break,
                                    b')' => depth -= 1,
                                    c if c.is_ascii_whitespace() && depth == 0 => break,
                                    _ => {}
                                }
                                j += 1;
                            }
                            (j > start).then_some((start, j, false))
                        }
                    }
                    _ => None,
                }
            } else if bytes[i] == b'<'
                && i + 4 <= bytes.len()
                && bytes[i + 1..i + 4].eq_ignore_ascii_case(b"img")
                && bytes
                    .get(i + 4)
                    .is_some_and(|c| c.is_ascii_whitespace() || *c == b'/' || *c == b'>')
            {
                // <img ... src="reference" ...>
                let tag_end = segment[i..].find('>').map(|e| i + e).unwrap_or(bytes.len());
                let tag = &segment[i..tag_end];
                let lower = tag.to_ascii_lowercase();
                let mut found = None;
                let mut search = 0usize;
                while let Some(rel) = lower[search..].find("src") {
                    let at = search + rel;
                    let before_ok = at == 0
                        || !(lower.as_bytes()[at - 1].is_ascii_alphanumeric()
                            || lower.as_bytes()[at - 1] == b'-');
                    let mut j = at + 3;
                    while j < tag.len() && tag.as_bytes()[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if before_ok && tag.as_bytes().get(j) == Some(&b'=') {
                        j += 1;
                        while j < tag.len() && tag.as_bytes()[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        match tag.as_bytes().get(j) {
                            Some(q @ (b'"' | b'\'')) => {
                                let start = j + 1;
                                if let Some(e) = tag[start..].find(*q as char) {
                                    found = Some((i + start, i + start + e, true));
                                }
                            }
                            Some(_) => {
                                let start = j;
                                let mut e = j;
                                while e < tag.len()
                                    && !tag.as_bytes()[e].is_ascii_whitespace()
                                    && tag.as_bytes()[e] != b'>'
                                {
                                    e += 1;
                                }
                                found = Some((i + start, i + e, true));
                            }
                            None => {}
                        }
                        break;
                    }
                    search = at + 3;
                }
                found
            } else {
                None
            };
            match dest_range {
                Some((start, end, angle)) => {
                    let raw = &segment[start..end];
                    if raw == reference || unescape(raw) == reference {
                        out.push_str(&segment[copied..start]);
                        if angle {
                            out.push_str(&display.replace('\\', "\\\\").replace('>', "\\>"));
                        } else if needs_angle {
                            out.push('<');
                            out.push_str(display);
                            out.push('>');
                        } else {
                            out.push_str(display);
                        }
                        *count += 1;
                        copied = end;
                    }
                    i = end.max(i + 1);
                }
                None => i += 1,
            }
        }
        out.push_str(&segment[copied..]);
    }
    fn replace_in_line(
        line: &str,
        reference: &str,
        display: &str,
        out: &mut String,
        count: &mut usize,
    ) {
        // Inline code spans (`…`, ``…``) are mentions, not refs.
        let bytes = line.as_bytes();
        let mut i = 0usize;
        let mut seg_start = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                // Find a closing run of exactly the same length.
                let mut j = i + run;
                let mut close = None;
                while j < bytes.len() {
                    if bytes[j] == b'`' {
                        let r = bytes[j..].iter().take_while(|&&b| b == b'`').count();
                        if r == run {
                            close = Some((j, j + r));
                            break;
                        }
                        j += r;
                    } else {
                        j += 1;
                    }
                }
                if let Some((cs, ce)) = close {
                    replace_in_segment(&line[seg_start..i], reference, display, out, count);
                    out.push_str(&line[i..ce]);
                    let _ = cs;
                    i = ce;
                    seg_start = ce;
                    continue;
                }
                i += run;
            } else {
                i += 1;
            }
        }
        replace_in_segment(&line[seg_start..], reference, display, out, count);
    }
    let mut out = String::with_capacity(text.len());
    let mut count = 0usize;
    let mut fence: Option<(u8, usize)> = None;
    for (n, line) in text.split_inclusive('\n').enumerate() {
        let _ = n;
        let body = line.strip_suffix('\n').unwrap_or(line);
        let newline = if line.ends_with('\n') { "\n" } else { "" };
        match fence {
            Some((ch, len)) => {
                out.push_str(line);
                if let Some((c2, l2, info)) = fence_marker(body) {
                    if c2 == ch && l2 >= len && info.trim().is_empty() {
                        fence = None;
                    }
                }
            }
            None => {
                if let Some((ch, len, info)) = fence_marker(body) {
                    // A backtick fence's info string may not itself
                    // contain backticks (that is inline code).
                    if ch == b'~' || !info.contains('`') {
                        fence = Some((ch, len));
                        out.push_str(line);
                        continue;
                    }
                }
                replace_in_line(body, reference, display, &mut out, &mut count);
                out.push_str(newline);
            }
        }
    }
    (out, count)
}

/// Byte offset + checked state of the task marker anchored at
/// the start of a list item's first line: optional indent, a
/// `-`/`*`/`+` bullet, whitespace, then `[ ]`/`[x]`/`[X]`.
/// Returns `None` when the line does not start with a task
/// marker — brackets later in the item text are not markers.
fn task_marker_offset(src: &str) -> Option<(usize, bool)> {
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= bytes.len() || !matches!(bytes[i], b'-' | b'*' | b'+') {
        return None;
    }
    i += 1;
    // Bullet must be followed by whitespace (not e.g. "-foo").
    if i >= bytes.len() || !matches!(bytes[i], b' ' | b'\t') {
        return None;
    }
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    let rest = src.get(i..i + 3)?;
    match rest {
        "[ ]" => Some((i, false)),
        "[x]" | "[X]" => Some((i, true)),
        _ => None,
    }
}

/// Cursor byte offset after the placeholder editor's buffer
/// changed from `prev` to `new`, derived from the diff (end of
/// the inserted run / start of the deleted run). The egui
/// `cursor_range` reported for the frame that batched several
/// fast-typed characters can lag behind the buffer (it pointed
/// after the first character of "aut"), and seeding the block
/// editor with that stale cursor made the following characters
/// insert mid-word, pushing the batched tail to the end
/// ("aofocus worksut"). The diff always agrees with the buffer.
pub(crate) fn placeholder_cursor_after_change(prev: &str, new: &str) -> usize {
    let (pb, nb) = (prev.as_bytes(), new.as_bytes());
    let mut prefix = 0;
    while prefix < pb.len().min(nb.len()) && pb[prefix] == nb[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < (pb.len() - prefix).min(nb.len() - prefix)
        && pb[pb.len() - 1 - suffix] == nb[nb.len() - 1 - suffix]
    {
        suffix += 1;
    }
    // Land on a char boundary in `new` (diff points can split a
    // multi-byte char when prev/new share lead bytes).
    let mut pos = nb.len() - suffix;
    while pos > 0 && !new.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

/// Markdown for smart paste from the clipboard's HTML target.
/// `None` when there is no HTML target or it converts to nothing
/// — the caller then lets the plain-text target paste instead.
/// With both targets present (browser copy) the HTML wins; with
/// only HTML, this is the only paste; with only text, `None`.
pub fn smart_paste_markdown(html: Option<&str>) -> Option<String> {
    let html = html?;
    let md = openmd_markdown::html2md::html_to_markdown(html);
    let md = md.trim();
    if md.is_empty() {
        None
    } else {
        Some(md.to_string())
    }
}

/// IME composition state after a frame's events: preedit text
/// means composing; commit / disabled / empty preedit ends it.
/// Pure so the composition lifecycle is unit-testable without a
/// real input method.
pub fn ime_composing_after(was: bool, events: &[egui::Event]) -> bool {
    let mut composing = was;
    for e in events {
        if let egui::Event::Ime(ime) = e {
            composing = match ime {
                egui::ImeEvent::Preedit(text) => !text.is_empty(),
                egui::ImeEvent::Commit(_) | egui::ImeEvent::Disabled => false,
                egui::ImeEvent::Enabled => composing,
            };
        }
    }
    composing
}

/// Normalize a block-editor commit: strip trailing blank
/// paragraphs (separators the editor added, e.g. heading Enter)
/// so they cannot dirty the document. If only trailing newlines
/// differ from the old source, return the old source verbatim
/// (commit_range then no-ops). Otherwise keep the old source's
/// trailing-newline style.
fn normalize_commit_source(old: &str, new: &str) -> String {
    let new_core = new.trim_end_matches(['\n', '\r']);
    if new_core.is_empty() {
        return new.to_string(); // block deletion handled by caller
    }
    let old_core = old.trim_end_matches(['\n', '\r']);
    if new_core == old_core {
        return old.to_string();
    }
    if new.ends_with("\n\n") {
        let old_suffix = &old[old_core.len()..];
        return format!("{new_core}{old_suffix}");
    }
    new.to_string()
}

/// A rename/new-file name must be a single path component:
/// `../evil`, `a/b`, `/abs/path` used to move/create files
/// outside the folder (v17 review I5). Returns the trimmed name.
fn valid_file_name(name: &str) -> Option<&str> {
    let name = name.trim();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return None;
    }
    Some(name)
}

/// Do two paths name the same filesystem object? Used to allow
/// case-only renames on case-insensitive filesystems, where the
/// destination "exists" because it is the source itself (I5).
fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (
            std::fs::symlink_metadata(a),
            std::fs::symlink_metadata(b),
        ) {
            return ma.dev() == mb.dev() && ma.ino() == mb.ino();
        }
        false
    }
    #[cfg(not(unix))]
    {
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => {
                ca.to_string_lossy().eq_ignore_ascii_case(&cb.to_string_lossy())
            }
            _ => false,
        }
    }
}

/// Would renaming `target` to `new_path` clobber something else?
/// `symlink_metadata`, not `exists`: a dangling symlink at the
/// destination was silently replaced (I5).
fn rename_would_clobber(
    target: &std::path::Path,
    new_path: &std::path::Path,
) -> bool {
    new_path != target
        && std::fs::symlink_metadata(new_path).is_ok()
        && !same_file(target, new_path)
}

pub struct OpenMdApp {
    pub text: String,
    pub doc: Document,
    pub parsed: ParsedDoc,
    pub ext: Extensions,
    pub path: Option<PathBuf>,
    pub folder: Option<PathBuf>,
    pub modified: bool,
    /// Text as of the last save/load. `modified` is `text !=
    /// saved_text`, recomputed after every edit/undo/redo, so
    /// editing back to the saved text clears the dirty flag.
    pub saved_text: String,
    pub undo_stack: Vec<String>,
    pub redo_stack: Vec<String>,
    pub editing: Option<usize>,
    pub editing_range: Range<usize>,
    pub edit_buf: String,
    pub edit_cursor: Option<Range<usize>>,
    pub edit_just_started: bool,
    pub pending_edit_cursor: Option<egui::text::CCursorRange>,
    pub view: ViewMode,
    pub source_buf: String,
    pub source_dirty_since: Option<Instant>,
    pub pending_source_sel: Option<(usize, usize)>, // char range in source_buf
    /// Cursor (char index) in the source editor, tracked each frame so
    /// smart paste can insert at the cursor.
    pub source_cursor: Option<usize>,
    pub sidebar_open: bool,
    pub sidebar_tab: SidebarTab,
    pub theme: ThemeTokens,
    pub theme_name: String,
    pub config: Config,
    /// Last config snapshot this window persisted (or loaded), for
    /// the multi-window three-way merge in `persist_config`.
    pub config_base: Config,
    /// Focus the source editor on its next frame (mode switch must
    /// not strand the keyboard: Ctrl+/ then typing used to vanish).
    pub source_focus_requested: bool,
    /// Which modal dialog already received its one-time keyboard
    /// focus (v17-c: confirm dialogs used to be mouse-only — no
    /// autofocus, no Esc, Tab never reached the buttons).
    pub dialog_focused_for: Option<&'static str>,
    pub zoom: f32,
    pub search: SearchState,
    pub last_search_query: String,
    pub search_focus_requested: bool,
    pub settings_open: bool,
    pub settings_tab: SettingsTab,
    /// Top-level menu button widget ids (File..Help), recorded
    /// each frame by the menu bar so Alt+mnemonic / F10 /
    /// Left-Right menu keyboard navigation can open them (v19).
    pub menu_button_ids: Vec<egui::Id>,
    /// Keep an auto-hidden menu bar revealed while a menu opened
    /// from the keyboard is up.
    pub menu_bar_reveal: bool,
    /// Menu index to open once the (auto-hidden) menu bar has
    /// rendered and recorded its button ids.
    pub menu_pending_open: Option<usize>,
    /// In-flight native file dialog (rfd). Kept off the UI thread
    /// on Windows/Linux so opening File → Open cannot freeze the
    /// window as "Not Responding".
    native_dialog: Option<NativeDialogJob>,
    pub about_open: bool,
    /// Help → Markdown Reference cheat-sheet window.
    pub md_reference_open: bool,
    /// Status-bar word-count detail popup.
    pub word_count_open: bool,
    /// Last frame's hovered-file identities for the drop
    /// overlay (v17 fix2): repaint only when the set changes,
    /// instead of spinning a frame loop for the whole hover.
    pub last_hovered_files: Vec<String>,
    /// Widget id of the current block editor, recorded by the
    /// renderer so handle_shortcuts can request focus back
    /// after Escape (egui's Focus::begin_pass surrenders focus
    /// on Escape before update runs — B1).
    pub edit_widget_id: Option<egui::Id>,
    /// Screen rect of the current block-editor selection, recorded
    /// by the renderer so the floating toolbar can follow it.
    pub edit_selection_rect: Option<egui::Rect>,
    /// Esc-triggered emoji/math completion popup state.
    pub completion: Option<Completion>,
    /// Pandoc install instructions shown when Pandoc is missing
    /// (File → Export/Import with Pandoc). `None` = no notice.
    pub pandoc_notice: Option<String>,
    /// Spell engine (Hunspell, built-in en_US dictionary).
    pub spell: crate::spell::SpellChecker,
    /// Cached misspelling count: (text_version, count).
    pub spell_err_count: Option<(u64, usize)>,
    /// In-progress chunked misspelling count:
    /// (text_version, next block index, running count). Counting a
    /// 5 MB document in one frame would stall the first frame, so
    /// the status bar advances it a few ms per frame instead.
    pub spell_count_job: Option<(u64, usize, usize)>,
    /// Misspelled-word rects recorded during this frame's render
    /// (rect, word, source range). The block row's interact is
    /// topmost, so the spell context menu is driven from the row
    /// response via these rects — a context menu on the word label
    /// itself never receives the right-click.
    pub spell_word_rects: Vec<(egui::Rect, String, usize, usize)>,
    /// Word the spell context menu was opened on:
    /// (block index, word, source range).
    pub spell_menu_target: Option<(usize, String, usize, usize)>,
    /// A request for the multi-window root (NewWindow / FocusNext).
    /// Drained by the root after each update.
    pub window_requests: Vec<WindowRequest>,
    /// The user clicked this window's close button (viewport
    /// close_requested). The root removes the window on seeing it.
    pub close_requested: bool,
    /// Stable id of this window, assigned by the root (0 = the first
    /// window). Used to find the next window for Ctrl+Tab.
    pub window_uid: u64,
    /// Last title sent to this viewport (avoids resending every frame).
    pub applied_viewport_title: String,
    /// Per-table column widths (px), keyed by a hash of the table
    /// source. A border drag stores the width; editing the table
    /// changes the hash and the widths reset to measured.
    pub table_col_widths: HashMap<u64, Vec<f32>>,
    /// Per-table layout recorded during this frame's rendering (for
    /// drop targets and the right-click menu). Cleared each frame.
    pub table_layouts: HashMap<u64, TableLayout>,
    /// An in-progress row/column drag reorder on a table.
    pub table_drag: Option<TableDrag>,
    /// The table cell the right-click menu was opened on:
    /// (block index, body row, column). Row/column are None over the
    /// header row / grip column.
    pub table_menu_target: Option<(usize, Option<usize>, Option<usize>)>,
    /// Hover table-toolbar button rects recorded while rendering:
    /// (block index, action, screen rect, frame recorded). Each table refreshes its
    /// own rects when rendered (last frame's rects feed the hover
    /// test, since the toolbar can be wider than the table); the
    /// block row click route dispatches toolbar clicks by coordinate
    /// because the row interact is topmost (see TableToolbarAction).
    pub table_toolbar_rects: Vec<(usize, TableToolbarAction, egui::Rect, u64)>,
    /// Clickable class-diagram link rects recorded while rendering:
    /// (block index, screen rect, URL). Only http/https/mailto.
    pub diagram_links: Vec<(usize, egui::Rect, String)>,
    /// Typewriter mode in Source/Split view: scroll offset that
    /// centres the cursor line, computed from the previous frame's
    /// galley and applied to the source ScrollArea.
    pub typewriter_source_scroll: Option<f32>,
    /// Session id for this window's untitled-document draft file
    /// (`untitled-draft-<id>.md` in the config dir); a fresh id per
    /// new document so sequential untitled docs keep separate drafts.
    pub untitled_draft_id: u64,
    pub last_draft_check: Instant,
    /// A row/column reorder decided during this frame's rendering
    /// (drag release inside the grid), applied after the grid so the
    /// commit (reparse) does not happen mid-render.
    /// (block index, drag, final index).
    pub table_pending_move: Option<(usize, TableDrag, usize)>,
    /// Interface language (from `config.language`).
    pub lang: Lang,
    /// Effective keybindings (defaults overridden by conf.user.json).
    pub bindings: HashMap<String, KeyboardShortcut>,
    /// Focus mode (F8): only the active paragraph stays at full
    /// strength; the rest is dimmed. Session-only, not persisted.
    pub focus_mode: bool,
    /// Typewriter mode (F9): the editing block stays centred.
    /// Session-only, not persisted.
    pub typewriter_mode: bool,
    /// Block the focus highlight follows (set when a block is clicked
    /// or jumped to; the editing block wins while editing).
    pub focus_block: Option<usize>,
    /// Insert-table grid picker (Ctrl+T / Paragraph → Table): open
    /// flag, hovered size (rows incl. header × columns), and the
    /// custom-size inputs for sizes beyond the grid.
    pub table_picker_open: bool,
    pub table_picker_hover: (usize, usize),
    pub table_picker_custom: (usize, usize),
    /// Quick Open (Ctrl+P) state. The file index is built lazily on
    /// first open, not at startup.
    pub qo_open: bool,
    pub qo_query: String,
    pub qo_results: Vec<PathBuf>,
    pub qo_index: Vec<PathBuf>,
    pub qo_index_root: Option<PathBuf>,
    pub qo_selected: usize,
    pub qo_focus_requested: bool,
    /// In-folder file search (sidebar Search tab).
    pub fs_query: String,
    pub fs_results: Vec<FileMatch>,
    pub fs_searched: bool,
    pub fullscreen: bool,
    pub draft_prompt: Option<(PathBuf, String)>,
    /// Leftover untitled draft currently being offered (v10: also
    /// when a file argument / restored session opened a document —
    /// restoring then opens a new window instead of replacing it).
    pub untitled_draft_prompt: Option<(PathBuf, String)>,
    /// Further untitled drafts waiting behind the current prompt,
    /// offered one at a time.
    pub untitled_draft_queue: Vec<(PathBuf, String)>,
    pub images: ImageCache,
    pub hl_cache: HlCache,
    /// Virtualization state (large documents): per-block height
    /// (estimate until the block has been rendered once, then measured,
    /// including the 8 px inter-block gap), its prefix sums, and the
    /// layout key the heights were built for. Cleared by `reparse()`.
    pub virt_heights: Vec<f32>,
    pub virt_prefix: Vec<f32>,
    /// Last layout width `virt_ensure` saw (for estimating the
    /// heights of blocks inserted by an incremental reparse).
    pub virt_avail_w: f32,
    /// Last scroll offset seen by the virtualized renderer, and a
    /// pending correction: when measured heights replace estimates
    /// for blocks above the viewport, the content would jump by
    /// the delta; the next frame's ScrollArea offset is shifted by
    /// the same amount so the visible content stays put.
    pub scroll_offset_y: f32,
    pub virt_scroll_adjust: f32,
    pub virt_key: (usize, u32, u32, u32, bool, u32),
    pub virt_footnote_est: f32,
    /// When the height estimates were last rebuilt, and whether a
    /// width-only rebuild is deferred (resize-drag throttle in
    /// `virt_ensure`).
    pub virt_last_rebuild: Option<std::time::Instant>,
    pub virt_width_pending: bool,
    /// Monotonic counter bumped on every mutation of `text`; the
    /// status-bar stats are cached against it so a 5 MB document is
    /// not re-scanned on every frame.
    pub text_version: u64,
    pub stats_cache: Option<(u64, Stats)>,
    /// In-flight background stats computation for a large
    /// document: (text_version it is counting, result channel).
    /// The status bar shows the previous stats until it lands
    /// instead of blocking the edit commit on a full recount.
    /// Cached Source-mode stats: (source_version, stats).
    pub stats_source_cache: Option<(u64, Stats)>,
    /// Cached uncommitted-edit stats delta (B4, v17 fix2):
    /// key (text_version, range start, range end, edit_buf
    /// len, edit_buf hash) -> (old block stats, new block
    /// stats). Without it `stats()` re-stripped and recounted
    /// the edited block on every frame (twice with the
    /// word-count window open).
    pub stats_edit_cache: Option<((u64, usize, usize, usize, u64), Stats, Stats)>,
    /// Cached placeholder-buffer stats: (len, hash) -> stats.
    pub stats_placeholder_cache: Option<((usize, u64), Stats)>,
    /// Cached `source_buf != text` verdict:
    /// (source_version, text_version, differs). The bare
    /// comparison was a full-document memcmp every frame.
    pub stats_source_diff_cache: Option<(u64, u64, bool)>,
    /// Cached word-count detail (stats, chars w/o spaces,
    /// paragraphs, headings) keyed like the edit delta plus
    /// source_version, so the detail window and the status
    /// bar share one口径 including uncommitted buffers (B4).
    pub word_count_cache:
        Option<((u64, u64, usize, usize, usize, u64), Stats, usize, usize, usize)>,
    pub stats_job: Option<(u64, std::sync::mpsc::Receiver<Stats>)>,
    /// Bumped on *every* `source_buf` content change: source
    /// editor typing, in-place `replace_range` actions, and
    /// wholesale replacement (commit / undo / redo / load / new /
    /// reload — all routed through `set_source_buf`, never a bare
    /// assignment). Together with the buffer's length and
    /// allocation pointer this keys the Source-mode caches below,
    /// replacing the per-frame O(document) scans/comparisons they
    /// used to do. A wholesale assignment that skipped the bump
    /// left `prev_source_buf` mirroring the previous document, so
    /// the first keystroke after a load/undo lost its typing
    /// transform (v15 B1).
    pub source_version: u64,
    /// `source_version` that `prev_source_buf` mirrors.
    pub prev_source_version: u64,
    /// Cached source-editor galley: (source_version, buf len,
    /// buf ptr, wrap width bits, font size bits, theme name,
    /// galley). egui calls the TextEdit layouter every frame;
    /// without this, each call copied the whole document into a
    /// LayoutJob and hashed it for egui's galley cache.
    pub source_galley_cache:
        Option<(u64, usize, usize, u32, u32, &'static str, std::sync::Arc<egui::Galley>)>,
    /// Cached line count: (source_version, buf len, buf ptr,
    /// line count).
    pub source_line_count_cache: Option<(u64, usize, usize, usize)>,
    /// Cached *visible* line-number galley: (line count, first
    /// line, last line, font size bits, colour, column width,
    /// galley). Only the viewport's numbers are laid out —
    /// a full-document numbers galley for 100k lines cost
    /// memory and per-frame tessellation for digits nobody
    /// could see.
    pub source_numbers_cache: Option<(
        usize,
        usize,
        usize,
        u32,
        egui::Color32,
        f32,
        std::sync::Arc<egui::Galley>,
    )>,
    /// Frames until a `malloc_trim` after leaving Source mode
    /// (Linux): egui's galley cache drops its reference to the
    /// source galley over a few frames, and only then can the
    /// allocator return the arena pages to the OS.
    pub malloc_trim_countdown: Option<u8>,
    /// Last cursor char-range converted to bytes:
    /// (source_version, buf len, buf ptr, char start, char end,
    /// byte start, byte end).
    pub source_sel_cache: Option<(u64, usize, usize, usize, usize, usize, usize)>,
    /// Cached `effective_modified` result and its key
    /// (text_version, source_version, source len, source ptr,
    /// text len, text ptr, saved len, saved ptr, modified flag,
    /// in-source-view flag). The pointers are belt-and-braces on
    /// top of the version counters: a same-length wholesale
    /// replacement must never hit a stale entry. `None` while a
    /// block edit is in progress (that path is not cached).
    pub effective_modified_cache: std::cell::Cell<
        Option<((u64, u64, usize, usize, usize, usize, usize, usize, bool, bool), bool)>,
    >,
    pub scroll_to: Option<usize>,
    pub inner_click: bool,
    pub expanded: HashSet<PathBuf>,
    /// The file tree needs a (re)scan before the sidebar shows it.
    /// Scanning is deferred until the sidebar first opens, so it
    /// stays off the startup path.
    pub tree_stale: bool,
    pub tree_entries: Vec<crate::sidebar::TreeEntry>,
    pub rename_target: Option<PathBuf>,
    pub rename_buf: String,
    pub new_file_open: bool,
    pub new_file_name: String,
    pub delete_target: Option<PathBuf>,
    pub status_msg: String,
    /// When the current `status_msg` was first displayed, for
    /// transient status messages (v19): success/info messages
    /// fall back to Ready after a few seconds instead of
    /// resident full paths; errors stay longer.
    pub status_seen: (String, Instant),
    /// Last config-save error already shown in `status_msg`
    /// (v15): repeated identical failures (e.g. a read-only
    /// config dir hit by every settings toggle) do not rewrite
    /// the status bar each time; cleared on the next success.
    pub config_save_error: Option<String>,
    pub last_autosave: Instant,
    pub last_draft_write: String,
    pub applied_theme: String,
    pub applied_font: f32,
    /// Fingerprint of the user-theme files at last load, for live
    /// reload when the file is edited on disk (v19-c).
    pub theme_stamp: u64,
    pub last_theme_check: Instant,
    /// Window geometry restore (v19-c): ignore viewport geometry
    /// until this instant (the WM may not have applied the
    /// restored size/position yet), then record changes into the
    /// config, persisted debounced + on exit.
    pub geometry_settle_until: Instant,
    pub geometry_dirty_since: Option<Instant>,
    pub profiled_first_frame: bool,
    /// Previous block-editor buffer, for typing transforms
    /// (auto-pair / smart punctuation / tab width).
    pub prev_edit_buf: String,
    /// Previous source-editor buffer, same purpose.
    pub prev_source_buf: String,
    /// Exit-confirmation dialog is open (confirm_on_exit setting).
    /// On-disk encoding of the open document (detected at load,
    /// preserved on save; see util::decode_document).
    pub doc_encoding: crate::util::DocEncoding,
    /// Suspected real encoding when the file was probably
    /// mis-decoded (Shift_JIS/Big5/EUC-KR/Latin-1 … read as GBK,
    /// or damaged bytes). While set, in-place save is blocked
    /// behind an explicit overwrite confirmation so the mojibake
    /// is never silently re-encoded over the original bytes.
    pub doc_encoding_suspect: Option<&'static str>,
    /// The encoding overwrite-confirmation dialog is open.
    pub encoding_save_confirm_open: bool,
    /// Save As target waiting on the encoding choice dialog.
    pub save_as_encoding_prompt: Option<PathBuf>,
    /// Task-list checkbox rects recorded during this frame's render:
    /// (block index, item source range, screen rect). The block row's
    /// interact is topmost, so checkbox clicks are routed by
    /// coordinate against these rects (like image clicks).
    pub task_rects: Vec<(usize, Range<usize>, egui::Rect)>,
    /// Footnote-reference rects recorded during this frame's
    /// render: (block index, screen rect, footnote label). Clicks
    /// are routed by coordinate like task checkboxes.
    pub footnote_rects: Vec<(usize, egui::Rect, String)>,
    /// The empty-document placeholder editor is active: `edit_buf`
    /// holds not-yet-committed placeholder text (whitespace only so
    /// far; the first real character commits and becomes a block).
    pub editing_placeholder: bool,
    /// Ask the placeholder editor to take keyboard focus next frame
    /// (empty start / new empty document: typing just works).
    pub placeholder_focus_requested: bool,
    /// Document-replacing action waiting on the unsaved-changes
    /// confirmation dialog.
    pub pending_doc_action: Option<PendingDocAction>,
    pub exit_confirm_open: bool,
    /// Background PDF export in flight, if any.
    pub pdf_export_job: Option<PdfExportJob>,
    /// Fingerprint of the open file as this window last read/wrote
    /// it (external-change detection; `None` = untitled / unknown).
    pub disk_stamp: Option<DiskStamp>,
    /// External change awaiting a Reload / Keep / Overwrite choice.
    pub external_conflict: Option<ExternalConflict>,
    /// Disk stamp the user already dismissed (Cancel), so the idle
    /// checker does not re-prompt until the file changes again.
    pub external_dismissed: Option<DiskStamp>,
    pub last_external_check: Instant,
    /// The open file vanished from disk (deleted / renamed /
    /// replaced by a directory) while this window holds the only
    /// copy. The document counts as unsaved for close/replace
    /// confirmation and keeps its recovery draft (v19-c: closing
    /// a clean-but-deleted document used to lose it silently).
    pub file_deleted_on_disk: bool,
    /// Last external-rename directory scan (B-9 throttle: once
    /// the file is known deleted, rescanning the folder on
    /// every check is wasted work).
    pub last_rename_scan: Option<Instant>,
    /// Files closed (or replaced) in this session, most recent last;
    /// Ctrl+Shift+T reopens from the end.
    pub closed_files: Vec<PathBuf>,
    /// Suppress the closed-files push for the load a reopen performs.
    pub suppress_closed_push: bool,
    /// Clickable Preview link rects recorded during this frame's
    /// render: (block index, screen rect, destination). The block
    /// row's interact is topmost, so link clicks are routed by
    /// coordinate against these rects (like task checkboxes).
    pub link_rects: Vec<(usize, egui::Rect, String)>,
    /// Surface Edit-menu clipboard commands act on (see EditSurface).
    pub edit_surface: EditSurface,
    /// Selection (byte range) in the source editor, tracked each
    /// frame so Edit-menu Cut/Copy/Paste work after the menu click
    /// steals keyboard focus.
    pub source_sel: Option<Range<usize>>,
    /// The source / block editor held keyboard focus last frame
    /// (native TextEdit clipboard handling owns Ctrl+C/X/V/A then).
    pub source_focused: bool,
    pub edit_focused: bool,
    /// Preview Select All: the whole document is selected (blocks
    /// render highlighted; Copy/Cut act on the full text).
    pub preview_select_all: bool,
    /// Cross-block document selection in Preview (source byte
    /// offsets, anchor/focus). `None` when nothing is selected;
    /// an empty range is a caret left by collapsing a selection.
    /// See `crate::docsel`.
    pub doc_sel: Option<crate::docsel::DocSelection>,
    /// In-progress pointer drag that may become `doc_sel`.
    pub sel_drag: Option<crate::docsel::SelDrag>,
    /// Text-run geometry recorded during the last Preview render
    /// pass, for selection hit-testing / highlight / visual-line
    /// keyboard motion. Rebuilt every frame; only the rendered
    /// (visible + overscan) blocks are present when virtualized.
    pub sel_segments: Vec<crate::docsel::TextSegment>,
    /// Block rects recorded during the last Preview render pass.
    pub sel_block_rects: Vec<crate::docsel::BlockRect>,
    /// Segment recording is enabled for the current render pass
    /// (interactive Preview only — the Split preview pane must not
    /// overwrite Preview geometry).
    pub sel_record: bool,
    /// A drag selection just ended: the block row's `clicked()`
    /// this frame must not enter the block editor.
    pub sel_suppress_click: bool,
    /// Block-editor geometry from the last render pass.
    pub editor_geom: Option<crate::docsel::EditorGeom>,
    /// Multi-click tracking for double-click word / triple-click
    /// paragraph selection (and drag granularity).
    pub sel_click: crate::docsel::ClickTracker,
    /// Large-file background load in flight, if any (v18).
    pub pending_load: Option<PendingLoad>,
    /// Generation counter for background loads: bumped on every
    /// new load and every cancellation, so a stale worker result
    /// can never install over a newer document.
    pub load_generation: u64,
    /// Virtualized Source editor state for large documents
    /// (v18, see `vsource.rs`); unused below the threshold.
    pub vsource: crate::vsource::VirtualSource,
    /// Visible-line galley cache for the virtualized editor:
    /// (source_version, font bits, theme name) -> line -> galley.
    /// Bounded to a few viewports by the renderer.
    pub vsource_galleys: (
        (u64, u32, &'static str),
        // line -> (display window, prefix ellipsis chars, galley)
        std::collections::HashMap<
            usize,
            (std::ops::Range<usize>, usize, std::sync::Arc<egui::Galley>),
        >,
    ),
    /// IME preedit (composition) text for the virtualized
    /// editor, painted at the cursor. Empty when not composing.
    pub vsource_preedit: String,
    /// Which Source editor rendered last frame (`true` =
    /// virtualized), for cursor/selection sync when an edit
    /// crosses the virtualization threshold and the other
    /// editor takes over. `None` after a view switch (the
    /// switch itself positions the cursor).
    pub source_virtual_last: Option<bool>,
    /// The user confirmed closing (Save/Discard in the dialog), so
    /// the next close request goes through.
    pub exit_confirmed: bool,
    /// Images pasted into an unsaved document: (staging file in the
    /// system temp dir, absolute path as inserted in the text). On
    /// the first save they are migrated next to the document (or into
    /// the copy-images folder) and the references rewritten, so the
    /// saved document never points into the temp dir.
    pub pending_pasted_images: Vec<(PathBuf, String)>,
    /// Local-file link awaiting the user's confirmation (absolute /
    /// outside-tree / .html-type target): (resolved path, fragment).
    pub pending_link_open: Option<(PathBuf, Option<String>)>,
    /// Background dictionary download in flight, if any.
    pub spell_download_rx: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    /// Folded code blocks, keyed by a hash of the block source
    /// (session-only, like table column widths).
    pub code_folded: HashSet<u64>,
    /// File-tree keyboard selection (sidebar Files tab).
    pub tree_selected: Option<PathBuf>,
    /// File-tree glob filter text (sidebar Files tab).
    pub tree_filter: String,
    /// Outline filter text (sidebar Outline tab).
    pub outline_filter: String,
    /// A sidebar text field (filter/search) held focus last frame,
    /// so clipboard chords belong to it, not the document.
    pub sidebar_text_focused: bool,
    /// IME composition (preedit) is active: shortcut/Enter/Escape
    /// handling must not steal composition keys or commit early.
    pub ime_composing: bool,
    /// A Paste event arrived for the current Ctrl+V press cycle and
    /// its V release has not been seen yet: the release fallback
    /// must not paste a second time, however long the key is held.
    pub paste_event_pending_release: bool,
    /// Registered non-document text fields (widget id + owning
    /// panel), for actual-focus clipboard/shortcut routing.
    pub other_text_fields: Vec<(egui::Id, TextFieldOwner)>,
    /// Document editor widget ids (block/placeholder + source), so
    /// they are never mistaken for "other" text fields.
    pub doc_editor_ids: Vec<egui::Id>,
    /// The sidebar was last clicked / keyboard-opened: file-tree
    /// arrow/Enter navigation only responds while this holds, so
    /// Preview scrolling and other panels keep their keys.
    pub sidebar_focused: bool,
    /// Last rendered sidebar rect, for click-focus tracking.
    pub sidebar_rect: Option<egui::Rect>,
    /// Cached Settings spell-language list: (fetched, languages).
    /// Rescanning dictionary dirs every frame is wasteful.
    pub spell_lang_cache: Option<(Instant, Vec<String>)>,
    /// PicGo uploads in flight (background threads).
    pub picgo_jobs: Vec<PicGoJob>,
    /// Clipboard image-URL verification in flight (B2, v17
    /// fix2): (doc_identity, result channel). The HEAD check
    /// used to run synchronously on the UI thread.
    pub image_url_job:
        Option<(u64, std::sync::mpsc::Receiver<(String, Result<bool, String>)>)>,
    /// Identity of the current document, bumped whenever the
    /// document is replaced (open / new / reload / draft restore).
    /// Async jobs (PicGo) bind to it so they never act on a
    /// different document than the one they started in. Save-as /
    /// rename keep the identity: same document, new path.
    pub doc_identity: u64,
}

/// Dialog button row (v19): right-aligned, primary action
/// rightmost (added first in the right-to-left layout),
/// matching Typora's dialogs instead of a left-aligned row of
/// identical buttons.
pub fn dialog_button_row<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), add)
        .inner
}

/// The emphasised default-action dialog button: accent fill
/// with a readable foreground. Focus still lands on the safe
/// Cancel/Later button (v17), so Enter never confirms a
/// destructive default by accident.
pub fn dialog_primary_button(
    ui: &mut egui::Ui,
    accent: egui::Color32,
    label: String,
) -> egui::Response {
    let lum = 0.2126 * accent.r() as f32 + 0.7152 * accent.g() as f32 + 0.0722 * accent.b() as f32;
    let fg = if lum > 150.0 {
        egui::Color32::from_rgb(0x1a, 0x1d, 0x21)
    } else {
        egui::Color32::WHITE
    };
    ui.add(
        egui::Button::new(egui::RichText::new(label).color(fg).strong())
            .fill(accent),
    )
}

/// How long a status message stays before falling back to
/// Ready (v19 transient status): errors/warnings linger,
/// everything else is brief. Progress messages refresh their
/// text as they change, which resets the clock.
pub fn status_ttl(msg: &str) -> Duration {
    let lower = msg.to_ascii_lowercase();
    let important = [
        "fail", "error", "warning", "could not", "cannot", "not found", "denied",
        "⚠", "失败", "失敗", "错误", "錯誤", "警告", "无法", "無法", "拒绝", "拒絕",
    ]
    .iter()
    .any(|k| lower.contains(k) || msg.contains(k));
    if important {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(6)
    }
}

impl OpenMdApp {
    /// Apply the configured theme to the egui context and record
    /// it as applied, so the first frame does not re-apply it.
    /// Split from construction so `main` can build the app on
    /// the startup-prep thread (no context there) and apply the
    /// theme in the eframe creation callback.
    pub fn apply_startup_theme(&mut self, ctx: &egui::Context) {
        theme::apply_theme(ctx, &self.theme, self.config.font_size);
        self.applied_theme = self.theme_name.clone();
        self.applied_font = self.font_size();
        crate::startup_prof::mark("apply_theme_done");
    }

    /// Construct the first window's app without an egui context:
    /// config, keybindings, initial file/folder or session
    /// restore, and the untitled-draft scan. Everything here is
    /// file IO and parsing, so `main` runs it on a prep thread
    /// overlapped with window/GL creation instead of serially
    /// after it. The caller applies the theme via
    /// [`Self::apply_startup_theme`] before the first frame;
    /// until then `applied_theme` is empty, so `update` would
    /// apply it on the first frame anyway.
    pub fn new_prepared(initial_path: Option<PathBuf>) -> Self {
        let (config, config_issue) = load_config_report();
        crate::startup_prof::mark("load_config_done");
        let lang = Lang::from_code(&config.language);
        let theme = theme::theme_by_name(&config.theme);
        let bindings = load_bindings();
        let mut app = Self::blank(config, lang, theme, bindings);
        let mut document_opened = false;
        if let Some(path) = initial_path {
            document_opened = true;
            if path.is_dir() {
                app.load_folder(path);
            } else {
                app.load_file(path);
            }
        } else if app.config.restore_session {
            // Reopen the last document (Typora startup behaviour).
            if let Some(last) = app.config.last_file.clone() {
                let p = PathBuf::from(&last);
                if p.is_file() {
                    document_opened = true;
                    app.load_file(p);
                } else {
                    app.reparse();
                }
            } else {
                app.reparse();
            }
        } else {
            app.reparse();
        }
        // Untitled-document draft recovery (v10): offer leftover
        // drafts at every startup — empty start, file argument and
        // restored session alike. They queue behind any titled-file
        // draft prompt and are offered one at a time; restoring
        // while a document is open opens a new window, so the open
        // document is never replaced or interrupted.
        app.untitled_draft_queue = Self::scan_untitled_drafts();
        app.advance_untitled_draft_prompt();
        // First-run welcome document (v18): only on a fresh
        // install — nothing opened or restored, no recent files,
        // no leftover drafts to recover, and a config that has
        // never recorded the welcome as shown (an existing config
        // without the field counts as shown; see config.rs). A
        // corrupt config also suppresses it: that user is not new,
        // and the status bar already has something to tell them.
        if !document_opened
            && !app.config.welcome_shown
            && app.config.recent_files.is_empty()
            && app.untitled_draft_queue.is_empty()
            && app.untitled_draft_prompt.is_none()
            && app.draft_prompt.is_none()
            && config_issue.is_none()
        {
            app.show_welcome_document();
        }
        app.note_config_issue(config_issue);
        crate::startup_prof::mark("load_file_done");
        app
    }

    /// A blank window (Ctrl+Shift+N): same initial state as `new`,
    /// but no initial file and no session restore; the theme is applied
    /// on its first frame in the new viewport's context (applied_theme
    /// starts empty, so `update` applies it there).
    pub fn new_blank() -> Self {
        let (config, config_issue) = load_config_report();
        let lang = Lang::from_code(&config.language);
        let theme = theme::theme_by_name(&config.theme);
        let bindings = load_bindings();
        let mut app = Self::blank(config, lang, theme, bindings);
        app.reparse();
        app.note_config_issue(config_issue);
        app
    }

    /// Present the first-run welcome document as a clean untitled
    /// document (unmodified, so closing it never prompts and no
    /// recovery draft is written for it) and persist
    /// `welcome_shown` immediately, so it is shown exactly once
    /// even if the app is killed right after startup.
    fn show_welcome_document(&mut self) {
        let text = crate::welcome::welcome_document(self.lang);
        self.text = text.to_string();
        self.bump_text_version();
        self.doc = Document::new(text);
        self.saved_text = text.to_string();
        self.modified = false;
        self.set_source_buf(text.to_string());
        self.reparse();
        self.config.welcome_shown = true;
        self.persist_config();
    }

    /// Surface a corrupt-config backup in the status bar (the file
    /// was copied aside and defaults are in use; see config.rs).
    fn note_config_issue(&mut self, issue: Option<crate::config::ConfigLoadIssue>) {
        if let Some(issue) = issue {
            self.status_msg = match &issue.backup {
                Some(backup) => {
                    self.tf("msg.config_corrupt", &[&backup.display().to_string()])
                }
                None => self.tf(
                    "msg.config_corrupt_no_backup",
                    &[&issue.path.display().to_string()],
                ),
            };
        }
    }

    /// Shared initial state for every window. The theme is NOT applied
    /// here: `new` applies it to the root context right away.
    fn blank(
        config: Config,
        lang: Lang,
        theme: ThemeTokens,
        bindings: HashMap<String, KeyboardShortcut>,
    ) -> Self {
        // Lazy: dictionary discovery + libhunspell dlopen + engine
        // load are deferred past the first frame (see spell.rs).
        // The downloaded-dictionary lookup happens in that deferred
        // construction, so downloaded languages still resolve.
        let spell = crate::spell::SpellChecker::lazy(&config.spell_language);
        let zoom = config.zoom.clamp(0.5, 3.0);
        let theme_stamp = crate::user_themes::theme_stamp(&config.theme);
        Self {
            text: String::new(),
            doc: Document::new(""),
            parsed: ParsedDoc::default(),
            ext: config.extensions,
            path: None,
            folder: None,
            modified: false,
            saved_text: String::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            editing: None,
            editing_range: 0..0,
            edit_buf: String::new(),
            edit_cursor: None,
            edit_just_started: false,
            pending_edit_cursor: None,
            view: ViewMode::Preview,
            source_buf: String::new(),
            source_dirty_since: None,
            pending_source_sel: None,
            source_cursor: None,
            sidebar_open: config.sidebar_open,
            sidebar_tab: SidebarTab::Files,
            theme_name: config.theme.clone(),
            theme,
            config_base: config.clone(),
            source_focus_requested: false,
            dialog_focused_for: None,
            config,
            zoom,
            search: SearchState::default(),
            last_search_query: String::new(),
            search_focus_requested: false,
            settings_open: false,
            settings_tab: SettingsTab::General,
            menu_button_ids: Vec::new(),
            menu_bar_reveal: false,
            menu_pending_open: None,
            native_dialog: None,
            about_open: false,
            md_reference_open: false,
            word_count_open: false,
            last_hovered_files: Vec::new(),
            edit_widget_id: None,
            edit_selection_rect: None,
            completion: None,
            pandoc_notice: None,
            spell,
            spell_err_count: None,
            spell_count_job: None,
            spell_word_rects: Vec::new(),
            spell_menu_target: None,
            window_requests: Vec::new(),
            close_requested: false,
            window_uid: 0,
            applied_viewport_title: String::new(),
            table_col_widths: HashMap::new(),
            table_layouts: HashMap::new(),
            table_drag: None,
            table_menu_target: None,
            table_toolbar_rects: Vec::new(),
            diagram_links: Vec::new(),
            typewriter_source_scroll: None,
            untitled_draft_id: Self::fresh_draft_id(0),
            last_draft_check: Instant::now(),
            table_pending_move: None,
            lang,
            bindings,
            focus_mode: false,
            typewriter_mode: false,
            focus_block: None,
            table_picker_open: false,
            table_picker_hover: (2, 2),
            table_picker_custom: (3, 3),
            qo_open: false,
            qo_query: String::new(),
            qo_results: Vec::new(),
            qo_index: Vec::new(),
            qo_index_root: None,
            qo_selected: 0,
            qo_focus_requested: false,
            fs_query: String::new(),
            fs_results: Vec::new(),
            fs_searched: false,
            fullscreen: false,
            draft_prompt: None,
            untitled_draft_prompt: None,
            untitled_draft_queue: Vec::new(),
            images: ImageCache::default(),
            hl_cache: HlCache::new(),
            virt_heights: Vec::new(),
            virt_prefix: Vec::new(),
            virt_avail_w: 800.0,
            scroll_offset_y: 0.0,
            virt_scroll_adjust: 0.0,
            virt_key: (usize::MAX, 0, 0, 0, false, 0),
            virt_footnote_est: 0.0,
            virt_last_rebuild: None,
            virt_width_pending: false,
            text_version: 0,
            stats_cache: None,
            stats_source_cache: None,
            stats_edit_cache: None,
            stats_placeholder_cache: None,
            stats_source_diff_cache: None,
            word_count_cache: None,
            stats_job: None,
            source_version: 0,
            prev_source_version: 0,
            source_galley_cache: None,
            source_line_count_cache: None,
            source_numbers_cache: None,
            malloc_trim_countdown: None,
            source_sel_cache: None,
            effective_modified_cache: std::cell::Cell::new(None),
            scroll_to: None,
            inner_click: false,
            expanded: HashSet::new(),
            tree_stale: false,
            tree_entries: Vec::new(),
            rename_target: None,
            rename_buf: String::new(),
            new_file_open: false,
            new_file_name: String::new(),
            delete_target: None,
            status_msg: tr(lang, "msg.ready").to_string(),
            status_seen: (String::new(), Instant::now()),
            config_save_error: None,
            last_autosave: Instant::now(),
            last_draft_write: String::new(),
            applied_theme: String::new(),
            applied_font: 0.0,
            theme_stamp,
            last_theme_check: Instant::now(),
            geometry_settle_until: Instant::now() + Duration::from_millis(1500),
            geometry_dirty_since: None,
            profiled_first_frame: false,
            prev_edit_buf: String::new(),
            prev_source_buf: String::new(),
            doc_encoding: crate::util::DocEncoding::default(),
            doc_encoding_suspect: None,
            encoding_save_confirm_open: false,
            save_as_encoding_prompt: None,
            task_rects: Vec::new(),
            footnote_rects: Vec::new(),
            editing_placeholder: false,
            placeholder_focus_requested: true,
            pending_doc_action: None,
            exit_confirm_open: false,
            pdf_export_job: None,
            exit_confirmed: false,
            pending_pasted_images: Vec::new(),
            pending_link_open: None,
            spell_download_rx: None,
            code_folded: HashSet::new(),
            tree_selected: None,
            tree_filter: String::new(),
            outline_filter: String::new(),
            sidebar_text_focused: false,
            ime_composing: false,
            paste_event_pending_release: false,
            other_text_fields: Vec::new(),
            doc_editor_ids: Vec::new(),
            sidebar_focused: false,
            sidebar_rect: None,
            spell_lang_cache: None,
            picgo_jobs: Vec::new(),
            image_url_job: None,
            doc_identity: 0,
            disk_stamp: None,
            external_conflict: None,
            external_dismissed: None,
            file_deleted_on_disk: false,
            last_rename_scan: None,
            last_external_check: Instant::now(),
            closed_files: Vec::new(),
            suppress_closed_push: false,
            link_rects: Vec::new(),
            edit_surface: EditSurface::Preview,
            source_sel: None,
            source_focused: false,
            edit_focused: false,
            preview_select_all: false,
            doc_sel: None,
            sel_drag: None,
            sel_segments: Vec::new(),
            sel_block_rects: Vec::new(),
            sel_record: false,
            sel_suppress_click: false,
            editor_geom: None,
            sel_click: crate::docsel::ClickTracker::default(),
            pending_load: None,
            load_generation: 0,
            vsource: crate::vsource::VirtualSource::default(),
            vsource_galleys: ((0, 0, ""), std::collections::HashMap::new()),
            vsource_preedit: String::new(),
            source_virtual_last: None,
        }
    }

    // -- basic accessors ---------------------------------------------------

    pub fn font_size(&self) -> f32 {
        // A user theme's `font_size` token overrides the setting
        // (Typora theme CSS wins over preferences).
        let base = self.theme.font_size.unwrap_or(self.config.font_size);
        (base * self.zoom).clamp(8.0, 48.0)
    }

    /// Document body font family from the default-font setting:
    /// standard/sansSerif -> proportional, serif -> the registered
    /// serif family (system serif + CJK fallback), monospace -> mono.
    pub fn body_font_family(&self) -> egui::FontFamily {
        match self
            .theme
            .font_family
            .unwrap_or(self.config.default_font_family.as_str())
        {
            // Bound to a placeholder at startup, replaced by the
            // system serif when the background font load finishes.
            "serif" => egui::FontFamily::Name("serif".into()),
            "monospace" => egui::FontFamily::Monospace,
            _ => egui::FontFamily::Proportional,
        }
    }

    /// Line-height multiplier from settings, clamped to the slider range.
    pub fn line_height_mult(&self) -> f32 {
        self.theme
            .line_height
            .unwrap_or(self.config.line_height)
            .clamp(1.0, 2.5)
    }

    /// Typing transform for one editor edit (auto-pair / smart
    /// punctuation / tab width settings). See `util::typing_transform`.
    /// Inside a code block (`in_code`) auto-pair and smart
    /// punctuation do not apply — code must stay literal; tab-width
    /// expansion still does.
    pub fn typing_transform(
        &self,
        prev: &str,
        new: &str,
        in_code: bool,
    ) -> Option<(String, usize)> {
        crate::util::typing_transform_ex(
            prev,
            new,
            self.config.auto_pair_brackets && !in_code,
            self.config.smart_punctuation && !in_code,
            Some(self.config.tab_width),
            !in_code,
        )
    }

    /// Source-editor typing transform: code-ness is derived from
    /// the fence state at the insertion point in the previous
    /// buffer.
    pub fn typing_transform_source(
        &self,
        prev: &str,
        new: &str,
    ) -> Option<(String, usize)> {
        // Insertion point = first differing byte (memcmp chunks,
        // not a byte iterator over a multi-MB buffer per key).
        let at = crate::util::common_prefix_len(prev.as_bytes(), new.as_bytes());
        let in_code = crate::util::in_fenced_code(prev, at);
        self.typing_transform(prev, new, in_code)
    }

    pub fn doc_dir(&self) -> Option<PathBuf> {
        self.path
            .as_ref()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    }

    /// Plain text of the first level-1 heading, if any (inline
    /// markup stripped via the parsed spans; whitespace collapsed,
    /// capped for title-bar use).
    pub fn first_heading_text(&self) -> Option<String> {
        let block = self.parsed.blocks.iter().find(|b| {
            matches!(b.kind, openmd_markdown::BlockKind::Heading(1))
        })?;
        let raw: String = block.spans.iter().map(|sp| sp.text.as_str()).collect();
        let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            None
        } else {
            Some(collapsed.chars().take(80).collect())
        }
    }

    pub fn title(&self) -> String {
        match &self.path {
            Some(p) => p
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "Untitled".to_string()),
            // Untitled documents are named by their first H1 (the
            // same name Save As proposes), so the window title,
            // export titles and the save dialog agree.
            None => self
                .first_heading_text()
                .unwrap_or_else(|| "Untitled".to_string()),
        }
    }

    /// `title()` cleaned for use as a file-name stem in a path
    /// (export default name, print temp file, `${filename}` image
    /// folder). `title()` itself stays verbatim for display, but
    /// an untitled document's first H1 can contain `/`, `../`, …
    /// which must never reach a path unsanitised.
    pub fn title_for_path(&self) -> String {
        sanitize_file_stem(&self.title()).unwrap_or_else(|| "Untitled".to_string())
    }

    /// Default file name proposed by Save As: the current file name
    /// for a titled document; for an untitled one, the first H1
    /// cleaned into a safe stem (`sanitize_file_stem`), falling back
    /// to `Untitled.md` when there is no usable heading.
    pub fn save_as_default_name(&self) -> String {
        if let Some(p) = &self.path {
            if let Some(name) = p.file_name() {
                return name.to_string_lossy().to_string();
            }
        }
        match self
            .first_heading_text()
            .and_then(|h| sanitize_file_stem(&h))
        {
            Some(stem) => format!("{stem}.md"),
            None => "Untitled.md".to_string(),
        }
    }

    /// This window's native title: the document name (file stem, or
    /// first H1 for an untitled document), or plain OpenMD for an
    /// untitled document with no heading yet.
    pub fn window_title(&self) -> String {
        let base = match &self.path {
            Some(_) => format!("{} - OpenMD", self.title()),
            None => match self.first_heading_text() {
                Some(h) => format!("{h} - OpenMD"),
                None => "OpenMD".to_string(),
            },
        };
        // Unsaved dot, like Typora's modified indicator, so the
        // state is visible in the taskbar / window list too.
        if self.effective_modified() {
            format!("● {base}")
        } else {
            base
        }
    }

    /// Take the pending multi-window request, if any.
    pub fn take_window_requests(&mut self) -> Vec<WindowRequest> {
        std::mem::take(&mut self.window_requests)
    }

    // -- i18n ---------------------------------------------------------------

    /// Translate a UI key for the current language.
    pub fn t(&self, key: &str) -> String {
        tr(self.lang, key)
    }

    /// Localise the common OS/network phrases inside an
    /// underlying error detail (PicGo/print/Pandoc/export, v19):
    /// the wrapper message was already trilingual, but the
    /// detail was raw English ("Permission denied (os error
    /// 13)"). Unknown detail (e.g. Pandoc's own diagnostics)
    /// passes through unchanged — it is diagnostic text.
    pub fn localize_detail(&self, detail: &str) -> String {
        if matches!(self.lang, crate::i18n::Lang::En) {
            return detail.to_string();
        }
        let mut out = detail.to_string();
        for (phrase, key) in [
            ("Permission denied", "err.permission_denied"),
            ("No such file or directory", "err.not_found"),
            ("File exists", "err.already_exists"),
            ("Is a directory", "err.is_directory"),
            ("Not a directory", "err.not_directory"),
            ("Connection refused", "err.connection_refused"),
            ("Connection timed out", "err.timed_out"),
            ("timed out", "err.timed_out"),
            ("Network is unreachable", "err.network_unreachable"),
            ("Name or service not known", "err.dns_failed"),
            ("failed to lookup address information", "err.dns_failed"),
            ("No space left on device", "err.no_space"),
            ("Read-only file system", "err.read_only_fs"),
            ("Broken pipe", "err.broken_pipe"),
        ] {
            if out.contains(phrase) {
                out = out.replace(phrase, &self.t(key));
            }
        }
        out
    }

    /// Translate a UI key, substituting `{}` placeholders in order.
    pub fn tf(&self, key: &str, args: &[&str]) -> String {
        tr_fmt(self.lang, key, args)
    }

    /// Switch the interface language now: applies immediately and
    /// persists to `config.json` (no restart needed).
    pub fn set_language(&mut self, lang: Lang) {
        if self.lang == lang {
            return;
        }
        self.lang = lang;
        self.config.language = lang.code().to_string();
        if self.persist_config() {
            self.status_msg = self.tf("msg.settings_saved", &[]);
        }
    }

    // -- spellcheck (Typora §3.4) ----------------------------------------

    /// Spellcheck is on only when the setting is enabled *and* a
    /// dictionary loaded (the vendored en_US is built in, so this is
    /// normally true whenever the setting is on).
    pub fn spell_enabled(&self) -> bool {
        self.config.spellcheck && self.spell.available()
    }

    /// Is `word` spelled correctly (per-word cache + session ignores)?
    pub fn spell_is_correct(&mut self, word: &str) -> bool {
        self.spell.check_word(word)
    }

    /// Suggestions for a misspelled word (up to 5).
    pub fn spell_suggest(&mut self, word: &str) -> Vec<String> {
        self.spell.suggest(word, 5)
    }

    /// Ignore `word` for this session.
    pub fn spell_ignore(&mut self, word: &str) {
        self.spell.ignore(word);
        self.spell_err_count = None;
    }

    /// Add a word to the user dictionary (persisted).
    pub fn spell_add_to_dictionary(&mut self, word: &str) {
        self.spell.add_to_dictionary(word);
        self.spell_err_count = None;
    }

    /// Number of misspelled words in the document, or `None` while
    /// the chunked count for the current text version is still
    /// running (the caller shows the dictionary name without a
    /// count and requests a repaint to advance the job). Cached by
    /// `text_version` — hashing the whole text every frame, as the
    /// old cache key did, cost milliseconds per frame on large
    /// documents.
    pub fn spell_error_count(&mut self) -> Option<usize> {
        if let Some((v, n)) = self.spell_err_count {
            if v == self.text_version {
                return Some(n);
            }
        }
        let (mut next, mut count) = match self.spell_count_job {
            Some((v, next, count)) if v == self.text_version => (next, count),
            _ => (0, 0),
        };
        let deadline = Instant::now() + Duration::from_millis(3);
        let total = self.parsed.blocks.len();
        while next < total {
            count += crate::spell::count_in_block(&self.parsed.blocks[next], &mut self.spell);
            next += 1;
            if next % 64 == 0 && Instant::now() >= deadline {
                break;
            }
        }
        if next >= total {
            self.spell_count_job = None;
            self.spell_err_count = Some((self.text_version, count));
            Some(count)
        } else {
            self.spell_count_job = Some((self.text_version, next, count));
            None
        }
    }

    /// Toggle spellcheck from the status bar; persists to config.json.
    pub fn toggle_spellcheck(&mut self) {
        self.config.spellcheck = !self.config.spellcheck;
        if self.config.spellcheck {
            // Turning it on is a real use: build the engine now so
            // a missing dictionary is reported immediately.
            self.spell.ensure_init();
        }
        let persisted = self.persist_config();
        self.status_msg = if !persisted {
            self.status_msg.clone()
        } else if self.config.spellcheck {
            self.t("msg.spell_enabled")
        } else {
            self.t("msg.spell_disabled")
        };
    }

    /// Switch the spellcheck dictionary language (settings picker);
    /// persists to config.json. A missing/corrupt dictionary leaves
    /// spellcheck paused with an honest status, never a crash.
    pub fn set_spell_language(&mut self, language: &str) {
        if self.config.spell_language == language && self.spell.language == language {
            return;
        }
        self.config.spell_language = language.to_string();
        self.spell.set_language(language);
        self.spell_err_count = None;
        self.spell_count_job = None;
        let persisted = self.persist_config();
        self.status_msg = if !persisted {
            self.status_msg.clone()
        } else if self.spell.available() {
            self.tf("msg.spell_language_changed", &[language])
        } else {
            self.tf("status.spell_missing_lang", &[language])
        };
    }

    /// Download the selected language's dictionary from
    /// LibreOffice on a background thread (a slow network must
    /// not block the UI) and reload the engine when it lands.
    /// One at a time.
    pub fn spell_download(&mut self) {
        if self.spell_download_rx.is_some() {
            return;
        }
        let language = self.config.spell_language.clone();
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        std::thread::spawn(move || {
            let _ = tx.send(crate::spell::download_dictionary_for(&language));
        });
        self.spell_download_rx = Some(rx);
        self.status_msg = self.t("msg.spell_downloading");
    }

    /// Settings spell-language list: installed dictionaries plus
    /// every downloadable language (so a missing de_DE can be
    /// selected and then downloaded), cached for a few seconds
    /// instead of rescanning dictionary dirs every frame.
    pub fn spell_language_options(&mut self) -> Vec<String> {
        if let Some((at, langs)) = &self.spell_lang_cache {
            if at.elapsed() < Duration::from_secs(3) {
                return langs.clone();
            }
        }
        let mut langs: Vec<String> = crate::spell::discover_dictionaries()
            .into_iter()
            .map(|d| d.language)
            .collect();
        for lang in crate::spell::downloadable_languages() {
            if !langs.iter().any(|l| l == lang) {
                langs.push(lang.to_string());
            }
        }
        langs.sort();
        self.spell_lang_cache = Some((Instant::now(), langs.clone()));
        langs
    }

    /// Drain the background dictionary download; called every frame.
    fn poll_spell_download(&mut self, ctx: &Context) {
        let Some(rx) = &self.spell_download_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(())) => {
                self.spell_download_rx = None;
                self.spell_lang_cache = None;
                self.spell.reload();
                self.spell_err_count = None;
                self.spell_count_job = None;
                self.status_msg = self.t("msg.spell_downloaded");
            }
            Ok(Err(e)) => {
                self.spell_download_rx = None;
                self.status_msg = self.tf("msg.spell_download_failed", &[&e]);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.spell_download_rx = None;
                self.status_msg = self.tf(
                    "msg.spell_download_failed",
                    &["download thread died"],
                );
            }
        }
    }

    /// Replace a byte range of the document text (spellcheck
    /// suggestions). Commits any in-progress edit first, then verifies
    /// the range still holds `expected` — if an edit moved things, do
    /// nothing rather than corrupt the text.
    pub fn replace_source_range(
        &mut self,
        range: std::ops::Range<usize>,
        expected: &str,
        replacement: &str,
    ) {
        if self.editing.is_some() {
            self.commit_edit();
        }
        if self.text.get(range.clone()) != Some(expected) {
            return;
        }
        let mut new_text = self.text.clone();
        new_text.replace_range(range, replacement);
        self.spell_err_count = None;
        self.commit_whole(&new_text);
    }

    // -- focus / typewriter modes (F8 / F9) ----------------------------------

    pub fn toggle_focus_mode(&mut self) {
        self.focus_mode = !self.focus_mode;
        self.status_msg = if self.focus_mode {
            self.tf("msg.focus_on", &[])
        } else {
            self.tf("msg.focus_off", &[])
        };
    }

    pub fn toggle_typewriter_mode(&mut self) {
        self.typewriter_mode = !self.typewriter_mode;
        self.status_msg = if self.typewriter_mode {
            self.tf("msg.typewriter_on", &[])
        } else {
            self.tf("msg.typewriter_off", &[])
        };
    }

    /// The block the focus highlight follows: the block being edited,
    /// else the last clicked / jumped-to block.
    pub fn active_block(&self) -> Option<usize> {
        self.editing.or(self.focus_block)
    }

    // -- quick open (Ctrl+P) ---------------------------------------------------

    /// Lazily build (or rebuild when the folder changed) the file
    /// index for Quick Open / file search.
    pub fn qo_ensure_index(&mut self) {
        let root = self.folder.clone().or_else(|| self.doc_dir());
        let Some(root) = root else { return };
        if self.qo_index_root.as_ref() == Some(&root) && !self.qo_index.is_empty() {
            return;
        }
        self.qo_index = crate::fileindex::index_files(&root);
        self.qo_index_root = Some(root);
    }

    pub fn qo_open(&mut self) {
        self.qo_ensure_index();
        self.qo_query.clear();
        self.qo_selected = 0;
        self.qo_refresh();
        self.qo_open = true;
        self.qo_focus_requested = true;
    }

    pub fn qo_refresh(&mut self) {
        let root = self
            .qo_index_root
            .clone()
            .or_else(|| self.folder.clone())
            .unwrap_or_default();
        self.qo_results =
            crate::fileindex::fuzzy_filter(&self.qo_index.clone(), &root, &self.qo_query, 50);
        if self.qo_selected >= self.qo_results.len() {
            self.qo_selected = 0;
        }
    }

    pub fn qo_open_selected(&mut self) {
        if let Some(path) = self.qo_results.get(self.qo_selected).cloned() {
            self.qo_open = false;
            self.load_file(path);
        }
    }

    // -- in-folder file search (sidebar Search tab) ---------------------------

    pub fn run_file_search(&mut self) {
        self.qo_ensure_index();
        let root = self
            .qo_index_root
            .clone()
            .or_else(|| self.folder.clone())
            .unwrap_or_default();
        let index = self.qo_index.clone();
        self.fs_results =
            crate::fileindex::search_files(&root, &index, &self.fs_query, 200);
        self.fs_searched = true;
    }

    /// Open the file of a search hit and jump to the matching line,
    /// reusing the find/replace state (Ctrl+F) so the two searches are
    /// connected: the match is selected in the document.
    pub fn jump_to_file_match(&mut self, m: &FileMatch) {
        let path = m.path.clone();
        let line_start = m.line_start;
        let query = self.fs_query.clone();
        if self.path.as_ref() != Some(&path) {
            self.load_file(path);
        }
        self.search.query = query;
        self.search.show_replace = false;
        self.search.refresh(&self.text);
        // Prefer the match on the exact line: find the first match at
        // or after the line start.
        if let Some(pos) = self
            .search
            .matches
            .iter()
            .position(|(s, _)| *s >= line_start)
        {
            self.search.current = pos;
        }
        self.search.open = true;
        self.jump_to_current_match();
        self.status_msg = self.tf("msg.opened", &[&m.path.display().to_string()]);
    }

    /// Word/char/line stats, cached against `text_version` so a large
    /// document is not re-scanned on every frame (the status bar calls
    /// this once per frame).
    /// Status-bar stats including uncommitted editor buffers:
    /// block-edit `edit_buf` (delta against the block's committed
    /// source, so a large document is not recounted per keystroke),
    /// the empty-document placeholder, and Source/Split `source_buf`.
    pub fn stats(&mut self) -> Stats {
        if self.editing_placeholder {
            let key = (self.edit_buf.len(), hash_str(&self.edit_buf));
            if let Some((k, s)) = self.stats_placeholder_cache {
                if k == key {
                    return s;
                }
            }
            let s = compute_doc_stats(&self.edit_buf);
            self.stats_placeholder_cache = Some((key, s));
            return s;
        }
        if matches!(self.view, ViewMode::Source | ViewMode::Split)
            && self.editing.is_none()
            && self.source_differs_from_text()
        {
            // Whole-buffer replacement: recount, cached by the
            // source version so idle frames do not rescan.
            if let Some((v, s)) = self.stats_source_cache {
                if v == self.source_version {
                    return s;
                }
            }
            let s = compute_doc_stats(&self.source_buf);
            self.stats_source_cache = Some((self.source_version, s));
            return s;
        }
        let base = self.base_stats();
        if self.editing.is_some() {
            let range = self.editing_range.clone();
            if range.end <= self.text.len() && range.start <= range.end {
                // Cached delta (B4): strip+count of the old and
                // new block text only when the buffer actually
                // changed, not on every frame.
                let key = (
                    self.text_version,
                    range.start,
                    range.end,
                    self.edit_buf.len(),
                    hash_str(&self.edit_buf),
                );
                let (old, new) = match self.stats_edit_cache {
                    Some((k, old, new)) if k == key => (old, new),
                    _ => {
                        let old = compute_doc_stats(&self.text[range]);
                        let new = compute_doc_stats(&self.edit_buf);
                        self.stats_edit_cache = Some((key, old, new));
                        (old, new)
                    }
                };
                let adj = |b: usize, o: usize, n: usize| {
                    (b as i64 - o as i64 + n as i64).max(0) as usize
                };
                let words = adj(base.words, old.words, new.words);
                return Stats {
                    words,
                    chars: adj(base.chars, old.chars, new.chars),
                    lines: adj(base.lines, old.lines, new.lines),
                    reading_minutes: words as f64 / 200.0,
                };
            }
        }
        base
    }

    /// `source_buf != text`, cached by (source_version,
    /// text_version) with a length pre-check (B4): the bare
    /// comparison memcmp'd the whole document every frame in
    /// Source/Split view.
    fn source_differs_from_text(&mut self) -> bool {
        let key = (self.source_version, self.text_version);
        if let Some((sv, tv, differs)) = self.stats_source_diff_cache {
            if (sv, tv) == key {
                return differs;
            }
        }
        let differs = self.source_buf.len() != self.text.len()
            || self.source_buf != self.text;
        self.stats_source_diff_cache = Some((key.0, key.1, differs));
        differs
    }

    /// Word-count detail for the status-bar popover: (stats,
    /// chars without spaces, paragraphs, headings), all over
    /// the effective text including uncommitted buffers — the
    /// same口径 as the status bar (B4; the popover used to
    /// strip the committed text only, so its numbers lagged
    /// typing). Cached; recomputed only when a buffer changes.
    pub fn word_count_detail(&mut self) -> (Stats, usize, usize, usize) {
        let range = if self.editing.is_some() {
            self.editing_range.clone()
        } else {
            0..0
        };
        let key = (
            self.text_version,
            self.source_version,
            range.start,
            range.end,
            self.edit_buf.len(),
            hash_str(&self.edit_buf)
                ^ (self.editing_placeholder as u64)
                ^ ((self.editing.is_some() as u64) << 1),
        );
        if let Some((k, stats, chars, paras, heads)) = self.word_count_cache {
            if k == key {
                return (stats, chars, paras, heads);
            }
        }
        let stats = self.stats();
        let effective = if matches!(self.view, ViewMode::Source | ViewMode::Split)
            && self.editing.is_none()
            && !self.editing_placeholder
            && self.source_differs_from_text()
        {
            self.source_buf.clone()
        } else {
            self.effective_text()
        };
        let plain = crate::util::strip_markdown_for_stats(&effective);
        let chars_no_spaces = plain.chars().filter(|c| !c.is_whitespace()).count();
        let (paragraphs, headings) = if effective == self.text {
            (
                self.parsed
                    .blocks
                    .iter()
                    .filter(|b| {
                        matches!(b.kind, openmd_markdown::BlockKind::Paragraph)
                    })
                    .count(),
                self.parsed.headings.len(),
            )
        } else {
            let doc = openmd_markdown::parse(&effective, &self.ext);
            (
                doc.blocks
                    .iter()
                    .filter(|b| {
                        matches!(b.kind, openmd_markdown::BlockKind::Paragraph)
                    })
                    .count(),
                doc.headings.len(),
            )
        };
        self.word_count_cache =
            Some((key, stats, chars_no_spaces, paragraphs, headings));
        (stats, chars_no_spaces, paragraphs, headings)
    }

    fn base_stats(&mut self) -> Stats {
        // Land a finished background count first.
        if let Some((version, rx)) = &self.stats_job {
            match rx.try_recv() {
                Ok(s) => {
                    let version = *version;
                    self.stats_job = None;
                    if version == self.text_version {
                        self.stats_cache = Some((version, s));
                        return s;
                    }
                    // Stale (edited again while counting): fall
                    // through and start a fresh count below.
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    // Still counting: show the previous stats
                    // rather than blocking this frame (the edit
                    // commit that bumped text_version used to pay
                    // strip+count over the whole document —
                    // ~14 ms + a full-size allocation at 5 MB).
                    if let Some((_, s)) = &self.stats_cache {
                        return *s;
                    }
                    return Stats {
                        words: 0,
                        chars: 0,
                        lines: 0,
                        reading_minutes: 0.0,
                    };
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.stats_job = None;
                }
            }
        }
        if let Some((v, s)) = &self.stats_cache {
            if *v == self.text_version {
                return *s;
            }
        }
        // Small documents count inline (sub-millisecond); large
        // ones go to a background thread with the old value
        // shown meanwhile. The status bar requests a repaint
        // while a job is in flight so the fresh numbers land
        // promptly without waiting for the heartbeat.
        const STATS_SYNC_MAX: usize = 256 * 1024;
        if self.text.len() > STATS_SYNC_MAX {
            let (tx, rx) = std::sync::mpsc::channel();
            let text = self.text.clone();
            let spawned = std::thread::Builder::new()
                .name("openmd-stats".to_string())
                .spawn(move || {
                    let _ = tx.send(compute_doc_stats(&text));
                });
            if spawned.is_ok() {
                self.stats_job = Some((self.text_version, rx));
                if let Some((_, s)) = &self.stats_cache {
                    return *s;
                }
                return Stats {
                    words: 0,
                    chars: 0,
                    lines: 0,
                    reading_minutes: 0.0,
                };
            }
            // Spawn failure: fall through to the inline count.
        }
        let s = compute_doc_stats(&self.text);
        self.stats_cache = Some((self.text_version, s));
        s
    }

    // -- parsing -----------------------------------------------------------

    pub fn reparse(&mut self) {
        self.parsed = openmd_markdown::parse(&self.text, &self.ext);
        // Block indices may have shifted: drop cached heights so the
        // virtualized renderer re-estimates them (measured heights are
        // re-learned as blocks scroll into view). The key is reset too,
        // so `virt_ensure` cannot early-return on a stale key while the
        // heights are empty.
        self.virt_heights.clear();
        self.virt_prefix.clear();
        self.virt_key = (usize::MAX, 0, 0, 0, false, 0);
        if self.search.open && !self.search.query.is_empty() {
            self.search.refresh(&self.text);
        }
    }

    /// Reparse after an edit to `text` (which was `old_text` before
    /// the edit). Large documents take the incremental path (only
    /// the edited neighbourhood is reparsed; measured block heights
    /// outside the splice are preserved, so the scroll position does
    /// not jump). Falls back to a full parse whenever the
    /// incremental path declines.
    pub fn reparse_after_edit(&mut self, old_text: &str) {
        if self.text.len() > 64 * 1024 {
            let old_doc = std::mem::take(&mut self.parsed);
            let old_block_count = old_doc.blocks.len();
            if let Some(inc) =
                openmd_markdown::parse_incremental(old_doc, old_text, &self.text, &self.ext)
            {
                self.parsed = inc.doc;
                // Splice the height cache the same way: measured
                // heights of untouched blocks survive the edit.
                if self.virt_heights.len() == old_block_count {
                    let font_size = self.font_size();
                    let zoom = self.zoom;
                    let line_numbers = self.config.code_line_numbers;
                    let avail_w = self.virt_avail_w;
                    let estimates: Vec<f32> = self.parsed.blocks
                        [inc.first..inc.first + inc.inserted]
                        .iter()
                        .map(|b| {
                            crate::virtual_list::estimate_block_height(
                                b,
                                avail_w,
                                font_size,
                                zoom,
                                line_numbers,
                                self.line_height_mult(),
                            ) + crate::virtual_list::BLOCK_GAP_PX
                        })
                        .collect();
                    self.virt_heights
                        .splice(inc.first..inc.first + inc.removed, estimates);
                    crate::virtual_list::build_prefix_into(
                        &self.virt_heights,
                        &mut self.virt_prefix,
                    );
                    // Keep the layout key in sync with the new block
                    // count so virt_ensure does not drop the cache.
                    self.virt_key.0 = self.parsed.blocks.len();
                } else {
                    self.virt_heights.clear();
                    self.virt_prefix.clear();
                    self.virt_key = (usize::MAX, 0, 0, 0, false, 0);
                }
                if self.search.open && !self.search.query.is_empty() {
                    self.search.refresh(&self.text);
                }
                return;
            }
            // Incremental declined; self.parsed was taken, so do a
            // full parse below.
        }
        self.reparse();
    }

    /// Bump the text version after `text` changed (invalidates the
    /// cached status-bar stats).
    fn bump_text_version(&mut self) {
        self.text_version = self.text_version.wrapping_add(1);
    }

    fn bump_source_version(&mut self) {
        self.source_version = self.source_version.wrapping_add(1);
    }

    /// Wholesale `source_buf` replacement (commit / undo / redo /
    /// load / new / reload / view switch). The single gate for
    /// assignment: bumps `source_version` so the Source-mode
    /// caches and the `prev_source_buf` sync in
    /// `show_source_editor` see the change on the next frame.
    /// `prev_source_buf` is *not* cloned here — in Preview it is
    /// empty and stays empty; in Source/Split the next frame's
    /// sync replaces it (freeing the old document's copy then,
    /// before any typing can diff against it).
    fn set_source_buf(&mut self, new: String) {
        self.source_buf = new;
        self.bump_source_version();
    }

    /// Mirror `text` into `source_buf` only when the source
    /// editor can actually show it (Source/Split). In Preview
    /// the buffer is released instead: every `source_buf` reader
    /// is gated on the source view/surface, and holding a second
    /// whole-document copy through Preview cost 5-36 MB and kept
    /// the Source-mode arena alive across toggles (v18).
    /// Entering Source/Split re-clones in `set_view_inner`.
    fn sync_source_buf_to_text(&mut self) {
        if matches!(self.view, ViewMode::Source | ViewMode::Split) {
            self.set_source_buf(self.text.clone());
        } else if !self.source_buf.is_empty() {
            self.set_source_buf(String::new());
        }
    }

    /// True when Source/Split uses the virtualized editor.
    pub fn source_virtual(&self) -> bool {
        self.source_buf.len() > crate::bigfile::VIRTUAL_SOURCE_BYTES
    }

    /// `prev_source_buf` now mirrors `source_buf` at the current
    /// version (typing transforms diff against it).
    fn sync_prev_source_buf(&mut self) {
        self.prev_source_buf = self.source_buf.clone();
        self.prev_source_version = self.source_version;
    }

    /// An in-place `source_buf` edit (replace_range action) has
    /// just been applied: bump the version and re-mirror `prev`
    /// so the next keystroke diffs against the edited text.
    fn note_source_buf_edited(&mut self) {
        self.bump_source_version();
        if self.source_virtual() {
            // The virtualized editor has no typing transforms
            // diffing against a previous-buffer copy; cloning the
            // whole document per keystroke was part of the old
            // Source-mode cost. Keep `prev` empty and current.
            self.prev_source_buf = String::new();
            self.prev_source_version = self.source_version;
        } else {
            self.sync_prev_source_buf();
        }
    }

    /// Sync the virtualized editor after an external in-place
    /// `source_buf` edit (cut/paste via menu or shortcut) that
    /// replaced `removed` bytes at `start` with `inserted`
    /// bytes, leaving the cursor at `cursor`. The line index
    /// must describe the new buffer *now*: the same frame's
    /// paint slices lines with it, and a stale index/selection
    /// over a shortened buffer panicked. Call after the
    /// replace, before `note_source_buf_edited` bumps the
    /// version; the index is re-keyed to the new version here
    /// once the caller bumps (see `edit_cut_text`).
    fn sync_vsource_external_edit(
        &mut self,
        start: usize,
        removed: usize,
        inserted: usize,
        cursor: usize,
    ) {
        if self.vsource.index_version == self.source_version
            && self.vsource.index.line_count() > 0
        {
            self.vsource
                .index
                .apply_edit(&self.source_buf, start, removed, inserted);
        } else {
            // Index already stale (another external change got
            // here first): incremental update would compound
            // the error, rebuild from the new buffer.
            self.vsource.index = crate::vsource::LineIndex::build(&self.source_buf);
        }
        self.vsource.cursor = crate::vsource::clamp_boundary(&self.source_buf, cursor);
        self.vsource.anchor = None;
        self.vsource.goal_col = None;
        self.vsource.scroll_to_cursor = true;
        self.vsource_galleys.1.clear();
    }

    /// Cursor/selection sync when `source_buf` crosses the
    /// virtualization threshold between frames and the other
    /// Source editor takes over: the incoming editor's state
    /// is stale (its cursor is wherever it was last used, or
    /// nowhere), so hand it the outgoing editor's selection.
    /// Called at the top of `show_source_editor`; a no-op when
    /// the editor did not change.
    fn sync_source_editor_threshold(&mut self) {
        let virtual_now = self.source_virtual();
        let crossed = self.source_virtual_last == Some(!virtual_now);
        self.source_virtual_last = Some(virtual_now);
        if !crossed {
            return;
        }
        self.source_focus_requested = true;
        if virtual_now {
            // TextEdit -> virtualized. A pending char selection
            // (jump/select-all) is consumed by the virtual
            // editor itself; otherwise take the byte selection,
            // else the char cursor.
            if self.pending_source_sel.is_none() {
                let (anchor, cursor) = match &self.source_sel {
                    Some(sel) => {
                        let start =
                            crate::vsource::clamp_boundary(&self.source_buf, sel.start);
                        let end =
                            crate::vsource::clamp_boundary(&self.source_buf, sel.end);
                        ((start != end).then_some(start), end)
                    }
                    None => (
                        None,
                        // Not `source_cursor_byte`: the buffer
                        // is already over the threshold, so that
                        // would read the stale virtual cursor.
                        match self.source_cursor {
                            Some(chars) => self
                                .source_buf
                                .char_indices()
                                .nth(chars)
                                .map(|(b, _)| b)
                                .unwrap_or(self.source_buf.len()),
                            None => 0,
                        },
                    ),
                };
                self.vsource.anchor = anchor;
                self.vsource.cursor =
                    crate::vsource::clamp_boundary(&self.source_buf, cursor);
                self.vsource.goal_col = None;
                self.vsource.scroll_to_cursor = true;
            }
            if self.vsource.index_version != self.source_version
                || self.vsource.index.line_count() == 0
            {
                self.vsource.rebuild(&self.source_buf, self.source_version);
                // rebuild clamps cursor/anchor but keeps them;
                // re-apply in case it clamped a stale anchor
                // onto the cursor.
                if self.vsource.anchor == Some(self.vsource.cursor) {
                    self.vsource.anchor = None;
                }
            }
        } else {
            // Virtualized -> TextEdit: hand over the selection
            // as the char range the TextEdit consumes. Byte ->
            // char counts scan the (now sub-threshold) buffer
            // once per crossing, not per frame.
            let sel = match &self.source_sel {
                Some(sel) => {
                    let start =
                        crate::vsource::clamp_boundary(&self.source_buf, sel.start);
                    let end = crate::vsource::clamp_boundary(&self.source_buf, sel.end);
                    start.min(end)..start.max(end)
                }
                None => 0..0,
            };
            let start_char = self.source_buf[..sel.start].chars().count();
            let end_char = start_char + self.source_buf[sel.clone()].chars().count();
            self.source_sel = Some(sel);
            self.pending_source_sel = Some((start_char, end_char));
            self.source_cursor = Some(end_char);
        }
    }

    /// Frame-top sync in `show_source_editor`: if a programmatic
    /// change bumped the version since `prev` was mirrored,
    /// re-mirror now — before the TextEdit can mutate the buffer
    /// and the typing transform diffs against a stale document.
    fn sync_prev_source_buf_if_stale(&mut self) {
        if self.source_virtual() {
            return;
        }
        if self.prev_source_version != self.source_version
            || (self.prev_source_buf.is_empty() && !self.source_buf.is_empty())
        {
            self.sync_prev_source_buf();
        }
    }

    /// Make sure the virtualization height cache matches the current
    /// document and layout width. Rebuilds estimates (dropping
    /// previously measured heights) when the block count, the
    /// available width, the font size, the zoom, or the code line
    /// number setting changed; otherwise keeps measured heights.
    pub fn virt_ensure(&mut self, avail_w: f32) {
        self.virt_avail_w = avail_w;
        let key = (
            self.parsed.blocks.len(),
            (avail_w / 4.0).round() as u32,
            self.font_size().to_bits(),
            self.zoom.to_bits(),
            self.config.code_line_numbers,
            self.line_height_mult().to_bits(),
        );
        if self.virt_key == key && self.virt_heights.len() == self.parsed.blocks.len() {
            self.virt_width_pending = false;
            if self.virt_prefix.len() != self.parsed.blocks.len() + 1 {
                crate::virtual_list::build_prefix_into(
                    &self.virt_heights,
                    &mut self.virt_prefix,
                );
            }
            return;
        }
        // Resize-drag throttle: a width-only change re-estimates
        // every block (parallel, but still a full span-text walk
        // plus thread spawns) and drops all measured heights.
        // During a drag that fired on nearly every frame. The
        // visible blocks render at the new width regardless; only
        // off-screen estimates are briefly stale, so rebuild at
        // most every 100 ms and let the renderer schedule the
        // settling frame (`virt_width_pending`).
        let only_width = self.virt_heights.len() == self.parsed.blocks.len()
            && self.virt_key.0 == key.0
            && self.virt_key.2 == key.2
            && self.virt_key.3 == key.3
            && self.virt_key.4 == key.4
            && self.virt_key.5 == key.5;
        if only_width
            && self
                .virt_last_rebuild
                .is_some_and(|t| t.elapsed() < Duration::from_millis(100))
        {
            self.virt_width_pending = true;
            return;
        }
        self.virt_width_pending = false;
        let font_size = self.font_size();
        let zoom = self.zoom;
        let line_numbers = self.config.code_line_numbers;
        let line_height = self.line_height_mult();
        let blocks = &self.parsed.blocks;
        let estimate = |b: &openmd_markdown::Block| {
            crate::virtual_list::estimate_block_height(
                b, avail_w, font_size, zoom, line_numbers, line_height,
            ) + crate::virtual_list::BLOCK_GAP_PX
        };
        // Estimating every block of a large document walks all its
        // span text; split it across threads (same results, the
        // estimate is a pure function of the block).
        self.virt_heights = if blocks.len() > 1024 {
            let threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(4);
            let chunk = blocks.len().div_ceil(threads.max(1));
            std::thread::scope(|scope| {
                let handles: Vec<_> = blocks
                    .chunks(chunk)
                    .map(|part| {
                        scope.spawn(move || part.iter().map(&estimate).collect::<Vec<f32>>())
                    })
                    .collect();
                let mut out = Vec::with_capacity(blocks.len());
                for (h, part) in handles.into_iter().zip(blocks.chunks(chunk)) {
                    // A panicking estimate worker must not take
                    // the frame down: recompute its chunk here
                    // (the estimate is pure, so this is exact).
                    match h.join() {
                        Ok(heights) => out.extend(heights),
                        Err(_) => out.extend(part.iter().map(&estimate)),
                    }
                }
                out
            })
        } else {
            blocks.iter().map(&estimate).collect()
        };
        crate::virtual_list::build_prefix_into(&self.virt_heights, &mut self.virt_prefix);
        self.virt_last_rebuild = Some(std::time::Instant::now());
        self.virt_footnote_est = if self.parsed.footnotes.is_empty() {
            0.0
        } else {
            let size = font_size * zoom;
            let mut h = 24.0; // separator + "Footnotes" label
            let mut seen_labels = std::collections::HashSet::new();
            for f in self
                .parsed
                .footnotes
                .iter()
                .filter(|f| seen_labels.insert(f.label.clone()))
            {
                h += crate::virtual_list::spans_height(&f.spans, avail_w, size - 1.0, self.line_height_mult()) + 4.0;
            }
            h
        };
        self.virt_key = key;
    }

    /// Rebuild the prefix sums from the current heights (after some
    /// blocks' measured heights replaced their estimates).
    pub fn virt_rebuild_prefix(&mut self) {
        crate::virtual_list::build_prefix_into(&self.virt_heights, &mut self.virt_prefix);
    }

    // -- document mutation ---------------------------------------------------

    fn push_undo(&mut self) {
        if self.undo_stack.last().map(|t| t.as_str()) != Some(self.text.as_str()) {
            self.undo_stack.push(self.text.clone());
            trim_snapshot_stack(&mut self.undo_stack);
        }
        self.redo_stack.clear();
    }

    /// Mirror an edit into the core `Document`. The app's own
    /// snapshot stack is the undo history; mirroring must not
    /// also record in core (unbounded duplicate copies).
    fn sync_doc_replace(&mut self, range: Range<usize>, new: &str) {
        self.doc.replace_range_no_history(range, new);
    }

    fn sync_doc_replace_text(&mut self, new: &str) {
        self.doc.replace_text_no_history(new);
    }

    /// Recompute the dirty flag from the saved snapshot.
    pub fn refresh_modified(&mut self) {
        self.modified = self.text != self.saved_text;
    }

    /// Capture dragged table column widths for tables overlapping
    /// `range` (by table ordinal), so they can be re-keyed after the
    /// edit changes the table source (and thus its hash key).
    fn capture_table_widths(
        &self,
        range: &Range<usize>,
    ) -> Vec<(usize, u64, Vec<f32>)> {
        let mut out = Vec::new();
        let mut ordinal = 0usize;
        for block in &self.parsed.blocks {
            if matches!(block.kind, openmd_markdown::BlockKind::Table) {
                let overlaps =
                    block.source_start < range.end && range.start < block.source_end
                        || (range.start == range.end
                            && range.start >= block.source_start
                            && range.start <= block.source_end);
                if overlaps {
                    let key = Self::table_width_key(block);
                    if let Some(w) = self.table_col_widths.get(&key) {
                        out.push((ordinal, key, w.clone()));
                    }
                }
                ordinal += 1;
            }
        }
        out
    }

    /// Re-key captured widths onto the post-edit tables (same
    /// ordinal), padding/truncating when columns were added/removed.
    fn restore_table_widths(&mut self, captured: Vec<(usize, u64, Vec<f32>)>) {
        if captured.is_empty() {
            return;
        }
        let tables: Vec<(u64, usize)> = self
            .parsed
            .blocks
            .iter()
            .filter(|b| matches!(b.kind, openmd_markdown::BlockKind::Table))
            .map(|b| {
                (
                    Self::table_width_key(b),
                    b.rows.first().map(|r| r.len()).unwrap_or(0),
                )
            })
            .collect();
        for (ordinal, old_key, mut widths) in captured {
            let Some(&(new_key, ncols)) = tables.get(ordinal) else {
                continue;
            };
            if ncols == 0 {
                continue;
            }
            widths.resize(ncols, 120.0);
            if new_key != old_key {
                self.table_col_widths.remove(&old_key);
            }
            self.table_col_widths.insert(new_key, widths);
        }
    }

    /// The single commit path for source edits.
    pub fn commit_range(&mut self, range: Range<usize>, new: &str) {
        if range.start > range.end || range.end > self.text.len() {
            return;
        }
        if self.text.get(range.clone()) == Some(new) {
            return;
        }
        self.preview_select_all = false;
        self.doc_sel = None;
        self.push_undo();
        let captured = self.capture_table_widths(&range);
        let old_text = self.text.clone();
        self.text.replace_range(range.clone(), new);
        self.bump_text_version();
        self.sync_doc_replace(range, new);
        self.refresh_modified();
        self.editing = None;
        self.editing_placeholder = false;
        self.sync_source_buf_to_text();
        self.reparse_after_edit(&old_text);
        self.restore_table_widths(captured);
    }

    fn commit_whole(&mut self, new_text: &str) {
        if new_text == self.text {
            return;
        }
        self.commit_whole_owned(new_text.to_string(), false);
    }

    /// `commit_whole` with an owned buffer. `keep_source_buf`
    /// is the virtualized-Source commit path: `source_buf`
    /// already holds exactly `new_text`, so it stays as the
    /// editor buffer (line index stays valid) instead of being
    /// replaced by yet another whole-document clone — the old
    /// path cloned a large document four times per debounce
    /// commit (v18).
    fn commit_whole_owned(&mut self, new_text: String, keep_source_buf: bool) {
        if new_text == self.text {
            return;
        }
        self.preview_select_all = false;
        self.doc_sel = None;
        self.push_undo();
        let full = 0..self.text.len();
        let captured = self.capture_table_widths(&full);
        self.sync_doc_replace_text(&new_text);
        let old_text = std::mem::replace(&mut self.text, new_text);
        self.bump_text_version();
        self.refresh_modified();
        self.editing = None;
        self.editing_placeholder = false;
        if !keep_source_buf {
            self.sync_source_buf_to_text();
        }
        self.reparse_after_edit(&old_text);
        self.restore_table_widths(captured);
    }

    // -- block editing -------------------------------------------------------

    /// Make `idx` the target block for menu/format actions:
    /// commit an in-progress edit of a *different* block first
    /// (a right-click elsewhere is a blur, not a cancel), then
    /// re-resolve the target index against the reparsed
    /// document and focus it. Returns the resolved index, or
    /// `None` when the document has no blocks left.
    ///
    /// The commit may not replace the block source verbatim:
    /// trailing blank lines are normalized away and deleting a
    /// block also removes a separator, so the edit-buffer length
    /// delta is not the document delta. Measure the document
    /// itself, or the target lookup lands bytes off and the
    /// numeric index opens the wrong block (v19-a: emptying
    /// block A then clicking B opened C).
    pub fn retarget_block(&mut self, idx: usize) -> Option<usize> {
        if idx >= self.parsed.blocks.len() {
            return None;
        }
        let mut idx = idx;
        if let Some(cur) = self.editing {
            if cur != idx {
                let target = self.parsed.blocks[idx].clone();
                let old_range = self.editing_range.clone();
                let old_len = self.text.len() as i64;
                self.commit_edit();
                let delta = self.text.len() as i64 - old_len;
                let shift = if target.source_start >= old_range.end {
                    delta
                } else {
                    0
                };
                let new_start = (target.source_start as i64 + shift).max(0) as usize;
                let new_end = (target.source_end as i64 + shift).max(0) as usize;
                if self.parsed.blocks.is_empty() {
                    self.focus_block = None;
                    return None;
                }
                if let Some(pos) = self
                    .parsed
                    .blocks
                    .iter()
                    .position(|b| b.source_start == new_start && b.source_end == new_end)
                {
                    idx = pos;
                } else if let Some(pos) = self
                    .parsed
                    .blocks
                    .iter()
                    .position(|b| b.source_start == new_start)
                {
                    idx = pos;
                } else {
                    // The commit merged/split blocks around the
                    // target: take the block now containing the
                    // target's shifted start (or the nearest
                    // preceding one), never the stale numeric
                    // index, which names a different block after
                    // a deletion above it.
                    idx = self
                        .parsed
                        .blocks
                        .partition_point(|b| b.source_start <= new_start)
                        .saturating_sub(1)
                        .min(self.parsed.blocks.len() - 1);
                }
            }
        }
        self.focus_block = Some(idx);
        Some(idx)
    }

    pub fn start_editing(&mut self, idx: usize) {
        // Clicking another block while one is being edited commits
        // the in-progress edit first: a click is a blur, not a
        // cancel. (Without this, the edit is silently discarded,
        // because the clicked block is rendered before the edited
        // block's editor gets its lost-focus commit.)
        let Some(idx) = self.retarget_block(idx) else {
            return;
        };
        let block = self.parsed.blocks[idx].clone();
        self.edit_surface = EditSurface::Preview;
        self.preview_select_all = false;
        self.doc_sel = None;
        self.editing_placeholder = false;
        self.editing = Some(idx);
        self.focus_block = Some(idx);
        self.editing_range = block.source_start..block.source_end;
        self.edit_buf = block.source.clone();
        self.edit_just_started = true;
        self.edit_cursor = None;
        self.pending_edit_cursor = None;
    }

    pub fn commit_edit(&mut self) {
        self.completion = None;
        if let Some(idx) = self.editing.take() {
            let mut range = self.editing_range.clone();
            let mut new_source = self.edit_buf.clone();
            self.edit_buf.clear();
            // Trailing blank paragraphs are separators, not
            // content: heading Enter appends "\n\n" to start a
            // new paragraph, and committing without typing used
            // to dirty the document with two extra blank lines
            // (v17 review I3). Verbatim blocks (code/math/diagram)
            // keep their trailing blank lines — inside an unclosed
            // fence they are content.
            let verbatim = matches!(
                self.parsed.blocks.get(idx).map(|b| &b.kind),
                Some(
                    openmd_markdown::BlockKind::CodeBlock { .. }
                        | openmd_markdown::BlockKind::Diagram { .. }
                        | openmd_markdown::BlockKind::Math { .. }
                )
            );
            if !verbatim {
                new_source = normalize_commit_source(
                    &self.text[range.clone()],
                    &new_source,
                );
            }
            if new_source.trim().is_empty()
                && !self.text[range.clone()].trim().is_empty()
            {
                // Deleting a block's text also removes one of the
                // blank-line separators around it; otherwise
                // "A\n\nP\n\nB" became "A\n\n\n\nB" (three
                // blank lines where the paragraph was).
                new_source = String::new();
                if self.text[range.end..].starts_with("\n\n") {
                    range.end += 2;
                } else if range.start >= 2
                    && self.text[..range.start].ends_with("\n\n")
                {
                    range.start -= 2;
                }
            }
            self.commit_range(range, &new_source);
        }
    }

    /// Try to open Esc completion at the edit cursor: `:smi`
    /// completes emoji, `\\alp` completes LaTeX commands.
    /// Returns true when a popup opened (Escape is then not a
    /// cancel).
    pub fn try_open_completion(&mut self) -> bool {
        // No completion inside code/diagram blocks (B1): Esc
        // there keeps its cancel meaning, and `:smi` in a code
        // sample is literal text.
        if let Some(idx) = self.editing {
            if matches!(
                self.parsed.blocks.get(idx).map(|b| &b.kind),
                Some(
                    openmd_markdown::BlockKind::CodeBlock { .. }
                        | openmd_markdown::BlockKind::Diagram { .. }
                        | openmd_markdown::BlockKind::Html
                )
            ) {
                return false;
            }
        }
        let cursor = self
            .edit_cursor
            .clone()
            .map(|r| r.start)
            .unwrap_or(self.edit_buf.len())
            .min(self.edit_buf.len());
        let cursor = floor_char_boundary(&self.edit_buf, cursor);
        let before = &self.edit_buf[..cursor];
        // Inside an inline code span on this line: literal.
        let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
        let ticks = before[line_start..]
            .bytes()
            .filter(|b| *b == b'`')
            .count();
        if ticks % 2 == 1 {
            return false;
        }
        // Emoji: `:partial` at the cursor, with the colon at a
        // word boundary (line start or after whitespace). This
        // keeps `12:30` (colon after a digit) and `a:smi` from
        // offering clock/emoji suggestions on Esc (B1).
        if let Some(colon) = before.rfind(':') {
            let query = &before[colon + 1..];
            let boundary = colon == 0
                || before[..colon]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_whitespace());
            if boundary
                && query.len() >= 2
                && query
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'))
            {
                let items: Vec<(String, String)> =
                    openmd_markdown::emoji_suggestions(query, 8)
                        .into_iter()
                        .map(|(name, emoji)| {
                            (format!("{emoji} :{name}:"), emoji.to_string())
                        })
                        .collect();
                if !items.is_empty() {
                    self.completion = Some(Completion {
                        items,
                        start: colon,
                        end: cursor,
                        partial: before[colon..].to_string(),
                        selected: 0,
                    });
                    return true;
                }
            }
        }
        // Math: `\partial` at the cursor.
        if let Some(slash) = before.rfind('\\') {
            let query = &before[slash + 1..];
            if query.len() >= 2 && query.chars().all(|c| c.is_ascii_alphabetic()) {
                let mut items: Vec<(String, String)> = MATH_COMMANDS
                    .iter()
                    .filter(|c| c.starts_with(query))
                    .map(|c| (format!("\\{c}"), format!("\\{c}")))
                    .collect();
                if items.is_empty() {
                    items = MATH_COMMANDS
                        .iter()
                        .filter(|c| c.contains(query))
                        .map(|c| (format!("\\{c}"), format!("\\{c}")))
                        .collect();
                }
                items.truncate(8);
                if !items.is_empty() {
                    self.completion = Some(Completion {
                        items,
                        start: slash,
                        end: cursor,
                        partial: before[slash..].to_string(),
                        selected: 0,
                    });
                    return true;
                }
            }
        }
        false
    }

    /// Apply completion item `i`: replace the partial word with
    /// the chosen text and place the cursor after it.
    pub fn apply_completion(&mut self, i: usize) {
        let Some(comp) = self.completion.take() else {
            return;
        };
        let Some((_, insert)) = comp.items.get(i) else {
            return;
        };
        let cursor = self
            .edit_cursor
            .clone()
            .map(|r| r.start)
            .unwrap_or(self.edit_buf.len())
            .min(self.edit_buf.len());
        // Validate the cursor is still at the partial word's
        // end and the partial is unchanged (B1): otherwise the
        // popup is stale (mouse moved the cursor, text edited)
        // and applying would replace the wrong range.
        if cursor != comp.end
            || comp.start > comp.end
            || comp.end > self.edit_buf.len()
            || &self.edit_buf[comp.start..comp.end] != comp.partial.as_str()
        {
            return;
        }
        let insert = insert.clone();
        self.edit_buf.replace_range(comp.start..comp.end, &insert);
        let byte = comp.start + insert.len();
        self.edit_cursor = Some(byte..byte);
        self.pending_edit_cursor = Some(egui::text::CCursorRange::one(
            egui::text::CCursor::new(self.edit_buf[..byte].chars().count()),
        ));
        self.prev_edit_buf = self.edit_buf.clone();
    }

    pub fn cancel_edit(&mut self) {
        self.completion = None;
        self.editing = None;
        self.editing_placeholder = false;
        self.edit_buf.clear();
    }

    /// Enter in a heading editor (v17-c): start a new paragraph
    /// below the heading and keep typing there, Typora-style. This
    /// used to commit the heading and exit editing entirely, so the
    /// next keystrokes went nowhere — a keyboard-only user could
    /// not write past the first heading. The block editor stays
    /// open with a blank line appended; committing later splits
    /// heading and paragraph into separate blocks.
    pub fn heading_enter_new_paragraph(&mut self) {
        // Split at the cursor: text after it becomes the new
        // paragraph (the newline the TextEdit just inserted sits at
        // the cursor, so strip newlines around the split point).
        let buf = self.edit_buf.clone();
        let pos = self
            .edit_cursor
            .as_ref()
            .map(|r| r.start.min(buf.len()))
            .unwrap_or(buf.len());
        let pos = floor_char_boundary(&buf, pos);
        let head = buf[..pos].trim_end_matches('\n');
        let tail = buf[pos..].trim_start_matches('\n');
        self.edit_buf = format!("{head}\n\n{tail}");
        self.prev_edit_buf = self.edit_buf.clone();
        let cursor_byte = head.len() + 2;
        self.edit_cursor = Some(cursor_byte..cursor_byte);
        self.pending_edit_cursor = Some(egui::text::CCursorRange::one(
            egui::text::CCursor::new(self.edit_buf[..cursor_byte].chars().count()),
        ));
    }

    /// The document text including any not-yet-committed editor
    /// buffer (block edit, placeholder, or source-mode debounce).
    /// Drafts and the dirty indicator use this so unsaved typing is
    /// never invisible; committing paths use `flush_pending_edits`.
    pub fn effective_text(&self) -> String {
        if self.editing_placeholder {
            return self.edit_buf.clone();
        }
        if self.editing.is_some() {
            let range = self.editing_range.clone();
            if range.end <= self.text.len() && range.start <= range.end {
                let mut out = String::with_capacity(self.text.len() + self.edit_buf.len());
                out.push_str(&self.text[..range.start]);
                out.push_str(&self.edit_buf);
                out.push_str(&self.text[range.end..]);
                return out;
            }
            return self.text.clone();
        }
        if matches!(self.view, ViewMode::Source | ViewMode::Split)
            && self.source_buf != self.text
        {
            return self.source_buf.clone();
        }
        self.text.clone()
    }

    /// Is the effective text (see `effective_text`) equal to
    /// `other`, without materialising it? The block-edit path
    /// compares segment-wise, cheapest discriminator first:
    /// total length (typing almost always changes it), then the
    /// edited segment, then prefix/suffix. The old form cloned
    /// the whole document and memcmp'd it several times per
    /// frame while editing a block in a large document
    /// (status bar + heartbeat + autosave check).
    pub fn effective_eq(&self, other: &str) -> bool {
        if self.editing_placeholder {
            return self.edit_buf == other;
        }
        if self.editing.is_some() {
            let range = &self.editing_range;
            if range.end <= self.text.len() && range.start <= range.end {
                let eff_len = self.text.len() - (range.end - range.start)
                    + self.edit_buf.len();
                if eff_len != other.len()
                    || !other.is_char_boundary(range.start)
                    || !other.is_char_boundary(range.start + self.edit_buf.len())
                {
                    // (If effective == other, both offsets are
                    // boundaries in `other` too.)
                    return false;
                }
                // Edited segment first: when the edit changed the
                // block, the mismatch is almost always here, so
                // the multi-MB prefix/suffix compares never run.
                let seg = &other[range.start..range.start + self.edit_buf.len()];
                if seg != self.edit_buf.as_str() {
                    return false;
                }
                return other[..range.start] == self.text[..range.start]
                    && other[range.start + self.edit_buf.len()..]
                        == self.text[range.end..];
            }
            return self.text == other;
        }
        if matches!(self.view, ViewMode::Source | ViewMode::Split)
            && self.source_buf != self.text
        {
            return self.source_buf == other;
        }
        self.text == other
    }

    /// True when the document (including uncommitted editor buffers)
    /// differs from the saved snapshot.
    ///
    /// Called several times per frame (status bar, heartbeat):
    /// the old form cloned the whole document via
    /// `effective_text()` and compared it against the saved
    /// snapshot every call — at 5 MB in Source mode that alone
    /// kept a core busy while idle. This compares in place and
    /// caches against the version counters (v15). The block-edit
    /// path compares segment-wise via `effective_eq` (no clone,
    /// length/segment discriminators first).
    pub fn effective_modified(&self) -> bool {
        if self.modified {
            return true;
        }
        if self.editing.is_some() {
            return !self.effective_eq(&self.saved_text);
        }
        let in_source = matches!(self.view, ViewMode::Source | ViewMode::Split);
        let key = (
            self.text_version,
            self.source_version,
            self.source_buf.len(),
            self.source_buf.as_ptr() as usize,
            self.text.len(),
            self.text.as_ptr() as usize,
            self.saved_text.len(),
            self.saved_text.as_ptr() as usize,
            self.modified,
            in_source,
        );
        if let Some((k, result)) = self.effective_modified_cache.get() {
            if k == key {
                return result;
            }
        }
        let result = if in_source {
            self.source_buf != self.saved_text
        } else {
            self.text != self.saved_text
        };
        self.effective_modified_cache.set(Some((key, result)));
        result
    }

    /// Commit every in-progress editor buffer into `text` (block
    /// edit / empty-document placeholder / source-mode debounce).
    /// This is the single gate every document-replacing or
    /// document-reading action (save, open, new, close, view
    /// switch, undo/redo, export, import) must pass through first,
    /// so an uncommitted edit can never be silently dropped or a
    /// save can never report success without the edit on disk.
    pub fn flush_pending_edits(&mut self) {
        if self.editing_placeholder {
            let buf = self.edit_buf.clone();
            self.editing_placeholder = false;
            self.edit_buf.clear();
            if buf != self.text {
                self.commit_whole(&buf);
            }
            return;
        }
        match self.view {
            ViewMode::Source | ViewMode::Split => self.commit_source(),
            ViewMode::Preview => {
                if self.editing.is_some() {
                    self.commit_edit();
                }
            }
        }
    }

    /// Flush, but keep the user editing the same block afterwards
    /// (save / export while typing must not kick them out of the
    /// editor or move the cursor).
    pub fn flush_pending_edits_preserving(&mut self) {
        let resume = self.editing.map(|idx| (idx, self.edit_cursor.clone()));
        self.flush_pending_edits();
        if let Some((idx, cursor)) = resume {
            self.reopen_editing(idx, cursor);
        }
    }

    /// Reopen the block editor at `idx` (clamped to the block list)
    /// after a commit that cleared it, restoring the cursor. Used
    /// by every path that rewrites the document under an open
    /// editor (save, image insert + YAML, paste migration) so the
    /// user is never kicked out or loses uncommitted typing.
    fn reopen_editing(&mut self, idx: usize, cursor: Option<Range<usize>>) {
        if self.editing.is_some() || self.parsed.blocks.is_empty() {
            return;
        }
        let idx = idx.min(self.parsed.blocks.len() - 1);
        self.start_editing(idx);
        self.edit_just_started = false;
        if let Some(range) = cursor {
            let s = floor_char_boundary(&self.edit_buf, range.start.min(self.edit_buf.len()));
            let e = floor_char_boundary(&self.edit_buf, range.end.min(self.edit_buf.len()));
            let (s, e) = (s.min(e), s.max(e));
            self.edit_cursor = Some(s..e);
            self.pending_edit_cursor = Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(self.edit_buf[..s].chars().count()),
                egui::text::CCursor::new(self.edit_buf[..e].chars().count()),
            ));
        }
    }

    /// True when the document has no blocks yet (empty or
    /// whitespace-only): the placeholder editor is shown.
    pub fn is_empty_document(&self) -> bool {
        self.parsed.blocks.is_empty()
    }

    /// Start editing an empty document with `initial` source (a
    /// heading/list/quote prefix from a shortcut, or typed text):
    /// commits it as the document text and opens the first block's
    /// editor with the cursor at `cursor_byte`, so the shortcut is
    /// never a dead end on an empty document. An untouched empty
    /// document is not dirtied by merely showing the placeholder —
    /// this only runs on an explicit keystroke/shortcut.
    pub fn begin_empty_edit(&mut self, initial: &str, cursor_byte: usize) {
        self.editing_placeholder = false;
        self.edit_buf.clear();
        if initial != self.text {
            let initial = initial.to_string();
            self.commit_whole(&initial);
        }
        if !self.parsed.blocks.is_empty() {
            self.start_editing(0);
            // Keep edit_just_started: the block editor is a different
            // widget from the placeholder, so it must request focus;
            // the pending cursor below is applied after the
            // just-started end-of-block placement and wins.
            let pos = floor_char_boundary(
                &self.edit_buf,
                cursor_byte.min(self.edit_buf.len()),
            );
            self.edit_cursor = Some(pos..pos);
            self.pending_edit_cursor = Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(self.edit_buf[..pos].chars().count()),
            ));
        } else {
            // Still no block (whitespace-only initial): stay in the
            // placeholder editor with the text in the buffer.
            self.editing_placeholder = true;
            self.edit_buf = initial.to_string();
            self.placeholder_focus_requested = true;
        }
    }

    /// Commit uncommitted Source/Split typing before an action
    /// that reads or rewrites `text` / `parsed` (format, list,
    /// clear-format, copy-as-…). Without this, the action works
    /// on the pre-debounce text and its `commit_range` then
    /// overwrites `source_buf`, silently dropping the typing.
    /// No-op in Preview, where block editing has its own buffer
    /// that these actions already operate on directly.
    fn flush_source_buf(&mut self) {
        if matches!(self.view, ViewMode::Source | ViewMode::Split)
            && self.source_buf != self.text
        {
            self.flush_pending_edits();
        }
    }

    /// Format from the floating toolbar. Normally the block is still
    /// being edited and `apply_format` applies; if the toolbar click
    /// already committed the edit (focus loss), wrap the remembered
    /// selection directly in the document text instead.
    pub fn apply_format_floating(&mut self, kind: FormatKind) {
        if self.editing.is_some() {
            self.apply_format(kind);
            return;
        }
        let Some(sel) = self.edit_cursor.clone() else {
            return;
        };
        if sel.start >= sel.end {
            return;
        }
        let (open, close) = kind.markers();
        let start = self.editing_range.start.saturating_add(sel.start);
        let end = self.editing_range.start.saturating_add(sel.end);
        if end > self.text.len() || start >= end {
            return;
        }
        let selected = self.text[start..end].to_string();
        self.commit_range(start..end, &format!("{}{}{}", open, selected, close));
        self.edit_cursor = None;
    }

    /// The block formatting shortcuts act on when nothing is being
    /// edited: the last focused (clicked) block, if it is a text
    /// block. Returns its index.
    fn format_target_block(&self) -> Option<usize> {
        let idx = self.focus_block?;
        let block = self.parsed.blocks.get(idx)?;
        use openmd_markdown::BlockKind::*;
        match block.kind {
            Paragraph | Heading(_) | BlockQuote | List { .. } | Callout { .. } => Some(idx),
            _ => None,
        }
    }

    /// Block index heading commands may retitle (non-editing):
    /// paragraph/heading only — a list/quote/callout/code/table
    /// first line must never gain `###### `.
    fn heading_target_block(&self) -> Option<usize> {
        let idx = self.focus_block?;
        let block = self.parsed.blocks.get(idx)?;
        use openmd_markdown::BlockKind::*;
        match block.kind {
            Paragraph | Heading(_) => Some(idx),
            _ => None,
        }
    }

    /// Block index list-indent commands may act on (non-editing).
    fn indent_target_block(&self) -> Option<usize> {
        let idx = self.focus_block?;
        let block = self.parsed.blocks.get(idx)?;
        use openmd_markdown::BlockKind::*;
        match block.kind {
            List { .. } | BlockQuote | Callout { .. } => Some(idx),
            _ => None,
        }
    }

    fn editing_block_kind(&self) -> Option<openmd_markdown::BlockKind> {
        self.editing
            .and_then(|idx| self.parsed.blocks.get(idx))
            .map(|b| b.kind.clone())
    }

    /// Rewrite the editing buffer in place (heading/indent while
    /// editing): stay in the editor and keep the cursor/selection
    /// on the same characters instead of committing and losing it.
    fn rewrite_edit_buf(&mut self, new: String) {
        let old = std::mem::replace(&mut self.edit_buf, new);
        if let Some(sel) = self.edit_cursor.clone() {
            let s = crate::util::map_cursor_after_line_rewrite(&old, &self.edit_buf, sel.start);
            let e = crate::util::map_cursor_after_line_rewrite(&old, &self.edit_buf, sel.end);
            let (s, e) = (s.min(e), s.max(e));
            self.edit_cursor = Some(s..e);
            self.pending_edit_cursor = Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(self.edit_buf[..s].chars().count()),
                egui::text::CCursor::new(self.edit_buf[..e].chars().count()),
            ));
        }
        self.prev_edit_buf = self.edit_buf.clone();
    }

    /// Source/Split heading/indent: act on the source cursor line
    /// (or the selected lines for indent), never on a stale
    /// Preview focus block. `f` rewrites the affected source text;
    /// the parsed block containing the cursor must be of an allowed
    /// kind, so code/diagram/table/math/YAML/HTML lines are safe.
    fn source_line_rewrite(
        &mut self,
        heading: bool,
        f: impl Fn(&str) -> Option<String>,
    ) -> bool {
        self.flush_source_buf();
        let cursor = self.source_cursor_byte().min(self.source_buf.len());
        // Allowed block kinds for this command at the cursor.
        use openmd_markdown::BlockKind::*;
        let block = self
            .parsed
            .blocks
            .iter()
            .find(|b| cursor >= b.source_start && cursor <= b.source_end);
        let allowed = match block {
            Some(b) if heading => matches!(b.kind, Paragraph | Heading(_)),
            Some(b) => matches!(b.kind, List { .. } | BlockQuote | Callout { .. }),
            None => false,
        };
        if !allowed {
            return false;
        }
        // Affected range: selected lines for indent, else cursor line.
        let (start, end) = if !heading {
            match &self.source_sel {
                Some(sel) if sel.start < sel.end && sel.end <= self.source_buf.len() => {
                    let s = Self::line_range_at(&self.source_buf, sel.start).start;
                    let e = Self::line_range_at(
                        &self.source_buf,
                        sel.end.saturating_sub(1),
                    )
                    .end;
                    (s, e)
                }
                _ => {
                    let r = Self::line_range_at(&self.source_buf, cursor);
                    (r.start, r.end)
                }
            }
        } else {
            let r = Self::line_range_at(&self.source_buf, cursor);
            (r.start, r.end)
        };
        if start > end || end > self.source_buf.len() {
            return false;
        }
        let old_segment = self.source_buf[start..end].to_string();
        let Some(new_segment) = f(&old_segment) else {
            return false;
        };
        if new_segment == old_segment {
            return false;
        }
        let rel_cursor = cursor - start;
        let new_rel =
            crate::util::map_cursor_after_line_rewrite(&old_segment, &new_segment, rel_cursor);
        self.source_buf.replace_range(start..end, &new_segment);
        self.note_source_buf_edited();
        self.source_dirty_since = Some(Instant::now());
        let new_cursor = start + new_rel;
        self.source_sel = Some(new_cursor..new_cursor);
        let chars = self.source_buf[..new_cursor].chars().count();
        self.source_cursor = Some(chars);
        self.pending_source_sel = Some((chars, chars));
        true
    }

    fn on_source_view(&self) -> bool {
        matches!(self.view, ViewMode::Source | ViewMode::Split)
    }

    /// Apply a format to the focused block's whole inline content
    /// (non-editing state: block selected, source editor not open).
    fn apply_format_to_focus_block(&mut self, kind: FormatKind) {
        let Some(idx) = self.format_target_block() else {
            self.status_msg = self.t("msg.click_edit_first");
            return;
        };
        let block = self.parsed.blocks[idx].clone();
        let (open, close) = kind.markers();
        let new_source = crate::util::wrap_block_source(&block.source, open, close);
        if new_source != block.source {
            self.commit_range(block.source_start..block.source_end, &new_source);
            self.focus_block = Some(idx);
        }
    }

    /// Clear inline formatting (Typora Ctrl+\): selection or whole
    /// editing block; in non-editing state, the focused block.
    pub fn clear_format(&mut self) {
        self.flush_source_buf();
        if self.editing.is_none() && self.is_empty_document() {
            self.placeholder_focus_requested = true;
            return;
        }
        if self.editing.is_some() {
            let (s, e) = self
                .edit_cursor
                .clone()
                .map(|r| (r.start, r.end))
                .unwrap_or((0, self.edit_buf.len()));
            let (s, e) = (s.min(self.edit_buf.len()), e.min(self.edit_buf.len()));
            if s == e {
                self.edit_buf = crate::util::clear_block_source(&self.edit_buf.clone());
            } else {
                let cleaned = crate::util::clear_inline_format(&self.edit_buf[s..e]);
                self.edit_buf.replace_range(s..e, &cleaned);
            }
            return;
        }
        let Some(idx) = self.format_target_block() else {
            self.status_msg = self.t("msg.click_edit_first");
            return;
        };
        let block = self.parsed.blocks[idx].clone();
        let new_source = crate::util::clear_block_source(&block.source);
        if new_source != block.source {
            self.commit_range(block.source_start..block.source_end, &new_source);
            self.focus_block = Some(idx);
        }
    }

    /// Toggle ordered/unordered list on the editing or focused
    /// block (Typora Ctrl+Shift+[ / Ctrl+Shift+]).
    pub fn toggle_list(&mut self, ordered: bool) {
        self.flush_source_buf();
        if self.editing.is_none() && self.is_empty_document() {
            let initial = if ordered { "1. " } else { "- " };
            self.begin_empty_edit(initial, initial.len());
            return;
        }
        if self.editing.is_some() {
            self.edit_buf = crate::util::toggle_list_source(&self.edit_buf.clone(), ordered);
            self.commit_edit();
            return;
        }
        let Some(idx) = self.format_target_block() else {
            self.status_msg = self.t("msg.click_edit_first");
            return;
        };
        let block = self.parsed.blocks[idx].clone();
        let new_source = crate::util::toggle_list_source(&block.source, ordered);
        if new_source != block.source {
            self.commit_range(block.source_start..block.source_end, &new_source);
            self.focus_block = Some(idx);
        }
    }

    /// Wrap the TextEdit selection (or insert markers at the cursor).
    /// With no block being edited, applies to the focused block.
    pub fn apply_format(&mut self, kind: FormatKind) {
        self.flush_source_buf();
        if self.editing.is_none() && self.is_empty_document() {
            let (open, close) = kind.markers();
            let label = match kind {
                FormatKind::Link => "link text",
                _ => "",
            };
            let initial = format!("{}{}{}", open, label, close);
            let cursor = open.len() + label.len();
            self.begin_empty_edit(&initial, cursor);
            return;
        }
        if self.editing.is_none() {
            // Cross-block selection: wrap the selected source
            // range and keep it selected (Typora Ctrl+B on a
            // multi-block selection).
            if let Some(range) = self.doc_sel_range() {
                // Multi-block selection: format per block/line
                // (Typora bolds each block; wrapping the raw range
                // made `**Alpha\n\nBeta**`, which renders
                // literally). Non-prose blocks (code/table/math/
                // HTML/YAML/diagram/Hr/Toc) are skipped verbatim.
                let blocks_spanned = self
                    .parsed
                    .blocks
                    .iter()
                    .filter(|b| b.source_start < range.end && b.source_end > range.start)
                    .count();
                if blocks_spanned > 1 || self.text[range.clone()].contains("\n\n") {
                    use openmd_markdown::BlockKind::*;
                    let skip: Vec<std::ops::Range<usize>> = self
                        .parsed
                        .blocks
                        .iter()
                        .filter(|b| {
                            !matches!(
                                b.kind,
                                Paragraph
                                    | Heading(_)
                                    | BlockQuote
                                    | List { .. }
                                    | FootnoteDef { .. }
                                    | Callout { .. }
                                    | DefinitionList
                            )
                        })
                        .map(|b| b.source_start..b.source_end)
                        .collect();
                    let (open, close) = kind.markers();
                    if let Some(new_text) = crate::util::wrap_range_per_line(
                        &self.text,
                        range.clone(),
                        &skip,
                        open,
                        close,
                    ) {
                        let delta = new_text.len() as i64
                            - (range.end - range.start) as i64;
                        let anchor = self.doc_sel.map(|s| s.anchor).unwrap_or(range.start);
                        self.commit_range(range.clone(), &new_text);
                        let new_end = (range.end as i64 + delta).max(range.start as i64) as usize;
                        self.doc_sel = Some(crate::docsel::DocSelection {
                            anchor: if anchor <= range.start { range.start } else { new_end },
                            focus: if anchor <= range.start { new_end } else { range.start },
                        });
                    }
                    return;
                }
                let (open, close) = kind.markers();
                let selected = self.text[range.clone()].to_string();
                let anchor = self.doc_sel.map(|s| s.anchor).unwrap_or(range.start);
                self.commit_range(
                    range.clone(),
                    &format!("{open}{selected}{close}"),
                );
                let shift = open.len();
                self.doc_sel = Some(crate::docsel::DocSelection {
                    anchor: if anchor <= range.start {
                        range.start + shift
                    } else {
                        range.end + shift
                    },
                    focus: if anchor <= range.start {
                        range.end + shift
                    } else {
                        range.start + shift
                    },
                });
                return;
            }
            self.apply_format_to_focus_block(kind);
            return;
        }
        let (open, close) = kind.markers();
        let (s, e) = self
            .edit_cursor
            .clone()
            .map(|r| (r.start, r.end))
            .unwrap_or_else(|| (self.edit_buf.len(), self.edit_buf.len()));
        let (s, e) = (s.min(self.edit_buf.len()), e.min(self.edit_buf.len()));
        if s == e {
            // No selection: insert markers and put the cursor between them.
            let label = match kind {
                FormatKind::Link => "link text",
                _ => "",
            };
            let mut buf = String::new();
            buf.push_str(&self.edit_buf[..s]);
            buf.push_str(open);
            buf.push_str(label);
            buf.push_str(close);
            buf.push_str(&self.edit_buf[e..]);
            self.edit_buf = buf;
            let mid = s + open.len() + label.len();
            self.pending_edit_cursor = Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(self.edit_buf[..mid].chars().count()),
            ));
        } else if self.edit_buf[s..e].starts_with(open)
            && self.edit_buf[s..e].ends_with(close)
            && e - s > open.len() + close.len()
        {
            // Already wrapped: toggle the format off.
            let inner = self.edit_buf[s + open.len()..e - close.len()].to_string();
            self.edit_buf.replace_range(s..e, &inner);
        } else if self.edit_buf[..s].ends_with(open) && self.edit_buf[e..].starts_with(close) {
            // Selection is the inside of a wrapped span: unwrap.
            let inner = self.edit_buf[s..e].to_string();
            self.edit_buf
                .replace_range(s - open.len()..e + close.len(), &inner);
        } else {
            let mut buf = String::new();
            buf.push_str(&self.edit_buf[..s]);
            buf.push_str(open);
            buf.push_str(&self.edit_buf[s..e]);
            buf.push_str(close);
            buf.push_str(&self.edit_buf[e..]);
            self.edit_buf = buf;
        }
    }

    /// Change the editing/focused block (or source cursor line)
    /// into a heading of `level` (0 = paragraph). Structural blocks
    /// (code/diagram/table/list/quote/…) are refused.
    pub fn set_heading(&mut self, level: u8) {
        if self.editing.is_none() && self.is_empty_document() && !self.on_source_view() {
            if level == 0 {
                self.placeholder_focus_requested = true;
            } else {
                let initial = format!("{} ", "#".repeat(level as usize));
                let cursor = initial.len();
                self.begin_empty_edit(&initial, cursor);
            }
            return;
        }
        if self.editing.is_some() {
            use openmd_markdown::BlockKind::*;
            if !matches!(self.editing_block_kind(), Some(Paragraph | Heading(_))) {
                return;
            }
            if let Some(new) = crate::util::set_heading_level(&self.edit_buf.clone(), level) {
                if new != self.edit_buf {
                    self.rewrite_edit_buf(new);
                }
            }
            return;
        }
        if self.on_source_view() {
            self.source_line_rewrite(true, |seg| {
                crate::util::set_heading_level(seg, level)
            });
            return;
        }
        let Some(idx) = self.heading_target_block() else {
            self.status_msg = self.t("msg.click_edit_heading");
            return;
        };
        let block = self.parsed.blocks[idx].clone();
        if let Some(new) = crate::util::set_heading_level(&block.source, level) {
            if new != block.source {
                self.commit_range(block.source_start..block.source_end, &new);
                self.focus_block = Some(idx);
            }
        }
    }

    /// Ctrl+= / Ctrl+-: promote/demote the editing or focused
    /// block's heading level (paragraph ↔ H6 ↔ … ↔ H1), or the
    /// source cursor line in Source/Split.
    pub fn adjust_heading(&mut self, delta: i32) {
        if self.editing.is_some() {
            use openmd_markdown::BlockKind::*;
            if !matches!(self.editing_block_kind(), Some(Paragraph | Heading(_))) {
                return;
            }
            if let Some(new) = crate::util::adjust_heading_level(&self.edit_buf.clone(), delta) {
                self.rewrite_edit_buf(new);
            }
            return;
        }
        if self.on_source_view() {
            if self.is_empty_document() && self.source_buf.trim().is_empty() {
                if delta < 0 {
                    self.set_source_buf("###### ".to_string());
                    self.sync_prev_source_buf();
                    self.source_dirty_since = Some(Instant::now());
                    self.source_cursor = Some(7);
                    self.pending_source_sel = Some((7, 7));
                }
                return;
            }
            self.source_line_rewrite(true, |seg| {
                crate::util::adjust_heading_level(seg, delta)
            });
            return;
        }
        if self.is_empty_document() {
            if delta < 0 {
                self.begin_empty_edit("###### ", 7);
            }
            return;
        }
        let Some(idx) = self.heading_target_block() else {
            self.status_msg = self.t("msg.click_edit_heading");
            return;
        };
        let block = self.parsed.blocks[idx].clone();
        if let Some(new) = crate::util::adjust_heading_level(&block.source, delta) {
            self.commit_range(block.source_start..block.source_end, &new);
            self.focus_block = Some(idx);
        }
    }

    /// Ctrl+] / Ctrl+[: indent/outdent the list lines of the
    /// editing or focused block, or the source cursor/selected
    /// lines in Source/Split.
    pub fn indent_list(&mut self, outdent: bool) {
        if self.editing.is_some() {
            use openmd_markdown::BlockKind::*;
            // Paragraph is allowed here only because the util
            // rewrite touches list lines exclusively (the user may
            // have just typed `- a` into a paragraph editor); every
            // structural kind is refused outright.
            if !matches!(
                self.editing_block_kind(),
                Some(Paragraph | List { .. } | BlockQuote | Callout { .. })
            ) {
                return;
            }
            if let Some(new) = crate::util::indent_list_lines(&self.edit_buf.clone(), outdent) {
                self.rewrite_edit_buf(new);
            }
            return;
        }
        if self.on_source_view() {
            self.source_line_rewrite(false, |seg| {
                crate::util::indent_list_lines(seg, outdent)
            });
            return;
        }
        let Some(idx) = self.indent_target_block() else {
            return;
        };
        let block = self.parsed.blocks[idx].clone();
        if let Some(new) = crate::util::indent_list_lines(&block.source, outdent) {
            self.commit_range(block.source_start..block.source_end, &new);
            self.focus_block = Some(idx);
        }
    }

    /// Ctrl+L / Ctrl+D: select the current line / word in whichever
    /// editor surface is active (source editor or block editor).
    pub fn select_line_or_word(&mut self, word: bool) {
        if matches!(self.view, ViewMode::Source | ViewMode::Split) && self.source_focused {
            let cursor = self
                .source_sel
                .clone()
                .map(|r| r.start)
                .or_else(|| {
                    self.source_cursor.map(|c| {
                        crate::util::char_range_to_byte_range(&self.source_buf, c, c).0
                    })
                })
                .unwrap_or(0);
            let range = if word {
                crate::util::word_range_at(&self.source_buf, cursor)
            } else {
                Some(crate::util::line_range_at(&self.source_buf, cursor))
            };
            if let Some(r) = range {
                let cs = self.source_buf[..r.start].chars().count();
                let ce = cs + self.source_buf[r.clone()].chars().count();
                self.pending_source_sel = Some((cs, ce));
                self.source_sel = Some(r);
            }
            return;
        }
        if self.editing.is_some() {
            let cursor = self.edit_cursor.clone().map(|r| r.start).unwrap_or(0);
            let range = if word {
                crate::util::word_range_at(&self.edit_buf, cursor)
            } else {
                Some(crate::util::line_range_at(&self.edit_buf, cursor))
            };
            if let Some(r) = range {
                let cs = self.edit_buf[..r.start].chars().count();
                let ce = cs + self.edit_buf[r.clone()].chars().count();
                self.edit_cursor = Some(r);
                self.pending_edit_cursor = Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(cs),
                    egui::text::CCursor::new(ce),
                ));
            }
        }
    }

    /// Ctrl+Shift+1/2/3 (Typora Outline / Articles / File Tree):
    /// open the sidebar on the given tab.
    pub fn show_sidebar_panel(&mut self, tab: SidebarTab) {
        self.sidebar_open = true;
        self.sidebar_tab = tab;
        self.sidebar_focused = true;
    }

    pub fn quote_current_block(&mut self) {
        if self.editing.is_none() && self.is_empty_document() {
            self.begin_empty_edit("> ", 2);
            return;
        }
        if self.editing.is_none() {
            self.status_msg = self.t("msg.click_edit_quote");
            return;
        }
        let quoted = self
            .edit_buf
            .lines()
            .map(|l| format!("> {}", l))
            .collect::<Vec<_>>()
            .join("\n");
        self.edit_buf = quoted;
        self.commit_edit();
    }

    /// The block insert actions anchor to when nothing is being
    /// edited, in priority order: the block containing the source
    /// cursor (Source/Split), the last focused (clicked) block, and
    /// finally the last block of the document. `None` only for an
    /// empty document (or a source cursor before the first block).
    fn current_block_anchor(&self, source_cursor: Option<usize>) -> Option<usize> {
        if let Some(cursor) = source_cursor {
            if let Some(idx) = self
                .parsed
                .blocks
                .iter()
                .rposition(|b| b.source_start <= cursor)
            {
                return Some(idx);
            }
            return None;
        }
        if let Some(idx) = self.focus_block {
            if idx < self.parsed.blocks.len() {
                return Some(idx);
            }
        }
        self.parsed.blocks.len().checked_sub(1)
    }

    /// Open the block editor on `idx` with the cursor at
    /// `cursor_byte` inside the block source.
    fn enter_block_editing(&mut self, idx: usize, cursor_byte: usize) {
        self.start_editing(idx);
        if self.editing != Some(idx) {
            return;
        }
        let pos = floor_char_boundary(&self.edit_buf, cursor_byte.min(self.edit_buf.len()));
        self.edit_cursor = Some(pos..pos);
        self.pending_edit_cursor = Some(egui::text::CCursorRange::one(
            egui::text::CCursor::new(self.edit_buf[..pos].chars().count()),
        ));
        self.scroll_to = Some(idx);
    }

    /// Insert `snippet` as a new block (Typora-style insert actions):
    /// at the edit cursor while a block is being edited, after the
    /// source cursor line in Source/Split, otherwise as a new block
    /// right after the current block (see `current_block_anchor`:
    /// last focused block, else the document end) — never a
    /// "click to edit first" dead end, and never silently appended
    /// to the document end when a current block exists. With
    /// `enter_edit` the new block opens in the editor with the
    /// cursor at `cursor_in_snippet`; otherwise it becomes the
    /// focused block.
    pub fn insert_block_after_current(
        &mut self,
        snippet: &str,
        cursor_in_snippet: usize,
        enter_edit: bool,
    ) {
        let snippet = snippet.trim_end_matches('\n');
        if self.editing.is_none() && self.is_empty_document() && !self.on_source_view() {
            self.begin_empty_edit(snippet, cursor_in_snippet);
            if !enter_edit {
                self.commit_edit();
                self.focus_block = Some(0);
            }
            return;
        }
        if let Some(anchor) = self.editing {
            // Inside a structural block (code/table/math/callout/
            // definition list/…) the snippet would corrupt the
            // block's own syntax: commit and insert as the next
            // block instead.
            if self
                .editing_block_kind()
                .is_some_and(|kind| is_structural_block(&kind))
            {
                self.commit_edit();
                self.focus_block = Some(anchor);
                self.insert_after_anchor_block(snippet, cursor_in_snippet, enter_edit);
                return;
            }
            self.insert_at_edit_cursor(&format!("\n\n{snippet}\n"));
            self.commit_edit();
            let idx = self
                .locate_inserted_block(anchor + 1, snippet)
                .or_else(|| self.locate_inserted_block(anchor, snippet))
                .or_else(|| {
                    (anchor + 1 < self.parsed.blocks.len()).then_some(anchor + 1)
                });
            if let Some(idx) = idx {
                if enter_edit {
                    self.enter_block_editing(idx, cursor_in_snippet);
                } else {
                    self.focus_block = Some(idx);
                    self.scroll_to = Some(idx);
                }
            }
            return;
        }
        if self.on_source_view() {
            // Insert into the source buffer after the cursor line
            // and put the source cursor inside the snippet; the
            // debounced commit picks it up like typed text. Flush
            // first so `parsed` offsets line up with `source_buf`
            // for the structural-block check below (uncommitted
            // typing must not be judged against stale blocks).
            self.flush_source_buf();
            let cursor = self.source_cursor_byte().min(self.source_buf.len());
            if self.source_buf.trim().is_empty() {
                self.set_source_buf(format!("{snippet}\n"));
                self.sync_prev_source_buf();
                self.source_dirty_since = Some(Instant::now());
                let chars = self.source_buf[..cursor_in_snippet.min(snippet.len())]
                    .chars()
                    .count();
                self.source_cursor = Some(chars);
                self.pending_source_sel = Some((chars, chars));
                return;
            }
            // Cursor inside a structural block (fence, YAML front
            // matter, table, math, raw HTML, …): inserting after
            // the cursor line would write the snippet into the
            // block itself, so insert after the whole block.
            let structural_end = self
                .current_block_anchor(Some(cursor))
                .and_then(|idx| self.parsed.blocks.get(idx))
                .filter(|b| cursor < b.source_end && is_structural_block(&b.kind))
                .map(|b| b.source_end);
            let insert_at = structural_end
                .unwrap_or_else(|| Self::line_range_at(&self.source_buf, cursor).end);
            // Keep a blank line between the snippet and whatever
            // follows when the following text does not already
            // provide one (e.g. a paragraph on the very next line
            // after a closing fence would otherwise be absorbed
            // into an inserted table).
            let rest = &self.source_buf[insert_at..];
            let inserted = if rest.is_empty() || rest == "\n" || rest.starts_with("\n\n") {
                format!("\n\n{snippet}")
            } else if rest.starts_with('\n') {
                format!("\n\n{snippet}\n")
            } else {
                format!("\n\n{snippet}\n\n")
            };
            self.source_buf.insert_str(insert_at, &inserted);
            self.note_source_buf_edited();
            self.source_dirty_since = Some(Instant::now());
            let at = insert_at + 2 + cursor_in_snippet.min(snippet.len());
            let chars = self.source_buf[..at.min(self.source_buf.len())]
                .chars()
                .count();
            self.source_cursor = Some(chars);
            self.pending_source_sel = Some((chars, chars));
            return;
        }
        self.insert_after_anchor_block(snippet, cursor_in_snippet, enter_edit);
    }

    /// Preview insert: commit any placeholder text first so the
    /// anchor indices match the committed document, then insert
    /// `snippet` as a new block after the current block.
    fn insert_after_anchor_block(
        &mut self,
        snippet: &str,
        cursor_in_snippet: usize,
        enter_edit: bool,
    ) {
        self.flush_pending_edits();
        if self.is_empty_document() {
            self.begin_empty_edit(snippet, cursor_in_snippet);
            if !enter_edit {
                self.commit_edit();
                self.focus_block = Some(0);
            }
            return;
        }
        let anchor = self.current_block_anchor(None);
        let (pos, expected) = match anchor {
            Some(idx) => (self.parsed.blocks[idx].source_end, idx + 1),
            None => (0, 0),
        };
        let rest = &self.text[pos..];
        let inserted = if pos == 0 {
            format!("{snippet}\n\n")
        } else if rest.is_empty() || rest.starts_with("\n\n") {
            format!("\n\n{snippet}")
        } else if rest.starts_with('\n') {
            format!("\n\n{snippet}\n")
        } else {
            format!("\n\n{snippet}\n\n")
        };
        self.commit_range(pos..pos, &inserted);
        let located = self
            .locate_inserted_block(expected, snippet)
            .or_else(|| (expected < self.parsed.blocks.len()).then_some(expected));
        if let Some(idx) = located {
            if enter_edit {
                self.enter_block_editing(idx, cursor_in_snippet);
            } else {
                self.focus_block = Some(idx);
                self.scroll_to = Some(idx);
            }
        }
    }

    /// First block at/after `from` whose source is exactly the
    /// inserted snippet (the commit re-parsed, so indices moved).
    fn locate_inserted_block(&self, from: usize, snippet: &str) -> Option<usize> {
        self.parsed
            .blocks
            .iter()
            .enumerate()
            .skip(from)
            .find(|(_, b)| b.source.trim_end_matches('\n') == snippet)
            .map(|(idx, _)| idx)
    }

    /// Ctrl+T / Paragraph → Table: open the grid size picker
    /// (insertion itself is `insert_table_with_size`).
    pub fn insert_table_snippet(&mut self) {
        self.table_picker_open = true;
    }

    /// Insert a table of `rows` (incl. header) × `cols` as a new
    /// block after the current one and edit its first header cell.
    pub fn insert_table_with_size(&mut self, rows: usize, cols: usize) {
        self.table_picker_open = false;
        let snippet = table_snippet(rows, cols);
        self.insert_block_after_current(&snippet, 2, true);
    }

    pub fn insert_codeblock_snippet(&mut self) {
        self.insert_block_after_current("```\n\n```", 4, true);
    }

    pub fn insert_mathblock_snippet(&mut self) {
        // No blank line between the fences: with the inline-math
        // extension off (the default) `$$\n\n$$` parses as two `$$`
        // paragraphs and the editor would open on the first fence
        // alone; `$$\n$$` stays one block either way, cursor on the
        // (empty) TeX line.
        self.insert_block_after_current("$$\n$$", 3, true);
    }

    /// Paragraph → Task List: convert the editing/focused
    /// paragraph or list into task items (toggling back to a plain
    /// bullet list when it already is one); with no convertible
    /// current block, insert a fresh task item after it.
    pub fn insert_task_list(&mut self) {
        if self.editing.is_none() && self.is_empty_document() && !self.on_source_view() {
            self.begin_empty_edit("- [ ] ", 6);
            return;
        }
        if self.editing.is_some() {
            use openmd_markdown::BlockKind::*;
            if matches!(
                self.editing_block_kind(),
                Some(Paragraph | List { .. })
            ) {
                let new = task_list_source(&self.edit_buf);
                if new != self.edit_buf {
                    self.rewrite_edit_buf(new);
                }
                return;
            }
            self.insert_block_after_current("- [ ] ", 6, true);
            return;
        }
        if !self.on_source_view() {
            if let Some(idx) = self.format_target_block() {
                let block = self.parsed.blocks[idx].clone();
                use openmd_markdown::BlockKind::*;
                if matches!(block.kind, Paragraph | List { .. }) {
                    let new = task_list_source(&block.source);
                    if new != block.source {
                        self.commit_range(block.source_start..block.source_end, &new);
                    }
                    let cursor = new.len();
                    self.enter_block_editing(idx, cursor);
                    return;
                }
            }
        }
        self.insert_block_after_current("- [ ] ", 6, true);
    }

    /// Paragraph → Table of Contents: insert a `[toc]` block after
    /// the current block and focus it (it renders as the TOC).
    pub fn insert_toc(&mut self) {
        self.insert_block_after_current("[toc]", 5, false);
    }

    /// Paragraph → Horizontal Rule: insert a `---` block after the
    /// current block and focus it.
    pub fn insert_horizontal_rule(&mut self) {
        self.insert_block_after_current("---", 3, false);
    }

    /// Paragraph → YAML Front Matter: prepend front matter (or open
    /// the existing one for editing) with the cursor on the title
    /// value. Front matter only exists at the document start, so
    /// this never inserts after the current block.
    pub fn insert_yaml_front_matter(&mut self) {
        self.flush_pending_edits();
        let has_yaml = self
            .parsed
            .blocks
            .first()
            .is_some_and(|b| matches!(b.kind, openmd_markdown::BlockKind::Yaml));
        if !has_yaml {
            if self.text.trim().is_empty() {
                self.commit_whole("---\ntitle: \n---\n");
            } else {
                self.commit_range(0..0, "---\ntitle: \n---\n\n");
            }
        }
        // Cursor after "title: " when present, else start of line 2.
        let cursor = self
            .parsed
            .blocks
            .first()
            .map(|b| {
                b.source
                    .find("title:")
                    .map(|at| {
                        let mut end = at + "title:".len();
                        if b.source[end..].starts_with(' ') {
                            end += 1;
                        }
                        end
                    })
                    .unwrap_or(4)
            })
            .unwrap_or(11);
        if self.on_source_view() {
            let chars = self.text[..cursor.min(self.text.len())].chars().count();
            self.source_cursor = Some(chars);
            self.pending_source_sel = Some((chars, chars));
        } else if !self.parsed.blocks.is_empty() {
            self.enter_block_editing(0, cursor);
        }
    }

    fn insert_at_edit_cursor(&mut self, snippet: &str) {
        // Replace the selection (paste-over-selection), or insert at
        // the cursor when there is none.
        let range = self
            .edit_cursor
            .clone()
            .unwrap_or_else(|| self.edit_buf.len()..self.edit_buf.len());
        let start = floor_char_boundary(&self.edit_buf, range.start.min(self.edit_buf.len()));
        let end = floor_char_boundary(&self.edit_buf, range.end.min(self.edit_buf.len()));
        let (start, end) = (start.min(end), start.max(end));
        self.edit_buf.replace_range(start..end, snippet);
        let after = start + snippet.len();
        self.edit_cursor = Some(after..after);
        self.pending_edit_cursor = Some(egui::text::CCursorRange::one(
            egui::text::CCursor::new(self.edit_buf[..after].chars().count()),
        ));
    }

    /// Toggle the `[ ]`/`[x]` marker inside the item at `range`
    /// (works for nested items too, whose index alone is ambiguous).
    /// Any in-progress edit is committed first — with the range
    /// shifted by the edit's length delta when it sits above the
    /// item — so toggling never discards typing. The toggle itself
    /// goes through `commit_range`: text, dirty flag and undo stack
    /// all update, and the next save writes it to disk.
    pub fn toggle_task_range(&mut self, range: Range<usize>) {
        let mut range = range;
        if self.editing.is_some() {
            let old_range = self.editing_range.clone();
            let delta = self.edit_buf.len() as i64
                - (old_range.end - old_range.start) as i64;
            self.flush_pending_edits();
            if old_range.end <= range.start {
                range = ((range.start as i64 + delta).max(0) as usize)
                    ..((range.end as i64 + delta).max(0) as usize);
            }
        } else {
            self.flush_pending_edits();
        }
        let src = self.text.get(range.clone()).unwrap_or("").to_string();
        // Anchor to the task marker at the start of the item's
        // first line: optional indent, a -, * or + bullet, then
        // the first [ ]/[x]. Searching the whole item for "[ ]"
        // first (the old code) toggled a bracket in the item text
        // of an already-checked item ("- [x] done see [ ] x").
        if let Some((pos, checked)) = task_marker_offset(&src) {
            let abs = range.start + pos;
            self.commit_range(abs..abs + 3, if checked { "[ ]" } else { "[x]" });
        }
    }

    /// Re-locate a block after `flush_pending_edits` re-parsed
    /// the document: the flush can split/merge blocks above (or
    /// inside) the target, so the pre-flush index may now point
    /// at a different block. Anchor on the block's exact source
    /// (nearest to its old start when duplicated); when the
    /// flushed edit rewrote the target itself, fall back to the
    /// block overlapping its old range, then to the old index.
    fn relocate_block(
        &self,
        old_idx: usize,
        old_start: usize,
        old_end: usize,
        old_source: &str,
    ) -> Option<usize> {
        if let Some((idx, _)) = self
            .parsed
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| b.source == old_source)
            .min_by_key(|(_, b)| b.source_start.abs_diff(old_start))
        {
            return Some(idx);
        }
        if let Some(idx) = self.parsed.blocks.iter().position(|b| {
            b.source_start < old_end && old_start < b.source_end
        }) {
            return Some(idx);
        }
        (old_idx < self.parsed.blocks.len()).then_some(old_idx)
    }

    pub fn table_edit(&mut self, block_idx: usize, f: impl FnOnce(&str) -> String) {
        // Capture the target's identity before flushing: the
        // flush may re-parse into a different block layout.
        let Some(old) = self.parsed.blocks.get(block_idx).cloned() else {
            return;
        };
        self.flush_pending_edits();
        let Some(idx) =
            self.relocate_block(block_idx, old.source_start, old.source_end, &old.source)
        else {
            return;
        };
        let block = self.parsed.blocks[idx].clone();
        if !matches!(block.kind, openmd_markdown::BlockKind::Table) {
            return;
        }
        let new_source = f(&block.source);
        if new_source != block.source {
            self.commit_range(block.source_start..block.source_end, &new_source);
        }
    }

    /// Change a fenced code block's language (floating label
    /// input): rewrites the fence info string in place.
    /// Set the language of a code block identified by its source
    /// range — works for code nested in lists/quotes, where the
    /// top-level block index points at the container and
    /// [`Self::set_code_language`] rewrote nothing.
    pub fn set_code_language_at(&mut self, start: usize, end: usize, lang: &str) {
        self.flush_pending_edits();
        if let Some((range, new_line)) =
            crate::util::rewrite_fence_lang_at(&self.text, start, end, lang)
        {
            if self.text[range.clone()] != new_line {
                self.commit_range(range, &new_line);
            }
        }
    }

    /// Column-width key for one table *instance*: two tables with
    /// identical source must not share dragged widths (dragging
    /// one used to resize the other). Capture/restore re-keys by
    /// ordinal across edits, so the start offset may move.
    pub fn table_width_key(block: &openmd_markdown::Block) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut h = DefaultHasher::new();
        block.source.hash(&mut h);
        block.source_start.hash(&mut h);
        h.finish()
    }

    /// Hash key for folded code blocks.
    pub fn table_key(source: &str) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut h = DefaultHasher::new();
        source.hash(&mut h);
        h.finish()
    }

    /// Resize one column of a table (drag on the column border).
    /// The renderer now compensates the neighbouring column
    /// itself (full-width tables); kept for API compatibility.
    #[allow(dead_code)]
    pub fn table_resize_col(&mut self, key: u64, col: usize, dx: f32) {
        if let Some(widths) = self.table_col_widths.get_mut(&key) {
            if let Some(w) = widths.get_mut(col) {
                *w = (*w + dx).clamp(40.0, 600.0);
            }
        }
    }

    /// Body row index of the edit cursor within the table being edited
    /// (0 = first body row). `None` when no table is being edited, or
    /// the cursor is on the header / separator line and `header_ok` is
    /// false. With `header_ok` the header/separator count as body row 0
    /// (for insert-below).
    fn table_editing_body_row(&self, header_ok: bool) -> Option<usize> {
        let idx = self.editing?;
        if !matches!(
            self.parsed.blocks.get(idx)?.kind,
            openmd_markdown::BlockKind::Table
        ) {
            return None;
        }
        let cursor = self
            .edit_cursor
            .clone()
            .map(|r| r.start)
            .unwrap_or(self.edit_buf.len())
            .min(self.edit_buf.len());
        let before = &self.edit_buf[..cursor];
        // 1-based line number of the cursor: newlines before it + 1.
        let line_no = before.matches('\n').count() + 1;
        if line_no <= 2 {
            // Header (1) or separator (2).
            if header_ok {
                Some(0)
            } else {
                None
            }
        } else {
            Some(line_no - 3)
        }
    }

    /// Byte offset of the start of the 0-based line `line` in `text`.
    fn line_start_byte(text: &str, line: usize) -> usize {
        let mut offset = 0;
        for (i, l) in text.split('\n').enumerate() {
            if i == line {
                return offset;
            }
            offset += l.len() + 1;
        }
        text.len()
    }

    /// Click on a missing cell of a ragged table row: pad the row
    /// with empty cells (one undoable commit), then open the
    /// editor with the cursor inside the first padded cell.
    /// Previously the click fell back to whole-block editing and
    /// typing appended after the last row, corrupting the table.
    pub fn table_pad_and_edit(&mut self, idx: usize, row: usize, col: usize, ncols: usize) {
        let Some(block) = self.parsed.blocks.get(idx).cloned() else {
            return;
        };
        if !matches!(block.kind, openmd_markdown::BlockKind::Table) {
            return;
        }
        // Flush first, then compute (B8, v17 fix2; same order
        // as set_code_language_at): padding was computed from
        // the pre-flush source, so an uncommitted edit in
        // another block (or this table) made the padded source
        // stale and the commit overwrote the flushed edit.
        self.flush_pending_edits();
        let Some(idx) = self.relocate_block(
            idx,
            block.source_start,
            block.source_end,
            &block.source,
        ) else {
            return;
        };
        let block = self.parsed.blocks[idx].clone();
        if !matches!(block.kind, openmd_markdown::BlockKind::Table) {
            return;
        }
        let Some((new_src, offset)) =
            crate::util::table_pad_ragged_row(&block.source, row, ncols)
        else {
            self.start_editing(idx);
            return;
        };
        self.commit_range(block.source_start..block.source_end, &new_src);
        // Re-find the table (same ordinal position: commit does
        // not move other blocks) and edit it at the padded cell.
        let Some(idx) = self
            .parsed
            .blocks
            .iter()
            .position(|b| b.source_start == block.source_start)
        else {
            return;
        };
        self.start_editing(idx);
        if self.editing.is_some() {
            let byte = offset.min(self.edit_buf.len());
            self.edit_cursor = Some(byte..byte);
            self.pending_edit_cursor = Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(self.edit_buf[..byte].chars().count()),
            ));
            let _ = col;
        }
    }

    /// Column index of the edit cursor within the table being
    /// edited, from the unescaped pipes before it on its line.
    fn table_editing_col(&self) -> Option<usize> {
        let idx = self.editing?;
        if !matches!(
            self.parsed.blocks.get(idx)?.kind,
            openmd_markdown::BlockKind::Table
        ) {
            return None;
        }
        let cursor = self
            .edit_cursor
            .clone()
            .map(|r| r.start)
            .unwrap_or(self.edit_buf.len())
            .min(self.edit_buf.len());
        let line_start = self.edit_buf[..cursor].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let before = &self.edit_buf[line_start..cursor];
        let pipes = before
            .bytes()
            .enumerate()
            .filter(|(i, b)| {
                *b == b'|'
                    && before[..*i].bytes().rev().take_while(|c| *c == b'\\').count() % 2 == 0
            })
            .count();
        // Leading pipe: cursor in first cell has 1 pipe before it.
        Some(pipes.saturating_sub(1))
    }

    /// Ctrl+Alt+Enter while editing a table: insert a column
    /// right of the cursor column.
    pub fn table_insert_col_editing(&mut self) {
        let Some(col) = self.table_editing_col() else {
            return;
        };
        let new_buf = crate::util::table_insert_col_at(&self.edit_buf, col + 1);
        if new_buf != self.edit_buf {
            self.edit_buf = new_buf;
        }
    }

    /// Ctrl+Alt+Backspace while editing a table: delete the
    /// cursor column.
    pub fn table_delete_col_editing(&mut self) {
        let Some(col) = self.table_editing_col() else {
            return;
        };
        let new_buf = crate::util::table_delete_col_at(&self.edit_buf, col);
        if new_buf == self.edit_buf {
            self.status_msg = self.t("msg.table_no_row");
            return;
        }
        self.edit_buf = new_buf;
    }

    /// Ctrl+Enter while editing a table: insert an empty row below the
    /// row the cursor is on (below the header when the cursor is on the
    /// header/separator). The cursor moves to the new row.
    pub fn table_insert_row_editing(&mut self) {
        let Some(body_row) = self.table_editing_body_row(true) else {
            return;
        };
        let new_buf = crate::util::table_insert_row_at(&self.edit_buf, body_row + 1);
        if new_buf == self.edit_buf {
            return;
        }
        self.edit_buf = new_buf;
        // New row is at 1-based line body_row + 4 (header + separator
        // + body_row + 1).
        let line = body_row + 3;
        let byte = Self::line_start_byte(&self.edit_buf, line);
        self.pending_edit_cursor = Some(egui::text::CCursorRange::one(
            egui::text::CCursor::new(self.edit_buf[..byte].chars().count()),
        ));
    }

    /// Ctrl+Shift+Backspace while editing a table: delete the row the
    /// cursor is on. The header/separator cannot be deleted.
    pub fn table_delete_row_editing(&mut self) {
        let Some(body_row) = self.table_editing_body_row(false) else {
            self.status_msg = self.t("msg.table_no_row");
            return;
        };
        let new_buf = crate::util::table_delete_row_at(&self.edit_buf, body_row);
        if new_buf == self.edit_buf {
            self.status_msg = self.t("msg.table_no_row");
            return;
        }
        self.edit_buf = new_buf;
        // Cursor to the start of the row that took the deleted row's
        // place (or the previous row when it was the last one).
        let nbody = self.edit_buf.lines().count().saturating_sub(2);
        let line = (body_row + 2).min(nbody + 1);
        let byte = Self::line_start_byte(&self.edit_buf, line);
        self.pending_edit_cursor = Some(egui::text::CCursorRange::one(
            egui::text::CCursor::new(self.edit_buf[..byte].chars().count()),
        ));
    }

    /// Rewrite the `{width=N}` attribute of one exact image in block
    /// `block_idx` (insert it when missing). `source_start` is the
    /// image span's document offset, so a second same-URL image is
    /// rewritten, not the first; titles (`](url "t")`) and an
    /// existing `{width height}` (height preserved) work. Returns
    /// false when the image cannot be found in the source — the
    /// caller must drop the live-width override instead of showing
    /// a fake success.
    pub fn set_image_width(
        &mut self,
        block_idx: usize,
        url: &str,
        source_start: usize,
        width: u32,
    ) -> bool {
        fn collect(block: &openmd_markdown::Block, url: &str, out: &mut Vec<usize>) {
            for span in &block.spans {
                if span.image.as_ref().is_some_and(|i| i.url == url) {
                    out.push(span.source_start);
                }
            }
            for item in &block.items {
                for span in &item.spans {
                    if span.image.as_ref().is_some_and(|i| i.url == url) {
                        out.push(span.source_start);
                    }
                }
                for child in &item.children {
                    collect(child, url, out);
                }
            }
            for row in &block.rows {
                for cell in row {
                    for span in cell {
                        if span.image.as_ref().is_some_and(|i| i.url == url) {
                            out.push(span.source_start);
                        }
                    }
                }
            }
            for child in &block.children {
                collect(child, url, out);
            }
        }
        let Some(old) = self.parsed.blocks.get(block_idx).cloned() else {
            return false;
        };
        // The exact image's occurrence among same-URL images in
        // its block, captured before the flush can shift offsets.
        let mut old_starts = Vec::new();
        collect(&old, url, &mut old_starts);
        old_starts.sort_unstable();
        let Some(old_occurrence) = old_starts.iter().position(|&st| st == source_start) else {
            return false;
        };
        self.flush_pending_edits();
        let Some(idx) =
            self.relocate_block(block_idx, old.source_start, old.source_end, &old.source)
        else {
            return false;
        };
        let block = self.parsed.blocks[idx].clone();
        let mut starts = Vec::new();
        collect(&block, url, &mut starts);
        starts.sort_unstable();
        // Exact target only: the same span offset, or the same
        // occurrence inside a byte-identical relocated block.
        // Anything else is an honest failure, never a rewrite of
        // a different (e.g. first) image.
        let (occurrence, target_start) =
            if let Some(pos) = starts.iter().position(|&st| st == source_start) {
                (pos, source_start)
            } else if block.source == old.source && old_occurrence < starts.len() {
                (old_occurrence, starts[old_occurrence])
            } else {
                return false;
            };
        let _ = target_start;
        // Span offsets point inside the image syntax (alt/dest),
        // not necessarily at `![`, so address the image by its
        // validated occurrence in this exact block instead.
        let Some(new_source) =
            rewrite_image_width_in_source(&block.source, url, None, occurrence, width)
        else {
            return false;
        };
        if new_source != block.source {
            self.commit_range(block.source_start..block.source_end, &new_source);
        }
        true
    }

    // -- undo / redo ---------------------------------------------------------

    pub fn undo(&mut self) {
        // Commit in-progress typing first: undo then steps back over
        // exactly that typing instead of discarding it unrecorded.
        self.flush_pending_edits();
        if let Some(prev) = self.undo_stack.pop() {
            self.redo_stack.push(self.text.clone());
            trim_snapshot_stack(&mut self.redo_stack);
            self.text = prev;
            self.bump_text_version();
            self.sync_doc_replace_text(&self.text.clone());
            self.doc_sel = None;
            self.preview_select_all = false;
            self.editing = None;
            self.editing_placeholder = false;
            self.edit_buf.clear();
            self.sync_source_buf_to_text();
            self.refresh_modified();
            self.reparse();
            // Undoing back to the saved text deletes the recovery
            // draft (write_draft's clean branch); undoing to a
            // different dirty text refreshes it immediately.
            self.write_draft();
        }
    }

    pub fn redo(&mut self) {
        // Flush first so redo never overwrites uncommitted typing
        // (the flush clears the redo stack, as any new edit does;
        // the typing itself is preserved in the document).
        self.flush_pending_edits();
        if let Some(next) = self.redo_stack.pop() {
            self.undo_stack.push(self.text.clone());
            trim_snapshot_stack(&mut self.undo_stack);
            self.text = next;
            self.bump_text_version();
            self.sync_doc_replace_text(&self.text.clone());
            self.doc_sel = None;
            self.preview_select_all = false;
            self.editing = None;
            self.editing_placeholder = false;
            self.edit_buf.clear();
            self.sync_source_buf_to_text();
            self.refresh_modified();
            self.reparse();
            self.write_draft();
        }
    }

    // -- files ---------------------------------------------------------------

    pub fn draft_path_for(path: &PathBuf) -> PathBuf {
        let mut s = path.as_os_str().to_string_lossy().to_string();
        s.push_str(".openmd-draft");
        PathBuf::from(s)
    }

    /// This window/session's own draft file for a titled document.
    /// Per-session (pid + draft id) so two windows — or two app
    /// processes — editing the same file never overwrite or delete
    /// each other's recovery draft. `draft_path_for` remains the
    /// legacy (pre-fix) name, still recognised on recovery.
    pub fn own_draft_path_for(&self, path: &std::path::Path) -> PathBuf {
        let mut s = path.as_os_str().to_string_lossy().to_string();
        s.push_str(&format!(
            ".openmd-draft-{}-{}",
            std::process::id(),
            self.untitled_draft_id
        ));
        PathBuf::from(s)
    }

    /// Owner pid encoded in a per-session draft file name
    /// (`…openmd-draft-<pid>-<id>` / `untitled-draft-<pid>-<id>.md`),
    /// if present.
    fn draft_owner_pid(file_name: &str) -> Option<u32> {
        let stem = file_name.strip_suffix(".md").unwrap_or(file_name);
        let tail = stem
            .rsplit("openmd-draft-")
            .next()
            .filter(|t| *t != stem)
            .or_else(|| stem.strip_prefix("untitled-draft-"))?;
        let (pid, _id) = tail.split_once('-')?;
        pid.parse().ok()
    }

    /// Is `pid` a live process that could still be writing its
    /// draft? Our own pid always counts (sibling windows); other
    /// pids are checked via /proc on Linux. Elsewhere unknown
    /// pids are treated as crashed (draft offered).
    fn draft_owner_alive(pid: u32) -> bool {
        if pid == std::process::id() {
            return true;
        }
        #[cfg(target_os = "linux")]
        {
            std::path::Path::new(&format!("/proc/{pid}")).exists()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Newest recoverable draft for `path`: the legacy name or any
    /// per-session sibling whose owner is not a live process
    /// (a live sibling window's draft is theirs, not a recovery
    /// prompt for this window — discarding it here would delete
    /// their crash protection).
    pub fn find_draft_for(path: &std::path::Path) -> Option<PathBuf> {
        let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
        let legacy = Self::draft_path_for(&path.to_path_buf());
        if legacy.is_file() {
            let mtime = std::fs::metadata(&legacy)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            candidates.push((mtime, legacy));
        }
        let prefix = format!(
            "{}.openmd-draft-",
            path.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        );
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            if let Ok(entries) = std::fs::read_dir(parent) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if !name.starts_with(&prefix) {
                        continue;
                    }
                    if let Some(pid) = Self::draft_owner_pid(&name) {
                        if Self::draft_owner_alive(pid) {
                            continue;
                        }
                    }
                    let mtime = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(std::time::UNIX_EPOCH);
                    candidates.push((mtime, entry.path()));
                }
            }
        }
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        candidates.into_iter().next().map(|(_, p)| p)
    }

    /// Gate for document-replacing actions (open / new / close):
    /// commit in-progress typing, keep a recovery draft, and — when
    /// confirm_on_exit is on and the document is dirty — hold the
    /// action behind the Save/Discard/Cancel dialog instead of
    /// silently discarding the document (Ctrl+N/W/O must not bypass
    /// the confirmation that closing the window honours). Returns
    /// true when the action may proceed now.
    fn guard_doc_replace(&mut self, action: PendingDocAction) -> bool {
        // Modal: while a confirmation is already pending (or the
        // exit confirmation is open), a new document-replacing
        // action must not overwrite the pending one — the user
        // answers the first dialog first.
        if self.pending_doc_action.is_some()
            || self.exit_confirm_open
            || self.external_conflict.is_some()
            || self.encoding_save_confirm_open
        {
            return false;
        }
        self.flush_pending_edits();
        // Refresh external state first (v19 fix2 I1): the idle
        // heartbeat can be 15 s away on a clean unfocused window,
        // so a file deleted (or changed) since the last check
        // must be seen now, not after this action discards the
        // only copy. A fresh conflict holds the action as
        // pending; the conflict dialog answers first, then
        // reload executes it / keep-mine surfaces the pending
        // confirmation (suppressed while the conflict is open).
        self.check_external_change(true);
        self.write_draft();
        if self.external_conflict.is_some()
            || (self.config.confirm_on_exit && self.modified)
            || self.file_deleted_on_disk
        {
            self.pending_doc_action = Some(action);
            return false;
        }
        true
    }

    /// A confirmation dialog is holding the document: editing,
    /// shortcuts and document actions are suspended until the
    /// user answers it.
    pub fn confirm_modal_open(&self) -> bool {
        self.pending_doc_action.is_some()
            || self.exit_confirm_open
            || self.external_conflict.is_some()
            || self.pending_link_open.is_some()
            || self.encoding_save_confirm_open
            // B5 (v17 fix2): the Save As encoding choice holds
            // the document too — editing/shortcuts/drops behind
            // it could change the text being saved.
            || self.save_as_encoding_prompt.is_some()
    }

    /// After a save that was detoured through a dialog (Save As
    /// encoding choice), resume the held document action / exit
    /// confirmation (B5). Returns true when something resumed.
    pub fn resume_after_save(&mut self) -> bool {
        if self.pending_doc_action.is_some() {
            self.execute_pending_doc_action();
            true
        } else if self.exit_confirm_open {
            self.exit_confirm_open = false;
            self.exit_confirmed = true;
            self.close_requested = true;
            true
        } else {
            false
        }
    }

    /// Any modal dialog/window is holding the keyboard. Broader
    /// than `confirm_modal_open`: rename/delete/new-file/draft/
    /// table-picker/save-as-encoding dialogs autofocus a field or
    /// button, which made `other_text_field_focused` false and let
    /// document-selection typing replace the selection behind the
    /// dialog (v17 review B3). Selection keyboard/pointer handling
    /// must stand down for every one of these.
    pub fn any_modal_dialog_open(&self) -> bool {
        self.confirm_modal_open()
            || self.rename_target.is_some()
            || self.delete_target.is_some()
            || self.new_file_open
            || self.draft_prompt.is_some()
            || self.untitled_draft_prompt.is_some()
            || self.table_picker_open
            || self.save_as_encoding_prompt.is_some()
            || self.pandoc_notice.is_some()
            || self.about_open
            || self.md_reference_open
            || self.word_count_open
            || self.settings_open
            || self.qo_open
    }

    /// Remember the outgoing titled document for Ctrl+Shift+T
    /// (reopen closed file), unless it is the file being opened or
    /// this load is itself a reopen.
    fn push_closed_current(&mut self, incoming: Option<&std::path::Path>) {
        if self.suppress_closed_push {
            return;
        }
        if let Some(path) = self.path.clone() {
            if incoming == Some(path.as_path()) {
                return;
            }
            self.closed_files.retain(|p| p != &path);
            self.closed_files.push(path);
            if self.closed_files.len() > 20 {
                self.closed_files.remove(0);
            }
        }
    }

    /// Record `path` in the persisted recent-files list.
    fn note_recent(&mut self, path: &std::path::Path) {
        crate::config::push_recent(&mut self.config.recent_files, &path.display().to_string());
    }

    /// Drop recent entries whose file disappeared (menu display and
    /// reopen both call this); persists when something changed.
    pub fn prune_recent_files(&mut self) {
        if crate::config::prune_recent(&mut self.config.recent_files) {
            self.persist_config();
        }
    }

    pub fn clear_recent_files(&mut self) {
        self.config.recent_files.clear();
        self.persist_config();
    }

    /// Ctrl+Shift+T: reopen the most recently closed file that
    /// still exists and is not already open.
    pub fn reopen_closed_file(&mut self) {
        while let Some(path) = self.closed_files.last().cloned() {
            if self.path.as_ref() == Some(&path) || !path.is_file() {
                self.closed_files.pop();
                self.prune_recent_files();
                continue;
            }
            self.suppress_closed_push = true;
            self.load_file(path.clone());
            self.suppress_closed_push = false;
            // Only consume the entry when the load actually went
            // ahead (or is held by the unsaved-changes dialog); a
            // cancelled confirmation keeps it reopenable.
            let proceeded = self.path.as_ref() == Some(&path)
                || matches!(
                    &self.pending_doc_action,
                    Some(PendingDocAction::Load(p)) if p == &path
                );
            if proceeded {
                self.closed_files.pop();
            }
            return;
        }
        self.status_msg = self.t("msg.no_closed_file");
    }

    /// Run a held-back document action after the user chose Save
    /// (already saved by the dialog) or Discard.
    pub fn execute_pending_doc_action(&mut self) {
        match self.pending_doc_action.take() {
            Some(PendingDocAction::New) => self.new_document_inner(),
            Some(PendingDocAction::Close) => self.close_document_inner(),
            Some(PendingDocAction::Load(path)) => self.load_file_inner(path),
            Some(PendingDocAction::ImportPandoc {
                source,
                md,
                warnings,
            }) => self.finish_pandoc_import(&source, &md, &warnings),
            None => {}
        }
    }

    pub fn load_file(&mut self, path: PathBuf) {
        if self.guard_doc_replace(PendingDocAction::Load(path.clone())) {
            self.load_file_inner(path);
        }
    }

    fn load_file_inner(&mut self, path: PathBuf) {
        if self.text.len() > 1024 * 1024 {
            // Leaving a large document: return its arenas to the OS
            // over the next frames instead of holding the high-water
            // mark for the rest of the session (v17-c stability).
            self.malloc_trim_countdown = Some(5);
        }
        // Flush + draft the outgoing document even on the direct
        // path (dialog Discard already decided, but the draft is
        // still the crash-recovery copy).
        self.flush_pending_edits();
        self.write_draft();
        // Large-file rules (v18, aligned with the reference
        // editor): over 4 GiB is refused with an error, over
        // 16 MiB opens in the background with a loading state.
        // No warning dialog either way.
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.is_file() && meta.len() > crate::bigfile::OPEN_LIMIT_BYTES {
                // The refused open still supersedes a background
                // load: it must not install afterwards over the
                // document the user is looking at.
                self.cancel_pending_load();
                self.status_msg = self.tf(
                    "msg.file_too_large",
                    &[
                        &path.display().to_string(),
                        &crate::bigfile::size_text(meta.len()),
                        &crate::bigfile::size_text(crate::bigfile::OPEN_LIMIT_BYTES),
                    ],
                );
                return;
            }
            if let Some(size) = crate::bigfile::large_file_size(&path) {
                self.start_pending_load(path, size);
                return;
            }
        }
        // A synchronous open supersedes any background load.
        self.cancel_pending_load();
        match std::fs::read(&path) {
            Ok(bytes) => {
                // Binary files are refused with a clear message
                // (v19) instead of mojibake that a save would
                // then write back over the original. The check
                // lives in the shared checked decoder so the
                // large-file paths refuse them too (B-4).
                let stamp = DiskStamp::of_bytes(&path, &bytes);
                let Some((content, encoding, enc_warning)) =
                    crate::util::decode_document_owned_checked(bytes)
                else {
                    self.status_msg = self.tf(
                        "msg.binary_file",
                        &[&path.display().to_string()],
                    );
                    return;
                };
                // Decode UTF-8 / UTF-8 BOM / UTF-16 / GBK instead of
                // failing (or showing an empty document) on anything
                // that is not plain UTF-8. Owned variant: plain
                // UTF-8 reuses the read buffer, no second copy.
                self.push_closed_current(Some(&path));
                self.doc_identity = self.doc_identity.wrapping_add(1);
                self.doc_encoding = encoding;
                self.doc_encoding_suspect = enc_warning.map(|w| w.suspected);
                self.encoding_save_confirm_open = false;
                self.path = Some(path.clone());
                self.folder = path.parent().map(|p| p.to_path_buf());
                self.config.last_file = Some(path.display().to_string());
                self.note_recent(&path);
                let config_persisted = self.persist_config();
                self.disk_stamp = Some(stamp);
                self.external_conflict = None;
                self.external_dismissed = None;
                self.file_deleted_on_disk = false;
                self.preview_select_all = false;
                self.doc_sel = None;
                self.sel_drag = None;
                self.sel_suppress_click = false;
                self.source_sel = None;
                self.text = content;
                self.bump_text_version();
                self.doc = Document::new(&self.text);
                self.undo_stack.clear();
                self.redo_stack.clear();
                self.editing = None;
                self.editing_placeholder = false;
                self.edit_buf.clear();
                self.focus_block = None;
                self.sync_source_buf_to_text();
                self.source_dirty_since = None;
                self.pending_pasted_images.clear();
                self.images.clear();
                self.hl_cache.clear();
                // Per-document table caches must not accumulate across
                // documents in a long session (v17-c stability).
                self.table_col_widths.clear();
                self.table_layouts.clear();
                self.saved_text = self.text.clone();
                self.modified = false;
                self.last_draft_write = String::new();
                crate::startup_prof::mark("load_file_read_done");
                self.reparse();
                crate::startup_prof::mark("load_file_reparse_done");
                // Warm the word/char stats cache now: the status
                // bar asks for it on the first frame, and counting
                // a multi-MB document there (strip + count over
                // the full text) used to sit between the menu and
                // the document on the cold-start path. At startup
                // this runs on the prep thread, overlapped with
                // GL creation; in-app opens already block on
                // read+parse, so the total is unchanged.
                let _ = self.stats();
                crate::startup_prof::mark("load_file_stats_done");
                self.placeholder_focus_requested = self.is_empty_document();
                self.status_msg = self.tf("msg.opened", &[&path.display().to_string()]);
                if let Some(suspected) = self.doc_encoding_suspect {
                    // Never present a probable mis-decode as a plain
                    // "(GBK)" success: say what it likely is and that
                    // in-place save is gated.
                    self.status_msg = format!(
                        "{} — {}",
                        self.status_msg,
                        self.tf("msg.encoding_suspect", &[suspected])
                    );
                } else if encoding != crate::util::DocEncoding::default() {
                    // Say which legacy encoding was detected (and will
                    // be preserved on save) instead of hiding it.
                    self.status_msg =
                        format!("{} ({})", self.status_msg, encoding.label());
                }
                if !config_persisted {
                    // The config-save failure was written to
                    // status_msg by persist_config, then the
                    // "Opened …" message above replaced it; keep
                    // both visible.
                    if let Some(err) = self.config_save_error.clone() {
                        self.status_msg = format!(
                            "{} — {}",
                            self.status_msg,
                            self.tf("msg.config_save_failed", &[&err])
                        );
                    }
                }
                // Defer the folder scan until the sidebar opens.
                self.tree_stale = true;
                // Draft recovery: a draft at least as new as the
                // file with different content means an unsaved
                // session (kill -9 with autosave off). Strictly-
                // newer missed same-second writes on coarse
                // timestamp filesystems.
                if let Some(draft) = Self::find_draft_for(&path) {
                    let newer = match (std::fs::metadata(&draft), std::fs::metadata(&path)) {
                        (Ok(d), Ok(f)) => d
                            .modified()
                            .and_then(|dm| f.modified().map(|fm| dm >= fm))
                            .unwrap_or(false),
                        _ => false,
                    };
                    if newer {
                        if let Ok(draft_bytes) = std::fs::read(&draft) {
                            let (draft_text, _) =
                                crate::util::decode_document(&draft_bytes);
                            if draft_text != self.text {
                                self.draft_prompt = Some((draft, draft_text));
                            }
                        }
                    }
                }
            }
            Err(e) => {
                self.status_msg = self.tf("msg.open_failed", &[&path.display().to_string(), &e.to_string()]);
            }
        }
    }

    /// Start a background load of a large file (v18). The
    /// current document stays untouched until the load succeeds
    /// (a failed/cancelled load loses nothing); the central area
    /// shows progress meanwhile. Supersedes any previous load.
    fn start_pending_load(&mut self, path: PathBuf, size: u64) {
        self.cancel_pending_load();
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        self.status_msg = self.tf(
            "msg.loading_file",
            &[
                &path.display().to_string(),
                &crate::bigfile::size_text(size),
            ],
        );
        self.pending_load = Some(PendingLoad {
            generation,
            path,
            size,
            progress: crate::bigfile::LoadProgress::new(size),
            rx: None,
        });
    }

    /// Spawn-failure fallback: read inline rather than
    /// refusing the file (resource exhaustion only).
    fn load_large_inline(&mut self, path: PathBuf) {
        // The inline fallback enforces the same open limit as
        // the background path: metadata first (no read at all
        // for a refused file), then the bytes actually read (a
        // file that grew past the limit in between).
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.is_file() && meta.len() > crate::bigfile::OPEN_LIMIT_BYTES {
                self.status_msg = self.tf(
                    "msg.file_too_large",
                    &[
                        &path.display().to_string(),
                        &crate::bigfile::size_text(meta.len()),
                        &crate::bigfile::size_text(crate::bigfile::OPEN_LIMIT_BYTES),
                    ],
                );
                return;
            }
        }
        match std::fs::read(&path) {
            Ok(bytes) if bytes.len() as u64 > crate::bigfile::OPEN_LIMIT_BYTES => {
                self.status_msg = self.tf(
                    "msg.file_too_large",
                    &[
                        &path.display().to_string(),
                        &crate::bigfile::size_text(bytes.len() as u64),
                        &crate::bigfile::size_text(crate::bigfile::OPEN_LIMIT_BYTES),
                    ],
                );
            }
            Ok(bytes) => {
                let stamp = DiskStamp::of_bytes(&path, &bytes);
                let Some((content, encoding, warning)) =
                    crate::util::decode_document_owned_checked(bytes)
                else {
                    self.status_msg = self.tf(
                        "msg.binary_file",
                        &[&path.display().to_string()],
                    );
                    return;
                };
                let parsed = openmd_markdown::parse(&content, &self.ext);
                self.install_loaded(
                    path,
                    crate::bigfile::LoadedDocument {
                        text: content,
                        encoding,
                        suspect: warning.map(|w| w.suspected),
                        parsed,
                        stamp_mtime: stamp.mtime,
                        stamp_len: stamp.len,
                        stamp_hash: stamp.hash,
                    },
                );
            }
            Err(e) => {
                self.status_msg = self.tf(
                    "msg.open_failed",
                    &[&path.display().to_string(), &e.to_string()],
                );
            }
        }
    }

    /// Cancel any background load: the worker stops at its next
    /// checkpoint and its result can never install (generation
    /// bump), whatever it was doing.
    pub fn cancel_pending_load(&mut self) {
        if let Some(pending) = self.pending_load.take() {
            pending.progress.cancel();
            self.load_generation = self.load_generation.wrapping_add(1);
        }
    }

    /// Poll the background load (called every frame). Installs
    /// the document on success, reports failure, and keeps
    /// frames coming while loading so progress animates.
    pub fn poll_pending_load(&mut self, ctx: &Context) {
        if self.pending_load.is_none() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(100));
        // Spawn the worker here, on the UI thread, so it does
        // not inherit the startup prep thread's nice level
        // (see PendingLoad::rx).
        if self.pending_load.as_ref().is_some_and(|p| p.rx.is_none()) {
            let pending = self.pending_load.as_ref().unwrap();
            let spawned = crate::bigfile::spawn_load(
                pending.generation,
                pending.path.clone(),
                self.ext,
                pending.progress.clone(),
            );
            match spawned {
                Some(rx) => {
                    self.pending_load.as_mut().unwrap().rx = Some(rx);
                }
                None => {
                    let pending = self.pending_load.take().unwrap();
                    self.load_large_inline(pending.path);
                    return;
                }
            }
        }
        let pending = self.pending_load.as_ref().unwrap();
        let (generation, outcome) = match pending.rx.as_ref().unwrap().try_recv() {
            Ok(pair) => pair,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // Worker died without sending (panic): report
                // the failure and clear the loading state
                // instead of spinning on it forever.
                let pending = self.pending_load.take().unwrap();
                self.status_msg = self.tf(
                    "msg.open_failed",
                    &[
                        &pending.path.display().to_string(),
                        &self.t("msg.loader_stopped"),
                    ],
                );
                return;
            }
        };
        let pending = self.pending_load.take().unwrap();
        if pending.generation != generation
            || !crate::bigfile::accept_result(
                self.load_generation,
                generation,
                pending.progress.is_cancelled(),
            )
        {
            return;
        }
        match outcome {
            crate::bigfile::LoadOutcome::Loaded(doc) => {
                self.install_loaded(pending.path, *doc);
            }
            crate::bigfile::LoadOutcome::Failed(e) => {
                self.status_msg = self.tf(
                    "msg.open_failed",
                    &[&pending.path.display().to_string(), &e],
                );
            }
            crate::bigfile::LoadOutcome::Binary => {
                self.status_msg = self.tf(
                    "msg.binary_file",
                    &[&pending.path.display().to_string()],
                );
            }
            crate::bigfile::LoadOutcome::Cancelled => {}
        }
    }

    /// Install a background-loaded document: the same state
    /// transition as the synchronous load success path, minus
    /// the read/decode/parse/stats work (done on the worker).
    fn install_loaded(&mut self, path: PathBuf, doc: crate::bigfile::LoadedDocument) {
        // Backstop for edits made while the load was in flight
        // (the UI gates editing during loading, but no gate is
        // exhaustive): a dirty outgoing document is drafted
        // before it is replaced, never silently overwritten.
        // Reopening it then offers the draft, as after a crash.
        self.flush_pending_edits();
        if self.effective_modified() {
            self.write_draft();
        }
        self.push_closed_current(Some(&path));
        self.doc_identity = self.doc_identity.wrapping_add(1);
        self.doc_encoding = doc.encoding;
        self.doc_encoding_suspect = doc.suspect;
        self.encoding_save_confirm_open = false;
        self.path = Some(path.clone());
        self.folder = path.parent().map(|p| p.to_path_buf());
        self.config.last_file = Some(path.display().to_string());
        self.note_recent(&path);
        let config_persisted = self.persist_config();
        self.disk_stamp = Some(DiskStamp {
            mtime: doc.stamp_mtime,
            len: doc.stamp_len,
            hash: doc.stamp_hash,
            ino: std::fs::metadata(&path).ok().as_ref().and_then(file_inode),
        });
        self.external_conflict = None;
        self.external_dismissed = None;
        self.file_deleted_on_disk = false;
        self.preview_select_all = false;
        self.doc_sel = None;
        self.sel_drag = None;
        self.sel_suppress_click = false;
        self.source_sel = None;
        self.text = doc.text;
        self.bump_text_version();
        self.doc = Document::new(&self.text);
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.editing = None;
        self.editing_placeholder = false;
        self.edit_buf.clear();
        self.focus_block = None;
        self.sync_source_buf_to_text();
        self.source_dirty_since = None;
        self.pending_pasted_images.clear();
        self.images.clear();
        self.hl_cache.clear();
        self.table_col_widths.clear();
        self.table_layouts.clear();
        self.saved_text = self.text.clone();
        self.modified = false;
        self.last_draft_write = String::new();
        // Parsed came from the worker: no reparse on install.
        // Stats count on the status bar's background job.
        self.parsed = doc.parsed;
        self.virt_heights.clear();
        self.virt_prefix.clear();
        self.virt_key = (usize::MAX, 0, 0, 0, false, 0);
        if self.search.open && !self.search.query.is_empty() {
            self.search.refresh(&self.text);
        }
        self.stats_cache = None;
        self.stats_job = None;
        self.placeholder_focus_requested = self.is_empty_document();
        self.status_msg = self.tf("msg.opened", &[&path.display().to_string()]);
        if let Some(suspected) = self.doc_encoding_suspect {
            self.status_msg = format!(
                "{} — {}",
                self.status_msg,
                self.tf("msg.encoding_suspect", &[suspected])
            );
        } else if doc.encoding != crate::util::DocEncoding::default() {
            self.status_msg = format!("{} ({})", self.status_msg, doc.encoding.label());
        }
        if !config_persisted {
            if let Some(err) = self.config_save_error.clone() {
                self.status_msg = format!(
                    "{} — {}",
                    self.status_msg,
                    self.tf("msg.config_save_failed", &[&err])
                );
            }
        }
        self.tree_stale = true;
        // Draft recovery, same rule as the synchronous path.
        // Size pre-check: a same-size draft still needs the
        // content compare, a different-size one is decided by
        // metadata alone without reading tens of MB.
        if let Some(draft) = Self::find_draft_for(&path) {
            let newer = match (std::fs::metadata(&draft), std::fs::metadata(&path)) {
                (Ok(d), Ok(f)) => d
                    .modified()
                    .and_then(|dm| f.modified().map(|fm| dm >= fm))
                    .unwrap_or(false),
                _ => false,
            };
            if newer {
                if let Ok(draft_bytes) = std::fs::read(&draft) {
                    let (draft_text, _) = crate::util::decode_document(&draft_bytes);
                    if draft_text != self.text {
                        self.draft_prompt = Some((draft, draft_text));
                    }
                }
            }
        }
        crate::startup_prof::mark("bigfile_load_installed");
    }

    pub fn load_folder(&mut self, path: PathBuf) {
        if !path.is_dir() {
            return;
        }
        self.folder = Some(path.clone());
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Files;
        self.load_folder_contents(path);
    }

    pub fn load_folder_contents(&mut self, folder: PathBuf) {
        self.tree_entries = crate::sidebar::scan_folder_opts(
            &folder,
            &self.expanded,
            self.config.show_hidden_files,
            &self.tree_filter,
        );
    }

    pub fn new_document(&mut self) {
        if self.guard_doc_replace(PendingDocAction::New) {
            self.new_document_inner();
        }
    }

    fn new_document_inner(&mut self) {
        self.cancel_pending_load();
        self.flush_pending_edits();
        self.write_draft();
        self.push_closed_current(None);
        self.doc_identity = self.doc_identity.wrapping_add(1);
        self.disk_stamp = None;
        self.external_conflict = None;
        self.external_dismissed = None;
        self.file_deleted_on_disk = false;
        self.preview_select_all = false;
        self.doc_sel = None;
        self.sel_drag = None;
        self.source_sel = None;
        self.untitled_draft_id = Self::fresh_draft_id(self.window_uid);
        self.last_draft_write = String::new();
        self.path = None;
        self.doc_encoding = crate::util::DocEncoding::default();
        self.doc_encoding_suspect = None;
        self.encoding_save_confirm_open = false;
        self.text = String::new();
        self.bump_text_version();
        self.doc = Document::new("");
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.editing = None;
        self.editing_placeholder = false;
        self.edit_buf.clear();
        self.focus_block = None;
        self.set_source_buf(String::new());
        self.source_dirty_since = None;
        self.pending_pasted_images.clear();
        self.images.clear();
        self.saved_text = String::new();
        self.modified = false;
        self.reparse();
        // Empty document: focus the placeholder so typing just works.
        self.placeholder_focus_requested = true;
        self.status_msg = self.t("msg.new_document");
    }

    pub fn close_document(&mut self) {
        if self.guard_doc_replace(PendingDocAction::Close) {
            self.close_document_inner();
        }
    }

    fn close_document_inner(&mut self) {
        self.new_document_inner();
        self.status_msg = self.t("msg.document_closed");
    }

    pub fn save(&mut self) -> bool {
        self.save_inner(false, true)
    }

    /// Autosave must never pop the encoding dialog (or write the
    /// mojibake): with a suspected mis-decode it just leaves the
    /// warning in the status bar and keeps the draft.
    fn save_autosave(&mut self) -> bool {
        self.save_inner(false, false)
    }

    fn save_inner(&mut self, force_overwrite: bool, prompt_encoding: bool) -> bool {
        // Commit in-progress typing first (keeping the editor open):
        // "Saved" must mean the edit the user sees is on disk.
        self.flush_pending_edits_preserving();
        let Some(path) = self.path.clone() else {
            return self.save_as();
        };
        // External-change guard: if the file on disk no longer
        // matches what this window last read/wrote (another editor,
        // git pull, a second OpenMD window), saving would silently
        // discard that version — ask first instead.
        if !force_overwrite {
            if let (Some(known), Some(disk)) = (self.disk_stamp, DiskStamp::read(&path)) {
                if !known.same_content(&disk) {
                    self.external_conflict = Some(ExternalConflict {
                        disk,
                        pending_save: true,
                    });
                    self.status_msg =
                        self.tf("msg.external_changed", &[&path.display().to_string()]);
                    return false;
                }
            }
        }
        // Suspected mis-decode: writing now would re-encode the
        // mojibake over the only copy of the original bytes.
        // Block and ask (manual save) instead of destroying it;
        // Save As (a different file, written as UTF-8) and the
        // dialog's explicit UTF-8 overwrite are the ways out.
        if let Some(suspected) = self.doc_encoding_suspect {
            self.status_msg = self.tf("msg.encoding_suspect", &[suspected]);
            if prompt_encoding {
                self.encoding_save_confirm_open = true;
            }
            return false;
        }
        // Pasted-into-unsaved-document images still pointing at the
        // temp staging dir move next to the document first, so the
        // file on disk never references the temp dir.
        self.migrate_pasted_images();
        // Write back in the document's original encoding (GBK stays
        // GBK, UTF-16 stays UTF-16+BOM, a UTF-8 BOM is preserved),
        // atomically: temp file + rename, never a truncating write.
        let bytes = crate::util::encode_document(&self.text, self.doc_encoding);
        match write_atomic(&path, &bytes) {
            Ok(()) => {
                self.saved_text = self.text.clone();
                self.doc.mark_saved();
                self.modified = false;
                self.disk_stamp = Some(DiskStamp::of_bytes(&path, &bytes));
                self.external_dismissed = None;
                self.file_deleted_on_disk = false;
                let _ = std::fs::remove_file(self.untitled_draft_path());
                let _ = std::fs::remove_file(self.own_draft_path_for(&path));
                let _ = std::fs::remove_file(Self::draft_path_for(&path));
                self.last_draft_write = self.text.clone();
                self.status_msg = self.tf("msg.saved", &[&path.display().to_string()]);
                true
            }
            Err(e) => {
                self.status_msg = self.tf("msg.save_failed", &[&e.to_string()]);
                false
            }
        }
    }

    pub fn save_as(&mut self) -> bool {
        self.flush_pending_edits_preserving();
        let default_name = self.save_as_default_name();
        // Dialog is async on Windows/Linux; completion runs
        // `save_as_to` / encoding prompt via `finish_native_dialog`.
        self.run_native_dialog(DialogThen::SaveAs, move || {
            DialogReply::File(
                rfd::FileDialog::new()
                    .set_file_name(default_name)
                    .add_filter("Markdown", &["md", "markdown", "txt"])
                    .save_file(),
            )
        });
        false
    }

    /// Save As to an already-picked path (split from the dialog so
    /// the encoding guard is testable).
    fn save_as_to(&mut self, path: PathBuf) -> bool {
        // Picking the original file itself is NOT the safe exit
        // from a suspected mis-decode: it would overwrite the only
        // copy of the original bytes with UTF-8 mojibake behind
        // nothing but the file dialog's generic replace prompt.
        // Route it back through the encoding confirmation instead,
        // suspect flag intact.
        if let Some(suspected) = self.doc_encoding_suspect {
            if self
                .path
                .as_ref()
                .is_some_and(|cur| same_file_path(cur, &path))
            {
                self.status_msg = self.tf("msg.encoding_suspect", &[suspected]);
                self.encoding_save_confirm_open = true;
                return false;
            }
        }
        // Snapshot for rollback: the suspect flag is only cleared
        // for the duration of the write (save() gates on it), and
        // a failed write must restore it — clearing it up front
        // used to let a later autosave write the mojibake with no
        // prompt at all.
        let prev_path = self.path.clone();
        let prev_folder = self.folder.clone();
        let prev_stamp = self.disk_stamp;
        let prev_conflict = self.external_conflict;
        let prev_encoding = self.doc_encoding;
        let prev_suspect = self.doc_encoding_suspect;
        // Choosing a different existing file in the dialog is an
        // explicit overwrite decision: acknowledge its current stamp
        // so the external-change guard does not second-guess it.
        // Saving-as onto the same path keeps the guard armed.
        if self.path.as_ref() != Some(&path) {
            self.disk_stamp = DiskStamp::read(&path);
            self.external_conflict = None;
        }
        self.path = Some(path.clone());
        self.folder = self.path.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf()));
        if prev_suspect.is_some() {
            // Save As to a *different* file is the safe exit from
            // a suspected mis-decode: the text as shown goes there
            // as UTF-8 and the original bytes stay untouched.
            self.doc_encoding_suspect = None;
            self.encoding_save_confirm_open = false;
            self.doc_encoding = crate::util::DocEncoding::Utf8 { bom: false };
        }
        if self.save() {
            self.note_recent(&path);
            self.config.last_file = Some(path.display().to_string());
            self.persist_config();
            true
        } else {
            if prev_suspect.is_some() {
                self.path = prev_path;
                self.folder = prev_folder;
                self.disk_stamp = prev_stamp;
                self.external_conflict = prev_conflict;
                self.doc_encoding = prev_encoding;
                self.doc_encoding_suspect = prev_suspect;
            }
            false
        }
    }

    // -- external changes ----------------------------------------------------


    /// Decide a window-close request: true when the window may
    /// close now. Refreshes external state first (v19 fix2 I1):
    /// a file deleted since the last heartbeat (up to 15 s on a
    /// clean unfocused window) makes this window the only copy,
    /// so closing must ask instead of silently discarding it.
    /// A fresh external conflict also holds the close behind
    /// the conflict dialog; reload then closes (document
    /// clean), keep-mine/cancel surface the exit confirmation.
    pub fn prepare_close(&mut self) -> bool {
        if self.exit_confirmed {
            return true;
        }
        // Uncommitted typing counts as unsaved: commit it so the
        // confirmation (and the draft) see the real document.
        self.flush_pending_edits();
        if self.pending_doc_action.is_some() {
            // A New/Close/Open confirmation is already holding
            // the document; answer it first, close again after.
            return false;
        }
        self.check_external_change(true);
        if self.external_conflict.is_some()
            || (self.config.confirm_on_exit && self.modified)
            || self.file_deleted_on_disk
        {
            self.exit_confirm_open = true;
            self.write_draft();
            return false;
        }
        true
    }

    /// Record window size/position/maximized + sidebar state into
    /// the config (debounced persist; flushed on exit), so the
    /// next launch restores them (v19-c). Geometry reported while
    /// minimized, or during the startup settle window, is ignored.
    pub fn track_window_geometry(&mut self, ctx: &Context) {
        // Only the first window records geometry/sidebar state
        // (v19 fix2 I3): secondary windows open cascaded from
        // the stored position, and recording that cascade (or
        // their own sidebar toggle) back made the stored
        // position drift +28px per launch and windows fight
        // over sidebar_open through the config merge. Their
        // runtime state stays per-window; it just is not the
        // persisted default. (If window 0 closes first, the
        // last recorded state stands until the next launch.)
        if self.window_uid != 0 {
            return;
        }
        let mut changed = false;
        if self.sidebar_open != self.config.sidebar_open {
            self.config.sidebar_open = self.sidebar_open;
            changed = true;
        }
        if Instant::now() >= self.geometry_settle_until {
            let vp = ctx.input(|i| i.viewport().clone());
            // Fullscreen geometry is the screen, not a restore
            // size/position (and must not clobber maximized).
            let fullscreen = vp.fullscreen == Some(true) || self.fullscreen;
            if vp.minimized != Some(true) && !fullscreen {
                if let Some(max) = vp.maximized {
                    if max != self.config.window_maximized {
                        self.config.window_maximized = max;
                        changed = true;
                    }
                }
                // While maximized, inner_rect is the screen size;
                // keep the last un-maximized geometry to restore to.
                if vp.maximized != Some(true) {
                    if let Some(inner) = vp.inner_rect {
                        let (w, h) = (inner.width(), inner.height());
                        if w >= 480.0 && h >= 320.0 {
                            if self.config.window_width.is_none_or(|v| (v - w).abs() > 1.0) {
                                self.config.window_width = Some(w);
                                changed = true;
                            }
                            if self.config.window_height.is_none_or(|v| (v - h).abs() > 1.0) {
                                self.config.window_height = Some(h);
                                changed = true;
                            }
                        }
                    }
                    if let Some(outer) = vp.outer_rect {
                        let (x, y) = (outer.min.x, outer.min.y);
                        if x.is_finite() && y.is_finite() {
                            if self.config.window_x.is_none_or(|v| (v - x).abs() > 1.0) {
                                self.config.window_x = Some(x);
                                changed = true;
                            }
                            if self.config.window_y.is_none_or(|v| (v - y).abs() > 1.0) {
                                self.config.window_y = Some(y);
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        if changed {
            self.geometry_dirty_since = Some(Instant::now());
        }
        if let Some(since) = self.geometry_dirty_since {
            if since.elapsed() >= Duration::from_secs(1) {
                self.geometry_dirty_since = None;
                self.persist_config();
            }
        }
    }

    /// Live user-theme reload (v19-c): editing the theme file (or
    /// an override) applies within a heartbeat instead of needing
    /// a restart. Throttled to once a second; the stamp is three
    /// stats per config dir.
    pub fn check_theme_reload(&mut self) {
        if self.last_theme_check.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last_theme_check = Instant::now();
        let stamp = crate::user_themes::theme_stamp(&self.theme_name);
        if stamp != self.theme_stamp {
            self.theme_stamp = stamp;
            self.theme = crate::theme::theme_by_name(&self.theme_name);
            // Force apply_theme on this frame and drop cached code
            // highlights (code_theme / palette may have changed).
            self.applied_theme = String::new();
            self.hl_cache.clear();
        }
    }

    /// Idle external-change check (throttled to once a second; the
    /// 2 s heartbeat frame drives it): a clean document reloads
    /// automatically, a dirty/editing one gets a Reload / Keep
    /// prompt. `force` skips the throttle (tests).
    pub fn check_external_change(&mut self, force: bool) {
        if self.pending_load.is_some() {
            return;
        }
        if self.external_conflict.is_some()
            || self.draft_prompt.is_some()
            || self.untitled_draft_prompt.is_some()
        {
            return;
        }
        if !force && self.last_external_check.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last_external_check = Instant::now();
        let (Some(path), Some(known)) = (self.path.clone(), self.disk_stamp) else {
            return;
        };
        // Fast path: unchanged mtime+length means unchanged file for
        // idle purposes — don't read+hash a multi-MB document on
        // every 2 s heartbeat. (Save still does the full hash check,
        // so a same-mtime/same-length rewrite cannot slip a save.)
        if !force {
            if let Ok(meta) = std::fs::metadata(&path) {
                if meta.len() == known.len
                    && meta.modified().ok() == known.mtime
                    && known.mtime.is_some()
                {
                    // The file is back with the known stamp (same
                    // length + mtime): a stale deleted flag must
                    // clear here too, or it sticks forever (the
                    // full path below never runs) and every close
                    // keeps prompting (v19 fix2 I5).
                    self.file_deleted_on_disk = false;
                    return;
                }
            }
        }
        let Some(disk) = DiskStamp::read(&path) else {
            // Deleted — or renamed/moved within the same folder?
            // Same inode under a new name is the same file:
            // follow it (path, recent list, title) instead of
            // reporting "deleted" and recreating the old name on
            // save (v19). A move to another folder still reads
            // as deleted; save recreates the old path.
            // Scan cost (B-9): DirEntry::ino reads the inode
            // from the directory entry itself on Unix — no stat
            // per entry — and once the file is known deleted
            // the scan repeats at most every 10 s (a rename
            // normally lands before the first check; the slow
            // rescan only covers rename-back-into-place).
            // Trade-offs of inode identity: a pre-existing hard
            // link to the same file also matches, which is
            // correct to follow (same content, surviving name);
            // a brand-new file reusing the inode after a delete
            // inside one check interval would be followed
            // wrongly — accepted, as verifying mtime/length
            // would also reject a genuine rename+edit.
            let scan_due = force
                || !self.file_deleted_on_disk
                || self
                    .last_rename_scan
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
            if scan_due {
                self.last_rename_scan = Some(Instant::now());
            }
            if let Some(ino) = known.ino.filter(|_| scan_due) {
                if let Some(parent) = path.parent() {
                    if let Ok(entries) = std::fs::read_dir(parent) {
                        for entry in entries.flatten() {
                            let candidate = entry.path();
                            if candidate == path {
                                continue;
                            }
                            #[cfg(unix)]
                            let entry_ino = {
                                use std::os::unix::fs::DirEntryExt;
                                Some(entry.ino())
                            };
                            #[cfg(not(unix))]
                            let entry_ino = entry
                                .metadata()
                                .ok()
                                .as_ref()
                                .and_then(file_inode);
                            // One stat, only for the matching
                            // entry: a directory reusing the
                            // inode must not become the document.
                            let same = entry_ino == Some(ino)
                                && entry
                                    .metadata()
                                    .map(|m| m.is_file())
                                    .unwrap_or(false);
                            if same {
                                self.path = Some(candidate.clone());
                                self.config.last_file =
                                    Some(candidate.display().to_string());
                                self.note_recent(&candidate);
                                self.persist_config();
                                self.tree_stale = true;
                                self.status_msg = self.tf(
                                    "msg.file_renamed",
                                    &[&candidate.display().to_string()],
                                );
                                break;
                            }
                        }
                    }
                }
            }
            // Not followed to a new name: deleted / moved away /
            // replaced by an unreadable entry — this window may
            // hold the only copy. Flag it (status bar + close
            // confirmation + recovery draft) instead of silently
            // treating the document as saved (v19-c).
            if self.path.as_deref() == Some(path.as_path()) {
                if !self.file_deleted_on_disk {
                    self.file_deleted_on_disk = true;
                    self.status_msg = format!(
                        "{}: {}",
                        self.t("status.file_deleted"),
                        path.display()
                    );
                    self.write_draft();
                }
            } else {
                self.file_deleted_on_disk = false;
            }
            return;
        };
        self.file_deleted_on_disk = false;
        if known.same_content(&disk) {
            self.disk_stamp = Some(disk); // bare touch: refresh mtime
            return;
        }
        if self.external_dismissed.is_some_and(|d| d.same_content(&disk)) {
            return;
        }
        let clean = !self.effective_modified()
            && self.editing.is_none()
            && !self.editing_placeholder;
        if clean {
            self.reload_from_disk();
        } else {
            self.external_conflict = Some(ExternalConflict {
                disk,
                pending_save: false,
            });
            self.status_msg = self.tf("msg.external_changed", &[&path.display().to_string()]);
        }
    }

    /// Replace the document with the file's current on-disk content
    /// (external reload). View mode and focus block are preserved
    /// where possible; undo history resets, like a fresh load.
    pub fn reload_from_disk(&mut self) -> bool {
        let Some(path) = self.path.clone() else {
            return false;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            return false;
        };
        // The file was replaced by a binary externally: keep
        // the current document instead of installing mojibake
        // a save would write back (B-4). Acknowledge this exact
        // disk state so the idle checker does not warn every
        // second; a further change is reported again.
        if crate::util::looks_binary(&bytes) {
            self.external_dismissed = Some(DiskStamp::of_bytes(&path, &bytes));
            self.status_msg = self.tf(
                "msg.binary_file",
                &[&path.display().to_string()],
            );
            return false;
        }
        let (content, encoding, enc_warning) =
            crate::util::decode_document_report(&bytes);
        self.doc_identity = self.doc_identity.wrapping_add(1);
        self.doc_encoding = encoding;
        self.doc_encoding_suspect = enc_warning.map(|w| w.suspected);
        self.encoding_save_confirm_open = false;
        self.disk_stamp = Some(DiskStamp::of_bytes(&path, &bytes));
        self.external_conflict = None;
        self.external_dismissed = None;
        self.file_deleted_on_disk = false;
        self.text = content;
        self.bump_text_version();
        self.doc = Document::new(&self.text);
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.editing = None;
        self.editing_placeholder = false;
        self.edit_buf.clear();
        self.sync_source_buf_to_text();
        self.source_dirty_since = None;
        self.source_sel = None;
        self.preview_select_all = false;
        // The selection offsets refer to the pre-reload text:
        // keeping them would let the next keystroke replace a
        // range in the *new* document (v17 review B1). Same
        // clearing as load_file_inner / set_view.
        self.doc_sel = None;
        self.sel_drag = None;
        self.sel_suppress_click = false;
        if self.focus_block.is_some_and(|i| i >= self.parsed.blocks.len()) {
            self.focus_block = None;
        }
        self.saved_text = self.text.clone();
        self.modified = false;
        self.last_draft_write = self.text.clone();
        let _ = std::fs::remove_file(self.own_draft_path_for(&path));
        let _ = std::fs::remove_file(Self::draft_path_for(&path));
        self.reparse();
        if self.focus_block.is_some_and(|i| i >= self.parsed.blocks.len()) {
            self.focus_block = None;
        }
        self.status_msg = self.tf("msg.external_reloaded", &[&path.display().to_string()]);
        if let Some(suspected) = self.doc_encoding_suspect {
            self.status_msg = format!(
                "{} — {}",
                self.status_msg,
                self.tf("msg.encoding_suspect", &[suspected])
            );
        }
        true
    }

    /// Conflict dialog: discard my version, take the disk version.
    pub fn external_reload(&mut self) {
        self.external_conflict = None;
        self.reload_from_disk();
        // A held New/Close/Open was waiting on a save that will now
        // never happen; the document is clean, so it may proceed.
        if self.pending_doc_action.is_some() {
            self.execute_pending_doc_action();
        } else if self.exit_confirm_open {
            // The close was held behind this conflict (I1); the
            // document is clean now, so it may proceed without
            // a redundant Save/Discard prompt.
            self.exit_confirm_open = false;
            self.exit_confirmed = true;
            self.close_requested = true;
        }
    }

    /// Conflict dialog (idle detection): keep editing my version;
    /// the acknowledged stamp means the next save overwrites the
    /// external change deliberately, without a second prompt.
    pub fn external_keep_mine(&mut self) {
        if let Some(conflict) = self.external_conflict.take() {
            self.disk_stamp = Some(conflict.disk);
            self.external_dismissed = None;
            self.file_deleted_on_disk = false;
            if conflict.pending_save {
                self.external_overwrite_inner();
            }
        }
    }

    /// Conflict dialog (save-time): overwrite the external version
    /// and complete any held document action / exit confirmation.
    pub fn external_overwrite(&mut self) {
        self.external_conflict = None;
        self.external_overwrite_inner();
    }

    fn external_overwrite_inner(&mut self) {
        if self.save_inner(true, true) {
            if self.pending_doc_action.is_some() {
                self.execute_pending_doc_action();
            } else if self.exit_confirm_open {
                self.exit_confirm_open = false;
                self.exit_confirmed = true;
                self.close_requested = true;
            }
        }
    }

    /// Conflict dialog: decide later. The idle checker stays quiet
    /// until the file changes again; a later save still prompts.
    pub fn external_cancel(&mut self) {
        if let Some(conflict) = self.external_conflict.take() {
            self.external_dismissed = Some(conflict.disk);
        }
    }

    /// Encoding dialog: the user explicitly accepts overwriting
    /// the original bytes with the text as shown, as UTF-8. Only
    /// now is the suspect flag cleared; a held New/Close/Open or
    /// exit confirmation then resumes, like the external-change
    /// overwrite path.
    pub fn encoding_overwrite_utf8(&mut self) {
        self.encoding_save_confirm_open = false;
        // Clear the flag only for the write itself: if the save
        // fails (write error, external-change conflict), the
        // original bytes are still on disk and still suspect, so
        // the flag and encoding come back — otherwise a later
        // autosave would overwrite them with no prompt.
        // With no path, save() detours through Save As, which
        // gates/clears/restores the flag itself — leave it set so
        // that path stays guarded.
        let prev_suspect = if self.path.is_some() {
            self.doc_encoding_suspect.take()
        } else {
            self.doc_encoding_suspect
        };
        let prev_encoding = self.doc_encoding;
        self.doc_encoding = crate::util::DocEncoding::Utf8 { bom: false };
        if self.save() {
            if self.pending_doc_action.is_some() {
                self.execute_pending_doc_action();
            } else if self.exit_confirm_open {
                self.exit_confirm_open = false;
                self.exit_confirmed = true;
                self.close_requested = true;
            }
        } else {
            self.doc_encoding_suspect = prev_suspect;
            self.doc_encoding = prev_encoding;
        }
    }

    /// Encoding dialog: keep the original file untouched. The
    /// suspect flag stays, so the next manual save asks again and
    /// autosave keeps refusing to write over the original.
    /// Save in the document's original encoding despite the
    /// suspect flag (v19): a true GBK file with one damaged
    /// byte was fully blocked with no way to keep GBK. The
    /// flag clears only for the write and returns on failure,
    /// like `encoding_overwrite_utf8`.
    pub fn encoding_save_original(&mut self) {
        self.encoding_save_confirm_open = false;
        let prev_suspect = if self.path.is_some() {
            self.doc_encoding_suspect.take()
        } else {
            self.doc_encoding_suspect
        };
        if self.save() {
            if self.pending_doc_action.is_some() {
                self.execute_pending_doc_action();
            } else if self.exit_confirm_open {
                self.exit_confirm_open = false;
                self.exit_confirmed = true;
                self.close_requested = true;
            }
        } else if self.path.is_some() {
            self.doc_encoding_suspect = prev_suspect;
        }
    }

    pub fn encoding_save_cancel(&mut self) {
        self.encoding_save_confirm_open = false;
        if let Some(suspected) = self.doc_encoding_suspect {
            self.status_msg = self.tf("msg.encoding_suspect", &[suspected]);
        }
    }

    /// Run a native file dialog. On macOS rfd must stay on the UI
    /// thread; elsewhere it runs on a worker so the egui/winit loop
    /// keeps pumping (File menu Open/Save no longer freezes Windows
    /// as "Not Responding").
    fn run_native_dialog(
        &mut self,
        then: DialogThen,
        run: impl FnOnce() -> DialogReply + Send + 'static,
    ) {
        if self.native_dialog.is_some() {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let started = Instant::now();
            let reply = run();
            if matches!(
                &reply,
                DialogReply::File(None) | DialogReply::Files(None)
            ) && started.elapsed() < Duration::from_millis(250)
            {
                self.status_msg = self.t("msg.dialog_unavailable");
            }
            self.finish_native_dialog(then, reply);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let started = Instant::now();
            let spawn_ok = std::thread::Builder::new()
                .name("openmd-rfd".into())
                .spawn(move || {
                    let reply = run();
                    let _ = tx.send((reply, started.elapsed()));
                })
                .is_ok();
            if spawn_ok {
                self.native_dialog = Some(NativeDialogJob { rx, then });
            } else {
                self.status_msg = self.t("msg.dialog_unavailable");
            }
        }
    }

    fn poll_native_dialog(&mut self, ctx: &Context) {
        let Some(job) = self.native_dialog.take() else {
            return;
        };
        match job.rx.try_recv() {
            Ok((reply, elapsed)) => {
                if matches!(
                    &reply,
                    DialogReply::File(None) | DialogReply::Files(None)
                ) && elapsed < Duration::from_millis(250)
                {
                    self.status_msg = self.t("msg.dialog_unavailable");
                }
                self.finish_native_dialog(job.then, reply);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.native_dialog = Some(job);
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.status_msg = self.t("msg.dialog_unavailable");
            }
        }
    }

    fn finish_native_dialog(&mut self, then: DialogThen, reply: DialogReply) {
        match (then, reply) {
            (DialogThen::OpenFile, DialogReply::File(Some(path))) => self.load_file(path),
            (DialogThen::OpenFolder, DialogReply::File(Some(path))) => self.load_folder(path),
            (DialogThen::SaveAs, DialogReply::File(Some(path))) => {
                if self.doc_encoding_suspect.is_none()
                    && self.doc_encoding != (crate::util::DocEncoding::Utf8 { bom: false })
                {
                    self.save_as_encoding_prompt = Some(path);
                } else {
                    let _ = self.save_as_to(path);
                }
            }
            (DialogThen::SaveAs, DialogReply::File(None)) => {
                if self.status_msg != self.t("msg.dialog_unavailable") {
                    self.status_msg = self.t("msg.save_cancelled");
                }
            }
            (DialogThen::ExportHtml { styled }, DialogReply::File(Some(path))) => {
                self.export_html_to(&path, styled);
            }
            (DialogThen::ExportPng, DialogReply::File(Some(path))) => {
                self.export_png_to(&path);
            }
            (DialogThen::ExportPdf, DialogReply::File(Some(path))) => {
                self.export_pdf_to(path);
            }
            (
                DialogThen::ExportPandoc { writer, ext },
                DialogReply::File(Some(path)),
            ) => {
                self.export_pandoc_to(&writer, &ext, &path);
            }
            (
                DialogThen::ExportHtml { .. }
                | DialogThen::ExportPng
                | DialogThen::ExportPdf
                | DialogThen::ExportPandoc { .. },
                DialogReply::File(None),
            ) => {
                if self.status_msg != self.t("msg.dialog_unavailable") {
                    self.status_msg = self.t("msg.save_cancelled");
                }
            }
            (DialogThen::ImportPandoc, DialogReply::File(Some(path))) => {
                self.do_import_pandoc_path(path);
            }
            (DialogThen::InsertImages, DialogReply::Files(Some(paths))) => {
                for path in paths {
                    self.insert_image_file(path);
                }
            }
            _ => {}
        }
    }

    pub fn open_with_dialog(&mut self) {
        if self.pending_doc_action.is_some() || self.exit_confirm_open {
            return;
        }
        self.run_native_dialog(DialogThen::OpenFile, || {
            DialogReply::File(
                rfd::FileDialog::new()
                    .add_filter("Markdown", &["md", "markdown", "mdown", "txt"])
                    .pick_file(),
            )
        });
    }

    pub fn open_folder_dialog(&mut self) {
        self.run_native_dialog(DialogThen::OpenFolder, || {
            DialogReply::File(rfd::FileDialog::new().pick_folder())
        });
    }

    // -- draft / autosave ----------------------------------------------------

    fn fresh_draft_id(window_uid: u64) -> u64 {
        // Unique across windows, processes and rapid successive
        // new documents: pid + a process-wide counter + nanosecond
        // time, mixed. (Millisecond time + window uid alone let
        // two processes — or two documents in the same millisecond
        // — share one draft file and overwrite each other.)
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let mut x = nanos
            ^ (std::process::id() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ window_uid.wrapping_mul(0xbf58_476d_1ce4_e5b9)
            ^ COUNTER
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_mul(0x94d0_49bb_1331_11eb);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    /// Draft file for an untitled document: config dir +
    /// `untitled-draft-<session id>.md`.
    pub fn untitled_draft_path(&self) -> PathBuf {
        crate::config::config_dir().join(format!(
            "untitled-draft-{}-{}.md",
            std::process::id(),
            self.untitled_draft_id
        ))
    }

    /// Leftover untitled drafts in the config dir, newest first.
    /// Also scans the pre-v12 legacy dir (migration normally copies
    /// drafts over first; this covers a failed copy), de-duplicated
    /// by file name so a migrated draft is offered only once.
    pub fn scan_untitled_drafts() -> Vec<(PathBuf, String)> {
        crate::config::migrate_legacy_config();
        let mut drafts = Self::scan_untitled_drafts_in(&crate::config::config_dir());
        if let Some(legacy) = crate::config::legacy_config_dir() {
            let seen: std::collections::HashSet<String> = drafts
                .iter()
                .filter_map(|(p, _)| p.file_name().map(|n| n.to_string_lossy().to_string()))
                .collect();
            for draft in Self::scan_untitled_drafts_in(&legacy) {
                let name = draft
                    .0
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                if !seen.contains(&name) {
                    drafts.push(draft);
                }
            }
        }
        drafts
    }

    /// Pure core of `scan_untitled_drafts`: non-empty
    /// `untitled-draft-*.md` files in `dir`, newest first (name
    /// breaks mtime ties so the order is deterministic).
    pub fn scan_untitled_drafts_in(dir: &std::path::Path) -> Vec<(PathBuf, String)> {
        let mut found: Vec<(std::time::SystemTime, PathBuf, String)> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with("untitled-draft-") && name.ends_with(".md") {
                    // A live process's in-progress draft is not a
                    // leftover: offering (and on discard deleting)
                    // it would steal that window's recovery copy.
                    if let Some(pid) = Self::draft_owner_pid(&name) {
                        if Self::draft_owner_alive(pid) {
                            continue;
                        }
                    }
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        if !text.trim().is_empty() {
                            let mtime = entry
                                .metadata()
                                .and_then(|m| m.modified())
                                .unwrap_or(std::time::UNIX_EPOCH);
                            found.push((mtime, path, text));
                        }
                    }
                }
            }
        }
        found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        found.into_iter().map(|(_, p, t)| (p, t)).collect()
    }

    /// Move the next queued untitled draft into the prompt slot.
    pub fn advance_untitled_draft_prompt(&mut self) {
        if self.untitled_draft_prompt.is_none() && !self.untitled_draft_queue.is_empty() {
            self.untitled_draft_prompt = Some(self.untitled_draft_queue.remove(0));
        }
    }

    /// True when restoring a draft can happen in this window
    /// without touching an open document (empty, untitled, clean).
    pub fn can_restore_draft_in_place(&self) -> bool {
        self.path.is_none() && !self.effective_modified() && self.effective_text().trim().is_empty()
    }

    /// Put recovered draft text into this (fresh) window.
    pub fn restore_draft_text(&mut self, draft_text: &str) {
        self.doc_identity = self.doc_identity.wrapping_add(1);
        self.commit_whole(draft_text);
        self.status_msg = self.t("msg.draft_restored");
    }

    pub fn write_draft(&mut self) {
        // Draft the effective text (including uncommitted typing)
        // without committing it: the editor stays open and a crash
        // still recovers the latest keystrokes. The clean /
        // unchanged checks compare segment-wise (`effective_eq`):
        // materialising + comparing a 5 MB clone every 2 s while
        // typing was a visible hitch, and most checks end here.
        if self.effective_eq(&self.saved_text) && !self.file_deleted_on_disk {
            // Clean (saved, or undone back to the saved text): any
            // recovery draft of ours is stale and must go, or the
            // next open would prompt to restore already-saved work.
            match &self.path {
                Some(path) => {
                    let _ = std::fs::remove_file(self.own_draft_path_for(path));
                }
                None => {
                    let _ = std::fs::remove_file(self.untitled_draft_path());
                }
            }
            if !self.effective_eq(&self.last_draft_write) {
                self.last_draft_write = self.effective_text();
            }
            return;
        }
        // Unchanged since the last draft write: skip even when
        // the file was deleted on disk (v19 fix2 I2) — the draft
        // already holds this text, and re-cloning + rewriting a
        // large clean-but-deleted document every 2 s was pure
        // churn. Only a missing draft file (removed while clean,
        // or deleted externally) is rewritten once.
        let draft = match &self.path {
            Some(path) => self.own_draft_path_for(path),
            None => self.untitled_draft_path(),
        };
        if self.effective_eq(&self.last_draft_write) && draft.exists() {
            return;
        }
        let effective = self.effective_text();
        if self.path.is_none() && effective.trim().is_empty() {
            return;
        }
        if let Some(parent) = draft.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if crate::util::write_atomic_private(&draft, effective.as_bytes()).is_ok() {
            self.last_draft_write = effective;
        }
    }

    fn check_autosave(&mut self, ctx: &Context) {
        // Drafts (titled and untitled) are written every couple of
        // seconds regardless of the autosave setting (the update
        // heartbeat guarantees a frame at least that often while
        // dirty), so a crash loses at most ~4 s of typing.
        if (self.effective_modified() || !self.last_draft_write.is_empty())
            && self.last_draft_check.elapsed() >= Duration::from_secs(2)
        {
            self.last_draft_check = Instant::now();
            self.write_draft();
        }
        if self.config.autosave_minutes == 0 || !self.effective_modified() {
            return;
        }
        let interval = Duration::from_secs(self.config.autosave_minutes * 60);
        if self.last_autosave.elapsed() >= interval {
            self.last_autosave = Instant::now();
            if self.path.is_some() {
                self.save_autosave();
            } else {
                self.write_draft();
            }
        }
        let _ = ctx;
    }

    // -- clipboard -----------------------------------------------------------

    pub fn copy_text_to_clipboard(&mut self, text: &str) {
        match arboard::Clipboard::new() {
            Ok(mut clip) => match clip.set_text(text) {
                Ok(()) => self.status_msg = self.t("msg.copied"),
                Err(e) => self.status_msg = self.tf("msg.copy_failed", &[&e.to_string()]),
            },
            Err(e) => self.status_msg = self.tf("msg.clipboard_unavailable", &[&e.to_string()]),
        }
    }

    fn html_of_source(&self, src: &str) -> String {
        openmd_markdown::render_html_body(src, &self.ext)
    }

    /// Put rich text on the clipboard: an HTML target plus a
    /// plain-text alternative, so pasting into Word/a browser
    /// keeps formatting and pasting into a text editor stays
    /// clean (Typora Ctrl+C in Preview).
    pub fn copy_rich_to_clipboard(&mut self, html: &str, plain: &str) {
        match arboard::Clipboard::new() {
            Ok(mut clip) => match clip.set_html(html, Some(plain)) {
                Ok(()) => self.status_msg = self.t("msg.copied"),
                Err(_) => self.copy_text_to_clipboard(plain),
            },
            Err(e) => {
                self.status_msg = self.tf("msg.clipboard_unavailable", &[&e.to_string()])
            }
        }
    }


    // -- cross-block document selection (Preview) ---------------------------
    //
    // `doc_sel` is a source-offset range (see crate::docsel). It
    // only exists in Preview with no block being edited, and is
    // mutually exclusive with `preview_select_all`.

    /// Non-empty document selection range, clamped to the text
    /// and snapped to char boundaries; `None` for no selection
    /// or a collapsed caret.
    pub fn doc_sel_range(&self) -> Option<Range<usize>> {
        let sel = self.doc_sel?;
        if sel.is_empty() {
            return None;
        }
        let range = sel.range();
        let start = crate::docsel::floor_boundary(&self.text, range.start);
        let end = crate::docsel::floor_boundary(&self.text, range.end);
        (start < end).then_some(start..end)
    }

    /// Source ranges of formatted inline spans in the parsed
    /// document, for Markdown-copy marker snapping.
    fn formatted_span_ranges(&self) -> Vec<(usize, usize)> {
        fn walk(block: &openmd_markdown::Block, out: &mut Vec<(usize, usize)>) {
            let visit = |spans: &[openmd_markdown::InlineSpan], out: &mut Vec<(usize, usize)>| {
                for span in spans {
                    if span.bold
                        || span.italic
                        || span.strike
                        || span.code
                        || span.kbd
                        || span.underline
                        || span.sub
                        || span.sup
                        || span.hl
                        || span.math
                        || span.link.is_some()
                        || span.color.is_some()
                        || span.bg.is_some()
                        || span.size_pct.is_some()
                    {
                        out.push((span.source_start, span.source_end));
                    }
                }
            };
            visit(&block.spans, out);
            for item in &block.items {
                visit(&item.spans, out);
                for child in &item.children {
                    walk(child, out);
                }
            }
            for row in &block.rows {
                for cell in row {
                    visit(cell, out);
                }
            }
            for child in &block.children {
                walk(child, out);
            }
        }
        let mut out = Vec::new();
        for block in &self.parsed.blocks {
            walk(block, &mut out);
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Markdown source of the document selection (Typora Copy as
    /// Markdown semantics: source slice, start snapped over
    /// inline markers).
    pub fn doc_sel_markdown(&self) -> Option<String> {
        let range = self.doc_sel_range()?;
        Some(crate::docsel::markdown_slice(
            &self.text,
            range,
            &self.formatted_span_ranges(),
        ))
    }

    /// Rendered plain text of a Markdown slice (the plain
    /// alternative of rich Copy): parse the slice and join block
    /// plain texts with blank lines, like Typora's clipboard
    /// plain text. Partial first/last blocks parse as paragraphs.
    fn plain_of_markdown_slice(&self, md: &str) -> String {
        let parsed = openmd_markdown::parse(md, &self.ext);
        // (plain text, verbatim?) — verbatim blocks (code/math)
        // must keep literal markers like `a ** b` (I4).
        let mut parts: Vec<(String, bool)> = Vec::new();
        for block in &parsed.blocks {
            let verbatim = matches!(
                &block.kind,
                openmd_markdown::BlockKind::CodeBlock { .. }
                    | openmd_markdown::BlockKind::Diagram { .. }
                    | openmd_markdown::BlockKind::Math { .. }
            );
            let part = match &block.kind {
                openmd_markdown::BlockKind::CodeBlock { .. }
                | openmd_markdown::BlockKind::Diagram { .. } => {
                    openmd_markdown::code_block_content(block)
                        .trim_end_matches('\n')
                        .to_string()
                }
                openmd_markdown::BlockKind::Math { tex } => tex.clone(),
                openmd_markdown::BlockKind::Hr | openmd_markdown::BlockKind::Toc => {
                    String::new()
                }
                // Quote/callout/html blocks carry both spans and
                // child blocks for the same text; children only,
                // or the plain text doubles.
                openmd_markdown::BlockKind::BlockQuote
                | openmd_markdown::BlockKind::Callout { .. }
                | openmd_markdown::BlockKind::Html
                    if !block.children.is_empty() =>
                {
                    block
                        .children
                        .iter()
                        .map(Self::block_plain_text)
                        .filter(|p| !p.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n")
                }
                _ => Self::block_plain_text(block),
            };
            if !part.is_empty() {
                parts.push((part, verbatim));
            }
        }
        if parts.is_empty() {
            let stripped = crate::util::strip_markdown_for_stats(md);
            return stripped.trim().to_string();
        }
        // A slice starting/ending inside a formatted span keeps a
        // residual marker in the first/last block's plain text
        // (Typora semantics); strip it there only. The old global
        // replace also ate literal `**`/`__`/`~~` in middle blocks
        // and code blocks (`a ** b` copied as `a  b`) (I4).
        let last = parts.len() - 1;
        for (i, (part, verbatim)) in parts.iter_mut().enumerate() {
            if (i == 0 || i == last) && !*verbatim {
                *part = part
                    .replace("**", "")
                    .replace("__", "")
                    .replace("~~", "");
            }
        }
        parts
            .into_iter()
            .map(|(part, _)| part)
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// Replace the document selection (or caret) with `insert`,
    /// then enter the block editor at the caret after the
    /// inserted text — Typora keeps editing in place after typing
    /// over a selection. Returns the caret offset.
    pub fn replace_doc_selection(&mut self, insert: &str) -> Option<usize> {
        let sel = self.doc_sel?;
        let range = sel.range();
        let start = crate::docsel::floor_boundary(&self.text, range.start);
        let end = crate::docsel::floor_boundary(&self.text, range.end);
        self.doc_sel = None;
        self.preview_select_all = false;
        let caret = start + insert.len();
        self.commit_range(start..end, insert);
        self.enter_editing_at_offset(caret);
        Some(caret)
    }

    /// Open the block editor for the block containing `offset`
    /// with the cursor at that offset (clamped into the block).
    pub fn enter_editing_at_offset(&mut self, offset: usize) {
        if self.parsed.blocks.is_empty() {
            // Empty document: the placeholder editor takes over.
            self.editing_placeholder = true;
            self.edit_buf = self.text.clone();
            self.prev_edit_buf = self.edit_buf.clone();
            self.placeholder_focus_requested = true;
            return;
        }
        let idx = self
            .parsed
            .blocks
            .iter()
            .position(|b| offset < b.source_end)
            .unwrap_or(self.parsed.blocks.len() - 1);
        let block = self.parsed.blocks[idx].clone();
        self.start_editing(idx);
        if self.editing.is_none() {
            return;
        }
        let byte = offset
            .saturating_sub(block.source_start)
            .min(self.edit_buf.len());
        let byte = crate::docsel::floor_boundary(&self.edit_buf, byte);
        self.edit_cursor = Some(byte..byte);
        self.pending_edit_cursor = Some(egui::text::CCursorRange::one(
            egui::text::CCursor::new(self.edit_buf[..byte].chars().count()),
        ));
        if !self.sel_block_rects.iter().any(|b| b.idx == idx) {
            self.scroll_to = Some(idx);
        }
    }

    /// Markdown source of the current selection, for Copy as
    /// Markdown / rich Copy: the editor selection when editing,
    /// the source selection on the source surface, the whole
    /// document on Preview Select All, else the focused block.
    /// `None` only for an empty document with nothing focused.
    pub fn selection_markdown(&self) -> Option<String> {
        if self.on_source_surface() {
            if let Some(sel) = &self.source_sel {
                if sel.start < sel.end && sel.end <= self.source_buf.len() {
                    return Some(self.source_buf[sel.clone()].to_string());
                }
            }
            let line = Self::line_range_at(&self.source_buf, self.source_cursor_byte());
            return Some(self.source_buf[line].to_string());
        }
        if self.editing.is_some() {
            if let Some(sel) = &self.edit_cursor {
                if sel.start < sel.end && sel.end <= self.edit_buf.len() {
                    return Some(self.edit_buf[sel.clone()].to_string());
                }
            }
            return Some(self.edit_buf.clone());
        }
        if let Some(md) = self.doc_sel_markdown() {
            return Some(md);
        }
        if self.preview_select_all {
            return Some(self.text.clone());
        }
        if let Some(block) = self
            .focus_block
            .and_then(|i| self.parsed.blocks.get(i))
        {
            return Some(block.source.clone());
        }
        if self.text.is_empty() {
            None
        } else {
            Some(self.text.clone())
        }
    }

    /// (html, plain) pair for rich Copy of the selection.
    pub fn selection_rich(&self) -> Option<(String, String)> {
        let md = self.selection_markdown()?;
        let html = self.html_of_source(&md);
        let plain = if self.doc_sel_range().is_some() && self.editing.is_none() {
            self.plain_of_markdown_slice(&md)
        } else if self.preview_select_all && self.editing.is_none() {
            self.parsed
                .blocks
                .iter()
                .map(Self::block_plain_text)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n")
        } else if self.editing.is_some() || self.on_source_surface() {
            // The plain alternative must be rendered text, not the
            // raw Markdown (`**para**`) the editor selection holds.
            let plain = crate::util::strip_markdown_for_stats(&md);
            let plain = plain.trim().to_string();
            if plain.is_empty() {
                md.clone()
            } else {
                plain
            }
        } else {
            self.edit_copy_text().unwrap_or_else(|| md.clone())
        };
        Some((html, plain))
    }

    pub fn copy_html(&mut self) {
        // Semantics (chosen): "Copy as HTML" copies the literal
        // HTML *source* as plain text, so pasting into a code/text
        // editor yields the markup — matching the menu name.
        // Rich-text copy (HTML target + plain alternative, for
        // Word/browsers) is plain Ctrl+C in Preview instead.
        // Source/Split debounce: copy what the user sees, not the
        // pre-debounce text. Selection-aware.
        self.flush_source_buf();
        if let Some(md) = self.selection_markdown() {
            let html = self.html_of_source(&md);
            self.copy_text_to_clipboard(&html);
        }
    }

    pub fn copy_markdown(&mut self) {
        self.flush_source_buf();
        if let Some(md) = self.selection_markdown() {
            self.copy_text_to_clipboard(&md);
        }
    }

    // -- Edit-menu clipboard commands ---------------------------------------
    //
    // Cut / Copy / Paste / Select All act on the surface last edited
    // (source editor vs Preview block/document), using the tracked
    // selections, so they work identically from the menu (which
    // steals focus) and from the keyboard. The `*_text` cores are
    // clipboard-free and unit-tested; wrappers do the clipboard I/O.

    fn on_source_surface(&self) -> bool {
        self.edit_surface == EditSurface::Source
            && matches!(self.view, ViewMode::Source | ViewMode::Split)
    }

    /// Byte range of the line containing byte `pos` in `text`
    /// (without the trailing newline).
    fn line_range_at(text: &str, pos: usize) -> Range<usize> {
        let pos = pos.min(text.len());
        let start = text[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let end = text[pos..]
            .find('\n')
            .map(|i| pos + i)
            .unwrap_or(text.len());
        start..end
    }

    fn source_cursor_byte(&self) -> usize {
        // Virtualized editor: the byte cursor is authoritative;
        // converting a char count would scan the whole document.
        if self.source_virtual()
            && matches!(self.view, ViewMode::Source | ViewMode::Split)
        {
            return self.vsource.cursor.min(self.source_buf.len());
        }
        match self.source_cursor {
            Some(chars) => self
                .source_buf
                .char_indices()
                .nth(chars)
                .map(|(b, _)| b)
                .unwrap_or(self.source_buf.len()),
            None => self.source_buf.len(),
        }
    }

    /// Rendered plain text of one block (spans / items / table cells
    /// / children), for Preview Copy of the focused block.
    fn block_plain_text(block: &openmd_markdown::Block) -> String {
        fn spans_text(spans: &[openmd_markdown::InlineSpan]) -> String {
            spans.iter().map(|s| s.text.as_str()).collect()
        }
        let mut parts: Vec<String> = Vec::new();
        if !block.spans.is_empty() {
            parts.push(spans_text(&block.spans));
        }
        for item in &block.items {
            parts.push(spans_text(&item.spans));
            for child in &item.children {
                parts.push(Self::block_plain_text(child));
            }
        }
        for row in &block.rows {
            parts.push(
                row.iter()
                    .map(|cell| spans_text(cell))
                    .collect::<Vec<_>>()
                    .join("\t"),
            );
        }
        for child in &block.children {
            parts.push(Self::block_plain_text(child));
        }
        let joined = parts
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if joined.is_empty() {
            block.source.clone()
        } else {
            joined
        }
    }

    pub fn edit_select_all(&mut self) {
        if self.on_source_surface() {
            self.source_sel = Some(0..self.source_buf.len());
            if self.source_virtual() {
                // No whole-document char counting in the
                // virtualized editor (v18).
                self.vsource.select_all(&self.source_buf);
                self.pending_source_sel = None;
                self.source_cursor = None;
            } else {
                let chars = self.source_buf.chars().count();
                self.pending_source_sel = Some((0, chars));
                self.source_cursor = Some(chars);
            }
        } else if self.editing.is_some() {
            let len = self.edit_buf.len();
            self.edit_cursor = Some(0..len);
            self.pending_edit_cursor = Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(self.edit_buf.chars().count()),
            ));
        } else {
            // Preview, nothing being edited: select the document.
            self.preview_select_all = true;
            self.doc_sel = None;
        }
    }

    /// Text Edit → Copy would put on the clipboard.
    pub fn edit_copy_text(&self) -> Option<String> {
        if self.on_source_surface() {
            if let Some(sel) = &self.source_sel {
                if sel.start < sel.end && sel.end <= self.source_buf.len() {
                    return Some(self.source_buf[sel.clone()].to_string());
                }
            }
            let line = Self::line_range_at(&self.source_buf, self.source_cursor_byte());
            return Some(self.source_buf[line].to_string());
        }
        if self.editing.is_some() {
            if let Some(sel) = &self.edit_cursor {
                if sel.start < sel.end && sel.end <= self.edit_buf.len() {
                    return Some(self.edit_buf[sel.clone()].to_string());
                }
            }
            return Some(self.edit_buf.clone());
        }
        if let Some(md) = self.doc_sel_markdown() {
            return Some(self.plain_of_markdown_slice(&md));
        }
        if self.preview_select_all {
            return Some(self.text.clone());
        }
        if let Some(block) = self
            .focus_block
            .and_then(|i| self.parsed.blocks.get(i))
        {
            return Some(Self::block_plain_text(block));
        }
        if self.text.is_empty() {
            None
        } else {
            Some(self.text.clone())
        }
    }

    pub fn edit_copy(&mut self) {
        // Preview, nothing being edited: Ctrl+C copies rich text
        // (HTML + plain alternative), like Typora. While editing
        // or on the source surface, Copy stays plain source text.
        if self.editing.is_none() && !self.on_source_surface() {
            if let Some((html, plain)) = self.selection_rich() {
                self.copy_rich_to_clipboard(&html, &plain);
                return;
            }
        }
        if let Some(text) = self.edit_copy_text() {
            self.copy_text_to_clipboard(&text);
        }
    }

    /// Cut: remove the *selection* and return it for the
    /// clipboard. With no selection this is a no-op (`None`, and
    /// the clipboard is left untouched) — unlike Copy, whose
    /// line/block/document fallback is kept, Cut must never
    /// delete a whole line/block/document the user did not select.
    /// Preview Select All counts as a selection.
    pub fn edit_cut_text(&mut self) -> Option<String> {
        if self.on_source_surface() {
            let range = match &self.source_sel {
                Some(sel) if sel.start < sel.end && sel.end <= self.source_buf.len() => {
                    sel.clone()
                }
                _ => return None,
            };
            let cut = self.source_buf[range.clone()].to_string();
            let virtual_now = self.source_virtual();
            self.source_buf.replace_range(range.clone(), "");
            if virtual_now {
                // Sync cursor/anchor/index to the shortened
                // buffer immediately: the virtual editor paints
                // with them this same frame (stale state sliced
                // past the new end and panicked), and counting
                // chars to the cursor would scan the document.
                self.sync_vsource_external_edit(
                    range.start,
                    range.end - range.start,
                    0,
                    range.start,
                );
            }
            self.note_source_buf_edited();
            if virtual_now {
                self.vsource.index_version = self.source_version;
            }
            self.source_dirty_since = Some(Instant::now());
            self.source_sel = Some(range.start..range.start);
            if virtual_now {
                self.pending_source_sel = None;
                self.source_cursor = None;
            } else {
                let chars = self.source_buf[..range.start].chars().count();
                self.pending_source_sel = Some((chars, chars));
                self.source_cursor = Some(chars);
            }
            return Some(cut);
        }
        if self.editing.is_some() {
            let range = match &self.edit_cursor {
                Some(sel) if sel.start < sel.end && sel.end <= self.edit_buf.len() => {
                    sel.clone()
                }
                _ => return None,
            };
            let cut = self.edit_buf[range.clone()].to_string();
            self.edit_buf.replace_range(range.clone(), "");
            self.edit_cursor = Some(range.start..range.start);
            self.pending_edit_cursor = Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(self.edit_buf[..range.start].chars().count()),
            ));
            return Some(cut);
        }
        if let Some(md) = self.doc_sel_markdown() {
            // Cut deletes the exact selected range (the clipboard
            // payload is the Markdown slice, as in Typora) and
            // leaves the caret in the block editor.
            self.replace_doc_selection("");
            return Some(md);
        }
        if self.preview_select_all {
            if self.text.is_empty() {
                return None;
            }
            let cut = self.text.clone();
            self.commit_whole("");
            return Some(cut);
        }
        None
    }

    pub fn edit_cut(&mut self) {
        // Cross-block selection: Cut puts the same rich payload
        // on the clipboard as Copy (Typora), then deletes.
        if self.editing.is_none()
            && !self.on_source_surface()
            && self.doc_sel_range().is_some()
        {
            if let Some((html, plain)) = self.selection_rich() {
                let _ = self.edit_cut_text();
                self.copy_rich_to_clipboard(&html, &plain);
                return;
            }
        }
        if let Some(text) = self.edit_cut_text() {
            self.copy_text_to_clipboard(&text);
        }
    }

    /// Paste `text` at the cursor / over the selection / after the
    /// focused Preview block.
    pub fn edit_paste_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.on_source_surface() {
            let range = match &self.source_sel {
                Some(sel) if sel.end <= self.source_buf.len() => sel.clone(),
                _ => {
                    let pos = self.source_cursor_byte();
                    pos..pos
                }
            };
            self.source_buf.replace_range(range.clone(), text);
            let after = range.start + text.len();
            // Virtualized (including a paste that just crossed
            // the threshold): sync the virtual editor now and
            // skip the whole-document char count, as in cut.
            let virtual_now = self.source_virtual();
            if virtual_now {
                self.sync_vsource_external_edit(
                    range.start,
                    range.end - range.start,
                    text.len(),
                    after,
                );
            }
            self.note_source_buf_edited();
            if virtual_now {
                self.vsource.index_version = self.source_version;
            }
            self.source_dirty_since = Some(Instant::now());
            self.source_sel = Some(after..after);
            if virtual_now {
                self.pending_source_sel = None;
                self.source_cursor = None;
            } else {
                let chars = self.source_buf[..after].chars().count();
                self.pending_source_sel = Some((chars, chars));
                self.source_cursor = Some(chars);
            }
            return;
        }
        if self.editing.is_some() {
            self.insert_at_edit_cursor(text);
            return;
        }
        if self.doc_sel.is_some() {
            // Paste over the cross-block selection / at its caret.
            self.replace_doc_selection(text);
            return;
        }
        if self.editing_placeholder || self.is_empty_document() {
            let buf = format!("{}{}", self.edit_buf, text);
            self.editing_placeholder = false;
            self.edit_buf.clear();
            self.commit_whole(&buf);
            return;
        }
        if self.preview_select_all {
            self.commit_whole(text);
            return;
        }
        if let Some(block) = self
            .focus_block
            .and_then(|i| self.parsed.blocks.get(i))
            .cloned()
        {
            let at = block.source_end;
            self.commit_range(at..at, &format!("\n\n{}", text.trim_end_matches('\n')));
        } else if self.text.is_empty() {
            self.commit_whole(text);
        } else {
            let at = self.text.len();
            let sep = if self.text.ends_with("\n\n") {
                ""
            } else if self.text.ends_with('\n') {
                "\n"
            } else {
                "\n\n"
            };
            self.commit_range(at..at, &format!("{}{}", sep, text));
        }
    }

    pub fn edit_paste(&mut self) {
        // An image on the clipboard wins over text while a block is
        // being edited (the image needs an editing block to land in).
        if self.editing.is_some() && self.paste_image_if_any() {
            return;
        }
        let Ok(mut clip) = arboard::Clipboard::new() else {
            self.status_msg = self.t("msg.clipboard_unavailable");
            return;
        };
        match clip.get_text() {
            // A pathological clipboard payload must not freeze the
            // editor inserting tens of megabytes at once.
            Ok(text) if text.len() > 32 * 1024 * 1024 => {
                self.status_msg = self.t("msg.clipboard_unavailable");
            }
            Ok(text) => self.edit_paste_text(&text),
            Err(_) => {
                self.status_msg = self.t("msg.clipboard_unavailable");
            }
        }
    }

    // -- Context-menu clipboard semantics (D1, v17 fix2) -------------
    //
    // The generic block right-click menu used to copy the raw
    // block source for both Copy and Copy Markdown, enable Cut
    // only under Select All (deleting the whole document), and
    // paste into whichever block was being edited (or replace
    // the whole document under Select All), bypassing smart
    // paste. The methods below give the menu explicit,
    // testable semantics.

    /// Is there a real selection Cut could act on right now?
    pub fn context_can_cut(&self) -> bool {
        if self.doc_sel_range().is_some() {
            return true;
        }
        if self.on_source_surface() {
            return self
                .source_sel
                .as_ref()
                .is_some_and(|sel| sel.start < sel.end);
        }
        if self.editing.is_some() {
            return self
                .edit_cursor
                .as_ref()
                .is_some_and(|sel| sel.start < sel.end);
        }
        self.preview_select_all && !self.text.is_empty()
    }

    fn has_real_selection(&self) -> bool {
        self.doc_sel_range().is_some()
            || self.preview_select_all
            || (self.editing.is_some()
                && self
                    .edit_cursor
                    .as_ref()
                    .is_some_and(|sel| sel.start < sel.end))
            || (self.on_source_surface()
                && self
                    .source_sel
                    .as_ref()
                    .is_some_and(|sel| sel.start < sel.end))
    }

    /// Context-menu Copy on block `idx`: a real selection wins
    /// (rich copy, like Ctrl+C); otherwise the block's rendered
    /// plain/rich text — not its Markdown source, which is
    /// Copy Markdown's job.
    pub fn context_copy_block(&mut self, idx: usize) {
        if self.has_real_selection() {
            self.edit_copy();
            return;
        }
        if self.editing.is_some() {
            // Copying must not flush/commit the in-progress
            // edit; render the target (or the edit buffer, for
            // the block being edited) directly.
            let md = if self.editing == Some(idx) {
                self.edit_buf.clone()
            } else {
                match self.parsed.blocks.get(idx) {
                    Some(block) => block.source.clone(),
                    None => return,
                }
            };
            let html = self.html_of_source(&md);
            let plain = self.plain_of_markdown_slice(&md);
            self.copy_rich_to_clipboard(&html, &plain);
            return;
        }
        self.focus_block = Some(idx);
        self.edit_copy();
    }

    /// Context-menu Copy Markdown on block `idx`: selection
    /// Markdown when a selection exists, else the block source.
    pub fn context_copy_markdown_block(&mut self, idx: usize) {
        if self.has_real_selection() {
            self.copy_markdown();
        } else if let Some(block) = self.parsed.blocks.get(idx) {
            let src = block.source.clone();
            self.copy_text_to_clipboard(&src);
        }
    }

    /// Context-menu Paste on block `idx` (D1): the landing
    /// spot is explicit — at the cursor when right-clicking
    /// the block being edited, otherwise as a new block after
    /// the right-clicked block. An in-progress edit elsewhere
    /// is flushed first (so the paste cannot land inside it),
    /// Select All / cross-block selection do not turn the
    /// paste into a whole-document replacement, and HTML
    /// clipboard content goes through smart paste like Ctrl+V.
    pub fn context_paste_block(&mut self, ctx: &Context, idx: usize) {
        self.context_paste_prepare(idx);
        if !self.smart_paste_if_html(ctx) {
            self.edit_paste();
        }
    }

    /// Land the paste target for `context_paste_block`
    /// (split out so the landing semantics are unit-testable
    /// without a clipboard).
    pub fn context_paste_prepare(&mut self, idx: usize) {
        if self.editing == Some(idx) {
            return; // paste at the edit cursor
        }
        let target = self.parsed.blocks.get(idx).cloned();
        self.flush_pending_edits();
        self.preview_select_all = false;
        self.doc_sel = None;
        if let Some(block) = target {
            if let Some(pos) = self.relocate_block(
                idx,
                block.source_start,
                block.source_end,
                &block.source,
            ) {
                self.focus_block = Some(pos);
            }
        }
    }

    /// Paste over a cross-block selection (its context menu),
    /// smart-paste aware like Ctrl+V.
    pub fn context_paste_selection(&mut self, ctx: &Context) {
        if !self.smart_paste_if_html(ctx) {
            self.edit_paste();
        }
    }

    /// Context-menu Select All: the whole document (an
    /// in-progress block edit is flushed first so the
    /// selection covers the text the user sees).
    pub fn context_select_all(&mut self) {
        if self.editing.is_some() {
            self.flush_pending_edits();
        }
        self.preview_select_all = true;
        self.doc_sel = None;
    }

    /// Smart paste (Typora §5): if the clipboard holds HTML, convert
    /// it to Markdown and insert it — in the block being edited, the
    /// source editor, or (Preview, nothing being edited) as a new
    /// block after the focused one. Returns true when it pasted
    /// (the caller then drops the plain-text Paste event, so the
    /// text is not inserted twice). Ctrl+Shift+V never reaches here,
    /// and a paste aimed at another text field (search box,
    /// settings) is left to that field.
    ///
    /// Record a non-document text field's widget id + owning panel
    /// (called every frame it renders; ids are stable).
    pub fn register_other_text_field(&mut self, id: egui::Id, owner: TextFieldOwner) {
        if !self.other_text_fields.contains(&(id, owner)) {
            self.other_text_fields.push((id, owner));
        }
    }

    fn text_field_owner_open(&self, owner: TextFieldOwner) -> bool {
        match owner {
            TextFieldOwner::Sidebar => self.sidebar_open,
            TextFieldOwner::Search => self.search.open,
            TextFieldOwner::QuickOpen => self.qo_open,
            TextFieldOwner::Settings => self.settings_open,
            TextFieldOwner::Dialog => {
                self.rename_target.is_some() || self.new_file_open
            }
            // The label input only exists while its floating bar
            // is shown, and focus on it is checked by widget id.
            TextFieldOwner::CodeLang => true,
        }
    }

    /// Is a text field other than the document editors actually
    /// focused right now? Judged by the real egui focus id against
    /// the registered fields (whose panel must still be open), not
    /// by panel-open flags: settings/find open with focus on a
    /// button leaves the clipboard with the document, and closing
    /// the sidebar cannot leave a stale claim behind.
    fn other_text_field_focused(&self, ctx: &Context) -> bool {
        if self.edit_focused || self.source_focused {
            return false;
        }
        let Some(focused) = ctx.memory(|m| m.focused()) else {
            return false;
        };
        if self.doc_editor_ids.contains(&focused) {
            return false;
        }
        if let Some((_, owner)) = self
            .other_text_fields
            .iter()
            .find(|(id, _)| *id == focused)
        {
            return self.text_field_owner_open(*owner);
        }
        // Unregistered text edits (settings DragValue text mode):
        // a focused widget carrying TextEditState is a text field,
        // but only while some panel that could contain it is open.
        egui::text_edit::TextEditState::load(ctx, focused).is_some()
            && (self.settings_open
                || self.search.open
                || self.qo_open
                || self.sidebar_open
                || self.rename_target.is_some()
                || self.new_file_open
                || self.confirm_modal_open())
    }

    fn smart_paste_if_html(&mut self, ctx: &Context) -> bool {
        if self.other_text_field_focused(ctx) {
            return false;
        }
        let Some(md) = smart_paste_markdown(crate::cliphtml::get_html_clipboard().as_deref())
        else {
            return false;
        };
        let md = md.as_str();
        if self.editing.is_some() {
            let pos = self
                .edit_cursor
                .clone()
                .map(|r| r.start)
                .unwrap_or(self.edit_buf.len())
                .min(self.edit_buf.len());
            let wrapped = crate::util::wrap_paste_for_block(&self.edit_buf, pos, md);
            self.insert_at_edit_cursor(&wrapped);
        } else if self.on_source_surface() {
            let pos = self.source_cursor_byte();
            let wrapped = crate::util::wrap_paste_for_block(&self.source_buf, pos, md);
            self.edit_paste_text(&wrapped);
        } else if matches!(self.view, ViewMode::Preview) {
            self.edit_paste_text(md);
        } else {
            return false;
        }
        self.status_msg = self.t("msg.smart_pasted");
        true
    }

    /// Open a clicked Preview link: internal anchors jump, external
    /// URLs go to the system handler, relative Markdown files open
    /// in OpenMD, unsafe schemes are refused.
    pub fn open_link(&mut self, ctx: &Context, url: &str) {
        match classify_link(url) {
            LinkAction::Anchor(anchor) => {
                self.jump_to_anchor(&anchor);
            }
            LinkAction::External(url) => {
                ctx.open_url(egui::OpenUrl::new_tab(url));
            }
            LinkAction::Relative(rel) => {
                let (rel_path, fragment) = match rel.split_once('#') {
                    Some((p, f)) => (p.to_string(), Some(f.to_string())),
                    None => (rel.clone(), None),
                };
                let decoded = percent_decode(&rel_path);
                let doc_dir = self.doc_dir();
                let target = match &doc_dir {
                    Some(dir) => dir.join(&decoded),
                    None => PathBuf::from(&decoded),
                };
                if !target.exists() {
                    let reason = self.t("msg.link_target_missing");
                    self.status_msg = self.tf(
                        "msg.open_failed_path",
                        &[&target.display().to_string(), &reason],
                    );
                    return;
                }
                // Untrusted-document safety: executables are
                // blocked; absolute / UNC / outside-tree / .html
                // targets need explicit confirmation showing the
                // resolved path. Normal relative Markdown and
                // images inside the tree open immediately.
                match link_open_risk(&decoded, &target, doc_dir.as_deref()) {
                    LinkRisk::Safe => self.open_link_target(target, fragment),
                    LinkRisk::Confirm => {
                        self.pending_link_open = Some((target, fragment));
                    }
                    LinkRisk::Blocked => {
                        self.status_msg = self.tf("msg.link_blocked", &[&rel]);
                    }
                }
            }
            LinkAction::Blocked(url) => {
                self.status_msg = self.tf("msg.link_blocked", &[&url]);
            }
        }
    }

    /// Open a local link target that has passed the risk check
    /// (or the user's confirmation): Markdown/text in OpenMD,
    /// everything else with the system handler.
    pub fn open_link_target(&mut self, target: PathBuf, fragment: Option<String>) {
        let ext = target
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if target.is_file() && matches!(ext.as_str(), "md" | "markdown" | "mdown" | "txt") {
            self.load_file(target.clone());
            // other.md#heading: jump once the target is open (if an
            // unsaved-changes dialog holds the load, the jump is
            // skipped rather than applied to the wrong document).
            if self.path.as_ref() == Some(&target) {
                if let Some(fragment) = &fragment {
                    self.jump_to_anchor(fragment);
                }
            }
        } else if let Err(e) = open_in_system(&target) {
            self.status_msg =
                self.tf("msg.open_failed_path", &[&target.display().to_string(), &e]);
        }
    }

    /// User confirmed the pending local-file link: open it.
    pub fn confirm_pending_link(&mut self) {
        if let Some((target, fragment)) = self.pending_link_open.take() {
            // Re-check at confirm time: the file may have been
            // swapped for an executable since the dialog opened.
            if link_open_risk(
                &target.display().to_string(),
                &target,
                self.doc_dir().as_deref(),
            ) == LinkRisk::Blocked
            {
                self.status_msg =
                    self.tf("msg.link_blocked", &[&target.display().to_string()]);
                return;
            }
            self.open_link_target(target, fragment);
        }
    }

    /// User cancelled the pending local-file link.
    pub fn cancel_pending_link(&mut self) {
        self.pending_link_open = None;
    }

    /// Jump to the heading whose GitHub slug is `anchor` (duplicate
    /// headings get `-1`, `-2`, … suffixes, as on GitHub).
    pub fn jump_to_anchor(&mut self, anchor: &str) -> bool {
        let wanted = percent_decode(anchor).to_ascii_lowercase();
        let headings = self.parsed.headings.clone();
        // Same deduplicated assignment as HTML ids / [toc] / PDF
        // destinations, including slug-vs-suffix collisions.
        let anchors = openmd_markdown::heading_anchors(&headings);
        // Two passes. First the current (shared) slug, with `_`
        // normalised to `-` so anchors written against the old
        // underscore-keeping slug still land. Only if nothing
        // matches, fall back to the full legacy slug the app used
        // before slug unification (punctuation dropped rather than
        // hyphenated: `Don't` -> `dont`, `a.b` -> `ab`, `a & b` ->
        // `a--b`), so pre-unification in-document links keep
        // working without ever shadowing a current-slug match on a
        // later heading. Legacy duplicates take `-1`, `-2`, …
        let legacy_slug = |text: &str| -> String {
            let mut out = String::new();
            for c in text.trim().chars() {
                match c {
                    ' ' | '-' => out.push('-'),
                    '_' => out.push('_'),
                    c if c.is_alphanumeric() => out.extend(c.to_lowercase()),
                    _ => {}
                }
            }
            out.trim_matches('-').to_string()
        };
        for legacy_pass in [false, true] {
            let mut legacy_seen: Vec<String> = Vec::new();
            for (h, candidate) in headings.iter().zip(anchors.iter()) {
                let matched = if legacy_pass {
                    let legacy = legacy_slug(&h.text);
                    let dup = legacy_seen.iter().filter(|s| **s == legacy).count();
                    legacy_seen.push(legacy.clone());
                    wanted == legacy || (dup > 0 && wanted == format!("{legacy}-{dup}"))
                } else {
                    let slug = openmd_markdown::heading_slug(&h.text);
                    let norm = |s: &str| s.replace('_', "-");
                    norm(candidate) == norm(&wanted) || norm(&slug) == norm(&wanted)
                };
                if matched {
                    let map = self.parsed.source_map();
                    if let Some(bi) = map.block_index_at_offset(h.source_start) {
                        self.scroll_to = Some(bi);
                        self.focus_block = Some(bi);
                        return true;
                    }
                }
            }
        }
        false
    }

    // -- export --------------------------------------------------------------

    fn export_default_path(&self, ext: &str) -> PathBuf {
        let stem = self.title_for_path();
        let dir = self
            .config
            .export_folder
            .as_ref()
            .map(PathBuf::from)
            .filter(|d| d.is_dir())
            .or_else(|| self.doc_dir());
        match dir {
            Some(dir) => dir.join(format!("{}.{}", stem, ext)),
            None => PathBuf::from(format!("{}.{}", stem, ext)),
        }
    }

    /// Start the save dialog for an export (async on Windows/Linux).
    fn begin_export_pick(&mut self, ext: &str, filter_name: &str, then: DialogThen) {
        let default_path = self.export_default_path(ext);
        let file_name = default_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let dir = default_path
            .parent()
            .filter(|d| d.is_dir())
            .map(|d| d.to_path_buf());
        let filter_name = filter_name.to_string();
        let ext = ext.to_string();
        self.run_native_dialog(then, move || {
            let mut dialog = rfd::FileDialog::new()
                .set_file_name(file_name)
                .add_filter(&filter_name, &[&ext]);
            if let Some(dir) = dir {
                dialog = dialog.set_directory(dir);
            }
            DialogReply::File(dialog.save_file())
        });
    }

    /// Export-target guards shared by HTML/PDF/Pandoc: never
    /// overwrite the source .md itself, and never race another
    /// export writing the same path. Returns the claim guard to
    /// hold for the write (PDF claims inside its worker instead,
    /// so it passes `claim = false` and only checks here).
    fn check_export_target(
        &mut self,
        out: &std::path::Path,
        claim: bool,
    ) -> Option<Option<crate::export::ExportTargetGuard>> {
        if let Some(src) = &self.path {
            if crate::export::same_file_path(src, out) {
                self.status_msg = self.t("msg.export_target_is_source");
                return None;
            }
        }
        if claim {
            match crate::export::try_claim_export_target(out) {
                Some(guard) => Some(Some(guard)),
                None => {
                    self.status_msg =
                        self.tf("msg.export_target_busy", &[&out.display().to_string()]);
                    None
                }
            }
        } else {
            Some(None)
        }
    }

    fn record_last_export(&mut self, kind: &str, writer: Option<&str>, out: &std::path::Path) {
        self.config.last_export_kind = Some(kind.to_string());
        self.config.last_export_writer = writer.map(|w| w.to_string());
        self.config.last_export_path = Some(out.to_string_lossy().to_string());
        #[cfg(not(test))]
        self.persist_config();
    }

    fn html_export_options(&self) -> openmd_markdown::HtmlExportOptions {
        openmd_markdown::HtmlExportOptions {
            sanitize_html: self.config.html_sanitize,
            lang: self.config.language.clone(),
            viewport: true,
        }
    }

    fn pdf_options(&self) -> crate::export::PdfOptions {
        crate::export::PdfOptions {
            doc_dir: self.doc_dir(),
            theme: self.theme.clone(),
            include_styles: self.config.pdf_include_styles,
            page_size: self.config.pdf_page_size.clone(),
            margin_mm: self.config.pdf_margin_mm,
            page_numbers: self.config.pdf_page_numbers,
            header: self.config.pdf_header.clone(),
            footer: self.config.pdf_footer.clone(),
            ..Default::default()
        }
    }

    pub fn do_export_html(&mut self) {
        self.do_export_html_styled(true);
    }

    /// HTML without theme styles (Typora "HTML (without styles)").
    pub fn do_export_html_plain(&mut self) {
        self.do_export_html_styled(false);
    }

    fn do_export_html_styled(&mut self, styled: bool) {
        self.flush_pending_edits_preserving();
        self.begin_export_pick("html", "HTML", DialogThen::ExportHtml { styled });
    }

    fn export_html_to(&mut self, out: &std::path::Path, styled: bool) {
        let Some(_guard) = self.check_export_target(out, true) else {
            return;
        };
        let css = if styled {
            crate::export::html_export_css(&self.theme, &self.config)
        } else {
            String::new()
        };
        let title = self.title();
        let text = self.text.clone();
        let parsed = self.parsed.clone();
        let doc_dir = self.doc_dir();
        match crate::export::export_html_file(
            &title,
            &text,
            &self.ext,
            &css,
            &parsed,
            doc_dir.as_deref(),
            out,
            crate::export::HtmlImageMode::from_config(&self.config.html_image_mode),
            &self.html_export_options(),
            self.theme.dark,
            styled,
        ) {
            Ok(warnings) => {
                self.record_last_export(if styled { "html" } else { "html-plain" }, None, out);
                let exported = self.tf("msg.exported_html", &[&out.display().to_string()]);
                self.status_msg = if warnings.is_empty() {
                    exported
                } else {
                    format!("{exported} ({})", warnings.join("; "))
                };
            }
            Err(e) => self.status_msg = self.tf("msg.export_html_failed", &[&self.localize_detail(&e)]),
        }
    }

    pub fn do_export_png(&mut self) {
        self.flush_pending_edits_preserving();
        self.begin_export_pick("png", "PNG", DialogThen::ExportPng);
    }

    fn export_png_to(&mut self, out: &std::path::Path) {
        let Some(_guard) = self.check_export_target(out, true) else {
            return;
        };
        let parsed = self.parsed.clone();
        let doc_dir = self.doc_dir();
        match crate::export::export_png_doc(&parsed, out, doc_dir.as_deref()) {
            Ok(()) => {
                self.record_last_export("png", None, out);
                self.status_msg = self.tf("msg.exported_png", &[&out.display().to_string()]);
            }
            Err(e) => self.status_msg = self.tf("msg.export_png_failed", &[&self.localize_detail(&e)]),
        }
    }

    /// Print: render the PDF export to a temp file and send it to
    /// the system printer (or open it for printing where no print
    /// command exists).
    pub fn do_print(&mut self) {
        self.flush_pending_edits_preserving();
        let dir = crate::config::private_temp_dir("openmd-print");
        if std::fs::create_dir_all(&dir).is_err() {
            self.status_msg = self.t("msg.print_failed");
            return;
        }
        let out = dir.join(format!("{}.pdf", self.title_for_path()));
        let opts = self.pdf_options();
        let title = self.title();
        let parsed = self.parsed.clone();
        match crate::export::export_pdf_doc(&title, &parsed, &out, &opts)
            .and_then(|_| crate::export::print_pdf_file(&out))
        {
            Ok(note) => self.status_msg = note,
            Err(e) => self.status_msg = self.tf("msg.print_failed_detail", &[&self.localize_detail(&e)]),
        }
    }

    /// Export with Previous: repeat the last export (kind, writer
    /// and target path) without a dialog.
    pub fn do_export_previous(&mut self) {
        self.flush_pending_edits_preserving();
        let (Some(kind), Some(path)) = (
            self.config.last_export_kind.clone(),
            self.config.last_export_path.clone(),
        ) else {
            self.status_msg = self.t("msg.no_previous_export");
            return;
        };
        let out = PathBuf::from(path);
        match kind.as_str() {
            "html" => self.export_html_to(&out, true),
            "html-plain" => self.export_html_to(&out, false),
            "png" => self.export_png_to(&out),
            "pdf" => self.export_pdf_to(out),
            "pandoc" => {
                let writer = self.config.last_export_writer.clone().unwrap_or_default();
                let ext = out.extension().and_then(|e| e.to_str()).unwrap_or("").to_string();
                self.export_pandoc_to(&writer, &ext, &out);
            }
            _ => self.status_msg = self.t("msg.no_previous_export"),
        }
    }

    pub fn do_export_pdf(&mut self) {
        if self.pdf_export_job.is_some() {
            return; // one export at a time; progress is in the status bar
        }
        self.flush_pending_edits_preserving();
        self.begin_export_pick("pdf", "PDF", DialogThen::ExportPdf);
    }

    fn export_pdf_to(&mut self, out: PathBuf) {
        if self.pdf_export_job.is_some() {
            return;
        }
        if self.check_export_target(&out, false).is_none() {
            return;
        }
        // Recorded in poll_pdf_export on success only: a failed
        // or cancelled export must not become the "previous" one.
        let opts = self.pdf_options();
        let title = self.title();
        let parsed = self.parsed.clone();
        let (tx, rx) = std::sync::mpsc::channel::<PdfExportMsg>();
        let out_thread = out.clone();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_thread = cancel.clone();
        std::thread::spawn(move || {
            let tx_progress = tx.clone();
            let last_pct = std::sync::atomic::AtomicUsize::new(usize::MAX);
            let progress = move |f: f32| {
                let pct = (f * 100.0) as usize;
                if last_pct.swap(pct, std::sync::atomic::Ordering::Relaxed) != pct {
                    let _ = tx_progress.send(PdfExportMsg::Progress(f));
                }
            };
            let result = crate::export::export_pdf_doc_cancellable(
                &title,
                &parsed,
                &out_thread,
                &opts,
                Some(&progress),
                Some(cancel_thread),
            );
            let _ = tx.send(PdfExportMsg::Done(result));
        });
        self.status_msg = format!("{}… 0%", self.t("file.export_pdf"));
        self.pdf_export_job = Some(PdfExportJob { rx, out, cancel });
    }

    /// Cancel the running background PDF export (status-bar button).
    pub fn cancel_pdf_export(&mut self) {
        if let Some(job) = &self.pdf_export_job {
            job.cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
            self.status_msg = self.t("msg.export_pdf_cancelled");
        }
    }

    /// Drain background PDF-export messages; called every frame.
    fn poll_pdf_export(&mut self, ctx: &Context) {
        let Some(job) = &self.pdf_export_job else {
            return;
        };
        let mut done: Option<Result<Option<String>, String>> = None;
        loop {
            match job.rx.try_recv() {
                Ok(PdfExportMsg::Progress(f)) => {
                    self.status_msg =
                        format!("{}… {}%", self.t("file.export_pdf"), (f * 100.0) as u32);
                }
                Ok(PdfExportMsg::Done(result)) => {
                    done = Some(result);
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    done = Some(Err("export thread died".to_string()));
                    break;
                }
            }
        }
        match done {
            Some(result) => {
                let job = self.pdf_export_job.take().unwrap();
                match result {
                    Ok(warning) => {
                        self.record_last_export("pdf", None, &job.out);
                        let exported =
                            self.tf("msg.exported_pdf", &[&job.out.display().to_string()]);
                        // Post-processing failure (links/outline/
                        // metadata dropped) is surfaced, not hidden
                        // behind an unqualified success.
                        self.status_msg = match warning {
                            Some(w) => format!("{exported} ({w})"),
                            None => exported,
                        };
                    }
                    Err(e) if e == crate::export::EXPORT_CANCELLED => {
                        self.status_msg = self.t("msg.export_pdf_cancelled");
                    }
                    Err(e) => {
                        self.status_msg = self.tf("msg.export_pdf_failed", &[&self.localize_detail(&e)]);
                    }
                }
            }
            None => ctx.request_repaint_after(Duration::from_millis(100)),
        }
    }

    /// Export via Pandoc (File → Export with Pandoc): internal AST →
    /// Pandoc JSON → target format. When Pandoc is missing, show the
    /// install instructions instead of failing silently.
    pub fn do_export_pandoc(&mut self, writer: &str, ext: &str) {
        self.flush_pending_edits_preserving();
        if !crate::pandoc::pandoc_available() {
            self.pandoc_notice = Some(self.t("dlg.pandoc_missing_body"));
            self.status_msg = self.t("msg.pandoc_missing");
            return;
        }
        self.begin_export_pick(
            ext,
            writer,
            DialogThen::ExportPandoc {
                writer: writer.to_string(),
                ext: ext.to_string(),
            },
        );
    }

    fn export_pandoc_to(&mut self, writer: &str, _ext: &str, out: &std::path::Path) {
        if !crate::pandoc::pandoc_available() {
            self.pandoc_notice = Some(self.t("dlg.pandoc_missing_body"));
            self.status_msg = self.t("msg.pandoc_missing");
            return;
        }
        let Some(_guard) = self.check_export_target(out, true) else {
            return;
        };
        // Relative images resolve against the document's directory
        // (None when unsaved: the exporter falls back to the target
        // directory), never against the process cwd.
        let doc_dir = self
            .path
            .as_deref()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf());
        match crate::pandoc::export_via_pandoc_with_options(
            &self.parsed,
            &self.title(),
            writer,
            out,
            doc_dir.as_deref(),
            self.config.html_sanitize,
        ) {
            Ok(warnings) => {
                self.record_last_export("pandoc", Some(writer), out);
                let exported =
                    self.tf("msg.pandoc_exported", &[writer, &out.display().to_string()]);
                // Surface Pandoc warnings (e.g. an image that could
                // not be fetched) instead of silently dropping them.
                self.status_msg = if warnings.is_empty() {
                    exported
                } else {
                    format!("{} ({})", exported, warnings.join("; "))
                };
            }
            Err(e) => self.status_msg = self.tf("msg.pandoc_export_failed", &[&self.localize_detail(&e)]),
        }
    }

    /// Import via Pandoc (File → Import with Pandoc): pick a file of
    /// one format, convert it to Markdown, and open the result as a new
    /// `.md` file next to the source (never overwriting: `-1`, `-2`, …).
    pub fn do_import_pandoc(&mut self, exts: &[&str]) {
        // Nothing touches the editor or the disk until the user has
        // actually picked a file: cancelling the file dialog (or
        // Pandoc being missing) must not kick them out of the block
        // they were editing or leave a draft behind.
        if !crate::pandoc::pandoc_available() {
            self.pandoc_notice = Some(self.t("dlg.pandoc_missing_body"));
            self.status_msg = self.t("msg.pandoc_missing");
            return;
        }
        let filter_exts: Vec<String> = exts.iter().map(|e| (*e).to_string()).collect();
        self.run_native_dialog(DialogThen::ImportPandoc, move || {
            let refs: Vec<&str> = filter_exts.iter().map(|s| s.as_str()).collect();
            DialogReply::File(
                rfd::FileDialog::new()
                    .add_filter("Pandoc import", &refs)
                    .pick_file(),
            )
        });
    }

    /// Import one file via Pandoc (dialog, drag-and-drop, …).
    pub fn do_import_pandoc_path(&mut self, path: PathBuf) {
        if !crate::pandoc::pandoc_available() {
            self.pandoc_notice = Some(self.t("dlg.pandoc_missing_body"));
            self.status_msg = self.t("msg.pandoc_missing");
            return;
        }
        // Commit in-progress typing (keeping the editor open on the
        // same block if the import is later cancelled at the
        // unsaved-changes confirmation) and keep a recovery draft.
        self.flush_pending_edits_preserving();
        self.write_draft();
        // Extracted images land in assets/ next to the source file,
        // which is also where the imported .md is written below.
        let target_dir = path.parent().map(|p| p.to_path_buf());
        match crate::pandoc::import_via_pandoc(&path, target_dir.as_deref()) {
            Ok((md, warnings)) => {
                if self.config.confirm_on_exit && self.modified {
                    // Hold the converted import behind the same
                    // Save/Discard/Cancel confirmation as Open/New:
                    // the .md is only written once the user decides,
                    // so Cancel leaves no orphan document (extracted
                    // assets/ images, written during conversion, are
                    // the one residue).
                    self.pending_doc_action = Some(PendingDocAction::ImportPandoc {
                        source: path,
                        md,
                        warnings,
                    });
                } else {
                    self.finish_pandoc_import(&path, &md, &warnings);
                }
            }
            Err(e) => self.status_msg = self.tf("msg.pandoc_import_failed", &[&self.localize_detail(&e)]),
        }
    }

    /// Write a converted Pandoc import to a new `.md` next to the
    /// source (never overwriting: `-2`, `-3`, …) and open it. The
    /// caller has already passed the unsaved-changes gate (or the
    /// user just confirmed Discard/Save), so this loads directly
    /// instead of re-arming the confirmation. Pandoc warnings are
    /// appended to the status message, as on export.
    fn finish_pandoc_import(
        &mut self,
        path: &std::path::Path,
        md: &str,
        warnings: &[String],
    ) {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "imported".to_string());
        let dir = path.parent().map(|p| p.to_path_buf());
        let mut out = match &dir {
            Some(d) => d.join(format!("{}.md", stem)),
            None => PathBuf::from(format!("{}.md", stem)),
        };
        let mut n = 1;
        while out.exists() {
            n += 1;
            out = match &dir {
                Some(d) => d.join(format!("{}-{}.md", stem, n)),
                None => PathBuf::from(format!("{}-{}.md", stem, n)),
            };
        }
        match std::fs::write(&out, md) {
            Ok(()) => {
                self.load_file_inner(out.clone());
                let imported = self.tf(
                    "msg.pandoc_imported",
                    &[&path.display().to_string(), &out.display().to_string()],
                );
                self.status_msg = if warnings.is_empty() {
                    imported
                } else {
                    format!("{} ({})", imported, warnings.join("; "))
                };
            }
            Err(e) => {
                self.status_msg = self.tf("msg.pandoc_import_failed", &[&self.localize_detail(&e.to_string())])
            }
        }
    }

    pub fn insert_image_dialog(&mut self) {
        // Multi-select: every picked image is inserted in order.
        self.run_native_dialog(DialogThen::InsertImages, || {
            DialogReply::Files(
                rfd::FileDialog::new()
                    .add_filter(
                        "Images",
                        &["png", "jpg", "jpeg", "gif", "webp", "svg", "svgz", "bmp", "avif"],
                    )
                    .pick_files(),
            )
        });
        // Each image lands in its own paragraph (see
        // insert_image_file_inner), the last one stays in edit mode.
    }

    /// True when the block being edited is a lone image paragraph:
    /// inserting another image then starts a new paragraph after it
    /// instead of gluing two images into one block (multi-select /
    /// multi-drop insert one image per paragraph).
    fn editing_lone_image(&self) -> bool {
        if self.editing.is_none() {
            return false;
        }
        let t = self.edit_buf.trim();
        t.starts_with("![") && t.contains("](") && t.ends_with(')')
    }

    fn insert_snippet(&mut self, snippet: &str) {
        if self.editing.is_some() && !self.editing_lone_image() {
            self.flush_pending_edits_preserving();
            self.insert_at_edit_cursor(snippet);
        } else {
            // Not editing: a new paragraph after the current block
            // (last focused, else document end), opened for editing
            // — not silently appended to the document end.
            self.insert_block_after_current(snippet, snippet.len(), true);
        }
    }

    /// Insert an image URL from the clipboard (Typora: paste an
    /// image link). Accepts http(s) URLs; the alt text is the file
    /// stem when the URL path has one.
    pub fn insert_clipboard_image_url(&mut self) {
        let text = arboard::Clipboard::new()
            .and_then(|mut c| c.get_text())
            .unwrap_or_default();
        let Some(url) = clipboard_image_url(&text) else {
            self.status_msg = self.t("msg.no_image_url_in_clipboard");
            return;
        };
        // Known image extension: no network needed, insert now.
        // Anything else is verified on a background thread (B2:
        // the HEAD check used to block the UI thread for up to
        // ~6 s, following redirects anywhere).
        if image_url_has_image_extension(&url) {
            self.insert_image_url_snippet(&url);
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let job_url = url.clone();
        let spawned = std::thread::Builder::new()
            .name("openmd-image-url".to_string())
            .spawn(move || {
                let result = verify_image_url(&job_url);
                let _ = tx.send((job_url, result));
            });
        match spawned {
            Ok(_) => {
                self.image_url_job = Some((self.doc_identity, rx));
                self.status_msg = self.t("msg.image_url_checking");
            }
            Err(_) => {
                self.status_msg = self.tf(
                    "msg.image_url_rejected",
                    &["could not start verification"],
                );
            }
        }
    }

    fn insert_image_url_snippet(&mut self, url: &str) {
        let alt = url
            .split(['?', '#'])
            .next()
            .unwrap_or(url)
            .rsplit('/')
            .next()
            .and_then(|f| f.rsplit_once('.').map(|(stem, _)| stem.to_string()))
            .filter(|stem| !stem.is_empty())
            .unwrap_or_else(|| "image".to_string());
        let snippet = crate::images::image_markdown(&alt, url);
        self.insert_snippet(&snippet);
        self.status_msg = self.t("msg.image_url_inserted");
    }

    /// Drain the background image-URL verification (B2).
    fn poll_image_url_job(&mut self, ctx: &Context) {
        let Some((identity, rx)) = &self.image_url_job else {
            return;
        };
        if *identity != self.doc_identity {
            // Document switched while checking: never insert
            // into the new document.
            self.image_url_job = None;
            return;
        }
        if self.confirm_modal_open() {
            ctx.request_repaint_after(Duration::from_millis(200));
            return;
        }
        match rx.try_recv() {
            Ok((url, Ok(true))) => {
                self.image_url_job = None;
                self.insert_image_url_snippet(&url);
            }
            Ok((_, Ok(false))) => {
                self.image_url_job = None;
                self.status_msg = self.tf(
                    "msg.image_url_rejected",
                    &["the URL does not point to an image"],
                );
            }
            Ok((_, Err(reason))) => {
                self.image_url_job = None;
                self.status_msg =
                    self.tf("msg.image_url_rejected", &[&reason]);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.image_url_job = None;
                self.status_msg = self.tf(
                    "msg.image_url_rejected",
                    &["verification thread died"],
                );
            }
        }
    }

    /// Upload through the configured uploader (PicGo or a custom
    /// command).
    fn upload_image(&self, path: &std::path::Path) -> Result<String, String> {
        if self.config.image_uploader.eq_ignore_ascii_case("custom") {
            upload_via_custom_command(&self.config.image_uploader_command, path)
        } else {
            upload_via_picgo(path)
        }
    }

    /// Upload every local image referenced by the document and
    /// rewrite the references to the returned URLs. Remote/data
    /// images and code samples are untouched; failures keep the
    /// local reference and are reported.
    pub fn upload_all_local_images(&mut self) {
        self.flush_pending_edits_preserving();
        let refs = find_local_image_refs(&self.text);
        if refs.is_empty() {
            self.status_msg = self.t("msg.no_local_images");
            return;
        }
        let doc_dir = self.doc_dir();
        let root_url = self.parsed.front_matter.root_url.clone();
        let mut uploaded: std::collections::HashMap<String, String> = Default::default();
        let mut failures: Vec<String> = Vec::new();
        // Each distinct destination is attempted once: a repeated
        // reference must not re-upload (or re-report a failure).
        let mut seen: std::collections::HashSet<String> = Default::default();
        for (_, dest) in &refs {
            if !seen.insert(dest.clone()) {
                continue;
            }
            let resolved = crate::images::ImageCache::resolve(
                doc_dir.as_deref(),
                root_url.as_deref(),
                dest,
            )
            .filter(|p| p.is_file());
            match resolved {
                // Extension + magic must agree: never upload an
                // arbitrary local file a document calls an image.
                Some(path) if !crate::images::validate_image_file(&path) => {
                    failures.push(format!("{dest}: not an image file"));
                }
                Some(path) => match self.upload_image(&path) {
                    Ok(url) => {
                        uploaded.insert(dest.clone(), url);
                    }
                    Err(e) => failures.push(format!("{dest}: {e}")),
                },
                None => failures.push(format!("{dest}: file not found")),
            }
        }
        if !uploaded.is_empty() {
            let mut text = self.text.clone();
            // Replace destination ranges back-to-front so offsets hold.
            let mut ranges: Vec<(std::ops::Range<usize>, String)> = refs
                .iter()
                .filter_map(|(range, dest)| {
                    uploaded.get(dest).map(|url| {
                        let image = crate::images::image_markdown("", url);
                        let dest_md = image
                            .strip_prefix("![](")
                            .and_then(|r| r.strip_suffix(')'))
                            .unwrap_or(url)
                            .to_string();
                        (range.clone(), dest_md)
                    })
                })
                .collect();
            ranges.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
            for (range, replacement) in ranges {
                text.replace_range(range, &replacement);
            }
            let len = self.text.len();
            self.commit_range(0..len, &text);
        }
        self.status_msg = if failures.is_empty() {
            self.tf("msg.images_uploaded", &[&uploaded.len().to_string()])
        } else {
            self.tf(
                "msg.images_upload_partial",
                &[&uploaded.len().to_string(), &failures.join("; ")],
            )
        };
    }

    /// The configured copy-images-to folder (YAML
    /// `typora-copy-images-to` wins over the config folder) and its
    /// resolved target directory, with `${filename}` expanded to the
    /// document stem. `None` when no folder is configured or the
    /// document has no directory yet.
    fn copy_images_target(&self) -> Option<(String, PathBuf)> {
        let folder = self
            .parsed
            .front_matter
            .copy_images_to
            .clone()
            .or_else(|| self.config.image_copy_to_folder.clone())?;
        let dir = self.doc_dir()?;
        let expanded = crate::images::expand_filename_var(&folder, &self.title_for_path());
        let target = if PathBuf::from(&expanded).is_absolute() {
            PathBuf::from(&expanded)
        } else {
            dir.join(&expanded)
        };
        Some((folder, target))
    }

    /// Insert an image file as Markdown, applying the image settings:
    /// copy to folder (YAML `typora-copy-images-to` wins over the config
    /// folder), relative path, and PicGo upload when enabled.
    pub fn insert_image_file(&mut self, path: PathBuf) {
        self.insert_image_file_inner(path, false, None);
    }

    /// `already_placed`: the file was created by paste directly at its
    /// final location — copying it again would leave an orphan twin
    /// (the old paste flow wrote the PNG into the document root and
    /// then copied it into assets/, leaving both). Returns the
    /// display path/URL written into the Markdown.
    fn insert_image_file_inner(&mut self, path: PathBuf, already_placed: bool, cleanup_on_upload: Option<PathBuf>) -> String {
        if self.editing.is_some() {
            // Commit uncommitted typing first (editor stays open,
            // cursor restored): the copy-images YAML commit below
            // rewrites the document and would otherwise orphan the
            // edit buffer — typing lost, image appended at the end.
            self.flush_pending_edits_preserving();
        } else {
            // Placeholder / source-debounce text must land in the
            // document before the image append commits over it.
            self.flush_pending_edits();
        }
        let alt = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "image".to_string());
        // 1. Copy into the images folder when configured. The copy
        // never truncates the source (dest == src is a no-op) and
        // never silently overwrites a different same-named file (it
        // lands at pic-1.png instead); see images::copy_image_to_folder.
        let mut final_path = path.clone();
        if let Some((folder, target_dir)) = self.copy_images_target() {
            if already_placed {
                if path.parent() == Some(target_dir.as_path())
                    && self.config.image_copy_to_folder.is_some()
                {
                    self.ensure_copy_images_to_yaml(&folder);
                }
            } else {
                match crate::images::copy_image_to_folder(&path, &target_dir) {
                    Ok(dest) => {
                        final_path = dest;
                        if self.config.image_copy_to_folder.is_some() {
                            self.ensure_copy_images_to_yaml(&folder);
                        }
                    }
                    Err(e) => {
                        self.status_msg = self.tf("msg.image_copy_failed", &[&e.to_string()]);
                    }
                }
            }
        }
        // 2. Display path: relative when the setting is on.
        let mut display = final_path.to_string_lossy().to_string();
        if self.config.image_use_relative_path {
            if let Some(dir) = self.doc_dir() {
                // `../` segments included: images outside the
                // document directory stay relative (movable doc).
                if let Some(rel) = crate::images::relative_path(&dir, &final_path) {
                    display = rel.to_string_lossy().replace('\\', "/");
                }
            }
        }
        // 3. Insert the Markdown with the local path right away:
        // at the edit cursor while typing in a text block, else as
        // a new paragraph after the current block (last focused,
        // else document end), opened for editing.
        let snippet = crate::images::image_markdown(&alt, &display);
        if self.editing.is_some() && !self.editing_lone_image() {
            self.insert_at_edit_cursor(&snippet);
        } else {
            self.insert_block_after_current(&snippet, snippet.len(), true);
        }
        // 4. PicGo upload in the background; on success the local
        // reference is rewritten to the remote URL (poll_picgo).
        if self.config.image_upload_on_insert {
            let (tx, rx) = std::sync::mpsc::channel();
            let upload_path = final_path.clone();
            let uploader = self.config.image_uploader.clone();
            let uploader_command = self.config.image_uploader_command.clone();
            std::thread::spawn(move || {
                let result = if uploader.eq_ignore_ascii_case("custom") {
                    upload_via_custom_command(&uploader_command, &upload_path)
                } else {
                    upload_via_picgo(&upload_path)
                };
                let _ = tx.send(result);
            });
            self.picgo_jobs.push(PicGoJob {
                rx,
                reference: display.clone(),
                cleanup: cleanup_on_upload,
                doc_identity: self.doc_identity,
            });
        }
        display
    }

    /// Drain finished PicGo uploads; called every frame. Success
    /// rewrites the local reference to the remote URL (outside code
    /// spans/fences); failure keeps the local path and says so.
    fn poll_picgo(&mut self, ctx: &Context) {
        if self.picgo_jobs.is_empty() {
            return;
        }
        let mut i = 0;
        while i < self.picgo_jobs.len() {
            match self.picgo_jobs[i].rx.try_recv() {
                Ok(result) => {
                    let job = self.picgo_jobs.remove(i);
                    if job.doc_identity != self.doc_identity {
                        // Document switched while uploading: never
                        // rewrite the new document, never delete
                        // the local file on its behalf.
                        continue;
                    }
                    match result {
                        Ok(url) => {
                            // Flush uncommitted typing first (v19):
                            // the reference may live in the block
                            // being edited (or the Source buffer),
                            // where `self.text` does not have it
                            // yet — rewriting then reopening the
                            // editor used to lose that typing and
                            // keep the local path.
                            let resume =
                                self.editing.map(|idx| (idx, self.edit_cursor.clone()));
                            self.flush_pending_edits();
                            let (new_text, replaced) =
                                replace_reference_outside_code(&self.text, &job.reference, &url);
                            if replaced > 0 {
                                self.commit_whole(&new_text);
                                if let Some((idx, cursor)) = resume {
                                    self.reopen_editing(idx, cursor);
                                }
                                self.pending_pasted_images
                                    .retain(|(_, d)| d != &job.reference);
                                if let Some(cleanup) = &job.cleanup {
                                    let _ = std::fs::remove_file(cleanup);
                                }
                                self.status_msg = self.t("msg.picgo_uploaded");
                            } else {
                                // Reference was edited/deleted meanwhile:
                                // keep the local file and surface the
                                // uploaded URL instead of claiming
                                // the rewrite happened.
                                if let Some((idx, cursor)) = resume {
                                    self.reopen_editing(idx, cursor);
                                }
                                self.status_msg = self.tf(
                                    "msg.picgo_uploaded_unreferenced",
                                    &[&url],
                                );
                            }
                        }
                        Err(e) => {
                            self.status_msg =
                                self.tf("msg.picgo_failed", &[&self.localize_detail(&e.to_string())]);
                        }
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => i += 1,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.picgo_jobs.remove(i);
                }
            }
        }
        if !self.picgo_jobs.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    /// Make sure the document's YAML front matter carries
    /// `typora-copy-images-to: {folder}` (insert the key, or prepend a
    /// YAML block when there is none). Skipped for unsaved documents.
    fn ensure_copy_images_to_yaml(&mut self, folder: &str) {
        if self.path.is_none() {
            return;
        }
        // The YAML commit clears the block editor; remember it so
        // inserting an image mid-edit keeps editing the same block
        // (shifted by one when a YAML block is prepended).
        let resume = self.editing.map(|idx| (idx, self.edit_cursor.clone()));
        if let Some(block) = self.parsed.blocks.first().cloned() {
            if matches!(block.kind, openmd_markdown::BlockKind::Yaml) {
                let src = block.source.clone();
                let range = block.source_start..block.source_end;
                let mut lines: Vec<String> = src.lines().map(|l| l.to_string()).collect();
                let mut found = false;
                for line in lines.iter_mut().skip(1) {
                    if line.trim() == "---" {
                        break;
                    }
                    // Top-level key only: an indented one belongs
                    // to a nested mapping.
                    if line.starts_with("typora-copy-images-to:") {
                        *line = format!("typora-copy-images-to: {}", folder);
                        found = true;
                        break;
                    }
                }
                if !found {
                    let pos = lines.len().saturating_sub(1);
                    lines.insert(pos, format!("typora-copy-images-to: {}", folder));
                }
                let new_source = lines.join("\n");
                if new_source != src {
                    self.commit_range(range, &new_source);
                }
                if let Some((idx, cursor)) = resume {
                    self.reopen_editing(idx, cursor);
                }
                return;
            }
        }
        let yaml = format!("---\ntypora-copy-images-to: {}\n---\n\n", folder);
        self.commit_range(0..0, &yaml);
        if let Some((idx, cursor)) = resume {
            self.reopen_editing(idx + 1, cursor);
        } else if let Some(idx) = self.focus_block {
            // The prepended YAML block shifted every block down one;
            // keep the focus (insert anchor) on the same block.
            self.focus_block = Some(idx + 1);
        }
    }

    /// Staging directory for images pasted into an unsaved document.
    /// They live here (referenced by absolute path) only until the
    /// first save migrates them next to the document.
    fn pasted_staging_dir() -> PathBuf {
        // Private (0700, symlink-checked) temp directory: pasted
        // images must not land through a pre-planted symlink at a
        // predictable shared-temp path.
        crate::config::private_temp_dir("openmd-pasted-images")
    }

    /// Paste an image from the clipboard (if the clipboard holds image
    /// data): save it as PNG and insert it. Returns true when an image
    /// was pasted.
    ///
    /// The PNG is written once, directly at its final location: the
    /// copy-images folder when configured, else the document folder —
    /// never both (no orphan twin). For an unsaved document it goes
    /// to the temp staging dir and is tracked in
    /// `pending_pasted_images` for migration on first save.
    pub fn paste_image_if_any(&mut self) -> bool {
        let Ok(mut clip) = arboard::Clipboard::new() else {
            return false;
        };
        let Ok(img) = clip.get_image() else {
            return false;
        };
        // Bound the decode/encode work a clipboard image can cause.
        if img.width.checked_mul(img.height).is_none_or(|px| px > 100_000_000) {
            return false;
        }
        let Some(rgba) = image::RgbaImage::from_raw(
            img.width as u32,
            img.height as u32,
            img.bytes.into_owned(),
        ) else {
            return false;
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let name = format!("pasted-{}.png", stamp);
        let (target_dir, staged) = match self.doc_dir() {
            Some(dir) => {
                let target = self
                    .copy_images_target()
                    .map(|(_, target)| target)
                    .unwrap_or(dir);
                (target, false)
            }
            None => (Self::pasted_staging_dir(), true),
        };
        if std::fs::create_dir_all(&target_dir).is_err() {
            return false;
        }
        let path = crate::images::unique_dest_path(&target_dir, std::ffi::OsStr::new(&name));
        if image::DynamicImage::ImageRgba8(rgba)
            .save_with_format(&path, image::ImageFormat::Png)
            .is_err()
        {
            return false;
        }
        // PicGo runs in the background; when it lands, poll_picgo
        // rewrites the reference and deletes this paste-created file.
        let display =
            self.insert_image_file_inner(path.clone(), !staged, Some(path.clone()));
        if staged && display == path.to_string_lossy() {
            // Referenced by absolute staging path: migrate on save
            // (unless the upload lands first and untracks it).
            self.pending_pasted_images.push((path, display));
        }
        true
    }

    /// Move staged pasted images (see `paste_image_if_any`) next to
    /// the now-saved document — into the copy-images folder when
    /// configured — and rewrite their references in the text. Runs
    /// before the file is written on save, so the document on disk
    /// never points into the temp dir. Also discovers staging
    /// references by scanning the text, which covers untitled-draft
    /// recovery (tracking list lost across restarts) and undo
    /// restoring a deleted reference. Entries whose reference is gone
    /// or whose copy fails stay tracked for a later save.
    fn migrate_pasted_images(&mut self) {
        let Some(dir) = self.doc_dir() else {
            return;
        };
        let staging_prefix = format!("{}/", Self::pasted_staging_dir().to_string_lossy());
        if self.pending_pasted_images.is_empty() && !self.text.contains(&staging_prefix) {
            return;
        }
        // Collect (staging file, reference as written) pairs: tracked
        // ones first, then any staging paths found in the text.
        let mut entries: Vec<(PathBuf, String)> =
            std::mem::take(&mut self.pending_pasted_images);
        let mut scan_from = 0;
        while let Some(rel) = self.text[scan_from..].find(&staging_prefix) {
            let start = scan_from + rel;
            let rest = &self.text[start..];
            // Inside <…> the path may contain spaces: end at '>'.
            // Bare, it ends at the first delimiter/whitespace.
            let in_angle = start > 0 && self.text.as_bytes()[start - 1] == b'<';
            let end = if in_angle {
                rest.find('>').unwrap_or(rest.len())
            } else {
                rest.find(|c: char| c == ')' || c == '>' || c == '"' || c.is_whitespace())
                    .unwrap_or(rest.len())
            };
            let reference = rest[..end].to_string();
            if !entries.iter().any(|(_, d)| d == &reference) {
                entries.push((PathBuf::from(&reference), reference));
            }
            scan_from = start + end.max(1);
        }
        let target_dir = self
            .copy_images_target()
            .map(|(_, target)| target)
            .unwrap_or_else(|| dir.clone());
        let mut text = self.text.clone();
        let mut changed = false;
        let mut remaining: Vec<(PathBuf, String)> = Vec::new();
        for (staging_file, reference) in entries {
            // Only a real Markdown reference counts: a mention in
            // a code fence/span neither migrates nor rewrites.
            if replace_reference_outside_code(&text, &reference, &reference).1 == 0 {
                // Reference deleted (undo may bring it back): keep
                // tracking, keep the file.
                remaining.push((staging_file, reference));
                continue;
            }
            match crate::images::copy_image_to_folder(&staging_file, &target_dir) {
                Ok(dest) => {
                    let mut display = dest.to_string_lossy().to_string();
                    if self.config.image_use_relative_path {
                        if let Some(rel) = crate::images::relative_path(&dir, &dest) {
                            display = rel.to_string_lossy().replace('\\', "/");
                        }
                    }
                    let (new_text, replaced) =
                        replace_reference_outside_code(&text, &reference, &display);
                    if replaced > 0 {
                        text = new_text;
                        changed = true;
                    }
                    // The staging file is deliberately NOT deleted:
                    // undo snapshots still reference it, and Ctrl+Z
                    // after save must restore a resolvable image,
                    // not a dead /tmp path. It stays tracked, so a
                    // later save after such an undo re-migrates it
                    // (copy reuses the identical destination). The
                    // temp dir reclaims it eventually.
                    remaining.push((staging_file, reference));
                }
                Err(_) => remaining.push((staging_file, reference)),
            }
        }
        self.pending_pasted_images = remaining;
        if changed {
            // Migration rewrites the document under the editor:
            // keep the user editing the same block (save promised
            // flush-preserving; migration must not kick them out).
            let resume = self.editing.map(|idx| (idx, self.edit_cursor.clone()));
            self.commit_whole(&text);
            if let Some((idx, cursor)) = resume {
                self.reopen_editing(idx, cursor);
            }
        }
    }

    // -- views / search --------------------------------------------------------

    pub fn set_view(&mut self, mode: ViewMode) {
        self.set_view_inner(mode, false);
    }

    fn set_view_inner(&mut self, mode: ViewMode, keyboard: bool) {
        if self.view == mode {
            return;
        }
        // Ctrl+/ and friends: commit whichever editor is active
        // (block edit in Preview, source debounce in Source/Split)
        // instead of dropping it on the floor.
        self.flush_pending_edits();
        self.editing = None;
        self.preview_select_all = false;
        self.doc_sel = None;
        self.sel_drag = None;
        self.sel_suppress_click = false;
        // The switch positions the Source cursor itself; the
        // threshold-crossing sync must not second-guess it with
        // state from before the switch.
        self.source_virtual_last = None;
        self.edit_surface = match mode {
            ViewMode::Preview => EditSurface::Preview,
            ViewMode::Source | ViewMode::Split => EditSurface::Source,
        };
        self.view = mode;
        if matches!(mode, ViewMode::Source | ViewMode::Split) {
            self.set_source_buf(self.text.clone());
            if self.source_virtual() {
                // Virtualized editor: no prev-buffer copy (see
                // note_source_buf_edited). Cursor starts at the
                // top / previous source selection.
                self.prev_source_buf = String::new();
                self.prev_source_version = self.source_version;
                self.vsource.rebuild(&self.source_buf, self.source_version);
                if let Some(sel) = &self.source_sel {
                    // Both ends clamp to the (possibly shorter)
                    // buffer and to char boundaries: a stale
                    // selection from a previous document/edit
                    // must not leave the anchor past the end or
                    // inside a multi-byte char for the paint and
                    // selection code to slice with.
                    let start =
                        crate::vsource::clamp_boundary(&self.source_buf, sel.start);
                    let end = crate::vsource::clamp_boundary(&self.source_buf, sel.end);
                    self.vsource.cursor = end;
                    self.vsource.anchor = (start != end).then_some(start);
                }
            } else {
                self.sync_prev_source_buf();
            }
            self.source_dirty_since = None;
            // Keyboard flow: typing right after Ctrl+/ must land in
            // the source editor, not vanish for lack of focus.
            self.source_focus_requested = true;
        } else {
            // Back to Preview: drop the Source-mode galleys and
            // the previous-buffer copy. A 5 MB source galley is
            // the bulk of Source mode's ~600 MiB PSS growth;
            // holding it (and a second full-text copy) while
            // previewing serves nothing — re-entering Source
            // re-clones and re-lays-out anyway. (egui's own
            // galley cache garbage-collects its reference over
            // the next frames.)
            self.source_galley_cache = None;
            self.source_line_count_cache = None;
            self.source_numbers_cache = None;
            self.source_sel_cache = None;
            self.malloc_trim_countdown = Some(5);
            self.prev_source_buf = String::new();
            // Land on the block under the source cursor, not
            // the document's last block: with no focus block
            // the keyboard path below used to open the editor
            // at the very end of a large document (and the
            // renderer then had to position it), wherever the
            // user actually was in Source.
            let cursor_byte = if self.source_virtual() {
                Some(self.vsource.cursor)
            } else {
                self.source_sel.as_ref().map(|sel| sel.end)
            };
            if let Some(byte) = cursor_byte {
                // Binary search: source_map() would allocate a
                // range per block just for this lookup.
                let byte = byte.min(self.text.len());
                let idx = self
                    .parsed
                    .blocks
                    .partition_point(|b| b.source_start <= byte)
                    .saturating_sub(1);
                if idx < self.parsed.blocks.len() {
                    self.focus_block = Some(idx);
                }
            }
            // Release the source buffer + virtual editor state
            // too (v18): flush_pending_edits above committed any
            // typing, so source_buf == text and Preview never
            // reads it. Repeated Source<->Preview toggles on a
            // large document used to keep every arena alive.
            self.vsource = crate::vsource::VirtualSource::default();
            self.vsource_galleys.1.clear();
            if !self.source_buf.is_empty() {
                self.set_source_buf(String::new());
            }
            self.prev_source_version = self.source_version;
            // Keyboard flow: returning to Preview via Ctrl+/
            // reopens the block editor (focused block, else the
            // last one) so typing continues instead of being
            // silently dropped. Menu/status-bar clicks must not
            // pop an editor open on the last block (I8). An empty
            // document keeps its placeholder editor either way.
            if keyboard && !self.parsed.blocks.is_empty() {
                let idx = self
                    .focus_block
                    .filter(|i| *i < self.parsed.blocks.len())
                    .unwrap_or(self.parsed.blocks.len() - 1);
                self.start_editing(idx);
            }
        }
    }

    /// Status-bar button (mouse): switching back to Preview does
    /// not auto-open a block editor.
    pub fn toggle_source_mode(&mut self) {
        match self.view {
            ViewMode::Preview => self.set_view(ViewMode::Source),
            _ => self.set_view(ViewMode::Preview),
        }
    }

    /// Ctrl+/ (keyboard): returning to Preview reopens the block
    /// editor so typing continues (see set_view_inner).
    pub fn toggle_source_mode_keyboard(&mut self) {
        match self.view {
            ViewMode::Preview => self.set_view_inner(ViewMode::Source, true),
            _ => self.set_view_inner(ViewMode::Preview, true),
        }
    }

    pub fn commit_source(&mut self) {
        if self.source_buf != self.text {
            if self.source_virtual() {
                // One clone (the new `text`); source_buf stays
                // as the editor buffer, line index intact.
                let new = self.source_buf.clone();
                self.commit_whole_owned(new, true);
            } else {
                let new = self.source_buf.clone();
                self.commit_whole(&new);
            }
        }
        self.source_dirty_since = None;
    }

    pub fn jump_to_current_match(&mut self) {
        // In Source/Split the matches were computed over
        // `text`, but uncommitted typing lives in `source_buf`:
        // jumping with stale offsets landed the selection
        // shifted by the typing delta (v19-a). Flush and
        // refresh first, like replace does.
        if matches!(self.view, ViewMode::Source | ViewMode::Split) {
            self.flush_source_buf();
            self.search.refresh(&self.text);
        }
        let Some((s, e)) = self.search.current_match() else {
            return;
        };
        let s = floor_char_boundary(&self.text, s);
        let e = floor_char_boundary(&self.text, e).max(s);
        match self.view {
            ViewMode::Preview => {
                let map = self.parsed.source_map();
                if let Some(bi) = map.block_index_at_offset(s) {
                    self.scroll_to = Some(bi);
                }
            }
            _ if self.source_virtual() => {
                // Byte offsets directly: converting through char
                // counts scanned the whole document twice per
                // jump (and the virtual editor scanned it back).
                self.vsource.anchor = (s != e).then_some(s);
                self.vsource.cursor = e;
                self.vsource.goal_col = None;
                self.vsource.scroll_to_cursor = true;
                self.pending_source_sel = None;
                self.source_sel = Some(s..e);
                self.source_focus_requested = true;
            }
            _ => {
                let start_char = self.text[..s].chars().count();
                let end_char = self.text[..e].chars().count();
                self.pending_source_sel = Some((start_char, end_char));
            }
        }
    }

    pub fn replace_current(&mut self) {
        self.flush_pending_edits();
        self.search.refresh(&self.text.clone());
        if self.search.query.is_empty() {
            return;
        }
        let Some((s, e)) = self.search.current_match() else {
            return;
        };
        let replacement = self.search.replace.clone();
        self.commit_range(s..e, &replacement);
        self.search.refresh(&self.text);
    }

    pub fn replace_all(&mut self) {
        self.flush_pending_edits();
        if self.search.query.is_empty() {
            return;
        }
        let matches = crate::util::find_matches_ex(
            &self.text,
            &self.search.query,
            self.search.case_sensitive,
            self.search.whole_word,
        );
        if matches.is_empty() {
            return;
        }
        let count = matches.len();
        let replacement = self.search.replace.clone();
        let mut out = String::with_capacity(self.text.len());
        let mut cursor = 0usize;
        for (s, e) in matches {
            out.push_str(&self.text[cursor..s]);
            out.push_str(&replacement);
            cursor = e;
        }
        out.push_str(&self.text[cursor..]);
        self.commit_whole(&out);
        self.status_msg = self.tf("msg.replaced", &[&count.to_string()]);
    }

    // -- settings --------------------------------------------------------------

    pub fn apply_config(&mut self, ctx: &Context) {
        self.apply_config_inner(ctx);
        if self.persist_config() {
            self.status_msg = self.t("msg.settings_saved");
        }
        self.reparse();
    }

    /// Apply the current config right now (theme, font, extensions,
    /// language) and persist it — used by the settings panel so every
    /// change takes effect immediately, without a Save button.
    /// Write the current config to disk (menu toggles that mutate
    /// `config` directly call this so they survive a restart).
    ///
    /// The single config-save path (v15): every former
    /// `let _ = save_config(…)` site routes here. A failure is
    /// surfaced in the status bar instead of being swallowed —
    /// a read-only config directory otherwise silently loses
    /// every setting change — de-duplicated so repeated
    /// identical failures do not rewrite the status bar on
    /// every toggle. Returns whether the save succeeded, for
    /// callers that would otherwise overwrite the failure with
    /// a success message.
    pub fn persist_config(&mut self) -> bool {
        // Multi-window merge (v17-c): another window may have changed
        // settings since this window loaded its copy; writing our
        // whole stale copy would revert them. Merge three-way
        // (base = last persisted snapshot) and adopt the result so
        // this window also picks up the other window's changes.
        // Missing/corrupt on disk: there is no other window's
        // state to merge with, and merging against synthesized
        // defaults would revert every untouched setting (B2).
        // Write this window's config as-is instead.
        if self.window_uid != 0 {
            // Secondary windows never own the persisted window
            // state (I3): present the base values so the merge
            // keeps whatever window 0 (or disk) recorded, even
            // if this window's config copy drifted.
            self.config.sidebar_open = self.config_base.sidebar_open;
            self.config.window_width = self.config_base.window_width;
            self.config.window_height = self.config_base.window_height;
            self.config.window_x = self.config_base.window_x;
            self.config.window_y = self.config_base.window_y;
            self.config.window_maximized = self.config_base.window_maximized;
        }
        let merged = match crate::config::load_config_opt().0 {
            Some(disk) => {
                crate::config::merge_config(&self.config_base, &self.config, &disk)
            }
            None => self.config.clone(),
        };
        if merged.theme != self.config.theme {
            self.theme_name = merged.theme.clone();
            self.theme = crate::theme::theme_by_name(&merged.theme);
            self.theme_stamp = crate::user_themes::theme_stamp(&self.theme_name);
        }
        if self.window_uid == 0 && merged.sidebar_open != self.sidebar_open {
            // Adopted sidebar state must sync the runtime flag,
            // or track_window_geometry writes the stale runtime
            // value straight back over the merge (I3).
            self.sidebar_open = merged.sidebar_open;
        }
        if (merged.zoom - self.config.zoom).abs() > f32::EPSILON {
            self.zoom = merged.zoom.clamp(0.5, 3.0);
        }
        // Adopted fields with derived runtime state must sync, or
        // the UI keeps the old language/extensions while config
        // (and the next save) carry the new ones (I6).
        if merged.language != self.config.language {
            self.lang = Lang::from_code(&merged.language);
        }
        let ext_changed = merged.extensions != self.config.extensions;
        if ext_changed {
            self.ext = merged.extensions;
        }
        self.config = merged;
        if ext_changed {
            self.reparse();
        }
        match save_config(&self.config) {
            Ok(()) => {
                self.config_save_error = None;
                self.config_base = self.config.clone();
                true
            }
            Err(e) => {
                let err = e.to_string();
                let msg = self.tf("msg.config_save_failed", &[&err]);
                // De-duplicate only while that failure is still
                // what the status bar shows: if another message
                // has replaced it since, a repeated failure must
                // surface again instead of staying swallowed.
                if self.config_save_error.as_deref() != Some(err.as_str())
                    || self.status_msg != msg
                {
                    self.status_msg = msg;
                    self.config_save_error = Some(err);
                }
                false
            }
        }
    }

    /// Set the editor zoom and persist it.
    pub fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom.clamp(0.5, 3.0);
        self.config.zoom = self.zoom;
        self.persist_config();
    }

    pub fn apply_config_live(&mut self, ctx: &Context) {
        self.apply_config_live_persist(ctx, true);
    }

    fn apply_config_live_persist(&mut self, ctx: &Context, persist: bool) {
        let ext_changed = self.ext != self.config.extensions;
        self.apply_config_inner(ctx);
        if persist {
            self.persist_config();
        }
        // Extension switches change the parse itself (highlight,
        // math, diagrams, callouts…): reparse immediately so the
        // toggle is visible without editing a character first.
        if ext_changed {
            self.reparse();
        }
    }

    fn apply_config_inner(&mut self, ctx: &Context) {
        self.ext = self.config.extensions;
        self.lang = Lang::from_code(&self.config.language);
        self.theme_name = self.config.theme.clone();
        self.theme = theme::theme_by_name(&self.config.theme);
        // The theme was just (re)loaded: refresh the live-reload
        // stamp for the (possibly new) name, or check_theme_reload
        // sees a stale stamp and reloads + drops the highlight
        // cache for nothing (v19 fix2).
        self.theme_stamp = crate::user_themes::theme_stamp(&self.theme_name);
        theme::apply_theme(ctx, &self.theme, self.font_size());
        self.applied_theme = self.theme_name.clone();
        self.applied_font = self.font_size();
    }

    pub fn set_theme(&mut self, name: &str, ctx: &Context) {
        self.config.theme = name.to_string();
        self.apply_config(ctx);
    }
}

// ---------------------------------------------------------------------------
// eframe App
// ---------------------------------------------------------------------------

impl eframe::App for OpenMdApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        let frame_t0 = crate::startup_prof::frame_begin();
        if !self.profiled_first_frame {
            crate::startup_prof::mark("first_update_enter");
        } else if self.config.spellcheck && self.spell.is_pending() {
            // Deferred spellcheck construction (v13): the first
            // frame has painted, so dictionary discovery + engine
            // load no longer sit on the cold-start path. When
            // spellcheck is off this never runs at all.
            crate::startup_prof::mark("spell_lazy_init_start");
            self.spell.ensure_init();
            crate::startup_prof::mark("spell_lazy_init_done");
        }
        // Install the CJK fonts as soon as the background loader finished
        // reading them (no-op once installed).
        crate::cjk_fonts::poll_install(ctx);
        // The user clicked this window's close button: flag it so the
        // multi-window root removes the window (the root viewport
        // closing exits the app on its own).
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.prepare_close() {
                self.close_requested = true;
            } else {
                // Hold the close and ask first (Save / Discard /
                // Cancel, or the external-change conflict).
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        }
        // Keep the native window title in sync with the document.
        let wt = self.window_title();
        if wt != self.applied_viewport_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(wt.clone()));
            self.applied_viewport_title = wt;
        }
        // Focus flags only update while their editor is rendered;
        // clear the one belonging to a hidden surface so clipboard
        // routing never waits on a stale "focused" editor.
        match self.view {
            ViewMode::Preview => self.source_focused = false,
            ViewMode::Source => self.edit_focused = false,
            ViewMode::Split => {}
        }
        if let Some(n) = self.malloc_trim_countdown {
            if n == 0 {
                self.malloc_trim_countdown = None;
                // Return freed arena pages (the dropped Source
                // galley) to the OS; without this PSS stays at
                // the Source-mode high-water mark in Preview.
                #[cfg(target_os = "linux")]
                unsafe {
                    extern "C" {
                        fn malloc_trim(pad: usize) -> i32;
                    }
                    let _ = malloc_trim(0);
                }
            } else {
                self.malloc_trim_countdown = Some(n - 1);
                ctx.request_repaint();
            }
        }
        if !self.sidebar_open {
            // Closing the sidebar must not leave focus claims
            // behind (clipboard routing / tree keys).
            self.sidebar_text_focused = false;
            self.sidebar_focused = false;
        }
        if !self.confirm_modal_open() {
            self.handle_shortcuts(ctx);
        }
        // Drag-and-drop: image files are inserted, .md files are
        // opened (ignored while a confirmation holds the document).
        let dropped = if self.confirm_modal_open()
            || self.pending_load.is_some()
            || self.settings_open
        {
            Vec::new()
        } else {
            ctx.input(|i| i.raw.dropped_files.clone())
        };
        // Several documents dropped at once: the first takes this
        // window, the rest open in new windows (previously each
        // load replaced the previous and only the last survived).
        // Images all insert into this document, as before.
        let mut doc_taken = false;
        for file in dropped {
            if let Some(path) = file.path {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                match ext.as_str() {
                    "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "svgz" | "bmp" | "avif" => {
                        self.insert_image_file(path)
                    }
                    "md" | "markdown" | "mdown" | "txt" => {
                        if doc_taken {
                            self.window_requests.push(WindowRequest::OpenFile(path));
                        } else {
                            doc_taken = true;
                            self.load_file(path);
                        }
                    }
                    _ if crate::pandoc::reader_for_extension(&ext).is_some() => {
                        if doc_taken {
                            self.window_requests
                                .push(WindowRequest::ImportFile(path));
                        } else {
                            doc_taken = true;
                            self.do_import_pandoc_path(path);
                        }
                    }
                    _ => {
                        self.status_msg =
                            self.tf("msg.unsupported_dropped_file", &[&ext]);
                    }
                }
            }
        }
        self.poll_pending_load(ctx);
        self.poll_native_dialog(ctx);
        self.poll_pdf_export(ctx);
        self.poll_picgo(ctx);
        self.poll_spell_download(ctx);
        self.poll_image_url_job(ctx);
        self.check_external_change(false);
        self.check_theme_reload();
        self.track_window_geometry(ctx);
        self.check_autosave(ctx);
        // Source-mode debounce commit (group ~1s of typing into one undo step).
        if let Some(since) = self.source_dirty_since {
            if since.elapsed() >= Duration::from_millis(1000) {
                self.commit_source();
            }
        }
        if self.applied_theme != self.theme_name || (self.applied_font - self.font_size()).abs() > f32::EPSILON {
            theme::apply_theme(ctx, &self.theme, self.font_size());
            self.applied_theme = self.theme_name.clone();
            self.applied_font = self.font_size();
        }
        // Keep the frame alive for draft / autosave / debounce /
        // external-change timing. While the document is dirty (draft
        // must land within seconds even if the user stops typing) or
        // titled (external changes should surface promptly), wake
        // every 2 s; a clean untitled window can sleep longer, and
        // a clean titled window that is not focused sleeps 15 s
        // (v19-c idle power: the 2 s full-frame heartbeat cost
        // ~1% of a core forever on a large document; external
        // changes still surface on the focus frame). This is a
        // timed wakeup, not a busy loop.
        let heartbeat = heartbeat_interval(
            self.effective_modified(),
            self.path.is_some(),
            ctx.input(|i| i.focused),
        );
        ctx.request_repaint_after(heartbeat);

        // Auto-hide menu bar: hidden until the pointer touches the
        // top edge (or a menu is open). A thin hover strip keeps the
        // reveal target discoverable.
        if self.menu_bar_reveal && !egui::Popup::is_any_open(ctx) {
            self.menu_bar_reveal = false;
        }
        let menu_visible = if self.config.auto_hide_menu_bar {
            let pointer_y = ctx.input(|i| i.pointer.latest_pos().map(|p| p.y));
            let menu_open = egui::Popup::is_any_open(ctx);
            menu_open || self.menu_bar_reveal || pointer_y.is_some_and(|y| y < 36.0)
        } else {
            true
        };
        if menu_visible {
            // Settings disables the main UI like a confirm modal
            // (v19): Tab focus used to escape the settings window
            // into the document/menu behind it.
            let modal = self.confirm_modal_open() || self.pending_load.is_some() || self.settings_open;
            egui::TopBottomPanel::top("menu-bar").show(ctx, |ui| {
                if modal {
                    ui.disable();
                }
                crate::menus::show_menu_bar(self, ctx, ui);
            });
        }
        if !self.profiled_first_frame {
            crate::startup_prof::mark("first_menu_done");
        }
        if self.sidebar_open {
            if self.tree_stale {
                self.tree_stale = false;
                if let Some(folder) = self.folder.clone() {
                    self.load_folder_contents(folder);
                }
            }
            let modal = self.confirm_modal_open() || self.pending_load.is_some() || self.settings_open;
            let panel = egui::SidePanel::left("sidebar")
                .default_width(self.config.sidebar_width.unwrap_or(240.0))
                .width_range(180.0..=360.0)
                .resizable(true)
                .show(ctx, |ui| {
                    if modal {
                        ui.disable();
                    }
                    crate::sidebar::show_sidebar(self, ui);
                });
            let w = panel.response.rect.width();
            if self.config.sidebar_width.is_none_or(|v| (v - w).abs() > 1.0) {
                self.config.sidebar_width = Some(w);
                if self.geometry_dirty_since.is_none() {
                    self.geometry_dirty_since = Some(Instant::now());
                }
            }
        }
        let modal = self.confirm_modal_open() || self.pending_load.is_some() || self.settings_open;
        egui::TopBottomPanel::bottom("status-bar").show(ctx, |ui| {
            if modal {
                ui.disable();
            }
            self.show_status_bar(ui);
        });
        if !self.profiled_first_frame {
            crate::startup_prof::mark("first_status_done");
        }
        let modal = self.confirm_modal_open() || self.settings_open;
        // The editing area paints with the theme `--bg`; `--panel`
        // is only the chrome (menu/sidebar/status) around it.
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new().fill(self.theme.bg).inner_margin(egui::Margin {
                    left: 8,
                    // No right inset: the scrollbar sits at the
                    // window edge (Typora), not 8px inside it.
                    // The floating bar allocates its own width,
                    // so content never slides under it.
                    right: 0,
                    top: 8,
                    bottom: 8,
                }),
            )
            .show(ctx, |ui| {
            if modal {
                ui.disable();
            }
            self.show_central(ctx, ui);
        });
        if !self.profiled_first_frame {
            crate::startup_prof::mark("first_central_done");
        }
        self.show_windows(ctx);
        // Drag-and-drop hover feedback (Typora shows a drop
        // overlay): while files hover the window, dim the
        // document and invite the drop. Previously only the
        // drop itself was handled, with no hover affordance.
        let hovered_files: Vec<String> = ctx.input(|i| {
            i.raw
                .hovered_files
                .iter()
                .map(|f| {
                    f.path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| f.mime.clone())
                })
                .collect()
        });
        if hovered_files != self.last_hovered_files {
            self.last_hovered_files = hovered_files.clone();
            ctx.request_repaint();
        }
        // The overlay must not cover the settings window or a
        // draft-recovery prompt (v17 fix2).
        if !hovered_files.is_empty()
            && self.pending_load.is_none()
            && !self.confirm_modal_open()
            && !self.settings_open
            && self.draft_prompt.is_none()
            && self.untitled_draft_prompt.is_none()
        {
            let screen = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("openmd-drop-overlay"),
            ));
            painter.rect_filled(
                screen,
                0.0,
                egui::Color32::from_rgba_unmultiplied(
                    self.theme.bg.r(),
                    self.theme.bg.g(),
                    self.theme.bg.b(),
                    170,
                ),
            );
            let inset = screen.shrink(18.0);
            painter.rect_stroke(
                inset,
                10.0,
                egui::Stroke::new(2.0_f32, self.theme.accent),
                egui::StrokeKind::Inside,
            );
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                self.t("msg.drop_hint"),
                egui::FontId::proportional(20.0),
                self.theme.accent,
            );
            // No unconditional request_repaint: the hover set
            // change above (and pointer motion) drives frames;
            // spinning here burned a core for the whole hover.
        }
        if !self.profiled_first_frame {
            self.profiled_first_frame = true;
            crate::startup_prof::mark("first_update_done");
            if self.config.spellcheck && self.spell.is_pending() {
                // Wake immediately for the deferred spell init
                // instead of waiting for the heartbeat.
                ctx.request_repaint();
            }
        }
        crate::startup_prof::frame_end(
            frame_t0,
            match self.view {
                ViewMode::Preview => "preview",
                ViewMode::Source => "source",
                ViewMode::Split => "split",
            },
        );
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.flush_pending_edits();
        self.write_draft();
        if self.geometry_dirty_since.take().is_some() {
            self.persist_config();
        }
    }
}

impl OpenMdApp {
    fn show_status_bar(&mut self, ui: &mut egui::Ui) {
        // Narrow windows (or an open sidebar) must not overlap
        // status items: low-priority stats hide first, and the
        // status message (often a long path) middle-truncates.
        let bar_w = ui.available_width();
        let show_read = bar_w > 980.0;
        let show_lines = bar_w > 860.0;
        let show_chars = bar_w > 740.0;
        let show_spell = bar_w > 760.0;
        // File deleted externally: mark it in the status bar.
        // Single source of truth is the flag maintained by
        // check_external_change (v19 fix2 I5): the badge used to
        // stat the path itself once a second and could disagree
        // with the close-confirmation flag.
        let file_deleted = self.file_deleted_on_disk;
        ui.horizontal(|ui| {
            // Flat chrome buttons (Typora's status bar is bare
            // icons/text, no boxed buttons) with hover tooltips.
            let flat = |ui: &mut egui::Ui, label: String, tip: String| {
                ui.add(egui::Button::new(RichText::new(label).small()).frame(false))
                    .on_hover_text(tip)
            };
            if flat(ui, self.t("status.sidebar"), self.t("status.sidebar_tip")).clicked() {
                self.sidebar_open = !self.sidebar_open;
            }
            if flat(ui, self.t("status.source"), self.t("status.source_tip")).clicked() {
                self.toggle_source_mode();
            }
            let stats = self.stats();
            if self.stats_job.is_some() {
                // Fresh stats are counting in the background;
                // wake soon to show them (see `stats`).
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(20));
            }
            let is_modified = self.effective_modified();
            let modified = if is_modified {
                self.t("status.unsaved")
            } else {
                self.t("status.saved")
            };
            ui.label(RichText::new(modified).small().color(if is_modified {
                egui::Color32::from_rgb(0xcb, 0x44, 0x3a)
            } else {
                self.theme.muted
            }));
            if file_deleted {
                ui.label(
                    RichText::new(self.t("status.file_deleted"))
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(0xcb, 0x44, 0x3a)),
                )
                .on_hover_text(
                    self.path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default(),
                );
            }
            // Large-file indication (v18): shown instead of any
            // warning dialog, like the reference editor's status
            // badge. Pending load size wins over current text.
            let large_bytes = match &self.pending_load {
                Some(p) => Some(p.size),
                None if self.text.len() as u64 > crate::bigfile::LARGE_FILE_BYTES => {
                    Some(self.text.len() as u64)
                }
                None => None,
            };
            if let Some(bytes) = large_bytes {
                ui.label(
                    RichText::new(self.tf(
                        "status.large_file",
                        &[&crate::bigfile::size_text(bytes)],
                    ))
                    .small()
                    .color(self.theme.muted),
                );
            }
            if self.focus_mode {
                ui.label(
                    RichText::new(self.t("status.focus"))
                        .small()
                        .strong()
                        .color(self.theme.accent),
                );
            }
            if self.typewriter_mode {
                ui.label(
                    RichText::new(self.t("status.typewriter"))
                        .small()
                        .strong()
                        .color(self.theme.accent),
                );
            }
            if self.pdf_export_job.is_some()
                && ui.small_button(self.t("dlg.cancel")).clicked()
            {
                self.cancel_pdf_export();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if show_read {
                    ui.label(
                        RichText::new(self.tf("status.read", &[&stats.reading_minutes.max(0.0).round().to_string()]))
                            .small(),
                    );
                }
                if show_lines {
                    ui.label(RichText::new(self.tf("status.lines", &[&stats.lines.to_string()])).small());
                }
                if show_chars {
                    ui.label(RichText::new(self.tf("status.chars", &[&stats.chars.to_string()])).small());
                }
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(
                                self.tf("status.words", &[&stats.words.to_string()]),
                            )
                            .small(),
                        )
                        .frame(false),
                    )
                    .on_hover_text(self.t("status.words_tip"))
                    .clicked()
                {
                    // Toggle, like Typora's word-count popover.
                    self.word_count_open = !self.word_count_open;
                }
                // Status message budget: whatever width remains
                // after the fixed items, middle-truncated so a
                // long path keeps its file name visible.
                let reserved = 430.0
                    + if file_deleted { 160.0 } else { 0.0 }
                    + if self.focus_mode { 60.0 } else { 0.0 }
                    + if self.typewriter_mode { 80.0 } else { 0.0 };
                let msg_budget = ((bar_w - reserved) / 7.0).clamp(0.0, 90.0) as usize;
                if msg_budget >= 20 {
                    // Transient status (v19): a changed message
                    // restarts its clock; after its TTL the bar
                    // falls back to Ready instead of showing a
                    // stale full path forever. Hover still shows
                    // the full current message while it is up.
                    if self.status_seen.0 != self.status_msg {
                        self.status_seen = (self.status_msg.clone(), Instant::now());
                    }
                    let ttl = status_ttl(&self.status_msg);
                    let age = self.status_seen.1.elapsed();
                    let display = if age >= ttl {
                        self.t("msg.ready")
                    } else {
                        ui.ctx().request_repaint_after(ttl - age);
                        self.status_msg.clone()
                    };
                    let msg = crate::sidebar::truncate_middle(&display, msg_budget);
                    ui.label(RichText::new(msg).small().color(self.theme.muted))
                        .on_hover_text(display);
                }
                if !show_spell {
                    return;
                }
                // Spell status (Typora §3.4): click to toggle spellcheck.
                let spell_lang = self.spell.language.clone();
                let spell_label = if !self.config.spellcheck {
                    self.t("status.spell_off")
                } else if self.spell.is_pending() {
                    // First frame only: engine builds next frame.
                    // Show "loading", not spell_ok — the dictionary
                    // may turn out to be missing.
                    self.tf("status.spell_loading", &[&spell_lang])
                } else if !self.spell.available() {
                    // Selected language has no usable dictionary:
                    // say which one, spellcheck is paused.
                    self.tf("status.spell_missing_lang", &[&spell_lang])
                } else {
                    match self.spell_error_count() {
                        // Count still running (chunked): show the
                        // dictionary name and keep frames coming.
                        None => {
                            ui.ctx().request_repaint();
                            self.tf("status.spell_ok", &[&spell_lang])
                        }
                        Some(0) => self.tf("status.spell_ok", &[&spell_lang]),
                        Some(n) => self.tf(
                            "status.spell_errors",
                            &[&spell_lang, &n.to_string()],
                        ),
                    }
                };
                if ui
                    .add(egui::Button::new(RichText::new(spell_label).small()).frame(false))
                    .on_hover_text(self.t("status.spell_tip"))
                    .clicked()
                {
                    self.toggle_spellcheck();
                }
            });
        });
    }

    /// Loading state for a large file opening in the background
    /// (v18): file name, size, phase and read progress, with a
    /// cancel button. No warning dialog precedes it — the file
    /// simply opens, like the reference editor.
    fn show_loading(&mut self, ui: &mut egui::Ui) {
        let (name, size, phase, fraction) = match &self.pending_load {
            Some(p) => (
                p.path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| p.path.display().to_string()),
                p.size,
                p.progress.phase(),
                p.progress.fraction(),
            ),
            None => return,
        };
        let phase_text = self.t(match phase {
            crate::bigfile::LoadPhase::Reading => "msg.loading_reading",
            crate::bigfile::LoadPhase::Decoding => "msg.loading_decoding",
            crate::bigfile::LoadPhase::Parsing => "msg.loading_parsing",
        });
        let mut cancel = false;
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.32).max(24.0));
            // No spinner: it requests a repaint every frame,
            // and on software rendering that steals a core
            // from the parse worker for the whole load. The
            // progress bar updates on the 100 ms poll cadence
            // (the reference editor steps its progress the
            // same way).
            ui.add_space(10.0);
            ui.label(RichText::new(name).strong().size(16.0));
            ui.label(
                RichText::new(format!(
                    "{} · {}",
                    crate::bigfile::size_text(size),
                    phase_text
                ))
                .color(self.theme.muted),
            );
            ui.add_space(8.0);
            let bar = egui::ProgressBar::new(fraction)
                .desired_width(320.0)
                .show_percentage();
            ui.add(bar);
            ui.add_space(12.0);
            if ui.button(self.t("dlg.cancel")).clicked() {
                cancel = true;
            }
        });
        if cancel {
            self.cancel_pending_load();
            self.status_msg = self.t("msg.loading_cancelled");
        }
    }

    fn show_central(&mut self, ctx: &Context, ui: &mut egui::Ui) {
        if self.pending_load.is_some() {
            self.show_loading(ui);
            return;
        }
        if self.search.open {
            self.show_search_bar(ctx, ui);
        }
        match self.view {
            ViewMode::Preview => {
                self.doc_scroll_area()
                    .id_salt("doc-scroll")
                    .show_viewport(ui, |ui, viewport| {
                        ui.set_width(ui.available_width());
                        render::render_blocks(self, ui, true, viewport);
                    });
            }
            ViewMode::Source => {
                self.show_source_editor(ui, ui.available_width());
            }
            ViewMode::Split => {
                ui.columns(2, |cols| {
                    let w0 = cols[0].available_width();
                    self.show_source_editor(&mut cols[0], w0);
                    self.doc_scroll_area()
                        .id_salt("split-preview")
                        .show_viewport(&mut cols[1], |ui, viewport| {
                            ui.set_width(ui.available_width());
                            render::render_blocks(self, ui, false, viewport);
                        });
                });
            }
        }
    }

    /// The document ScrollArea, with any pending scroll-anchor
    /// correction applied (see `virt_scroll_adjust`).
    fn doc_scroll_area(&mut self) -> egui::ScrollArea {
        let area = egui::ScrollArea::vertical();
        if self.virt_scroll_adjust.abs() > 0.5 {
            let target = (self.scroll_offset_y + self.virt_scroll_adjust).max(0.0);
            self.virt_scroll_adjust = 0.0;
            area.vertical_scroll_offset(target)
        } else {
            area
        }
    }

    /// Virtualized Source/Split editor for large documents
    /// (v18): only the visible lines are laid out and painted,
    /// where egui's `TextEdit` built one galley for the whole
    /// document (~1.4 GiB Anon entering Source on 5 MB, not
    /// returned on leaving). Editing is real (cursor, selection,
    /// mouse, keyboard, clipboard, IME preedit/commit,
    /// auto-pair, smart punctuation), the buffer is the same
    /// `source_buf` with the same debounced commit; what it
    /// does not do is wrap long lines (horizontal scroll
    /// instead, like the reference editor's large-file view).
    fn show_virtual_source_editor(&mut self, ui: &mut egui::Ui) {
        // External edits (cut/paste/undo/menu actions) bump the
        // version without updating the index: rebuild then.
        // Own typing updates the index incrementally and re-keys.
        if self.vsource.index_version != self.source_version
            || self.vsource.index.line_count() == 0
        {
            self.vsource.rebuild(&self.source_buf, self.source_version);
            self.vsource_galleys.1.clear();
        }
        // Pending selection from find/jump/select-all/menu
        // actions arrives as a char range; converting scans the
        // document once per jump, not per frame.
        if let Some((cs, ce)) = self.pending_source_sel.take() {
            let (bs, be) = crate::util::char_range_to_byte_range(&self.source_buf, cs, ce);
            self.vsource.anchor = (bs != be).then_some(bs);
            self.vsource.cursor = be;
            self.vsource.scroll_to_cursor = true;
            self.source_focus_requested = true;
        }
        let font = FontId::monospace(self.font_size());
        let row_h = ui.fonts(|f| f.row_height(&font));
        let char_w = ui.fonts(|f| {
            f.layout_job(egui::text::LayoutJob::simple_singleline(
                "M".to_string(),
                font.clone(),
                self.theme.text,
            ))
            .size()
            .x
        });
        let line_count = self.vsource.index.line_count();
        let digits = line_count.to_string().len();
        let numbers_w = digits as f32 * char_w + 12.0;
        let avail = ui.available_size();
        let total_h = line_count as f32 * row_h + row_h;
        let content_w = ((self.vsource.index.max_line_bytes as f32 * char_w) + 48.0)
            .max(avail.x - numbers_w)
            .min(400_000.0);
        // Scroll-to-cursor: only when the cursor line is outside
        // the last viewport (keyboard motion inside the viewport
        // must not recenter), or always in typewriter mode.
        let cursor_line = self.vsource.index.line_of(self.vsource.cursor);
        let cursor_y = cursor_line as f32 * row_h;
        let (vp_top, vp_bottom) = self.vsource.last_viewport;
        let mut scroll_offset: Option<f32> = None;
        if self.typewriter_mode && self.source_focused {
            scroll_offset = Some((cursor_y - avail.y / 2.0).max(0.0));
        } else if self.vsource.scroll_to_cursor
            && (cursor_y < vp_top || cursor_y + row_h > vp_bottom)
        {
            scroll_offset = Some(if cursor_y < vp_top {
                (cursor_y - row_h * 2.0).max(0.0)
            } else {
                cursor_y + row_h * 3.0 - avail.y
            });
        }
        // Horizontal follow: only the vertical offset was
        // ever set, so End on a long line moved the cursor
        // tens of thousands of pixels off-screen and typing
        // there was invisible (v19-a GUI check). Measure the
        // cursor x from the same display-window galley the
        // painter uses.
        let font_bits = self.font_size().to_bits();
        let mut h_scroll_offset: Option<f32> = None;
        if self.vsource.scroll_to_cursor {
            let (galley, window, prefix) =
                self.vsource_line_galley(ui, cursor_line, &font, font_bits);
            let col = prefix
                + self.source_buf[window.start
                    ..self.vsource.cursor.clamp(window.start, window.end)]
                    .chars()
                    .count();
            let cursor_x = 4.0
                + galley
                    .pos_from_cursor(egui::text::CCursor::new(col))
                    .min
                    .x;
            let (vp_left, vp_right) = self.vsource.last_viewport_x;
            if vp_right > vp_left {
                h_scroll_offset =
                    crate::vsource::h_scroll_to_cursor(cursor_x, vp_left, vp_right);
            }
            self.vsource.scroll_to_cursor = false;
        }
        let theme = self.theme.clone();
        let mut scroll_y = 0.0f32;
        let mut first_line = 0usize;
        let mut last_line = 0usize;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (numbers_rect, _) =
                ui.allocate_exact_size(egui::vec2(numbers_w, avail.y), egui::Sense::hover());
            let mut area = egui::ScrollArea::both()
                .id_salt("vsource-scroll")
                .auto_shrink([false, false]);
            if let Some(offset) = scroll_offset {
                area = area.vertical_scroll_offset(offset.max(0.0));
            }
            if let Some(offset) = h_scroll_offset {
                area = area.horizontal_scroll_offset(offset.max(0.0));
            }
            area.show_viewport(ui, |ui, viewport| {
                scroll_y = viewport.min.y;
                self.vsource.last_viewport = (viewport.min.y, viewport.max.y);
                self.vsource.last_viewport_x = (viewport.min.x, viewport.max.x);
                let (rect, response) = ui.allocate_exact_size(
                    egui::vec2(content_w, total_h),
                    egui::Sense::click_and_drag(),
                );
                if !self.doc_editor_ids.contains(&response.id) {
                    self.doc_editor_ids.push(response.id);
                }
                if self.source_focus_requested {
                    response.request_focus();
                    self.source_focus_requested = false;
                }
                let focused = response.has_focus() || response.clicked();
                // -- pointer -----------------------------------
                let pointer_pos = response
                    .interact_pointer_pos()
                    .map(|p| p - rect.min);
                if response.clicked() || response.drag_started() {
                    response.request_focus();
                    if let Some(pos) = pointer_pos {
                        let byte = self.vsource_byte_at(pos, row_h, &font, ui);
                        let extend = ui.input(|i| i.modifiers.shift);
                        self.vsource.set_cursor(byte, extend);
                        if !extend {
                            self.vsource.anchor = Some(byte);
                        }
                    }
                } else if response.dragged() {
                    if let Some(pos) = pointer_pos {
                        let byte = self.vsource_byte_at(pos, row_h, &font, ui);
                        self.vsource.cursor = byte;
                        self.vsource.goal_col = None;
                    }
                }
                if response.double_clicked() {
                    let range =
                        crate::util::word_range_at(&self.source_buf, self.vsource.cursor)
                            .unwrap_or(self.vsource.cursor..self.vsource.cursor);
                    self.vsource.anchor = Some(range.start);
                    self.vsource.cursor = range.end;
                }
                if response.triple_clicked() {
                    let line = self.vsource.index.line_of(self.vsource.cursor);
                    let range = self.vsource.index.line_range(&self.source_buf, line);
                    self.vsource.anchor = Some(range.start);
                    self.vsource.cursor = range.end;
                }
                // -- keyboard ----------------------------------
                let mut edited = false;
                if focused {
                    edited = self.vsource_handle_keys(ui, viewport.height(), row_h);
                }
                if edited {
                    // Typing past the right edge must scroll
                    // with the cursor next frame.
                    self.vsource.scroll_to_cursor = true;
                    self.bump_source_version();
                    self.vsource.index_version = self.source_version;
                    self.vsource_galleys.1.clear();
                    self.source_dirty_since = Some(Instant::now());
                    self.prev_source_buf = String::new();
                    self.prev_source_version = self.source_version;
                }
                self.source_focused = focused;
                if focused {
                    self.edit_surface = EditSurface::Source;
                }
                // Clamp before painting / publishing: any
                // same-frame mutation that left the cursor or
                // anchor past the new end (or inside a char)
                // must not slice the buffer out of range below
                // or resurrect the stale selection in
                // `source_sel` for the next cut/copy.
                self.vsource.cursor =
                    crate::vsource::clamp_boundary(&self.source_buf, self.vsource.cursor);
                self.vsource.anchor = self
                    .vsource
                    .anchor
                    .map(|a| crate::vsource::clamp_boundary(&self.source_buf, a))
                    .filter(|&a| a != self.vsource.cursor);
                let sel = self.vsource.selection();
                self.source_sel = Some(sel.clone());
                self.source_cursor = None;
                // Pointer/keyboard above may have moved the
                // cursor to another line this frame; the paint
                // below must not use the pre-input line (it
                // sliced the buffer with a stale range).
                let cursor_line = self.vsource.index.line_of(self.vsource.cursor);
                // -- paint visible lines only ------------------
                first_line = ((viewport.min.y / row_h).floor() as i64 - 1).max(0) as usize;
                first_line = first_line.min(line_count.saturating_sub(1));
                last_line = (((viewport.max.y / row_h).ceil() as usize) + 1).min(line_count);
                let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
                // Current-line highlight.
                let cur_y = rect.min.y + cursor_line as f32 * row_h;
                painter.rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(rect.min.x, cur_y),
                        egui::vec2(content_w, row_h),
                    ),
                    0.0,
                    theme.panel_alt,
                );
                for line in first_line..last_line {
                    let y = rect.min.y + line as f32 * row_h;
                    let range = self.vsource.index.line_range(&self.source_buf, line);
                    // Selection background for this line.
                    if sel.start < sel.end
                        && sel.start < range.end + 1
                        && sel.end > range.start
                    {
                        let (galley, window, prefix) =
                            self.vsource_line_galley(ui, line, &font, font_bits);
                        // Columns are relative to the display
                        // window (a long line shows a slice), so
                        // counting never walks the whole line.
                        let col_of = |buf: &str, pos: usize| {
                            prefix
                                + buf[window.start..pos.clamp(window.start, window.end)]
                                    .chars()
                                    .count()
                        };
                        let s_col = col_of(&self.source_buf, sel.start);
                        let e_col = col_of(&self.source_buf, sel.end);
                        let x0 = galley
                            .pos_from_cursor(egui::text::CCursor::new(s_col))
                            .min
                            .x;
                        let mut x1 = galley
                            .pos_from_cursor(egui::text::CCursor::new(e_col))
                            .min
                            .x;
                        if sel.end > window.end {
                            x1 += char_w; // past the window / the newline
                        }
                        painter.rect_filled(
                            egui::Rect::from_min_size(
                                egui::pos2(rect.min.x + 4.0 + x0, y),
                                egui::vec2((x1 - x0).max(2.0), row_h),
                            ),
                            0.0,
                            theme.selection,
                        );
                    }
                    let (galley, _, _) =
                        self.vsource_line_galley(ui, line, &font, font_bits);
                    painter.galley(
                        egui::pos2(rect.min.x + 4.0, y),
                        galley,
                        theme.text,
                    );
                }
                // Cursor (blinking while focused), IME preedit
                // and the IME output the platform needs to
                // enable composition at all: without
                // `output.ime` winit never calls
                // set_ime_allowed, so CJK input in a large
                // document's Source view was dead (v19-a).
                if focused {
                    let line = cursor_line;
                    let (galley, window, prefix) =
                        self.vsource_line_galley(ui, line, &font, font_bits);
                    let col = prefix
                        + self.source_buf[window.start
                            ..self.vsource.cursor.clamp(window.start, window.end)]
                            .chars()
                            .count();
                    let x = galley
                        .pos_from_cursor(egui::text::CCursor::new(col))
                        .min
                        .x;
                    let cx = rect.min.x + 4.0 + x;
                    let cursor_rect = egui::Rect::from_min_size(
                        egui::pos2(cx, cur_y),
                        egui::vec2(2.0, row_h),
                    );
                    ui.ctx().output_mut(|o| {
                        o.ime = Some(egui::output::IMEOutput {
                            rect: rect.intersect(ui.clip_rect()),
                            cursor_rect,
                        });
                        o.mutable_text_under_cursor = true;
                    });
                    if !self.vsource_preedit.is_empty() {
                        let preedit = self.vsource_preedit.clone();
                        let galley = ui.fonts(|f| {
                            f.layout_job(egui::text::LayoutJob::simple_singleline(
                                preedit,
                                font.clone(),
                                theme.text,
                            ))
                        });
                        let pre_rect = egui::Rect::from_min_size(
                            egui::pos2(cx, cur_y),
                            egui::vec2(galley.size().x, row_h),
                        );
                        painter.rect_filled(pre_rect, 0.0, theme.selection);
                        painter.galley(egui::pos2(cx, cur_y), galley, theme.text);
                        painter.line_segment(
                            [
                                egui::pos2(cx, cur_y + row_h - 1.0),
                                egui::pos2(pre_rect.max.x, cur_y + row_h - 1.0),
                            ],
                            egui::Stroke::new(1.0_f32, theme.text),
                        );
                    }
                    let blink_on = (ui.input(|i| i.time) * 1.8) % 2.0 < 1.2;
                    if blink_on {
                        painter.line_segment(
                            [egui::pos2(cx, cur_y + 1.0), egui::pos2(cx, cur_y + row_h - 1.0)],
                            egui::Stroke::new(1.6_f32, theme.text),
                        );
                    }
                    ui.ctx()
                        .request_repaint_after(Duration::from_millis(400));
                } else if !self.vsource_preedit.is_empty() {
                    self.vsource_preedit.clear();
                }
                if response.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
                }
            });
            // Line numbers, painted into the reserved column at
            // the text scroll offset (visible slice only).
            let painter = ui.painter().with_clip_rect(numbers_rect);
            for line in first_line..last_line {
                let y = numbers_rect.min.y + line as f32 * row_h - scroll_y;
                if y + row_h < numbers_rect.min.y || y > numbers_rect.max.y {
                    continue;
                }
                let label = (line + 1).to_string();
                let galley = ui.fonts(|f| {
                    f.layout_job(egui::text::LayoutJob::simple_singleline(
                        label,
                        FontId::monospace(self.font_size() - 1.0),
                        theme.muted,
                    ))
                });
                painter.galley(
                    egui::pos2(numbers_rect.max.x - 8.0 - galley.size().x, y),
                    galley,
                    theme.muted,
                );
            }
            painter.line_segment(
                [
                    egui::pos2(numbers_rect.max.x - 0.5, numbers_rect.min.y),
                    egui::pos2(numbers_rect.max.x - 0.5, numbers_rect.max.y),
                ],
                egui::Stroke::new(1.0_f32, theme.border),
            );
        });
    }

    /// Byte offset for a pointer position in virtual-editor
    /// content coordinates.
    fn vsource_byte_at(
        &mut self,
        pos: egui::Vec2,
        row_h: f32,
        font: &FontId,
        ui: &egui::Ui,
    ) -> usize {
        let line_count = self.vsource.index.line_count();
        let line = ((pos.y / row_h).floor() as i64).clamp(0, line_count as i64 - 1) as usize;
        let font_bits = self.font_size().to_bits();
        let (galley, window, prefix) = self.vsource_line_galley(ui, line, font, font_bits);
        let col = galley
            .cursor_from_pos(egui::vec2((pos.x - 4.0).max(0.0), row_h / 2.0))
            .index
            .saturating_sub(prefix);
        // Advance `col` chars from the window start (bounded
        // by the display cap, never the whole line).
        let mut byte = window.start;
        for _ in 0..col {
            if byte >= window.end {
                break;
            }
            byte += self.source_buf[byte..]
                .chars()
                .next()
                .map(|c| c.len_utf8())
                .unwrap_or(0);
        }
        byte.min(window.end)
    }

    /// Cached galley for one line (visible lines only; the
    /// cache is dropped on every edit/version change and bounded
    /// to a few viewports). Returns the galley, the display
    /// window it shows, and the number of leading ellipsis
    /// chars. Very long lines show a cursor-centred window
    /// (see `vsource::line_display_window`): laying out a
    /// megabyte-long line helps nobody, but showing only its
    /// first 8 KiB left the rest invisible and unclickable.
    fn vsource_line_galley(
        &mut self,
        ui: &egui::Ui,
        line: usize,
        font: &FontId,
        font_bits: u32,
    ) -> (std::sync::Arc<egui::Galley>, std::ops::Range<usize>, usize) {
        let key = (self.source_version, font_bits, self.theme.name);
        if self.vsource_galleys.0 != key {
            self.vsource_galleys = (key, std::collections::HashMap::new());
        }
        let range = self.vsource.index.line_range(&self.source_buf, line);
        const DISPLAY_CAP: usize = 8192;
        let window = crate::vsource::line_display_window(
            &self.source_buf,
            range.clone(),
            self.vsource.cursor,
            DISPLAY_CAP,
        );
        if let Some((cached_window, prefix, g)) = self.vsource_galleys.1.get(&line) {
            if *cached_window == window {
                return (g.clone(), window, *prefix);
            }
        }
        if self.vsource_galleys.1.len() > 512 {
            self.vsource_galleys.1.clear();
        }
        let shown = &self.source_buf[window.clone()];
        let prefix = usize::from(window.start > range.start);
        let capped_end = window.end < range.end;
        // Same cheap per-line colouring as the small-document
        // source layout (headings/fences/quotes/tables).
        let trimmed = shown.trim_start();
        let color = if trimmed.starts_with('#')
            && trimmed.chars().take_while(|c| *c == '#').count() <= 6
        {
            self.theme.heading
        } else if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            self.theme.muted
        } else if trimmed.starts_with('>') {
            self.theme.muted
        } else if trimmed.starts_with('|') {
            self.theme.accent
        } else {
            self.theme.text
        };
        let owned = format!(
            "{}{shown}{}",
            if prefix > 0 { "…" } else { "" },
            if capped_end { "…" } else { "" }
        );
        let galley = ui.fonts(|f| {
            f.layout_job(egui::text::LayoutJob::simple_singleline(
                owned,
                font.clone(),
                color,
            ))
        });
        self.vsource_galleys
            .1
            .insert(line, (window.clone(), prefix, galley.clone()));
        (galley, window, prefix)
    }

    /// Keyboard/clipboard/IME handling for the virtualized
    /// editor. Returns true when the buffer changed. Global
    /// shortcuts (Ctrl+Z/S/O/…) have already run in
    /// `handle_shortcuts`; clipboard events reach here because
    /// `source_focused` kept them from the Preview routing.
    fn vsource_handle_keys(&mut self, ui: &egui::Ui, viewport_h: f32, row_h: f32) -> bool {
        let events = ui.ctx().input(|i| i.events.clone());
        let mut edited = false;
        for event in events {
            match event {
                egui::Event::Text(text) => {
                    if !text.is_empty()
                        && text.chars().all(|c| !c.is_control() || c == '\t')
                    {
                        edited |= self.vsource_insert_text(&text);
                    }
                }
                egui::Event::Paste(text) => {
                    if !text.is_empty() {
                        let text = text.replace("\r\n", "\n");
                        self.vsource.insert(&mut self.source_buf, &text);
                        edited = true;
                    }
                }
                egui::Event::Copy => {
                    self.edit_copy();
                }
                egui::Event::Cut => {
                    // edit_cut_text mutates the buffer and syncs
                    // cursor/anchor/index to the shortened text;
                    // `edited` must still be set so this frame
                    // re-keys the index version, clears galleys
                    // and marks the source dirty — without it the
                    // paint below used the pre-cut selection and
                    // line index over the new buffer (panic).
                    if let Some(cut) = self.edit_cut_text() {
                        edited = true;
                        self.copy_text_to_clipboard(&cut);
                    }
                }
                egui::Event::Ime(egui::ImeEvent::Preedit(text)) => {
                    self.vsource_preedit = text;
                }
                egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
                    self.vsource_preedit.clear();
                    if !text.is_empty() {
                        self.vsource.insert(&mut self.source_buf, &text);
                        edited = true;
                    }
                }
                egui::Event::Ime(egui::ImeEvent::Disabled) => {
                    self.vsource_preedit.clear();
                }
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    let shift = modifiers.shift;
                    let cmd = modifiers.command || modifiers.ctrl;
                    match key {
                        Key::Enter => {
                            self.vsource_enter();
                            edited = true;
                        }
                        Key::Backspace => {
                            edited |= if cmd || modifiers.alt {
                                self.vsource.delete_word(&mut self.source_buf, false)
                            } else {
                                self.vsource_delete_pair_or_char(false)
                            };
                        }
                        Key::Delete => {
                            edited |= if cmd || modifiers.alt {
                                self.vsource.delete_word(&mut self.source_buf, true)
                            } else {
                                self.vsource.delete(&mut self.source_buf, true)
                            };
                        }
                        Key::ArrowLeft => {
                            self.vsource.move_horizontal(
                                &self.source_buf,
                                -1,
                                shift,
                                cmd || modifiers.alt,
                            );
                        }
                        Key::ArrowRight => {
                            self.vsource.move_horizontal(
                                &self.source_buf,
                                1,
                                shift,
                                cmd || modifiers.alt,
                            );
                        }
                        Key::ArrowUp => {
                            if cmd {
                                self.vsource.set_cursor(0, shift);
                                self.vsource.scroll_to_cursor = true;
                            } else {
                                self.vsource
                                    .move_vertical(&self.source_buf, -1, shift);
                            }
                        }
                        Key::ArrowDown => {
                            if cmd {
                                let end = self.source_buf.len();
                                self.vsource.set_cursor(end, shift);
                                self.vsource.scroll_to_cursor = true;
                            } else {
                                self.vsource
                                    .move_vertical(&self.source_buf, 1, shift);
                            }
                        }
                        Key::Home => {
                            if cmd {
                                self.vsource.set_cursor(0, shift);
                                self.vsource.scroll_to_cursor = true;
                            } else {
                                self.vsource
                                    .move_line_edge(&self.source_buf, false, shift);
                            }
                        }
                        Key::End => {
                            if cmd {
                                let end = self.source_buf.len();
                                self.vsource.set_cursor(end, shift);
                                self.vsource.scroll_to_cursor = true;
                            } else {
                                self.vsource
                                    .move_line_edge(&self.source_buf, true, shift);
                            }
                        }
                        Key::PageUp | Key::PageDown => {
                            let page = ((viewport_h / row_h) as i32 - 2).max(1);
                            let delta = if key == Key::PageUp { -page } else { page };
                            self.vsource
                                .move_vertical(&self.source_buf, delta, shift);
                        }
                        Key::Tab => {
                            if shift {
                                edited |= self.vsource_dedent();
                            } else if self.vsource.selection().start
                                < self.vsource.selection().end
                            {
                                edited |= self.vsource_indent_selection();
                            } else {
                                let spaces = " ".repeat(self.config.tab_width.max(1) as usize);
                                self.vsource.insert(&mut self.source_buf, &spaces);
                                edited = true;
                            }
                        }
                        Key::Escape => {
                            self.commit_source();
                            ui.ctx().memory_mut(|m| {
                                if let Some(id) = m.focused() {
                                    m.surrender_focus(id);
                                }
                            });
                            self.source_focused = false;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        edited
    }

    /// Insert typed text mirroring the small Source editor's
    /// typing transform (`util::typing_transform_ex`): auto-pair
    /// with skip-over, smart punctuation, and both disabled
    /// inside fenced code. The virtualized editor originally
    /// only paired brackets, so in a >512 KiB document `don't`
    /// gained a stray closing quote, brackets paired inside
    /// code fences, and smart punctuation silently stopped
    /// applying at the threshold (v19-a).
    fn vsource_insert_text(&mut self, text: &str) -> bool {
        if text.chars().count() == 1 {
            let c = text.chars().next().unwrap();
            let auto_pair = self.config.auto_pair_brackets;
            let smart = self.config.smart_punctuation;
            let pair = match c {
                '(' => Some(')'),
                '[' => Some(']'),
                '{' => Some('}'),
                '"' => Some('"'),
                '\'' => Some('\''),
                '`' => Some('`'),
                _ => None,
            };
            let sel = self.vsource.selection();
            // Fence scan only for characters a transform could
            // touch; ordinary typing never pays for it.
            let transformable = pair.is_some()
                || matches!(c, ')' | ']' | '}' | '-' | '.');
            if (auto_pair || smart)
                && transformable
                && !crate::util::in_fenced_code(&self.source_buf, sel.start)
            {
                if sel.start == sel.end {
                    let cursor = self.vsource.cursor;
                    let prev = self.source_buf[..cursor].chars().next_back();
                    // Smart punctuation runs first, as in the
                    // small editor: `--`/`---`/`...` collapse.
                    if smart && c == '-' && prev == Some('-') {
                        self.vsource.anchor = Some(cursor - 1);
                        self.vsource.insert(&mut self.source_buf, "\u{2013}");
                        return true;
                    }
                    if smart && c == '-' && prev == Some('\u{2013}') {
                        self.vsource.anchor = Some(cursor - '\u{2013}'.len_utf8());
                        self.vsource.insert(&mut self.source_buf, "\u{2014}");
                        return true;
                    }
                    if smart
                        && c == '.'
                        && self.source_buf[..cursor].ends_with("..")
                    {
                        self.vsource.anchor = Some(cursor - 2);
                        self.vsource.insert(&mut self.source_buf, "\u{2026}");
                        return true;
                    }
                    if auto_pair {
                        // Typing a closer over the auto-inserted
                        // one just moves past it.
                        if matches!(c, ')' | ']' | '}' | '"' | '\'' | '`')
                            && self.source_buf[cursor..].starts_with(c)
                        {
                            self.vsource.cursor += c.len_utf8();
                            self.vsource.anchor = None;
                            return false;
                        }
                        // Don't pair an apostrophe inside a word.
                        let pair = if c == '\''
                            && prev.is_some_and(|p| p.is_alphanumeric())
                        {
                            None
                        } else {
                            pair
                        };
                        if let Some(close) = pair {
                            let both = if smart && c == '"' {
                                "\u{201c}\u{201d}".to_string()
                            } else if smart && c == '\'' {
                                "\u{2018}\u{2019}".to_string()
                            } else {
                                format!("{c}{close}")
                            };
                            let close_len = both.len() / 2;
                            self.vsource.insert(&mut self.source_buf, &both);
                            self.vsource.cursor -= close_len;
                            return true;
                        }
                    }
                    if smart && (c == '"' || c == '\'') {
                        let opening = match prev {
                            None => true,
                            Some(p) => {
                                p.is_whitespace()
                                    || matches!(p, '(' | '[' | '{' | '\u{201c}' | '\u{2018}')
                            }
                        };
                        let q = match (c, opening) {
                            ('"', true) => "\u{201c}",
                            ('"', false) => "\u{201d}",
                            (_, true) => "\u{2018}",
                            (_, false) => "\u{2019}",
                        };
                        self.vsource.insert(&mut self.source_buf, q);
                        return true;
                    }
                } else if auto_pair {
                    if let Some(close) = pair {
                        // Wrap the selection.
                        let selected = self.source_buf[sel.clone()].to_string();
                        let wrapped = format!("{c}{selected}{close}");
                        self.vsource.insert(&mut self.source_buf, &wrapped);
                        self.vsource.anchor = Some(sel.start + c.len_utf8());
                        self.vsource.cursor =
                            sel.start + c.len_utf8() + selected.len();
                        return true;
                    }
                }
            }
        }
        self.vsource.insert(&mut self.source_buf, text);
        true
    }

    /// Enter in the virtualized editor: list/quote continuation
    /// (and empty-item exit) exactly as the small Source editor,
    /// plain indent-keeping newline otherwise. Originally this
    /// only kept the indent, so list editing silently degraded
    /// above the virtualization threshold (v19-a).
    fn vsource_enter(&mut self) {
        let sel = self.vsource.selection();
        if sel.start == sel.end
            && !crate::util::in_fenced_code(&self.source_buf, sel.start)
        {
            let (before, after) = self.source_buf.split_at(sel.start);
            if let Some((delete_before, insert, cursor_in_insert)) =
                crate::util::enter_continuation_edit(before, after)
            {
                let edit_start = sel.start - delete_before;
                self.vsource.anchor = Some(edit_start);
                self.vsource.cursor = sel.start;
                self.vsource.insert(&mut self.source_buf, &insert);
                self.vsource.cursor = edit_start + cursor_in_insert;
                self.vsource.anchor = None;
                return;
            }
        }
        // Keep the current line's indent.
        let line = self.vsource.index.line_of(sel.start);
        let range = self.vsource.index.line_range(&self.source_buf, line);
        let indent: String = self.source_buf[range]
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        self.vsource
            .insert(&mut self.source_buf, &format!("\n{indent}"));
    }

    fn vsource_delete_pair_or_char(&mut self, _forward: bool) -> bool {
        // Backspace between an auto-paired couple deletes both.
        let cursor = self.vsource.cursor;
        if self.config.auto_pair_brackets
            && self.vsource.selection().start == self.vsource.selection().end
            && cursor > 0
            && cursor < self.source_buf.len()
        {
            let before = self.source_buf[..cursor].chars().next_back();
            let after = self.source_buf[cursor..].chars().next();
            let paired = matches!(
                (before, after),
                (Some('('), Some(')'))
                    | (Some('['), Some(']'))
                    | (Some('{'), Some('}'))
                    | (Some('"'), Some('"'))
                    | (Some('\''), Some('\''))
                    | (Some('`'), Some('`'))
            );
            if paired {
                self.vsource.anchor = Some(cursor - before.unwrap().len_utf8());
                self.vsource.cursor = cursor + after.unwrap().len_utf8();
                return self.vsource.delete(&mut self.source_buf, false);
            }
        }
        self.vsource.delete(&mut self.source_buf, false)
    }

    fn vsource_indent_selection(&mut self) -> bool {
        let sel = self.vsource.selection();
        let reversed = self.vsource.anchor.is_some_and(|a| a > self.vsource.cursor);
        let first = self.vsource.index.line_of(sel.start);
        let last = self
            .vsource
            .index
            .line_of(sel.end.saturating_sub(1).max(sel.start));
        let spaces = " ".repeat(self.config.tab_width.max(1) as usize);
        let mut added = 0usize;
        for line in (first..=last).rev() {
            let at = self.vsource.index.line_start(line);
            self.source_buf.insert_str(at, &spaces);
            added += spaces.len();
        }
        self.vsource.index = crate::vsource::LineIndex::build(&self.source_buf);
        let (anchor, cursor) = if reversed {
            (sel.end + added, sel.start + spaces.len())
        } else {
            (sel.start + spaces.len(), sel.end + added)
        };
        self.vsource.anchor = Some(anchor);
        self.vsource.cursor = cursor;
        true
    }

    fn vsource_dedent(&mut self) -> bool {
        let sel = self.vsource.selection();
        let reversed = self.vsource.anchor.is_some_and(|a| a > self.vsource.cursor);
        let first = self.vsource.index.line_of(sel.start);
        let last = self
            .vsource
            .index
            .line_of(sel.end.saturating_sub(1).max(sel.start));
        let width = self.config.tab_width.max(1) as usize;
        // Collect (line_start, strip) before mutating so the
        // selection can be mapped through the removals. The old
        // arithmetic (`sel.start - removed_first`) moved a
        // selection that started inside the indent onto the
        // previous line, so typing over it deleted a newline
        // the user never selected (v19-a).
        let mut strips: Vec<(usize, usize)> = Vec::new();
        for line in first..=last {
            let range = self.vsource.index.line_range(&self.source_buf, line);
            let text = &self.source_buf[range.clone()];
            let strip = if text.starts_with('\t') {
                1
            } else {
                text.chars().take(width).take_while(|c| *c == ' ').count()
            };
            if strip > 0 {
                strips.push((range.start, strip));
            }
        }
        if strips.is_empty() {
            return false;
        }
        // Map a pre-dedent offset: subtract strips entirely
        // before it, clamp inside a stripped indent to that
        // line's (shifted) start.
        let map_pos = |pos: usize| -> usize {
            let mut removed_before = 0usize;
            for &(line_start, strip) in &strips {
                if pos <= line_start {
                    break;
                }
                if pos < line_start + strip {
                    return line_start - removed_before;
                }
                removed_before += strip;
            }
            pos - removed_before
        };
        let new_start = map_pos(sel.start);
        let new_end = map_pos(sel.end);
        for &(line_start, strip) in strips.iter().rev() {
            self.source_buf
                .replace_range(line_start..line_start + strip, "");
        }
        self.vsource.index = crate::vsource::LineIndex::build(&self.source_buf);
        if sel.start == sel.end {
            self.vsource.anchor = None;
            self.vsource.cursor = new_start;
        } else if reversed {
            self.vsource.anchor = Some(new_end);
            self.vsource.cursor = new_start;
        } else {
            self.vsource.anchor = Some(new_start);
            self.vsource.cursor = new_end;
        }
        true
    }

    fn show_source_editor(&mut self, ui: &mut egui::Ui, _width: f32) {
        self.sync_source_editor_threshold();
        if self.source_virtual() {
            self.show_virtual_source_editor(ui);
            return;
        }
        // v15 Source-mode idle-CPU stopgap. This used to redo
        // O(document) work every frame (cursor-blink repaints
        // included): `lines().count()` over the full text, a
        // freshly built line-number string (then hashed by
        // egui's galley cache), a LayoutJob copy of the whole
        // document plus its hash in the layouter, a
        // `prev_source_buf` memcmp, and an O(n) cursor
        // char->byte conversion — ~25% of a core idle at 5 MB.
        // Everything is now keyed by (source_version, len, ptr):
        // the version bumps on every buffer mutation, wholesale
        // replacements included (see `set_source_buf`).
        let buf_key = (
            self.source_version,
            self.source_buf.len(),
            self.source_buf.as_ptr() as usize,
        );
        // `prev_source_buf` must mirror the buffer as of the
        // last frame for typing transforms; sync it only when
        // the version says it is stale (programmatic change),
        // not by comparing the whole text every frame.
        self.sync_prev_source_buf_if_stale();
        let numbers_font_size = self.font_size() - 1.0;
        let numbers_color = self.theme.muted;
        let line_count = match self.source_line_count_cache {
            Some((v, len, ptr, count)) if (v, len, ptr) == buf_key => count,
            _ => {
                let count = if self.source_buf.is_empty() {
                    1
                } else {
                    (self.source_buf.matches('\n').count() + 1
                        - usize::from(self.source_buf.ends_with('\n')))
                    .max(1)
                };
                self.source_line_count_cache =
                    Some((buf_key.0, buf_key.1, buf_key.2, count));
                count
            }
        };
        let numbers_row_h = ui.fonts(|f| {
            f.row_height(&FontId::monospace(numbers_font_size))
        });
        let viewport_h = ui.available_height();
        let mut area = egui::ScrollArea::vertical().id_salt("source-scroll");
        if self.typewriter_mode {
            if let Some(offset) = self.typewriter_source_scroll {
                area = area.vertical_scroll_offset(offset);
            }
        }
        area.show_viewport(ui, |ui, viewport| {
                ui.horizontal(|ui| {
                    // Visible line numbers only (see the cache
                    // field): allocate the full column height so
                    // scrolling geometry is unchanged, but lay
                    // out and paint just the viewport's slice.
                    let first_line = ((viewport.min.y / numbers_row_h).floor() as i64 - 1)
                        .max(0) as usize;
                    let first_line = first_line.min(line_count.saturating_sub(1));
                    let visible = (viewport.height() / numbers_row_h).ceil() as usize + 3;
                    let last_line = (first_line + visible).min(line_count);
                    let (numbers_width, numbers_galley) = match &self.source_numbers_cache {
                        Some((count, first, last, font_bits, color, width, galley))
                            if *count == line_count
                                && *first == first_line
                                && *last == last_line
                                && *font_bits == numbers_font_size.to_bits()
                                && *color == numbers_color =>
                        {
                            (*width, galley.clone())
                        }
                        _ => {
                            use std::fmt::Write as _;
                            let digits = line_count.to_string().len();
                            let width = ui.fonts(|f| {
                                f.layout_job(egui::text::LayoutJob::simple_singleline(
                                    "0".repeat(digits),
                                    FontId::monospace(numbers_font_size),
                                    numbers_color,
                                ))
                                .size()
                                .x
                            });
                            let mut numbers =
                                String::with_capacity((last_line - first_line) * 4);
                            for n in first_line + 1..=last_line {
                                if n > first_line + 1 {
                                    numbers.push('\n');
                                }
                                let _ = write!(numbers, "{n}");
                            }
                            let galley = ui.fonts(|f| {
                                f.layout_job(egui::text::LayoutJob::simple(
                                    numbers,
                                    FontId::monospace(numbers_font_size),
                                    numbers_color,
                                    f32::INFINITY,
                                ))
                            });
                            self.source_numbers_cache = Some((
                                line_count,
                                first_line,
                                last_line,
                                numbers_font_size.to_bits(),
                                numbers_color,
                                width,
                                galley.clone(),
                            ));
                            (width, galley)
                        }
                    };
                    let (numbers_rect, _) = ui.allocate_exact_size(
                        egui::vec2(numbers_width, line_count as f32 * numbers_row_h),
                        egui::Sense::hover(),
                    );
                    ui.painter().galley(
                        numbers_rect.min
                            + egui::vec2(0.0, first_line as f32 * numbers_row_h),
                        numbers_galley,
                        numbers_color,
                    );
                    ui.separator();
                    let font = FontId::monospace(self.font_size());
                    let theme = self.theme.clone();
                    let theme_name = self.theme.name;
                    let font_bits = self.font_size().to_bits();
                    let galley_cache = &mut self.source_galley_cache;
                    let mut layouter_calls = 0usize;
                    let mut layouter = |ui: &egui::Ui,
                                        buf: &dyn egui::TextBuffer,
                                        wrap_width: f32| {
                        layouter_calls += 1;
                        // egui calls the layouter once per frame,
                        // plus a second time in the same frame
                        // only after the text mutated. The first
                        // call serves the cached galley when the
                        // key matches — no document copy, no
                        // hash. Above 512 KB the job is a single
                        // plain run anyway (see
                        // markdown_layout_job), so the cache is
                        // the whole win there.
                        if layouter_calls == 1 {
                            if let Some((v, len, ptr, wrap_bits, fbits, tname, galley)) =
                                galley_cache.as_ref()
                            {
                                if (*v, *len, *ptr) == buf_key
                                    && *wrap_bits == wrap_width.to_bits()
                                    && *fbits == font_bits
                                    && *tname == theme_name
                                {
                                    return galley.clone();
                                }
                            }
                        }
                        let mut job = markdown_layout_job(buf.as_str(), &theme, font.clone());
                        job.wrap.max_width = wrap_width;
                        let galley = ui.fonts(|f| f.layout_job(job));
                        *galley_cache = Some((
                            buf_key.0,
                            buf.as_str().len(),
                            buf.as_str().as_ptr() as usize,
                            wrap_width.to_bits(),
                            font_bits,
                            theme_name,
                            galley.clone(),
                        ));
                        galley
                    };
                    // Fill the viewport height: a short document
                    // used to end at 20 rows with a dead zone
                    // below where clicks/typing went nowhere.
                    let viewport_rows =
                        (viewport_h / numbers_row_h).ceil() as usize + 1;
                    let out = egui::TextEdit::multiline(&mut self.source_buf)
                        .font(font.clone())
                        .layouter(&mut layouter)
                        .desired_width(f32::INFINITY)
                        .desired_rows(line_count.max(viewport_rows))
                        .show(ui);
                    // Typing transforms (auto-pair / smart punctuation
                    // / tab width): rewrite the buffer and cursor.
                    if out.response.changed() {
                        // The TextEdit mutated `source_buf` in
                        // place; this bump covers that edit and
                        // the transform rewrite below (one version
                        // per keystroke, `prev` re-mirrored after).
                        self.bump_source_version();
                        let transformed = self.typing_transform_source(
                            &self.prev_source_buf,
                            &self.source_buf,
                        );
                        if let Some((text, cursor)) = transformed {
                            self.source_buf = text;
                            let mut state = out.state.clone();
                            state.cursor.set_char_range(Some(
                                egui::text::CCursorRange::one(egui::text::CCursor::new(cursor)),
                            ));
                            state.store(ui.ctx(), out.response.id);
                            self.source_cursor = Some(cursor);
                        } else if let Some(cache) = &mut self.source_galley_cache {
                            // The galley laid out after the edit
                            // already matches the new content;
                            // re-key it to the new version so the
                            // next frame hits instead of relaying
                            // out the whole document again.
                            if cache.1 == self.source_buf.len() {
                                cache.0 = self.source_version;
                                cache.2 = self.source_buf.as_ptr() as usize;
                            }
                        }
                        self.sync_prev_source_buf();
                    }
                    // Track the cursor so smart paste can insert at it.
                    if let Some(range) = out.cursor_range {
                        self.source_cursor = Some(range.primary.index);
                        let sorted = range.as_sorted_char_range();
                        let sel_key = (
                            self.source_version,
                            self.source_buf.len(),
                            self.source_buf.as_ptr() as usize,
                            sorted.start,
                            sorted.end,
                        );
                        let (bs, be) = match self.source_sel_cache {
                            Some((v, len, ptr, cs, ce, bs, be))
                                if (v, len, ptr, cs, ce) == sel_key =>
                            {
                                (bs, be)
                            }
                            _ => {
                                let pair = crate::util::char_range_to_byte_range(
                                    &self.source_buf,
                                    sorted.start,
                                    sorted.end,
                                );
                                self.source_sel_cache = Some((
                                    sel_key.0, sel_key.1, sel_key.2,
                                    sel_key.3, sel_key.4, pair.0, pair.1,
                                ));
                                pair
                            }
                        };
                        self.source_sel = Some(bs..be);
                    }
                    if self.source_focus_requested {
                        out.response.request_focus();
                        self.source_focus_requested = false;
                    }
                    self.source_focused = out.response.has_focus();
                    if !self.doc_editor_ids.contains(&out.response.id) {
                        self.doc_editor_ids.push(out.response.id);
                    }
                    if self.source_focused {
                        self.edit_surface = EditSurface::Source;
                    }
                    // Typewriter mode: centre the cursor line in
                    // Source/Split view too (offset applied next
                    // frame; converges as the cursor moves).
                    if self.typewriter_mode {
                        if let Some(cursor) = self.source_cursor {
                            let pos = out
                                .galley
                                .pos_from_cursor(egui::text::CCursor::new(cursor));
                            let target = (pos.center().y - viewport_h / 2.0).max(0.0);
                            if std::env::var_os("OPENMD_TYPEWRITER_DEBUG").is_some() {
                                eprintln!(
                                    "[typewriter-source] cursor {cursor} y {:.1} viewport {viewport_h:.1} target {target:.1}",
                                    pos.center().y
                                );
                            }
                            self.typewriter_source_scroll = Some(target);
                        }
                    } else {
                        self.typewriter_source_scroll = None;
                    }
                    if out.response.changed() && self.source_dirty_since.is_none() {
                        self.source_dirty_since = Some(Instant::now());
                    }
                    if out.response.changed() {
                        self.source_dirty_since = Some(self.source_dirty_since.unwrap_or_else(Instant::now));
                    }
                    if let Some((s, e)) = self.pending_source_sel.take() {
                        let mut state = out.state.clone();
                        state.cursor.set_char_range(Some(
                            egui::text::CCursorRange::two(
                                egui::text::CCursor::new(s),
                                egui::text::CCursor::new(e),
                            ),
                        ));
                        state.store(ui.ctx(), out.response.id);
                        out.response.request_focus();
                    }
                    if out.response.lost_focus() {
                        self.commit_source();
                    }
                });
            });
    }

    fn show_search_bar(&mut self, ctx: &Context, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(self.t("search.find"));
            let find_hint = self.t("search.hint");
            let resp = egui::TextEdit::singleline(&mut self.search.query)
                .hint_text(find_hint)
                .desired_width(220.0)
                .show(ui)
                .response;
            self.register_other_text_field(resp.id, TextFieldOwner::Search);
            if self.search_focus_requested {
                resp.request_focus();
                self.search_focus_requested = false;
            }
            if self.search.query != self.last_search_query {
                self.last_search_query = self.search.query.clone();
                self.search.refresh(&self.text);
                self.jump_to_current_match();
            }
            // A single-line TextEdit surrenders focus on Enter, so
            // has_focus() is already false in the Enter frame —
            // checking it alone made Enter-in-find a dead key
            // (v17-c). Accept the lost-focus frame and take focus
            // back so Enter can repeat.
            if (resp.has_focus() || resp.lost_focus())
                && !self.ime_composing
                && ui.input(|i| i.key_pressed(Key::Enter))
            {
                resp.request_focus();
                // Enter = next match, Shift+Enter = previous.
                if ui.input(|i| i.modifiers.shift) {
                    self.search.prev();
                } else {
                    self.search.next();
                }
                self.jump_to_current_match();
            }
            // Typora find bar: prev/next chevrons, a red
            // "No results" when nothing matches (instead of a
            // grey 0/0), and Aa / whole-word as toggle chips
            // rather than labelled checkboxes.
            let has_matches = !self.search.matches.is_empty();
            if ui
                .add_enabled(has_matches, egui::Button::new("↑").small())
                .on_hover_text(self.t("search.previous"))
                .clicked()
            {
                self.search.prev();
                self.jump_to_current_match();
            }
            if ui
                .add_enabled(has_matches, egui::Button::new("↓").small())
                .on_hover_text(self.t("search.next_match"))
                .clicked()
            {
                self.search.next();
                self.jump_to_current_match();
            }
            if !self.search.query.is_empty() && !has_matches {
                ui.label(
                    RichText::new(self.t("search.no_results"))
                        .color(egui::Color32::from_rgb(0xcb, 0x44, 0x3a)),
                );
            } else {
                ui.label(self.search.counter_text());
            }
            let case_tip = self.t("search.case_sensitive");
            if ui
                .selectable_label(self.search.case_sensitive, "Aa")
                .on_hover_text(case_tip)
                .clicked()
            {
                self.search.case_sensitive = !self.search.case_sensitive;
                self.search.refresh(&self.text);
                self.jump_to_current_match();
            }
            let whole_tip = self.t("search.whole_word");
            if ui
                .selectable_label(self.search.whole_word, whole_tip.clone())
                .on_hover_text(whole_tip)
                .clicked()
            {
                self.search.whole_word = !self.search.whole_word;
                self.search.refresh(&self.text);
                self.jump_to_current_match();
            }
            if self.search.show_replace {
                ui.label(self.t("search.replace"));
                let resp = egui::TextEdit::singleline(&mut self.search.replace)
                    .desired_width(140.0)
                    .show(ui)
                    .response;
                self.register_other_text_field(resp.id, TextFieldOwner::Search);
                if ui.small_button(self.t("search.replace_btn")).clicked() {
                    self.replace_current();
                }
                if ui.small_button(self.t("search.replace_all")).clicked() {
                    self.replace_all();
                }
            }
            if ui
                .small_button("×")
                .on_hover_text(self.t("search.close"))
                .clicked()
            {
                self.search.open = false;
                self.search.show_replace = false;
            }
        });
        let _ = ctx;
    }

    /// Insert-table picker (Ctrl+T): a Typora-style hover grid
    /// (up to 8 rows × 10 columns; rows include the header row,
    /// drawn in the accent tint) plus custom row/column inputs for
    /// larger tables. Clicking a cell inserts that size at once.
    /// Table-picker keyboard (v17-c sizing, v17-review I2
    /// consumption): arrows move the hover grid, Enter inserts,
    /// Escape cancels. Runs from `handle_shortcuts`, i.e. before
    /// the block editor renders, and consumes the events so the
    /// still-focused editor cannot also move its cursor / insert
    /// a newline / receive typed text behind the picker. Skipped
    /// while a custom-size DragValue is being typed in (that field
    /// owns the keys then, and the editor is not focused).
    fn handle_table_picker_keys(&mut self, ctx: &Context) {
        if self.other_text_field_focused(ctx) {
            return;
        }
        let events = ctx.input(|i| i.events.clone());
        let pressed = |key: Key| {
            events.iter().any(|e| {
                matches!(e, egui::Event::Key { key: k, pressed: true, .. } if *k == key)
            })
        };
        // Consume everything the editor would act on, whether or
        // not the picker uses it: the picker is modal.
        ctx.input_mut(|i| {
            i.events.retain(|e| {
                !matches!(
                    e,
                    egui::Event::Text(_)
                        | egui::Event::Paste(_)
                        | egui::Event::Copy
                        | egui::Event::Cut
                        | egui::Event::Key {
                            key: Key::ArrowLeft
                                | Key::ArrowRight
                                | Key::ArrowUp
                                | Key::ArrowDown
                                | Key::Enter
                                | Key::Escape
                                | Key::Backspace
                                | Key::Delete
                                | Key::Home
                                | Key::End
                                | Key::Tab,
                            ..
                        }
                )
            })
        });
        if pressed(Key::Escape) {
            self.table_picker_open = false;
            return;
        }
        let (mut rows, mut cols) = self.table_picker_hover;
        if pressed(Key::ArrowRight) {
            cols = (cols + 1).min(10);
        }
        if pressed(Key::ArrowLeft) {
            cols = cols.saturating_sub(1).max(1);
        }
        if pressed(Key::ArrowDown) {
            rows = (rows + 1).min(8);
        }
        if pressed(Key::ArrowUp) {
            rows = rows.saturating_sub(1).max(2);
        }
        self.table_picker_hover = (rows, cols);
        if pressed(Key::Enter) {
            self.insert_table_with_size(rows, cols);
        }
    }

    fn show_table_picker(&mut self, ctx: &Context) {
        if !self.table_picker_open {
            return;
        }
        // Keyboard sizing lives in handle_table_picker_keys,
        // called from handle_shortcuts before the editor renders
        // (see there for why).
        let l = self.lang;
        let (accent, panel_alt, border) =
            (self.theme.accent, self.theme.panel_alt, self.theme.border);
        let mut open = true;
        let mut hover = self.table_picker_hover;
        let mut custom = self.table_picker_custom;
        let mut chosen: Option<(usize, usize)> = None;
        let mut cancelled = false;
        egui::Window::new(tr(l, "table.insert_title")).id(egui::Id::new(("openmd-window", "table.insert_title", 1)))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, -30.0))
            .show(ctx, |ui| {
                ui.label(tr_fmt(
                    l,
                    "table.size",
                    &[&hover.0.to_string(), &hover.1.to_string()],
                ));
                ui.label(
                    RichText::new(tr(l, "table.rows_incl_header"))
                        .small()
                        .weak(),
                );
                ui.add_space(4.0);
                for r in 1..=8usize {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        for c in 1..=10usize {
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(24.0, 24.0),
                                egui::Sense::click(),
                            );
                            // Screen-reader label + keyboard focus
                            // drives the size preview like hover
                            // does (v19-c): the cells were unnamed
                            // and focus was invisible.
                            resp.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::WidgetType::Button,
                                    true,
                                    format!("{} × {}", r.max(2), c),
                                )
                            });
                            if resp.hovered() || resp.has_focus() {
                                // At least header + one body row.
                                hover = (r.max(2), c);
                            }
                            if resp.clicked() {
                                chosen = Some((r.max(2), c));
                            }
                            let selected = r <= hover.0 && c <= hover.1;
                            let fill = if selected && r == 1 {
                                accent
                            } else if selected {
                                accent.gamma_multiply(0.45)
                            } else {
                                panel_alt
                            };
                            let painter = ui.painter();
                            painter.rect_filled(rect, 3.0, fill);
                            painter.rect_stroke(
                                rect,
                                3.0,
                                egui::Stroke::new(1.0_f32, border),
                                egui::StrokeKind::Inside,
                            );
                            if resp.has_focus() {
                                painter.rect_stroke(
                                    rect.shrink(1.0),
                                    3.0,
                                    egui::Stroke::new(2.0_f32, accent),
                                    egui::StrokeKind::Inside,
                                );
                            }
                        }
                    });
                }
                ui.add_space(6.0);
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(tr(l, "table.custom"));
                    ui.label(tr(l, "table.rows"));
                    ui.add(
                        egui::DragValue::new(&mut custom.0)
                            .range(2..=50)
                            .speed(0.2),
                    );
                    ui.label(tr(l, "table.columns"));
                    ui.add(
                        egui::DragValue::new(&mut custom.1)
                            .range(1..=20)
                            .speed(0.2),
                    );
                    if ui.button(tr(l, "table.insert_btn")).clicked() {
                        chosen = Some(custom);
                    }
                    if ui.button(tr(l, "dlg.cancel")).clicked() {
                        cancelled = true;
                    }
                });
            });
        self.table_picker_hover = hover;
        self.table_picker_custom = custom;
        self.table_picker_open = open && !cancelled;
        if let Some((rows, cols)) = chosen {
            self.insert_table_with_size(rows, cols);
        }
    }

    fn show_windows(&mut self, ctx: &Context) {
        self.show_table_picker(ctx);
        // Language used by every label in this fn. `tr(l, …)` takes
        // no borrow of self, so labels can be built next to
        // `&mut self.config.…` widget arguments.
        let l = self.lang;
        let accent = self.theme.accent;
        // External-change conflict: the file changed on disk under
        // us. Modal (confirm_modal_open disables the document UI)
        // until the user picks Reload / Keep / Overwrite / Cancel.
        if let Some(conflict) = self.external_conflict {
            let path_label = self
                .path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let mut action: Option<&str> = None;
            let mut cancel_resp: Option<egui::Response> = None;
            egui::Window::new(tr(l, "dlg.external_title")).id(egui::Id::new(("openmd-window", "dlg.external_title", 1)))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ui.label(tr_fmt(
                        l,
                        if conflict.pending_save {
                            "dlg.external_save_body"
                        } else {
                            "dlg.external_body"
                        },
                        &[&path_label],
                    ));
                    dialog_button_row(ui, |ui| {
                        if dialog_primary_button(ui, accent, tr(l, "dlg.external_reload")).clicked() {
                            action = Some("reload");
                        }
                        if conflict.pending_save {
                            if ui.button(tr(l, "dlg.external_overwrite")).clicked() {
                                action = Some("overwrite");
                            }
                        } else if ui.button(tr(l, "dlg.external_keep")).clicked() {
                            action = Some("keep");
                        }
                        let resp = ui.button(tr(l, "dlg.cancel"));
                        if resp.clicked() {
                            action = Some("cancel");
                        }
                        cancel_resp = Some(resp);
                    });
                });
            if let Some(resp) = &cancel_resp {
                self.dialog_autofocus("external", resp);
            }
            if action.is_none() && ctx.input(|i| i.key_pressed(Key::Escape)) {
                action = Some("cancel");
            }
            match action {
                Some("reload") => self.external_reload(),
                Some("overwrite") => self.external_overwrite(),
                Some("keep") => self.external_keep_mine(),
                Some("cancel") => self.external_cancel(),
                _ => {}
            }
        }
        // Suspected-encoding save confirmation: in-place save of a
        // probable mis-decode is blocked until the user explicitly
        // accepts overwriting the original bytes as UTF-8.
        if self.encoding_save_confirm_open {
            let path_label = self
                .path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let suspected = self.doc_encoding_suspect.unwrap_or("unknown");
            let encoding_label = self.doc_encoding.label();
            let mut action: Option<&str> = None;
            let mut cancel_resp: Option<egui::Response> = None;
            egui::Window::new(tr(l, "dlg.encoding_title")).id(egui::Id::new(("openmd-window", "dlg.encoding_title", 1)))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ui.set_max_width(520.0);
                    ui.label(tr_fmt(
                        l,
                        "dlg.encoding_save_body",
                        &[&path_label, suspected],
                    ));
                    dialog_button_row(ui, |ui| {
                        if dialog_primary_button(ui, accent, tr(l, "dlg.encoding_overwrite_utf8")).clicked() {
                            action = Some("overwrite");
                        }
                        if ui
                            .button(tr_fmt(
                                l,
                                "dlg.encoding_keep_original",
                                &[encoding_label],
                            ))
                            .clicked()
                        {
                            action = Some("keep_original");
                        }
                        if ui.button(tr(l, "file.save_as")).clicked() {
                            action = Some("save_as");
                        }
                        let resp = ui.button(tr(l, "dlg.cancel"));
                        if resp.clicked() {
                            action = Some("cancel");
                        }
                        cancel_resp = Some(resp);
                    });
                });
            if let Some(resp) = &cancel_resp {
                self.dialog_autofocus("encoding", resp);
            }
            if action.is_none() && ctx.input(|i| i.key_pressed(Key::Escape)) {
                action = Some("cancel");
            }
            match action {
                Some("overwrite") => self.encoding_overwrite_utf8(),
                Some("keep_original") => self.encoding_save_original(),
                Some("save_as") => {
                    self.encoding_save_confirm_open = false;
                    self.save_as();
                }
                Some("cancel") => self.encoding_save_cancel(),
                _ => {}
            }
        }
        // Save As encoding choice for non-UTF-8 documents.
        if let Some(path) = self.save_as_encoding_prompt.clone() {
            use crate::util::DocEncoding;
            let current = self.doc_encoding;
            let mut choice: Option<Option<DocEncoding>> = None;
            let mut cancel_resp: Option<egui::Response> = None;
            egui::Window::new(tr(l, "dlg.save_as_encoding_title"))
                .id(egui::Id::new(("openmd-window", "dlg.save_as_encoding_title", 1)))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ui.set_max_width(460.0);
                    ui.label(tr_fmt(
                        l,
                        "dlg.save_as_encoding_body",
                        &[current.label()],
                    ));
                    ui.horizontal_wrapped(|ui| {
                        if dialog_primary_button(
                            ui,
                            accent,
                            tr_fmt(l, "dlg.encoding_keep", &[current.label()]),
                        )
                        .clicked()
                        {
                            choice = Some(Some(current));
                        }
                        for enc in [
                            DocEncoding::Utf8 { bom: false },
                            DocEncoding::Utf8 { bom: true },
                            DocEncoding::Gbk,
                            DocEncoding::Utf16Le,
                        ] {
                            if enc != current && ui.button(enc.label()).clicked() {
                                choice = Some(Some(enc));
                            }
                        }
                        let resp = ui.button(tr(l, "dlg.cancel"));
                        if resp.clicked() {
                            choice = Some(None);
                        }
                        cancel_resp = Some(resp);
                    });
                });
            if let Some(resp) = &cancel_resp {
                self.dialog_autofocus("save-as-encoding", resp);
            }
            if choice.is_none() && ctx.input(|i| i.key_pressed(Key::Escape)) {
                choice = Some(None);
            }
            if let Some(choice) = choice {
                self.save_as_encoding_prompt = None;
                if let Some(enc) = choice {
                    // B5: the chosen encoding lands only when
                    // the save succeeds (a failed write used to
                    // leave doc_encoding switched, so the next
                    // in-place save re-encoded the file), and a
                    // completed save resumes the held
                    // New/Close/Open or exit confirmation.
                    let prev_encoding = self.doc_encoding;
                    self.doc_encoding = enc;
                    if self.save_as_to(path) {
                        if self.resume_after_save() && self.exit_confirmed {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    } else if self.external_conflict.is_none() {
                        // Keep the chosen encoding only when an
                        // external-change overwrite is pending,
                        // so that write uses the chosen encoding.
                        self.doc_encoding = prev_encoding;
                    }
                }
            }
        }
        // Local-file link confirmation (absolute / outside-tree /
        // active-content target): show the resolved path so the
        // user sees exactly what would open.
        if let Some((target, _fragment)) = self.pending_link_open.clone() {
            let mut action: Option<bool> = None;
            let mut cancel_resp: Option<egui::Response> = None;
            egui::Window::new(tr(l, "dlg.link_title")).id(egui::Id::new(("openmd-window", "dlg.link_title", 1)))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ui.label(tr_fmt(
                        l,
                        "dlg.link_body",
                        &[&target.display().to_string()],
                    ));
                    dialog_button_row(ui, |ui| {
                        if dialog_primary_button(ui, accent, tr(l, "dlg.link_open")).clicked() {
                            action = Some(true);
                        }
                        let resp = ui.button(tr(l, "dlg.cancel"));
                        if resp.clicked() {
                            action = Some(false);
                        }
                        cancel_resp = Some(resp);
                    });
                });
            if let Some(resp) = &cancel_resp {
                self.dialog_autofocus("link", resp);
            }
            if action.is_none() && ctx.input(|i| i.key_pressed(Key::Escape)) {
                action = Some(false);
            }
            match action {
                Some(true) => self.confirm_pending_link(),
                Some(false) => self.cancel_pending_link(),
                None => {}
            }
        }
        // Draft recovery prompt (centred modal).
        if let Some((draft_path, draft_text)) = self.draft_prompt.clone() {
            // Some(true) = restore, Some(false) = discard,
            // Some(None) = later (keep the draft file, ask again
            // next launch).
            let mut close: Option<Option<bool>> = None;
            let mut later_resp: Option<egui::Response> = None;
            let modal = egui::Modal::new(egui::Id::new("draft-prompt")).show(ctx, |ui| {
                ui.set_width(420.0);
                ui.heading(tr(l, "dlg.draft_title"));
                ui.label(tr(l, "dlg.draft_body"));
                dialog_button_row(ui, |ui| {
                    if dialog_primary_button(ui, accent, tr(l, "dlg.restore")).clicked() {
                        close = Some(Some(true));
                    }
                    if ui.button(tr(l, "dlg.discard")).clicked() {
                        close = Some(Some(false));
                    }
                    let resp = ui.button(tr(l, "dlg.later"));
                    if resp.clicked() {
                        close = Some(None);
                    }
                    later_resp = Some(resp);
                });
            });
            // Keyboard reachability: focus the safe default
            // (Later), like the other dialogs' Cancel buttons.
            if let Some(resp) = &later_resp {
                self.dialog_autofocus("draft", resp);
            }
            if close.is_none() && modal.should_close() {
                close = Some(None);
            }
            if let Some(action) = close {
                if let Some(restore) = action {
                    if restore {
                        self.commit_whole(&draft_text);
                        self.status_msg = tr(l, "msg.draft_restored");
                    }
                    let _ = std::fs::remove_file(&draft_path);
                }
                self.draft_prompt = None;
            }
        }
        // Untitled draft recovery (v10): offered at every startup,
        // one draft at a time, after any titled-file draft prompt.
        // Restoring with a document open opens a new window; on an
        // empty start it restores in place. Discard deletes the file.
        if self.draft_prompt.is_none() {
            if let Some((draft_path, draft_text)) = self.untitled_draft_prompt.clone() {
                let remaining = self.untitled_draft_queue.len();
                // "discard_all" needs a second confirming click.
                let confirm_id = egui::Id::new("draft-discard-all-confirm");
                let mut confirming: bool =
                    ctx.data_mut(|d| d.get_temp(confirm_id)).unwrap_or(false);
                // Some(true) = restore, Some(false) = discard,
                // Some(None) = later; discard_all separate flag.
                let mut close: Option<Option<bool>> = None;
                let mut discard_all = false;
                let mut later_resp: Option<egui::Response> = None;
                let modal =
                    egui::Modal::new(egui::Id::new("untitled-draft-prompt")).show(ctx, |ui| {
                        ui.set_width(460.0);
                        ui.heading(tr(l, "dlg.draft_title"));
                        ui.label(tr(l, "dlg.untitled_draft_body"));
                        if remaining > 0 {
                            ui.label(tr_fmt(
                                l,
                                "dlg.draft_more",
                                &[&remaining.to_string()],
                            ));
                        }
                        if confirming {
                            ui.label(tr_fmt(
                                l,
                                "dlg.discard_all_confirm",
                                &[&remaining.to_string()],
                            ));
                            dialog_button_row(ui, |ui| {
                                if ui.button(tr(l, "dlg.discard_all")).clicked() {
                                    discard_all = true;
                                }
                                if ui.button(tr(l, "dlg.cancel")).clicked() {
                                    confirming = false;
                                }
                            });
                        } else {
                            dialog_button_row(ui, |ui| {
                                if dialog_primary_button(ui, accent, tr(l, "dlg.restore")).clicked() {
                                    close = Some(Some(true));
                                }
                                if ui.button(tr(l, "dlg.discard")).clicked() {
                                    close = Some(Some(false));
                                }
                                if remaining > 0
                                    && ui.button(tr(l, "dlg.discard_all")).clicked()
                                {
                                    confirming = true;
                                }
                                let resp = ui.button(tr(l, "dlg.later"));
                                if resp.clicked() {
                                    close = Some(None);
                                }
                                later_resp = Some(resp);
                            });
                        }
                    });
                if let Some(resp) = &later_resp {
                    self.dialog_autofocus("untitled-draft", resp);
                }
                if close.is_none() && !discard_all && modal.should_close() {
                    close = Some(None);
                }
                ctx.data_mut(|d| d.insert_temp(confirm_id, confirming && !discard_all && close.is_none()));
                if discard_all {
                    let _ = std::fs::remove_file(&draft_path);
                    for (path, _) in self.untitled_draft_queue.drain(..) {
                        let _ = std::fs::remove_file(&path);
                    }
                    self.untitled_draft_prompt = None;
                } else if let Some(action) = close {
                    match action {
                        Some(restore) => {
                            if restore {
                                if self.can_restore_draft_in_place() {
                                    self.restore_draft_text(&draft_text);
                                } else {
                                    self.window_requests
                                        .push(WindowRequest::OpenDraft(draft_text.clone()));
                                }
                            }
                            let _ = std::fs::remove_file(&draft_path);
                            self.untitled_draft_prompt = None;
                            self.advance_untitled_draft_prompt();
                        }
                        None => {
                            // Later: keep every draft file; stop
                            // asking for this session.
                            self.untitled_draft_prompt = None;
                            self.untitled_draft_queue.clear();
                        }
                    }
                }
            }
        }
        // Unsaved-changes confirmation for New/Close/Open
        // (confirm_on_exit): same Save/Discard/Cancel choice as
        // closing the window, so Ctrl+N/W/O cannot bypass it.
        let pending = self
            .pending_doc_action
            .clone()
            .filter(|_| self.external_conflict.is_none());
        if let Some(pending) = pending {
            let mut action: Option<&str> = None;
            // Wording names the held action, so "Save changes
            // before closing?" is not shown for New/Open.
            let body = match &pending {
                PendingDocAction::New => tr(l, "dlg.new_body"),
                PendingDocAction::Close => tr(l, "dlg.close_body"),
                PendingDocAction::Load(path) => {
                    tr_fmt(l, "dlg.open_body", &[&path.display().to_string()])
                }
                PendingDocAction::ImportPandoc { source, .. } => {
                    tr_fmt(l, "dlg.open_body", &[&source.display().to_string()])
                }
            };
            let mut cancel_resp: Option<egui::Response> = None;
            egui::Window::new(tr(l, "dlg.exit_title")).id(egui::Id::new(("openmd-window", "dlg.exit_title", 1)))
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(body);
                    dialog_button_row(ui, |ui| {
                        if dialog_primary_button(ui, accent, tr(l, "dlg.save")).clicked() {
                            action = Some("save");
                        }
                        if ui.button(tr(l, "dlg.exit_discard")).clicked() {
                            action = Some("discard");
                        }
                        let resp = ui.button(tr(l, "dlg.cancel"));
                        if resp.clicked() {
                            action = Some("cancel");
                        }
                        cancel_resp = Some(resp);
                    });
                });
            if let Some(resp) = &cancel_resp {
                self.dialog_autofocus("pending", resp);
            }
            if action.is_none() && ctx.input(|i| i.key_pressed(Key::Escape)) {
                action = Some("cancel");
            }
            match action {
                Some("save") => {
                    if self.save() {
                        self.execute_pending_doc_action();
                    }
                    // Save failed/cancelled: keep the pending action
                    // (and the document) so the user can retry.
                }
                Some("discard") => {
                    self.execute_pending_doc_action();
                }
                Some("cancel") => {
                    self.pending_doc_action = None;
                }
                _ => {}
            }
        }
        // Exit confirmation (confirm_on_exit with unsaved changes).
        // Suppressed while an external conflict is open: that
        // dialog answers first (I1 sequencing).
        if self.exit_confirm_open && self.external_conflict.is_none() {
            let mut action: Option<&str> = None;
            let mut cancel_resp: Option<egui::Response> = None;
            egui::Window::new(tr(l, "dlg.exit_title")).id(egui::Id::new(("openmd-window", "dlg.exit_title", 2)))
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(tr(l, "dlg.exit_body"));
                    dialog_button_row(ui, |ui| {
                        if dialog_primary_button(ui, accent, tr(l, "dlg.save")).clicked() {
                            action = Some("save");
                        }
                        if ui.button(tr(l, "dlg.exit_discard")).clicked() {
                            action = Some("discard");
                        }
                        let resp = ui.button(tr(l, "dlg.cancel"));
                        if resp.clicked() {
                            action = Some("cancel");
                        }
                        cancel_resp = Some(resp);
                    });
                });
            if let Some(resp) = &cancel_resp {
                self.dialog_autofocus("exit", resp);
            }
            if action.is_none() && ctx.input(|i| i.key_pressed(Key::Escape)) {
                action = Some("cancel");
            }
            match action {
                Some("save") => {
                    if self.save() {
                        self.exit_confirm_open = false;
                        self.exit_confirmed = true;
                        self.close_requested = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    // Save failed (e.g. untitled, dialog cancelled):
                    // stay open so the user can decide again.
                }
                Some("discard") => {
                    self.exit_confirm_open = false;
                    self.exit_confirmed = true;
                    self.close_requested = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Some("cancel") => {
                    self.exit_confirm_open = false;
                }
                _ => {}
            }
        }
        // About.
        if self.about_open {
            let mut about_open = true;
            egui::Window::new(tr(l, "dlg.about_title")).id(egui::Id::new(("openmd-window", "dlg.about_title", 1)))
                .open(&mut about_open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.heading(concat!("OpenMD ", env!("CARGO_PKG_VERSION")));
                    ui.label(tr(l, "dlg.about_body1"));
                    ui.label(tr(l, "dlg.about_body2"));
                    ui.label(tr(l, "dlg.about_body3"));
                });
            self.about_open = about_open;
        }

        // Help → Markdown Reference: built-in cheat sheet.
        if self.md_reference_open {
            let mut open = true;
            egui::Window::new(tr(l, "help.md_reference")).id(egui::Id::new(("openmd-window", "help.md_reference", 1)))
                .open(&mut open)
                .collapsible(false)
                .default_size([520.0, 560.0])
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        let body = match l {
                            crate::i18n::Lang::En => MD_REFERENCE_EN,
                            crate::i18n::Lang::ZhCn => MD_REFERENCE_ZH_CN,
                            crate::i18n::Lang::ZhTw => MD_REFERENCE_ZH_TW,
                        };
                        ui.label(egui::RichText::new(body).monospace().size(13.0));
                    });
                });
            self.md_reference_open = open;
        }
        // Status-bar word count detail.
        if self.word_count_open
            && ctx.input(|i| i.key_pressed(Key::Escape))
        {
            self.word_count_open = false;
        }
        if self.word_count_open {
            let mut open = true;
            // One口径 with the status bar, uncommitted buffers
            // included, cached (B4).
            let (stats, chars_no_spaces, paragraphs, headings) =
                self.word_count_detail();
            egui::Window::new(tr(l, "status.detail_title")).id(egui::Id::new(("openmd-window", "status.detail_title", 1)))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                // Anchored to the status bar it was opened from.
                .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-12.0, -40.0))
                .show(ctx, |ui| {
                    ui.label(tr_fmt(l, "status.detail_words", &[&stats.words.to_string()]));
                    ui.label(tr_fmt(l, "status.detail_chars", &[&stats.chars.to_string()]));
                    ui.label(tr_fmt(
                        l,
                        "status.detail_chars_no_spaces",
                        &[&chars_no_spaces.to_string()],
                    ));
                    ui.label(tr_fmt(l, "status.detail_lines", &[&stats.lines.to_string()]));
                    ui.label(tr_fmt(
                        l,
                        "status.detail_paragraphs",
                        &[&paragraphs.to_string()],
                    ));
                    ui.label(tr_fmt(
                        l,
                        "status.detail_headings",
                        &[&headings.to_string()],
                    ));
                    ui.label(tr_fmt(
                        l,
                        "status.detail_reading",
                        &[&stats.reading_minutes.max(0.0).round().to_string()],
                    ));
                });
            self.word_count_open = open;
        }
        // Pandoc missing: install instructions (File → Export/Import
        // with Pandoc). The dialog is the notice — never a silent fail.
        if let Some(notice) = self.pandoc_notice.clone() {
            let mut open = true;
            egui::Window::new(tr(l, "dlg.pandoc_missing_title")).id(egui::Id::new(("openmd-window", "dlg.pandoc_missing_title", 1)))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(notice);
                });
            if !open {
                self.pandoc_notice = None;
            }
        }
        // Settings window (Typora Preferences layout; see
        // settings.rs). Changes apply immediately and are written
        // to config.json — there is no Save/Cancel.
        crate::settings::show(self, ctx, l);
        // Quick Open (Ctrl+P): fuzzy file picker over the current
        // folder and its subfolders.
        if self.qo_open {
            let modal = egui::Modal::new(egui::Id::new("quick-open")).show(ctx, |ui| {
                    ui.set_width(540.0);
                    ui.heading(tr(l, "qo.title"));
                    ui.label(tr(l, "qo.hint"));
                    let resp = egui::TextEdit::singleline(&mut self.qo_query)
                        .desired_width(f32::INFINITY)
                        .show(ui)
                        .response;
                    self.register_other_text_field(resp.id, TextFieldOwner::QuickOpen);
                    if self.qo_focus_requested {
                        resp.request_focus();
                        self.qo_focus_requested = false;
                    }
                    if resp.changed() {
                        self.qo_refresh();
                    }
                    // Same lost-focus-on-Enter trap as the find bar:
                    // Quick Open's headline "Enter opens the first
                    // match" never fired (v17-c).
                    if (resp.has_focus() || resp.lost_focus())
                        && !self.ime_composing
                        && ui.input(|i| i.key_pressed(Key::Enter))
                    {
                        self.qo_open_selected();
                    }
                    if !self.ime_composing
                        && ui.input(|i| i.key_pressed(Key::ArrowDown))
                        && !self.qo_results.is_empty()
                    {
                        self.qo_selected = (self.qo_selected + 1) % self.qo_results.len();
                    }
                    if !self.ime_composing
                        && ui.input(|i| i.key_pressed(Key::ArrowUp))
                        && !self.qo_results.is_empty()
                    {
                        self.qo_selected = if self.qo_selected == 0 {
                            self.qo_results.len() - 1
                        } else {
                            self.qo_selected - 1
                        };
                    }
                    egui::ScrollArea::vertical()
                        .id_salt("quick-open-list")
                        .max_height(300.0)
                        .show(ui, |ui| {
                            if self.folder.is_none() && self.doc_dir().is_none() {
                                ui.label(tr(l, "qo.empty_folder"));
                            } else if self.qo_results.is_empty() {
                                ui.label(tr(l, "qo.no_results"));
                            } else {
                                let root = self
                                    .qo_index_root
                                    .clone()
                                    .or_else(|| self.folder.clone())
                                    .unwrap_or_default();
                                for (i, path) in self.qo_results.clone().iter().enumerate() {
                                    let rel = path
                                        .strip_prefix(&root)
                                        .map(|r| r.display().to_string())
                                        .unwrap_or_else(|_| path.display().to_string());
                                    let selected = i == self.qo_selected;
                                    if ui.selectable_label(selected, rel).clicked() {
                                        self.qo_selected = i;
                                        self.qo_open_selected();
                                    }
                                }
                            }
                        });
                    ui.label(tr_fmt(l, "qo.files_indexed", &[&self.qo_index.len().to_string()]));
                });
            if modal.should_close() {
                self.qo_open = false;
            }
        }
        // Floating format toolbar (Typora 1.14): appears above the
        // editor while text is selected in the block being edited.
        let show_toolbar = self.config.floating_toolbar
            && self.editing.is_some()
            && self
                .edit_cursor
                .clone()
                .map(|r| r.start < r.end)
                .unwrap_or(false);
        if show_toolbar {
            // Follow the selection: centred above it, clamped to
            // the window; below it when there is no room above.
            let screen = ctx.screen_rect();
            let pos = match self.edit_selection_rect {
                Some(sel) => floating_toolbar_pos(sel, screen),
                None => egui::pos2(screen.center().x - 110.0, screen.min.y + 44.0),
            };
            egui::Window::new("openmd-format-bar")
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .fixed_pos(pos)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        // Flat icon-style buttons with named
                        // tooltips (Typora's selection toolbar);
                        // "</>" instead of an English "Code" label
                        // in every interface language.
                        let mut action: Option<FormatKind> = None;
                        let mut fmt_btn = |ui: &mut egui::Ui,
                                           label: RichText,
                                           tip_key: &str,
                                           kind: FormatKind| {
                            if ui
                                .add(egui::Button::new(label).frame(false))
                                .on_hover_text(tr(l, tip_key))
                                .clicked()
                            {
                                action = Some(kind);
                            }
                        };
                        fmt_btn(ui, RichText::new("B").strong(), "fmt.bold", FormatKind::Bold);
                        fmt_btn(ui, RichText::new("I"), "fmt.italic", FormatKind::Italic);
                        fmt_btn(ui, RichText::new("</>"), "fmt.inline_code", FormatKind::Code);
                        fmt_btn(ui, RichText::new(tr(l, "fmt.link")), "fmt.link", FormatKind::Link);
                        fmt_btn(
                            ui,
                            RichText::new("S").strikethrough(),
                            "fmt.strikethrough",
                            FormatKind::Strikethrough,
                        );
                        if let Some(kind) = action {
                            self.apply_format_floating(kind);
                        }
                    });
                });
        }
        // Rename file.
        if let Some(target) = self.rename_target.clone() {
            let mut done: Option<bool> = None;
            let mut field_resp: Option<egui::Response> = None;
            egui::Window::new(tr(l, "dlg.rename_title")).id(egui::Id::new(("openmd-window", "dlg.rename_title", 1)))
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    let resp = egui::TextEdit::singleline(&mut self.rename_buf).show(ui).response;
                    self.register_other_text_field(resp.id, TextFieldOwner::Dialog);
                    if (resp.has_focus() || resp.lost_focus())
                        && ui.input(|i| i.key_pressed(Key::Enter))
                    {
                        done = Some(true);
                    }
                    field_resp = Some(resp);
                    dialog_button_row(ui, |ui| {
                        if dialog_primary_button(ui, accent, tr(l, "dlg.rename_btn")).clicked() {
                            done = Some(true);
                        }
                        if ui.button(tr(l, "dlg.cancel")).clicked() {
                            done = Some(false);
                        }
                    });
                });
            if let Some(resp) = &field_resp {
                self.dialog_autofocus("rename", resp);
            }
            if done.is_none() && ctx.input(|i| i.key_pressed(Key::Escape)) {
                done = Some(false);
            }
            if let Some(ok) = done {
                if ok && valid_file_name(&self.rename_buf).is_none() {
                    // Path traversal / empty name: keep the dialog
                    // open so the name can be fixed (I5).
                    self.status_msg = tr_fmt(
                        l,
                        "msg.rename_failed",
                        &[&format!("invalid file name: {}", self.rename_buf)],
                    );
                } else if ok {
                    let new_path = target
                        .with_file_name(valid_file_name(&self.rename_buf).unwrap());
                    // Renaming onto an existing file silently replaced
                    // it on Unix (v17-c): refuse instead. Dangling
                    // symlinks count; case-only renames of the same
                    // file do not (I5).
                    if rename_would_clobber(&target, &new_path) {
                        self.status_msg = tr_fmt(
                            l,
                            "msg.rename_failed",
                            &[&format!("{} already exists", new_path.display())],
                        );
                        self.rename_target = None;
                    } else {
                        match std::fs::rename(&target, &new_path) {
                            Ok(()) => {
                                if self.path.as_ref() == Some(&target) {
                                    self.path = Some(new_path);
                                }
                                self.status_msg = tr(l, "msg.renamed");
                            }
                            Err(e) => {
                                self.status_msg =
                                    tr_fmt(l, "msg.rename_failed", &[&e.to_string()])
                            }
                        }
                        if let Some(folder) = self.folder.clone() {
                            self.load_folder_contents(folder);
                        }
                        self.rename_target = None;
                    }
                } else {
                    self.rename_target = None;
                }
            }
        }
        // New file.
        if self.new_file_open {
            let mut done: Option<bool> = None;
            let mut field_resp: Option<egui::Response> = None;
            egui::Window::new(tr(l, "dlg.new_file_title")).id(egui::Id::new(("openmd-window", "dlg.new_file_title", 1)))
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(tr(l, "dlg.new_file_label"));
                    let resp = egui::TextEdit::singleline(&mut self.new_file_name).show(ui).response;
                    self.register_other_text_field(resp.id, TextFieldOwner::Dialog);
                    if (resp.has_focus() || resp.lost_focus())
                        && ui.input(|i| i.key_pressed(Key::Enter))
                    {
                        done = Some(true);
                    }
                    field_resp = Some(resp);
                    dialog_button_row(ui, |ui| {
                        if dialog_primary_button(ui, accent, tr(l, "dlg.create")).clicked() {
                            done = Some(true);
                        }
                        if ui.button(tr(l, "dlg.cancel")).clicked() {
                            done = Some(false);
                        }
                    });
                });
            if let Some(resp) = &field_resp {
                self.dialog_autofocus("new-file", resp);
            }
            if done.is_none() && ctx.input(|i| i.key_pressed(Key::Escape)) {
                done = Some(false);
            }
            if let Some(ok) = done {
                if ok && valid_file_name(&self.new_file_name).is_none() {
                    // Path traversal / empty name: keep the dialog
                    // open so the name can be fixed (I5).
                    if !self.new_file_name.trim().is_empty() {
                        self.status_msg = tr_fmt(
                            l,
                            "msg.create_failed",
                            &[&format!(
                                "invalid file name: {}",
                                self.new_file_name
                            )],
                        );
                    }
                } else if ok {
                    let raw = valid_file_name(&self.new_file_name).unwrap();
                    let name = if raw.ends_with(".md") {
                        raw.to_string()
                    } else {
                        format!("{raw}.md")
                    };
                    if let Some(folder) = self.folder.clone() {
                        let path = folder.join(name);
                        // create_new, never write: "New file" with an
                        // existing name used to truncate that file to
                        // "# \n" (v17-c data loss).
                        let created = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&path)
                            .and_then(|mut f| {
                                use std::io::Write;
                                f.write_all(b"# \n")
                            });
                        match created {
                            Ok(()) => {
                                self.load_folder_contents(folder);
                                self.load_file(path);
                            }
                            Err(e) => self.status_msg = tr_fmt(l, "msg.create_failed", &[&e.to_string()]),
                        }
                    }
                }
                if !ok || valid_file_name(&self.new_file_name).is_some() {
                    self.new_file_open = false;
                    self.new_file_name.clear();
                }
            }
        }
        // Delete confirm.
        if let Some(target) = self.delete_target.clone() {
            let mut done: Option<bool> = None;
            let mut cancel_resp: Option<egui::Response> = None;
            egui::Window::new(tr(l, "dlg.delete_title")).id(egui::Id::new(("openmd-window", "dlg.delete_title", 1)))
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(tr_fmt(l, "dlg.delete_body", &[&target.display().to_string()]));
                    dialog_button_row(ui, |ui| {
                        if ui.button(tr(l, "dlg.delete_btn")).clicked() {
                            done = Some(true);
                        }
                        let resp = ui.button(tr(l, "dlg.cancel"));
                        if resp.clicked() {
                            done = Some(false);
                        }
                        cancel_resp = Some(resp);
                    });
                });
            if let Some(resp) = &cancel_resp {
                self.dialog_autofocus("delete", resp);
            }
            if done.is_none() && ctx.input(|i| i.key_pressed(Key::Escape)) {
                done = Some(false);
            }
            if let Some(ok) = done {
                if ok {
                    let is_dir = target.is_dir();
                    let res = if is_dir {
                        std::fs::remove_dir_all(&target)
                    } else {
                        std::fs::remove_file(&target)
                    };
                    match res {
                        Ok(()) => {
                            if self.path.as_ref() == Some(&target) {
                                self.close_document();
                            }
                            self.status_msg = tr(l, "msg.deleted");
                        }
                        Err(e) => self.status_msg = tr_fmt(l, "msg.delete_failed", &[&e.to_string()]),
                    }
                    if let Some(folder) = self.folder.clone() {
                        self.load_folder_contents(folder);
                    }
                }
                self.delete_target = None;
            }
        }
        if !self.confirm_modal_open()
            && self.rename_target.is_none()
            && !self.new_file_open
            && self.delete_target.is_none()
            && self.draft_prompt.is_none()
            && self.untitled_draft_prompt.is_none()
            && self.save_as_encoding_prompt.is_none()
            && !self.table_picker_open
        {
            self.dialog_focused_for = None;
        }
    }

    /// Does the effective binding for `command` fire this frame?
    /// Looks the shortcut up in `self.bindings` (defaults overridden
    /// by conf.user.json), so a remapped shortcut works everywhere.
    fn hit_cmd(&mut self, ctx: &Context, command: &str) -> bool {
        let Some(sc) = self.bindings.get(command).copied() else {
            return false;
        };
        ctx.input_mut(|i| i.consume_shortcut(&sc))
    }

    /// One-time autofocus for a modal dialog's safe (Cancel) button
    /// so Tab/Enter work from the keyboard; reset when no dialog is
    /// open (see the end of `show_windows`).
    fn dialog_autofocus(&mut self, name: &'static str, resp: &egui::Response) {
        if self.dialog_focused_for != Some(name) {
            resp.request_focus();
            self.dialog_focused_for = Some(name);
        }
    }

    /// Pointer handling for cross-block selection, called at the
    /// top of the Preview render pass with last frame's recorded
    /// geometry. A press arms a potential drag; only movement
    /// past the click threshold turns it into a drag selection,
    /// so plain clicks keep their existing meaning (enter the
    /// block editor, follow a link, toggle a checkbox, image
    /// select, table toolbar, floating format bar) with no
    /// added latency. A double/triple click that does not drag
    /// selects the word/paragraph on release instead (see
    /// `finish_multi_click` and `crate::docsel::ClickTracker`
    /// for the timing model).
    pub fn doc_sel_pointer(&mut self, ui: &mut egui::Ui, clip: egui::Rect) {
        if !matches!(self.view, ViewMode::Preview) || self.any_modal_dialog_open() {
            return;
        }
        let (pressed, released, down, pos, time, modifiers) = ui.input(|i| {
            (
                i.pointer.button_pressed(egui::PointerButton::Primary),
                i.pointer.button_released(egui::PointerButton::Primary),
                i.pointer.button_down(egui::PointerButton::Primary),
                i.pointer.latest_pos(),
                i.time,
                i.modifiers,
            )
        });
        let Some(pos) = pos else { return };
        // Table column/row drags and image resize drags own the
        // pointer; abort any selection drag that started on their
        // handles.
        if self.table_drag.is_some() || self.images.is_resizing() {
            if let Some(drag) = self.sel_drag.take() {
                if drag.moved {
                    self.doc_sel = None;
                }
            }
            return;
        }
        if pressed {
            self.sel_suppress_click = false;
            if egui::Popup::is_any_open(ui.ctx()) {
                return;
            }
            // Inside the document viewport, excluding the
            // scrollbar strip on the right. Presses outside the
            // document do not start or continue a multi-click
            // sequence.
            if !clip.contains(pos) || pos.x > clip.right() - 14.0 {
                return;
            }
            // Press on the floating table toolbar: its click
            // route owns it; do not arm a selection drag.
            if self.table_toolbar_hit(pos, ui.ctx().cumulative_frame_nr()).is_some() {
                return;
            }
            let in_editor = self.editing_placeholder
                || (self.editing.is_some()
                    && self.editor_geom.as_ref().is_some_and(|g| {
                        Some(g.block_idx) == self.editing && g.rect.contains(pos)
                    }));
            let count = self.sel_click.press(time, pos, in_editor);
            let granularity = self.sel_click.granularity();
            // A double/triple click converts to a word/paragraph
            // selection on release only when the sequence
            // started in Preview (not inside an editor the user
            // was already using), without modifiers, and not on
            // a special click target whose first click already
            // acted (link follow, checkbox toggle, image
            // select, table toolbar, footnote jump) — those
            // keep their existing second-click behaviour (e.g.
            // image double-click edits its source).
            let multi_click_select = self.sel_click.from_preview
                && !modifiers.ctrl
                && !modifiers.command
                && !modifiers.alt
                && !(count >= 2 && self.multi_click_special_target(pos, ui.ctx().cumulative_frame_nr()));
            if self.editing.is_some() {
                // Press inside the editor: the TextEdit owns the
                // drag unless it leaves the editor (conversion in
                // the down branch). Press outside: arm a drag
                // anchored at the press point; the edit commits
                // only if the drag actually moves, so clicks on
                // other blocks / toolbars keep existing behaviour.
                // Record the first press's landing point in
                // another block, and snapshot the first click's
                // source offset on the second/third press —
                // before the editor renders this frame and its
                // TextEdit moves the cursor to the marker-shifted
                // galley position (v18 review).
                if count == 1 && !in_editor {
                    if let Some(offset) = self.hit_test_offset(ui, pos) {
                        if self.block_index_at(offset) != self.editing {
                            self.record_first_click_offset(offset);
                        }
                    }
                }
                let press_offset = if count >= 2 && self.sel_click.from_preview {
                    self.first_click_source_offset()
                } else {
                    None
                };
                self.sel_drag = Some(crate::docsel::SelDrag {
                    press_pos: pos,
                    anchor: 0..0,
                    granularity,
                    moved: false,
                    click_count: count,
                    multi_click_select,
                    from_editor: in_editor,
                    pending_anchor: !in_editor,
                    press_offset,
                });
                return;
            }
            if self.editing_placeholder {
                return;
            }
            let Some(offset) = self.hit_test_offset(ui, pos) else {
                return;
            };
            if count == 1 {
                self.record_first_click_offset(offset);
            }
            let anchor = self.anchor_range_at(offset, granularity);
            self.sel_drag = Some(crate::docsel::SelDrag {
                press_pos: pos,
                anchor,
                granularity,
                moved: false,
                click_count: count,
                multi_click_select,
                from_editor: false,
                pending_anchor: false,
                press_offset: Some(offset),
            });
            return;
        }
        if down {
            let Some(mut drag) = self.sel_drag.clone() else {
                return;
            };
            if !drag.moved && pos.distance(drag.press_pos) <= 4.0 {
                return;
            }
            if drag.from_editor {
                let outside = self.editor_geom.as_ref().is_none_or(|g| {
                    pos.y < g.rect.top() - 6.0 || pos.y > g.rect.bottom() + 6.0
                });
                if !outside {
                    return; // still a block-local TextEdit drag
                }
                self.convert_editor_drag(ui, &mut drag, pos);
                self.sel_drag = Some(drag);
                return;
            }
            if drag.pending_anchor {
                // First real movement: commit the block edit, then
                // resolve the anchor next frame against the fresh
                // geometry (the editor collapsing shifts blocks).
                if self.editing.is_some() {
                    self.commit_edit();
                    drag.moved = true;
                    self.sel_drag = Some(drag);
                    ui.ctx().request_repaint();
                    return;
                }
                let Some(offset) = self.hit_test_offset(ui, drag.press_pos) else {
                    self.sel_drag = None;
                    return;
                };
                drag.anchor = self.anchor_range_at(offset, drag.granularity);
                drag.pending_anchor = false;
            }
            drag.moved = true;
            self.update_drag_selection(ui, &drag, pos);
            self.autoscroll_drag(ui, clip, pos);
            self.sel_drag = Some(drag);
            return;
        }
        if released {
            let Some(mut drag) = self.sel_drag.take() else {
                return;
            };
            if !drag.moved
                && pos.distance(drag.press_pos) <= 4.0
                && self.finish_multi_click(&drag)
            {
                // Double/triple click without drag: word /
                // paragraph document selection; the row click
                // is suppressed inside.
                return;
            }
            if !drag.moved && pos.distance(drag.press_pos) > 4.0 {
                // Fast drag released before a down-frame saw the
                // movement: treat it as a drag, not a click.
                drag.moved = true;
                if drag.from_editor {
                    let outside = self.editor_geom.as_ref().is_none_or(|g| {
                        pos.y < g.rect.top() - 6.0 || pos.y > g.rect.bottom() + 6.0
                    });
                    if outside {
                        self.convert_editor_drag(ui, &mut drag, pos);
                    } else {
                        drag.moved = false;
                    }
                } else if drag.pending_anchor {
                    if self.editing.is_some() {
                        self.commit_edit();
                    }
                    if let Some(offset) = self.hit_test_offset(ui, drag.press_pos) {
                        drag.anchor = self.anchor_range_at(offset, drag.granularity);
                        drag.pending_anchor = false;
                        self.update_drag_selection(ui, &drag, pos);
                    }
                } else {
                    self.update_drag_selection(ui, &drag, pos);
                }
            } else if drag.moved && drag.pending_anchor && !drag.from_editor {
                // Fast drag from another block while editing:
                // press -> move (committed the edit, anchor still
                // pending) -> release, all before a down-frame
                // could resolve the anchor. Resolve it now from
                // the press point or the selection is lost (I1).
                if self.editing.is_some() {
                    self.commit_edit();
                }
                if let Some(offset) = self.hit_test_offset(ui, drag.press_pos) {
                    drag.anchor = self.anchor_range_at(offset, drag.granularity);
                    drag.pending_anchor = false;
                    self.update_drag_selection(ui, &drag, pos);
                }
            } else if drag.moved && !drag.from_editor && !drag.pending_anchor {
                // Final focus from the release position.
                self.update_drag_selection(ui, &drag, pos);
            }
            if drag.moved {
                // The block row's clicked() this frame must not
                // enter the editor / follow a link / toggle a task.
                self.sel_suppress_click = true;
            } else if !drag.from_editor {
                // Plain click in the document clears the selection;
                // row click handling does the rest.
                self.doc_sel = None;
            }
        }
    }

    pub(crate) fn hit_test_offset(
        &self,
        ui: &egui::Ui,
        pos: egui::Pos2,
    ) -> Option<usize> {
        let ctx = ui.ctx().clone();
        ctx.fonts(|fonts| {
            crate::docsel::hit_test(
                fonts,
                &self.text,
                &self.sel_segments,
                &self.sel_block_rects,
                pos,
            )
        })
    }

    /// Anchor range for a drag starting at `offset`.
    /// Right-click outside the document selection: drop the
    /// selection so the block's own context menu (spellcheck /
    /// table) is reachable again instead of the selection menu
    /// (v17 review suggestion). Inside the selection, keep it.
    pub fn clear_doc_sel_for_context_menu(&mut self, click_offset: Option<usize>) {
        if let Some(range) = self.doc_sel_range() {
            if click_offset.is_none_or(|o| o < range.start || o > range.end) {
                self.doc_sel = None;
            }
        }
    }

    fn anchor_range_at(
        &self,
        offset: usize,
        granularity: crate::docsel::SelGranularity,
    ) -> Range<usize> {
        match granularity {
            crate::docsel::SelGranularity::Char => offset..offset,
            crate::docsel::SelGranularity::Word => {
                crate::docsel::word_range_at(&self.text, offset)
            }
            crate::docsel::SelGranularity::Paragraph => {
                self.paragraph_range_at(offset)
            }
        }
    }

    /// Index of the top-level block containing `offset` (the
    /// first block ending after it, else the last block).
    /// Binary search over block source ends — blocks are in
    /// document order — so a double-click at the end of a
    /// 20,000-block document is O(log n), never a full scan
    /// (the Winc-style block index; v17 scanned linearly).
    fn block_index_at(&self, offset: usize) -> Option<usize> {
        let blocks = &self.parsed.blocks;
        if blocks.is_empty() {
            return None;
        }
        let i = blocks.partition_point(|b| b.source_end <= offset);
        Some(i.min(blocks.len() - 1))
    }

    /// Paragraph range at `offset` (triple-click selection):
    /// the innermost paragraph-like unit — a list item, a
    /// quote/callout inner paragraph, a table cell, a code
    /// line — falling back to the whole top-level block.
    fn paragraph_range_at(&self, offset: usize) -> Range<usize> {
        match self.block_index_at(offset) {
            Some(idx) => {
                Self::paragraph_range_in_block(&self.parsed.blocks[idx], offset, &self.text)
            }
            None => 0..self.text.len(),
        }
    }

    fn paragraph_range_in_block(
        block: &openmd_markdown::Block,
        offset: usize,
        text: &str,
    ) -> Range<usize> {
        use openmd_markdown::BlockKind;
        let contains = |start: usize, end: usize| offset >= start && offset < end;
        for item in &block.items {
            if contains(item.source_start, item.source_end) {
                for child in &item.children {
                    if contains(child.source_start, child.source_end) {
                        return Self::paragraph_range_in_block(child, offset, text);
                    }
                }
                return Self::trim_trailing_newline(
                    text,
                    item.source_start..item.source_end,
                );
            }
        }
        for child in &block.children {
            if contains(child.source_start, child.source_end) {
                return Self::paragraph_range_in_block(child, offset, text);
            }
        }
        match &block.kind {
            BlockKind::Table => Self::table_cell_range(text, offset)
                .unwrap_or_else(|| block.source_start..block.source_end),
            BlockKind::CodeBlock { .. }
            | BlockKind::Diagram { .. }
            | BlockKind::Math { .. } => Self::line_range_in(text, offset),
            _ => Self::trim_trailing_newline(
                text,
                block.source_start..block.source_end,
            ),
        }
    }

    fn trim_trailing_newline(text: &str, mut range: Range<usize>) -> Range<usize> {
        while range.end > range.start
            && text[..range.end].ends_with(['\n', '\r'])
        {
            range.end -= 1;
        }
        range
    }

    /// Source line containing `offset`, without its terminator.
    fn line_range_in(text: &str, offset: usize) -> Range<usize> {
        let offset = offset.min(text.len());
        let start = text[..offset].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let end = text[offset..]
            .find('\n')
            .map(|i| offset + i)
            .unwrap_or(text.len());
        Self::trim_trailing_newline(text, start..end)
    }

    /// Table cell content range at `offset`: the pipe-delimited
    /// segment of the source line, trimmed of padding spaces.
    fn table_cell_range(text: &str, offset: usize) -> Option<Range<usize>> {
        let line = Self::line_range_in(text, offset);
        let bytes = text.as_bytes();
        let mut seg_start = line.start;
        let mut i = line.start;
        while i <= line.end {
            let at_pipe = i < line.end
                && bytes[i] == b'|'
                && (i == 0 || bytes[i - 1] != b'\\');
            if at_pipe || i == line.end {
                if offset >= seg_start && offset <= i {
                    let mut start = seg_start;
                    let mut end = i;
                    while start < end && matches!(bytes[start], b' ' | b'\t') {
                        start += 1;
                    }
                    while end > start && matches!(bytes[end - 1], b' ' | b'\t') {
                        end -= 1;
                    }
                    return (start < end).then_some(start..end);
                }
                seg_start = i + 1;
            }
            i += 1;
        }
        None
    }

    /// Whether `pos` hits a special click target (last frame's
    /// recorded rects) whose click already acted on the first
    /// click of a sequence: link, task checkbox, footnote,
    /// diagram link, table toolbar, image (incl. its handles /
    /// controls / retry button). Double-clicks there keep the
    /// existing behaviour instead of selecting a word.
    /// Fresh table-toolbar button under `pos`, if any (see
    /// `table_toolbar_rect_fresh` for why stale rects never hit).
    pub fn table_toolbar_hit(
        &self,
        pos: egui::Pos2,
        now_frame: u64,
    ) -> Option<(usize, TableToolbarAction)> {
        self.table_toolbar_rects
            .iter()
            .find(|(_, _, r, f)| table_toolbar_rect_fresh(*f, now_frame) && r.contains(pos))
            .map(|(bidx, action, _, _)| (*bidx, *action))
    }

    fn multi_click_special_target(&self, pos: egui::Pos2, now_frame: u64) -> bool {
        self.task_rects.iter().any(|(_, _, r)| r.contains(pos))
            || self.link_rects.iter().any(|(_, r, _)| r.contains(pos))
            || self.footnote_rects.iter().any(|(_, r, _)| r.contains(pos))
            || self.diagram_links.iter().any(|(_, r, _)| r.contains(pos))
            || self.table_toolbar_hit(pos, now_frame).is_some()
            || self.sel_block_rects.iter().any(|b| {
                self.images.image_at(b.idx, pos).is_some()
                    || self.images.handle_hit(b.idx, pos)
                    || self.images.controls_hit(b.idx, pos)
                    || self.images.retry_at(b.idx, pos).is_some()
            })
    }

    /// Record where the first press of a click sequence landed
    /// in the source (relative to its block's start), from the
    /// rendered-geometry hit test. See
    /// `crate::docsel::ClickTracker::first_rel_offset`.
    fn record_first_click_offset(&mut self, offset: usize) {
        if let Some(idx) = self.block_index_at(offset) {
            let start = self.parsed.blocks[idx].source_start;
            self.sel_click.first_rel_offset =
                Some(offset.saturating_sub(start));
        }
    }

    /// Document source offset the first click of the current
    /// multi-click sequence landed on, snapshotted at the
    /// second press. For blocks whose click placement sets
    /// `edit_cursor` from the rendered hit test (inline-
    /// expansion blocks and tables) that cursor is the exact
    /// landing point, already relative to the post-commit edit
    /// buffer. Other blocks (code/math/…) open with the cursor
    /// at the block end, so their landing point comes from the
    /// recorded first-press hit offset instead.
    fn first_click_source_offset(&self) -> Option<usize> {
        let idx = self.editing?;
        let kind = &self.parsed.blocks.get(idx)?.kind;
        let click_placed = crate::inline_edit::supports(kind)
            || matches!(kind, openmd_markdown::BlockKind::Table);
        if click_placed {
            if let Some(cursor) = &self.edit_cursor {
                let byte = crate::docsel::floor_boundary(
                    &self.edit_buf,
                    cursor.start.min(self.edit_buf.len()),
                );
                return Some(self.editing_range.start + byte);
            }
        }
        self.sel_click.first_rel_offset.map(|rel| {
            let byte = crate::docsel::floor_boundary(
                &self.edit_buf,
                rel.min(self.edit_buf.len()),
            );
            self.editing_range.start + byte
        })
    }

    /// Edit-buffer byte offset a multi-click / editor drag
    /// should anchor at. Prefers the press offset recorded
    /// before inline-marker expansion shifted the editor
    /// galley (double-clicking the first word of `# Hi there`,
    /// `- item` or a short `**bold**` used to select the
    /// marker); falls back to reverse-mapping the press
    /// position through the galley for presses that started
    /// inside an already-open editor, where the galley is the
    /// surface the user actually pressed on.
    fn editor_press_byte(
        &self,
        drag: &crate::docsel::SelDrag,
        geom: &crate::docsel::EditorGeom,
    ) -> usize {
        if let Some(byte) = drag
            .press_offset
            .and_then(|o| o.checked_sub(geom.src_start))
            .filter(|b| *b <= self.edit_buf.len())
        {
            return crate::docsel::floor_boundary(&self.edit_buf, byte);
        }
        let cursor = geom
            .galley
            .cursor_from_pos(drag.press_pos - geom.galley_pos);
        self.edit_buf
            .char_indices()
            .nth(cursor.index)
            .map(|(b, _)| b)
            .unwrap_or(self.edit_buf.len())
    }

    /// Finish a double/triple click that did not drag: select
    /// the word/paragraph as the document selection (Typora),
    /// so Copy / Copy as Markdown / typing / Shift+arrows use
    /// the v17 selection semantics. Returns false when this
    /// release is not such a click and the old handling
    /// applies.
    ///
    /// The first click already entered the block editor
    /// immediately (no delay); here that editor is committed —
    /// a no-op when nothing was typed, so the document is
    /// untouched — and replaced by the selection.
    fn finish_multi_click(&mut self, drag: &crate::docsel::SelDrag) -> bool {
        use crate::docsel::SelGranularity;
        if drag.click_count < 2 || !drag.multi_click_select || drag.moved {
            return false;
        }
        let range = if self.editing.is_some() {
            let Some(geom) = self.editor_geom.clone() else {
                return false;
            };
            let byte = self.editor_press_byte(drag, &geom);
            let range = match drag.granularity {
                SelGranularity::Char => return false,
                SelGranularity::Word => {
                    let r = crate::docsel::word_range_at(&self.edit_buf, byte);
                    (geom.src_start + r.start)..(geom.src_start + r.end)
                }
                SelGranularity::Paragraph => {
                    let unchanged = self
                        .parsed
                        .blocks
                        .get(geom.block_idx)
                        .is_some_and(|b| b.source == self.edit_buf);
                    if unchanged {
                        // Document ranges are exact and stay
                        // valid across the no-op commit.
                        self.paragraph_range_at(geom.src_start + byte)
                    } else {
                        let r = self.editor_paragraph_range(byte);
                        (geom.src_start + r.start)..(geom.src_start + r.end)
                    }
                }
            };
            self.commit_edit();
            range
        } else if drag.pending_anchor {
            return false;
        } else {
            // Anchor was resolved at press time against the
            // rendered geometry (word/paragraph at the point).
            drag.anchor.clone()
        };
        let start = crate::docsel::floor_boundary(&self.text, range.start);
        let end = crate::docsel::floor_boundary(&self.text, range.end);
        if start >= end || end > self.text.len() {
            return false;
        }
        self.doc_sel = Some(crate::docsel::DocSelection {
            anchor: start,
            focus: end,
        });
        self.preview_select_all = false;
        if let Some(idx) = self.block_index_at(start) {
            self.focus_block = Some(idx);
        }
        // The block row's clicked() this frame must not
        // re-enter the editor / follow a link / toggle a task.
        self.sel_suppress_click = true;
        true
    }

    /// Paragraph range inside the block editor buffer at
    /// `byte` (edit-buffer coordinates), for a triple-click
    /// after the buffer was modified: table cell / code or
    /// list line / blank-line-delimited chunk.
    fn editor_paragraph_range(&self, byte: usize) -> Range<usize> {
        use openmd_markdown::BlockKind;
        let kind = self
            .editing
            .and_then(|idx| self.parsed.blocks.get(idx))
            .map(|b| &b.kind);
        match kind {
            Some(BlockKind::Table) => {
                Self::table_cell_range(&self.edit_buf, byte)
                    .unwrap_or(0..self.edit_buf.len())
            }
            Some(
                BlockKind::CodeBlock { .. }
                | BlockKind::Diagram { .. }
                | BlockKind::Math { .. }
                | BlockKind::List { .. },
            ) => Self::line_range_in(&self.edit_buf, byte),
            _ => {
                let text = &self.edit_buf;
                let byte = byte.min(text.len());
                let start = text[..byte]
                    .rfind("\n\n")
                    .map(|i| i + 2)
                    .unwrap_or(0);
                let end = text[byte..]
                    .find("\n\n")
                    .map(|i| byte + i)
                    .unwrap_or(text.len());
                Self::trim_trailing_newline(text, start..end)
            }
        }
    }

    /// Convert a drag that started inside the block editor and
    /// left it into a document selection anchored at the press
    /// point (word/paragraph granularity from the click count).
    fn convert_editor_drag(
        &mut self,
        ui: &egui::Ui,
        drag: &mut crate::docsel::SelDrag,
        pos: egui::Pos2,
    ) {
        let Some(geom) = self.editor_geom.clone() else {
            return;
        };
        let byte = self.editor_press_byte(drag, &geom);
        drag.anchor = match drag.granularity {
            crate::docsel::SelGranularity::Char => {
                (geom.src_start + byte)..(geom.src_start + byte)
            }
            crate::docsel::SelGranularity::Word => {
                let r = crate::docsel::word_range_at(&self.edit_buf, byte);
                (geom.src_start + r.start)..(geom.src_start + r.end)
            }
            crate::docsel::SelGranularity::Paragraph => {
                let unchanged = self
                    .parsed
                    .blocks
                    .get(geom.block_idx)
                    .is_some_and(|b| b.source == self.edit_buf);
                if unchanged {
                    self.paragraph_range_at(geom.src_start + byte)
                } else {
                    let r = self.editor_paragraph_range(byte);
                    (geom.src_start + r.start)..(geom.src_start + r.end)
                }
            }
        };
        drag.from_editor = false;
        drag.moved = true;
        // Commit the edit (the anchor offsets stay valid: the
        // buffer replaces the block source verbatim). Geometry
        // for the focus is one frame stale; it refines as the
        // drag continues and on release.
        self.commit_edit();
        self.update_drag_selection(ui, drag, pos);
    }

    /// Whether a drag from `anchor` to `focus` crosses between
    /// the document body and the footnote area (or between two
    /// footnote definitions). Footnote definitions render at
    /// the end of the document but keep their true source
    /// offsets, so a body-to-footnote drag used to select the
    /// whole source range in between — the copy then contained
    /// text the highlight never showed (v19 review B-8). Such
    /// drags simply do not extend past the boundary.
    pub fn drag_crosses_footnote_zone(
        footnote_ranges: &[Range<usize>],
        anchor: &Range<usize>,
        focus: &Range<usize>,
    ) -> bool {
        let anchor_note = footnote_ranges
            .iter()
            .find(|r| anchor.start >= r.start && anchor.start < r.end);
        match anchor_note {
            Some(note) => focus.start < note.start || focus.end > note.end,
            None => footnote_ranges
                .iter()
                .any(|r| focus.start < r.end && focus.end > r.start),
        }
    }

    fn update_drag_selection(
        &mut self,
        ui: &egui::Ui,
        drag: &crate::docsel::SelDrag,
        pos: egui::Pos2,
    ) {
        let Some(offset) = self.hit_test_offset(ui, pos) else {
            return;
        };
        let focus_range = self.anchor_range_at(offset, drag.granularity);
        // Keep the drag on one side of the body/footnote-area
        // boundary (B-8): ignore focus points across it, so the
        // selection stays at its last in-zone extent.
        let footnote_ranges: Vec<Range<usize>> = self
            .parsed
            .blocks
            .iter()
            .filter(|b| {
                matches!(b.kind, openmd_markdown::BlockKind::FootnoteDef { .. })
            })
            .map(|b| b.source_start..b.source_end)
            .collect();
        if !footnote_ranges.is_empty()
            && Self::drag_crosses_footnote_zone(
                &footnote_ranges,
                &drag.anchor,
                &focus_range,
            )
        {
            return;
        }
        let (anchor, focus) = if focus_range.end <= drag.anchor.start {
            (drag.anchor.end, focus_range.start)
        } else if focus_range.start >= drag.anchor.end {
            (drag.anchor.start, focus_range.end)
        } else {
            (drag.anchor.start, drag.anchor.end)
        };
        self.doc_sel = Some(crate::docsel::DocSelection { anchor, focus });
        self.preview_select_all = false;
        if let Some(idx) = self.block_index_at(focus) {
            self.focus_block = Some(idx);
        }
    }

    /// Scroll the document while drag-selecting near the
    /// viewport edges.
    fn autoscroll_drag(&self, ui: &mut egui::Ui, clip: egui::Rect, pos: egui::Pos2) {
        const EDGE: f32 = 36.0;
        const STEP: f32 = 48.0;
        if pos.y < clip.top() + EDGE {
            let rect = egui::Rect::from_min_size(
                egui::pos2(pos.x, clip.top() - STEP),
                egui::vec2(1.0, 1.0),
            );
            ui.scroll_to_rect(rect, None);
            ui.ctx().request_repaint();
        } else if pos.y > clip.bottom() - EDGE {
            let rect = egui::Rect::from_min_size(
                egui::pos2(pos.x, clip.bottom() + STEP),
                egui::vec2(1.0, 1.0),
            );
            ui.scroll_to_rect(rect, None);
            ui.ctx().request_repaint();
        }
    }

    /// Menu-bar keyboard navigation (v19): Alt+F/E/P/O/V/T/H
    /// (File/Edit/Paragraph/fOrmat/View/Themes/Help) and F10 open
    /// a top-level menu with its first row focused; Left/Right
    /// move between top-level menus while one is open (unless a
    /// submenu is open, where arrows belong to it). Previously
    /// Alt+F/F10 did nothing and Right behaved erratically.
    fn handle_menu_keys(&mut self, ctx: &Context) -> bool {
        // Alt+mnemonic / F10 must not hijack text input or a
        // modal (v19 review B-5): on macOS Option+letter is
        // character input, Alt+F inside rename/search/QuickOpen
        // opened the File menu behind the dialog, and a custom
        // Alt+letter binding was stolen by the mnemonic. Arrow
        // switching between already-open menus stays available.
        let text_or_modal = self.any_modal_dialog_open()
            || self.pending_load.is_some()
            || self.search.open
            || self.editing.is_some()
            || self.editing_placeholder
            || self.edit_focused
            || self.source_focused
            || self.other_text_field_focused(ctx);
        let events = ctx.input(|i| i.events.clone());
        for event in &events {
            let egui::Event::Key { key, pressed: true, modifiers, .. } = event else {
                continue;
            };
            let (key, modifiers) = (*key, *modifiers);
            let open_index = self
                .menu_button_ids
                .iter()
                .position(|id| egui::Popup::is_id_open(ctx, id.with("popup")));
            let custom_alt_binding = modifiers.alt
                && self.bindings.values().any(|sc| {
                    sc.modifiers.alt
                        && !sc.modifiers.command
                        && !sc.modifiers.ctrl
                        && sc.logical_key == key
                });
            let target = if modifiers.alt
                && !modifiers.command
                && !modifiers.ctrl
                && !modifiers.shift
                && !text_or_modal
                && self.doc_sel.is_none()
                && !custom_alt_binding
            {
                match key {
                    Key::F => Some(0),
                    Key::E => Some(1),
                    Key::P => Some(2),
                    Key::O => Some(3),
                    Key::V => Some(4),
                    Key::T => Some(5),
                    Key::H => Some(6),
                    _ => None,
                }
            } else if key == Key::F10
                && !modifiers.command
                && !modifiers.ctrl
                && !modifiers.alt
                && !modifiers.shift
                && !text_or_modal
            {
                Some(open_index.unwrap_or(0))
            } else if matches!(key, Key::ArrowLeft | Key::ArrowRight)
                && !modifiers.alt
                && !modifiers.command
                && !modifiers.ctrl
                && !modifiers.shift
                && open_index.is_some()
            {
                let submenu_open = ctx
                    .data(|d| d.get_temp::<u64>(egui::Id::new("openmd-submenu-open-frame")))
                    .is_some_and(|f| ctx.cumulative_frame_nr().saturating_sub(f) <= 1);
                if submenu_open {
                    None
                } else {
                    let n = self.menu_button_ids.len();
                    let cur = open_index.unwrap();
                    Some(if key == Key::ArrowRight {
                        (cur + 1) % n
                    } else {
                        (cur + n - 1) % n
                    })
                }
            } else {
                None
            };
            if let Some(idx) = target {
                if self.menu_button_ids.get(idx).is_none() {
                    // Auto-hidden bar never rendered yet: reveal
                    // it and open the menu after it renders.
                    self.menu_pending_open = Some(idx);
                    self.menu_bar_reveal = true;
                    ctx.input_mut(|i| {
                        i.events.retain(|e| {
                            !matches!(e, egui::Event::Key { key: k, pressed: true, .. } if *k == key)
                        })
                    });
                    return true;
                }
                if self.menu_button_ids.get(idx).is_some() {
                    crate::menus::open_top_menu(self, ctx, idx);
                    ctx.data_mut(|d| {
                        d.insert_temp(egui::Id::new("openmd-menu-focus-first"), true)
                    });
                    self.menu_bar_reveal = true;
                    ctx.input_mut(|i| {
                        i.events.retain(|e| {
                            !matches!(e, egui::Event::Key { key: k, pressed: true, .. } if *k == key)
                        })
                    });
                    return true;
                }
            }
        }
        false
    }

    /// Pure-keyboard entry into Preview editing (v19): with no
    /// caret/selection and no block being edited, an arrow/Home/End
    /// key plants a document caret at the focused (or first/last
    /// visible) block and the same event then moves it via
    /// `handle_doc_sel_keys`; Enter/F2 opens the block editor.
    /// Previously a document opened by keyboard (or after Esc)
    /// could not be entered without the mouse. Returns true when
    /// Enter/F2 was consumed (arrow entry returns false so the
    /// selection handler processes the event).
    fn handle_preview_keyboard_entry(&mut self, ctx: &Context) -> bool {
        if self.doc_sel.is_some()
            || self.editing.is_some()
            || self.editing_placeholder
            || self.preview_select_all
            || !matches!(self.view, ViewMode::Preview)
            || self.parsed.blocks.is_empty()
            || self.other_text_field_focused(ctx)
            || self.search.open
            || self.any_modal_dialog_open()
            || self.sidebar_focused
            || egui::Popup::is_any_open(ctx)
        {
            return false;
        }
        let events = ctx.input(|i| i.events.clone());
        for event in &events {
            let egui::Event::Key { key, pressed: true, modifiers, .. } = event else {
                continue;
            };
            let (key, modifiers) = (*key, *modifiers);
            if modifiers.alt {
                continue;
            }
            let forward = matches!(key, Key::ArrowDown | Key::ArrowRight | Key::Home);
            let backward = matches!(key, Key::ArrowUp | Key::ArrowLeft | Key::End);
            if forward || backward {
                if modifiers.command && !matches!(key, Key::Home | Key::End) {
                    continue;
                }
                let pos = if modifiers.command {
                    if key == Key::Home { 0 } else { self.text.len() }
                } else {
                    let visible: Vec<usize> =
                        self.sel_block_rects.iter().map(|b| b.idx).collect();
                    let target = match self.focus_block {
                        Some(idx)
                            if idx < self.parsed.blocks.len()
                                && (visible.is_empty() || visible.contains(&idx)) =>
                        {
                            Some(idx)
                        }
                        _ if forward => visible.iter().min().copied().or(Some(0)),
                        _ => visible
                            .iter()
                            .max()
                            .copied()
                            .or(Some(self.parsed.blocks.len() - 1)),
                    };
                    let Some(idx) = target else { return false };
                    let block = &self.parsed.blocks[idx];
                    self.focus_block = Some(idx);
                    if forward { block.source_start } else { block.source_end }
                };
                self.doc_sel = Some(crate::docsel::DocSelection { anchor: pos, focus: pos });
                return false;
            }
            if matches!(key, Key::Enter | Key::F2) && !modifiers.command && !modifiers.shift {
                // A keyboard-focused button keeps its Enter.
                if ctx.memory(|m| m.focused()).is_some() {
                    continue;
                }
                let visible_min = self.sel_block_rects.iter().map(|b| b.idx).min();
                let target = self
                    .focus_block
                    .filter(|idx| *idx < self.parsed.blocks.len())
                    .or(visible_min)
                    .unwrap_or(0);
                ctx.input_mut(|i| {
                    i.events.retain(|e| {
                        !matches!(e, egui::Event::Key { key: k, pressed: true, .. } if *k == key)
                    })
                });
                self.start_editing(target);
                return true;
            }
        }
        false
    }

    /// Keyboard handling for the cross-block document selection:
    /// Shift+arrows/Home/End extend the focus (across blocks,
    /// visual-line based for Up/Down/Home/End), plain arrows
    /// collapse, typing/Backspace/Delete/Enter replace the
    /// selection and continue in the block editor, Escape clears.
    /// Returns true when an event was consumed.
    fn handle_doc_sel_keys(&mut self, ctx: &Context) -> bool {
        if self.doc_sel.is_none()
            || self.editing.is_some()
            || self.editing_placeholder
            || !matches!(self.view, ViewMode::Preview)
            || self.other_text_field_focused(ctx)
            || self.search.open
            || self.any_modal_dialog_open()
            || self.sidebar_focused
            || egui::Popup::is_any_open(ctx)
        {
            return false;
        }
        let events = ctx.input(|i| i.events.clone());
        // Typing replaces the selection (Typora). Collect all
        // text committed this frame so fast typing lands whole.
        let typed: String = events
            .iter()
            .filter_map(|e| match e {
                egui::Event::Text(t) => Some(t.as_str()),
                egui::Event::Ime(egui::ImeEvent::Commit(t)) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        if !typed.is_empty() && !typed.chars().all(|c| c.is_control()) {
            self.replace_doc_selection(&typed);
            ctx.input_mut(|i| {
                i.events.retain(|e| {
                    !matches!(e, egui::Event::Text(_) | egui::Event::Ime(_))
                })
            });
            return true;
        }
        for event in &events {
            let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            else {
                continue;
            };
            let (key, modifiers) = (*key, *modifiers);
            if modifiers.alt && !matches!(key, Key::ArrowLeft | Key::ArrowRight) {
                continue;
            }
            let sel = self.doc_sel.unwrap();
            let range = sel.range();
            let shift = modifiers.shift;
            let word = modifiers.command || modifiers.alt;
            let mut new_sel: Option<crate::docsel::DocSelection> = None;
            let mut handled = true;
            match key {
                Key::ArrowLeft | Key::ArrowRight => {
                    let forward = key == Key::ArrowRight;
                    let move_from = |from: usize| -> usize {
                        if word {
                            if forward {
                                crate::docsel::next_word_end(&self.text, from)
                            } else {
                                crate::docsel::prev_word_start(&self.text, from)
                            }
                        } else {
                            crate::docsel::move_char(&self.text, from, forward)
                        }
                    };
                    if shift {
                        new_sel = Some(crate::docsel::DocSelection {
                            anchor: sel.anchor,
                            focus: move_from(sel.focus),
                        });
                    } else if !sel.is_empty() && !word {
                        let caret = if forward { range.end } else { range.start };
                        new_sel = Some(crate::docsel::DocSelection {
                            anchor: caret,
                            focus: caret,
                        });
                    } else {
                        let caret = move_from(sel.focus);
                        new_sel = Some(crate::docsel::DocSelection {
                            anchor: caret,
                            focus: caret,
                        });
                    }
                }
                Key::ArrowUp | Key::ArrowDown => {
                    let down = key == Key::ArrowDown;
                    if modifiers.command {
                        // Ctrl+Up/Down: document edge.
                        let edge = if down { self.text.len() } else { 0 };
                        new_sel = Some(if shift {
                            crate::docsel::DocSelection {
                                anchor: sel.anchor,
                                focus: edge,
                            }
                        } else {
                            crate::docsel::DocSelection {
                                anchor: edge,
                                focus: edge,
                            }
                        });
                    } else {
                        let from = if shift {
                            sel.focus
                        } else if down {
                            range.end
                        } else {
                            range.start
                        };
                        let target = ctx.fonts(|fonts| {
                            crate::docsel::move_visual_line(
                                fonts,
                                &self.text,
                                &self.sel_segments,
                                &self.sel_block_rects,
                                from,
                                down,
                            )
                        });
                        new_sel = Some(if shift {
                            crate::docsel::DocSelection {
                                anchor: sel.anchor,
                                focus: target,
                            }
                        } else {
                            crate::docsel::DocSelection {
                                anchor: target,
                                focus: target,
                            }
                        });
                    }
                }
                Key::Home | Key::End => {
                    let home = key == Key::Home;
                    let target = if modifiers.command {
                        if home { 0 } else { self.text.len() }
                    } else {
                        let from = if shift {
                            sel.focus
                        } else if home {
                            range.start
                        } else {
                            range.end
                        };
                        let (lo, hi) = ctx.fonts(|fonts| {
                            crate::docsel::visual_line_bounds(
                                fonts,
                                &self.text,
                                &self.sel_segments,
                                from,
                            )
                        });
                        if home { lo } else { hi }
                    };
                    new_sel = Some(if shift {
                        crate::docsel::DocSelection {
                            anchor: sel.anchor,
                            focus: target,
                        }
                    } else {
                        crate::docsel::DocSelection {
                            anchor: target,
                            focus: target,
                        }
                    });
                }
                Key::Backspace | Key::Delete => {
                    if modifiers.command {
                        handled = false;
                    } else if !sel.is_empty() {
                        self.replace_doc_selection("");
                    } else {
                        let caret = sel.focus;
                        let other = crate::docsel::move_char(
                            &self.text,
                            caret,
                            key == Key::Delete,
                        );
                        if other != caret {
                            self.doc_sel = Some(crate::docsel::DocSelection {
                                anchor: caret.min(other),
                                focus: caret.max(other),
                            });
                            self.replace_doc_selection("");
                        }
                    }
                }
                Key::Enter => {
                    if modifiers.command || modifiers.shift {
                        handled = false;
                    } else {
                        self.doc_sel_enter();
                    }
                }
                Key::Escape => {
                    self.doc_sel = None;
                }
                _ => handled = false,
            }
            if handled {
                if let Some(sel) = new_sel {
                    self.doc_sel = Some(sel);
                    self.preview_select_all = false;
                    if let Some(idx) = self
                        .parsed
                        .blocks
                        .iter()
                        .position(|b| sel.focus >= b.source_start && sel.focus <= b.source_end)
                    {
                        self.focus_block = Some(idx);
                        if !self.sel_block_rects.iter().any(|b| b.idx == idx) {
                            self.scroll_to = Some(idx);
                        }
                    }
                }
                ctx.input_mut(|i| {
                    i.events.retain(|e| {
                        !matches!(e, egui::Event::Key { key: k, pressed: true, .. } if *k == key)
                    })
                });
                return true;
            }
        }
        false
    }

    /// Enter with a document selection/caret: replace with a
    /// paragraph break in prose blocks; in list/table/code blocks
    /// delete the selection and insert a plain newline in the
    /// block editor (source semantics, like editing the block).
    fn doc_sel_enter(&mut self) {
        let Some(sel) = self.doc_sel else { return };
        let range = sel.range();
        let block_kind = self
            .parsed
            .blocks
            .iter()
            .find(|b| range.start >= b.source_start && range.start <= b.source_end)
            .map(|b| b.kind.clone());
        let prose = matches!(
            block_kind,
            Some(
                openmd_markdown::BlockKind::Paragraph
                    | openmd_markdown::BlockKind::Heading(_)
                    | openmd_markdown::BlockKind::BlockQuote
                    | openmd_markdown::BlockKind::Callout { .. }
            ) | None
        );
        if prose {
            self.replace_doc_selection("\n\n");
        } else {
            self.replace_doc_selection("");
            if self.editing.is_some() {
                if let Some(cursor) = self.edit_cursor.clone() {
                    let at = cursor.start.min(self.edit_buf.len());
                    self.edit_buf.insert(at, '\n');
                    self.prev_edit_buf = self.edit_buf.clone();
                    let byte = at + 1;
                    self.edit_cursor = Some(byte..byte);
                    self.pending_edit_cursor = Some(egui::text::CCursorRange::one(
                        egui::text::CCursor::new(
                            self.edit_buf[..byte].chars().count(),
                        ),
                    ));
                }
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &Context) {
        // IME composition: track preedit state and let the input
        // method own the keyboard while composing — candidate
        // selection keys (Enter/Escape/arrows/digits) must not
        // fire shortcuts, commit the block, or cancel the edit.
        // The events themselves are left for the focused TextEdit,
        // which renders the preedit and inserts the commit.
        let events = ctx.input(|i| i.events.clone());
        let was_composing = self.ime_composing;
        self.ime_composing = ime_composing_after(was_composing, &events);
        // Safety: composition whose focus moved to no widget or to
        // a non-text widget without a Disabled event must not wedge
        // shortcuts forever.
        if self.ime_composing {
            let focused = ctx.memory(|m| m.focused());
            let on_text = focused.is_some_and(|id| {
                self.doc_editor_ids.contains(&id)
                    || self.other_text_fields.iter().any(|(f, _)| *f == id)
                    || egui::text_edit::TextEditState::load(ctx, id).is_some()
            });
            if !on_text {
                self.ime_composing = false;
            }
        }
        if self.ime_composing || was_composing {
            return;
        }
        // Large file loading in the background: the central
        // area shows progress, but the old document is still
        // the one shortcuts would edit — and `install_loaded`
        // would then silently replace those edits. Only
        // non-editing chords run (open/new/close supersede or
        // cancel the load; save preserves the old document;
        // copy/zoom/window chords are read-only). Everything
        // else — typing over a selection, cut/paste, undo,
        // formatting, table/completion keys — waits for the
        // load to land or be cancelled. `install_loaded` also
        // drafts a dirty outgoing document as a backstop.
        if self.pending_load.is_some() {
            self.table_picker_open = false;
            if self.hit_cmd(ctx, "new_window") {
                self.window_requests.push(WindowRequest::NewWindow);
            } else if self.hit_cmd(ctx, "next_window") {
                self.window_requests.push(WindowRequest::FocusNext);
            } else if self.hit_cmd(ctx, "reopen_closed") {
                self.reopen_closed_file();
            } else if self.hit_cmd(ctx, "open_file") {
                self.open_with_dialog();
            } else if self.hit_cmd(ctx, "quick_open") {
                self.qo_open();
            } else if self.hit_cmd(ctx, "new_document") {
                self.new_document();
            } else if self.hit_cmd(ctx, "close_document") {
                self.close_document();
            } else if self.hit_cmd(ctx, "save") {
                self.save();
            } else if self.hit_cmd(ctx, "settings") {
                self.settings_open = true;
            } else if self.hit_cmd(ctx, "toggle_sidebar") {
                self.sidebar_open = !self.sidebar_open;
                self.sidebar_focused = self.sidebar_open;
            } else if self.hit_cmd(ctx, "toggle_fullscreen") {
                self.fullscreen = !self.fullscreen;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
            } else if self.hit_cmd(ctx, "zoom_in") {
                self.set_zoom(self.zoom + 0.1);
            } else if self.hit_cmd(ctx, "zoom_out") {
                self.set_zoom(self.zoom - 0.1);
            } else if self.hit_cmd(ctx, "zoom_reset") {
                self.set_zoom(1.0);
            } else if self.hit_cmd(ctx, "copy_markdown") {
                self.copy_markdown();
            } else if self.hit_cmd(ctx, "copy_html") {
                self.copy_html();
            } else if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
                self.edit_copy();
            }
            return;
        }
        // Modal pickers/prompts own the keyboard (v17-c): Ctrl+F/H
        // used to open find/replace *behind* the table picker and
        // Quick Open, and typing then went to the hidden panel.
        // The table picker's keys are handled (and consumed) here,
        // before the central panel renders the block editor: in
        // show_table_picker they ran *after* the editor, so arrows
        // moved the edit cursor while resizing the grid and Enter
        // inserted a newline before inserting the table (I2).
        if self.table_picker_open {
            self.handle_table_picker_keys(ctx);
            return;
        }
        if self.qo_open
            || self.draft_prompt.is_some()
            || self.untitled_draft_prompt.is_some()
            || self.rename_target.is_some()
            || self.delete_target.is_some()
            || self.new_file_open
            || self.save_as_encoding_prompt.is_some()
        {
            return;
        }
        // Esc completion + Escape priority (B1, v17 fix2).
        // This MUST run before rendering: egui's TextEdit drops
        // focus on Escape, so checking in render_editor (after
        // `lost_focus()` committed the edit) meant the popup
        // could never open in the GUI. Consuming the key event
        // here keeps focus in the editor. Priority:
        //   completion open  -> Esc closes it, Enter/Tab pick,
        //                       arrows move the selection;
        //   word-count open  -> Esc closes it (never opens
        //                       completion / cancels the edit);
        //   search/settings  -> Esc closes them, edit survives;
        //   editing          -> Esc opens completion, else
        //                       cancels the block edit.
        {
            let (esc, enter, tab, down, up, plain) = ctx.input(|i| {
                (
                    i.key_pressed(Key::Escape),
                    i.key_pressed(Key::Enter),
                    i.key_pressed(Key::Tab),
                    i.key_pressed(Key::ArrowDown),
                    i.key_pressed(Key::ArrowUp),
                    !i.modifiers.command
                        && !i.modifiers.ctrl
                        && !i.modifiers.alt
                        && !i.modifiers.shift,
                )
            });
            let consume = |ctx: &Context, key: Key| {
                ctx.input_mut(|i| {
                    i.events.retain(|e| {
                        !matches!(e, egui::Event::Key { key: k, pressed: true, .. } if *k == key)
                    })
                });
            };
            // egui's Focus::begin_pass already surrendered the
            // editor's focus on Escape (TextEdit's event filter
            // has escape=false) before this code runs; consuming
            // the event alone cannot undo that, and render_editor
            // would see lost_focus() and commit. Request focus
            // back so the editor keeps it (B1).
            let edit_widget_id = self.edit_widget_id;
            let refocus = |ctx: &Context| {
                if let Some(id) = edit_widget_id {
                    ctx.memory_mut(|m| m.request_focus(id));
                }
            };
            if self.completion.is_some() {
                if esc {
                    self.completion = None;
                    consume(ctx, Key::Escape);
                    refocus(ctx);
                    return;
                }
                if plain && (down || up) {
                    if let Some(comp) = &mut self.completion {
                        if down {
                            comp.selected =
                                (comp.selected + 1).min(comp.items.len().saturating_sub(1));
                        }
                        if up {
                            comp.selected = comp.selected.saturating_sub(1);
                        }
                    }
                    consume(ctx, if down { Key::ArrowDown } else { Key::ArrowUp });
                    return;
                }
                if plain && (enter || tab) {
                    let selected =
                        self.completion.as_ref().map(|c| c.selected).unwrap_or(0);
                    // Consume first so the TextEdit never sees
                    // the newline/tab: no stray character is
                    // left after the completed word.
                    consume(ctx, if enter { Key::Enter } else { Key::Tab });
                    self.apply_completion(selected);
                    refocus(ctx);
                    return;
                }
            } else if esc && self.word_count_open {
                self.word_count_open = false;
                consume(ctx, Key::Escape);
                if self.editing.is_some() {
                    refocus(ctx);
                }
                return;
            } else if esc && self.editing.is_some() && self.edit_focused {
                if self.search.open {
                    self.search.open = false;
                    consume(ctx, Key::Escape);
                    refocus(ctx);
                    return;
                }
                if self.settings_open {
                    self.settings_open = false;
                    consume(ctx, Key::Escape);
                    refocus(ctx);
                    return;
                }
                consume(ctx, Key::Escape);
                if self.try_open_completion() {
                    refocus(ctx);
                } else {
                    self.cancel_edit();
                }
                return;
            }
        }
        // Settings is modal for the document (v19 review B-6):
        // Ctrl+S/O/N/B used to act on the document behind it.
        // Esc still closes Settings (also handled above when
        // the editor had focus); every other chord waits.
        if self.settings_open {
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                self.settings_open = false;
            }
            return;
        }
        // Cross-block selection keys (Shift+arrows, typing over
        // the selection, …) before the chord handlers: plain
        // typing/arrows are not shortcuts, and Ctrl+C/X/V/A still
        // fall through to the clipboard routing below. The
        // keyboard-entry hook first plants a caret when Preview
        // has none, so the same arrow event moves it.
        if self.handle_menu_keys(ctx) {
            return;
        }
        if self.handle_preview_keyboard_entry(ctx) {
            return;
        }
        if self.handle_doc_sel_keys(ctx) {
            return;
        }
        // Smart paste (Typora §5): Ctrl+V with HTML on the clipboard
        // pastes Markdown converted from the HTML; Ctrl+Shift+V stays
        // plain text. egui-winit turns both chords into an
        // `Event::Paste(text)` with no modifiers, so the Shift state is
        // read from the frame's modifiers (Shift is still held when the
        // V press fires the Paste event).
        let has_paste = ctx.input(|i| {
            i.events.iter().any(|e| matches!(e, egui::Event::Paste(_)))
        });
        // Press-cycle tracking for the Ctrl+V release fallback: a
        // Paste event from this chord (command held, no shift)
        // marks the cycle; the matching V release consumes it.
        let v_released_any = ctx.input(|i| {
            i.events.iter().any(|e| {
                matches!(e, egui::Event::Key {
                    key: egui::Key::V,
                    pressed: false,
                    ..
                })
            })
        });
        if has_paste {
            let mods = ctx.input(|i| i.modifiers);
            if mods.command && !mods.shift && !v_released_any {
                self.paste_event_pending_release = true;
            }
            let shift = mods.shift;
            if !shift && self.smart_paste_if_html(ctx) {
                ctx.input_mut(|i| {
                    i.events
                        .retain(|e| !matches!(e, egui::Event::Paste(_)));
                });
                return;
            }
        }
        // Table editing shortcuts: Ctrl+Enter inserts a row below the
        // cursor row, Ctrl+Shift+Backspace deletes the cursor row.
        // Only while a table block is being edited; elsewhere the keys
        // keep their normal meaning (newline / delete word).
        let editing_table = self.editing.map(|idx| {
            matches!(
                self.parsed.blocks.get(idx).map(|b| &b.kind),
                Some(openmd_markdown::BlockKind::Table)
            )
        }).unwrap_or(false);
        if editing_table {
            if self.hit_cmd(ctx, "table_insert_row") {
                self.table_insert_row_editing();
                return;
            }
            if self.hit_cmd(ctx, "table_delete_row") {
                self.table_delete_row_editing();
                return;
            }
            if self.hit_cmd(ctx, "table_insert_col") {
                self.table_insert_col_editing();
                return;
            }
            if self.hit_cmd(ctx, "table_delete_col") {
                self.table_delete_col_editing();
                return;
            }
        }
        // Ctrl+V pastes an image when the clipboard holds image data.
        // egui-winit swallows the V *press* for the paste shortcut (it
        // turns it into an `Event::Paste` carrying text only), so
        // `key_pressed(Key::V)` never fires for Ctrl+V; the V *release*
        // event does reach us, and that is the signal we use. When an
        // image is pasted, any pending text `Paste` event is dropped so
        // the TextEdit does not insert text as well.
        let v_released = ctx.input(|i| {
            i.events.iter().any(|e| {
                matches!(e, egui::Event::Key {
                    key: egui::Key::V,
                    pressed: false,
                    modifiers,
                    ..
                } if modifiers.command && !modifiers.shift)
            })
        });
        if v_released_any && !v_released {
            // Ctrl was released before V: the cycle is over, do not
            // leave a stale pending flag for the next press.
            self.paste_event_pending_release = false;
        }
        if v_released {
            let had_paste_event = self.paste_event_pending_release || has_paste;
            self.paste_event_pending_release = false;
            // When the clipboard also holds text, the text `Paste` event
            // (already emitted on the V press) owns the paste and the
            // image is left alone; only an image-only clipboard pastes
            // an image, so text and image can never double-paste.
            let has_text = arboard::Clipboard::new()
                .and_then(|mut c| c.get_text())
                .map(|t| !t.is_empty())
                .unwrap_or(false);
            if !has_text && self.paste_image_if_any() {
                ctx.input_mut(|i| {
                    i.events
                        .retain(|e| !matches!(e, egui::Event::Paste(_)));
                });
                return;
            }
            // Preview, nothing being edited: Ctrl+V must paste
            // even when no Paste event was generated (no TextEdit
            // has focus in Preview, and some integrations only
            // emit Paste for a focused editor). The release is
            // the signal; a Paste event from this same press cycle
            // suppresses the fallback however long the key was
            // held, and rapid re-presses each get their own cycle
            // (no time window to drop or double a paste).
            if has_text
                && paste_release_fallback(had_paste_event)
                && self.editing.is_none()
                && !self.editing_placeholder
                && matches!(self.view, ViewMode::Preview)
                && !self.other_text_field_focused(ctx)
            {
                if !self.smart_paste_if_html(ctx) {
                    self.edit_paste();
                }
                return;
            }
        }
        // Quick Open / file search first: they open their own panels
        // and must not fall through to the editing shortcuts.
        if self.hit_cmd(ctx, "quick_open") {
            self.qo_open();
            return;
        }
        if self.hit_cmd(ctx, "file_search") {
            self.sidebar_open = true;
            self.sidebar_tab = SidebarTab::Search;
            self.sidebar_focused = true;
            return;
        }
        if self.hit_cmd(ctx, "focus_mode") {
            self.toggle_focus_mode();
            return;
        }
        if self.hit_cmd(ctx, "typewriter_mode") {
            self.toggle_typewriter_mode();
            return;
        }
        if self.hit_cmd(ctx, "toggle_fullscreen") {
            self.fullscreen = !self.fullscreen;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
            return;
        }
        // Shift variants first: consume_shortcut matches logically, so a
        // plain Ctrl+Z shortcut would also match Ctrl+Shift+Z.
        // While a non-document text field (find box, settings, …) is
        // focused, Ctrl+Z/Y belong to that field's native undo, not
        // the document's (v17-c: undoing a find query reverted the
        // document edit instead).
        if !self.other_text_field_focused(ctx) {
            if self.hit_cmd(ctx, "redo") || self.hit_cmd(ctx, "redo_alt") {
                self.redo();
                return;
            }
            if self.hit_cmd(ctx, "undo") {
                self.undo();
                return;
            }
        }
        // Ctrl+Shift+T reopens the last closed file (before
        // insert_table's plain Ctrl+T can see the chord).
        if self.hit_cmd(ctx, "reopen_closed") {
            self.reopen_closed_file();
            return;
        }
        // Clipboard chords. egui-winit turns Ctrl+C/X/V into
        // Event::Copy/Cut/Paste; when one of our text editors has
        // focus it handles them natively, and when some other text
        // field (search box, settings) has focus they belong to it.
        // In Preview with nothing being edited there is no native
        // handler, so route them to the Edit commands here. Remapped
        // (non-standard) chords arrive as Key events and are caught
        // by hit_cmd below.
        let other_field_focused = self.other_text_field_focused(ctx);
        if !other_field_focused && !self.edit_focused && !self.source_focused {
            let mut handled = false;
            let events = ctx.input(|i| i.events.clone());
            for event in &events {
                match event {
                    egui::Event::Copy => {
                        // Ctrl+Shift+C (Copy as Markdown) and
                        // Ctrl+Alt+C (Copy as HTML) can also arrive
                        // as Event::Copy, with modifiers held.
                        let mods = ctx.input(|i| i.modifiers);
                        if mods.alt {
                            self.copy_html();
                        } else if mods.shift {
                            self.copy_markdown();
                        } else {
                            self.edit_copy();
                        }
                        handled = true;
                    }
                    egui::Event::Cut => {
                        self.edit_cut();
                        handled = true;
                    }
                    egui::Event::Paste(text) => {
                        let text = text.clone();
                        self.edit_paste_text(&text);
                        handled = true;
                    }
                    _ => {}
                }
            }
            if handled {
                ctx.input_mut(|i| {
                    i.events.retain(|e| {
                        !matches!(
                            e,
                            egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_)
                        )
                    })
                });
                return;
            }
        }
        if !other_field_focused {
            if self.hit_cmd(ctx, "select_all") {
                self.edit_select_all();
                return;
            }
            // Remapped clipboard chords (the standard Ctrl+X/C/V
            // were handled as events above / by the focused editor;
            // running them here too would cut twice).
            let standard = |app: &Self, cmd: &str, key: Key| {
                app.bindings.get(cmd).is_some_and(|sc| {
                    sc.logical_key == key
                        && sc.modifiers.command
                        && !sc.modifiers.shift
                        && !sc.modifiers.alt
                })
            };
            if !standard(self, "cut", Key::X) && self.hit_cmd(ctx, "cut") {
                self.edit_cut();
                return;
            }
            if !standard(self, "copy", Key::C) && self.hit_cmd(ctx, "copy") {
                self.edit_copy();
                return;
            }
            if !standard(self, "paste", Key::V) && self.hit_cmd(ctx, "paste") {
                self.edit_paste();
                return;
            }
        }
        // Shift variants first: consume_shortcut matches logically, so a
        // plain Ctrl+N shortcut would also match Ctrl+Shift+N (same for
        // redo/undo above).
        if self.hit_cmd(ctx, "new_window") {
            self.window_requests.push(WindowRequest::NewWindow);
            return;
        }
        if self.hit_cmd(ctx, "new_document") {
            self.new_document();
            return;
        }
        if self.hit_cmd(ctx, "next_window") {
            self.window_requests.push(WindowRequest::FocusNext);
            return;
        }
        if self.hit_cmd(ctx, "open_file") {
            self.open_with_dialog();
            return;
        }
        if self.hit_cmd(ctx, "save_as") {
            self.save_as();
            return;
        }
        if self.hit_cmd(ctx, "save") {
            self.save();
            return;
        }
        if self.hit_cmd(ctx, "close_document") {
            self.close_document();
            return;
        }
        if self.hit_cmd(ctx, "settings") {
            self.settings_open = true;
            return;
        }
        if self.hit_cmd(ctx, "copy_markdown") {
            self.copy_markdown();
            return;
        }
        if self.hit_cmd(ctx, "copy_html") {
            self.copy_html();
            return;
        }
        if self.hit_cmd(ctx, "replace") {
            self.search.open = true;
            self.search.show_replace = true;
            self.search_focus_requested = true;
            return;
        }
        if self.hit_cmd(ctx, "find") {
            self.search.open = true;
            self.search.show_replace = false;
            self.search_focus_requested = true;
            return;
        }
        if self.hit_cmd(ctx, "toggle_source_mode") {
            self.toggle_source_mode_keyboard();
            return;
        }
        if self.hit_cmd(ctx, "toggle_sidebar") {
            self.sidebar_open = !self.sidebar_open;
            self.sidebar_focused = self.sidebar_open;
            if !self.sidebar_open {
                self.sidebar_text_focused = false;
            }
            return;
        }
        if self.hit_cmd(ctx, "zoom_in") {
            self.set_zoom(self.zoom + 0.1);
            return;
        }
        if self.hit_cmd(ctx, "zoom_out") {
            self.set_zoom(self.zoom - 0.1);
            return;
        }
        if self.hit_cmd(ctx, "zoom_reset") {
            self.set_zoom(1.0);
            return;
        }
        // Document-editing chords (format/insert/list/heading/
        // indent/select-line/panels) must not steal keys from a
        // focused find/settings/QuickOpen/dialog text field.
        if !other_field_focused {
        if self.hit_cmd(ctx, "insert_table") {
            self.insert_table_snippet();
            return;
        }
        if self.hit_cmd(ctx, "insert_code_block") {
            self.insert_codeblock_snippet();
            return;
        }
        if self.hit_cmd(ctx, "insert_math_block") {
            self.insert_mathblock_snippet();
            return;
        }
        if self.hit_cmd(ctx, "quote_block") {
            self.quote_current_block();
            return;
        }
        if self.hit_cmd(ctx, "insert_image") {
            self.insert_image_dialog();
            return;
        }
        if self.hit_cmd(ctx, "bold") {
            self.apply_format(FormatKind::Bold);
            return;
        }
        if self.hit_cmd(ctx, "italic") {
            self.apply_format(FormatKind::Italic);
            return;
        }
        if self.hit_cmd(ctx, "inline_code") {
            self.apply_format(FormatKind::Code);
            return;
        }
        if self.hit_cmd(ctx, "insert_link") {
            self.apply_format(FormatKind::Link);
            return;
        }
        if self.hit_cmd(ctx, "strikethrough") {
            self.apply_format(FormatKind::Strikethrough);
            return;
        }
        if self.hit_cmd(ctx, "underline") {
            self.apply_format(FormatKind::Underline);
            return;
        }
        if self.hit_cmd(ctx, "clear_format") {
            self.clear_format();
            return;
        }
        // Ctrl+Shift+[ / ]: on many layouts Shift turns the logical
        // key into { / }, so accept both forms.
        if self.hit_cmd(ctx, "ordered_list")
            || ctx.input_mut(|i| {
                i.consume_shortcut(&egui::KeyboardShortcut::new(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::OpenCurlyBracket,
                ))
            })
        {
            self.toggle_list(true);
            return;
        }
        if self.hit_cmd(ctx, "unordered_list")
            || ctx.input_mut(|i| {
                i.consume_shortcut(&egui::KeyboardShortcut::new(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::CloseCurlyBracket,
                ))
            })
        {
            self.toggle_list(false);
            return;
        }
        // Ctrl+Shift+1/2/3 panels before plain Ctrl+1..6 headings
        // (consume_shortcut would let the plain chord see the
        // shifted one).
        if self.hit_cmd(ctx, "panel_outline") {
            self.show_sidebar_panel(SidebarTab::Outline);
            return;
        }
        // Typora Articles (Ctrl+Shift+2): no separate flat-list
        // view, so it opens the file-list sidebar.
        if self.hit_cmd(ctx, "panel_articles") {
            self.show_sidebar_panel(SidebarTab::Files);
            return;
        }
        if self.hit_cmd(ctx, "panel_files") {
            self.show_sidebar_panel(SidebarTab::Files);
            return;
        }
        if self.hit_cmd(ctx, "panel_search") {
            self.show_sidebar_panel(SidebarTab::Search);
            return;
        }
        if self.hit_cmd(ctx, "heading_promote") {
            self.adjust_heading(-1);
            return;
        }
        if self.hit_cmd(ctx, "heading_demote") {
            self.adjust_heading(1);
            return;
        }
        if self.hit_cmd(ctx, "list_indent") {
            self.indent_list(false);
            return;
        }
        if self.hit_cmd(ctx, "list_outdent") {
            self.indent_list(true);
            return;
        }
        if self.hit_cmd(ctx, "select_line") {
            self.select_line_or_word(false);
            return;
        }
        if self.hit_cmd(ctx, "select_word") {
            self.select_line_or_word(true);
            return;
        }
        for (level, name) in [
            (1u8, "heading_1"),
            (2, "heading_2"),
            (3, "heading_3"),
            (4, "heading_4"),
            (5, "heading_5"),
            (6, "heading_6"),
        ] {
            if self.hit_cmd(ctx, name) {
                self.set_heading(level);
                return;
            }
        }
        if self.hit_cmd(ctx, "paragraph") {
            self.set_heading(0);
            return;
        }
        } // !other_field_focused
        if self.search.open && ctx.input(|i| i.key_pressed(Key::F3)) {
            if ctx.input(|i| i.modifiers.shift) {
                self.search.prev();
            } else {
                self.search.next();
            }
            self.jump_to_current_match();
            return;
        }
        if self.search.open && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.search.open = false;
        }
        if self.qo_open && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.qo_open = false;
        }
        if self.settings_open && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.settings_open = false;
        }
    }

}


const MD_REFERENCE_EN: &str = "\
# Heading 1        ## Heading 2       ### Heading 3\n\
**bold**  *italic*  ~~strike~~  `code`  ==highlight==\n\
[link text](https://example.com)   ![alt](image.png)\n\
- bullet item      1. ordered item    - [ ] task\n\
> block quote      > [!NOTE] callout\n\
| A | B |          table header\n\
| :--- | ---: |    alignment row\n\
```rust            fenced code block\n\
$$x^2 + y^2$$      display math    $x^2$ inline math\n\
---                horizontal rule\n\
[^1] footnote ref  [^1]: footnote text\n\
```mermaid         diagrams (flowchart, sequence, …)\n\
Ctrl+1..6 heading  Ctrl+0 paragraph  Ctrl+= / Ctrl+- level\n\
Ctrl+B/I bold/italic   Ctrl+K link   Ctrl+Shift+K code\n\
Ctrl+/ source mode     Ctrl+P quick open   F8 focus  F9 typewriter";

const MD_REFERENCE_ZH_CN: &str = "\
# 一级标题        ## 二级标题       ### 三级标题\n\
**粗体**  *斜体*  ~~删除线~~  `代码`  ==高亮==\n\
[链接文字](https://example.com)   ![替代文字](image.png)\n\
- 无序列表        1. 有序列表       - [ ] 任务\n\
> 引用            > [!NOTE] 提示框\n\
| A | B |          表格表头\n\
| :--- | ---: |    对齐行\n\
```rust            代码块\n\
$$x^2 + y^2$$      行间公式    $x^2$ 行内公式\n\
---                分隔线\n\
[^1] 脚注引用      [^1]: 脚注内容\n\
```mermaid         图表（流程图、时序图等）\n\
Ctrl+1..6 标题  Ctrl+0 正文  Ctrl+= / Ctrl+- 升降级\n\
Ctrl+B/I 粗体/斜体   Ctrl+K 链接   Ctrl+Shift+K 代码块\n\
Ctrl+/ 源码模式     Ctrl+P 快速打开   F8 专注  F9 打字机";

const MD_REFERENCE_ZH_TW: &str = "\
# 一級標題        ## 二級標題       ### 三級標題\n\
**粗體**  *斜體*  ~~刪除線~~  `程式碼`  ==醒目提示==\n\
[連結文字](https://example.com)   ![替代文字](image.png)\n\
- 無序清單        1. 有序清單       - [ ] 任務\n\
> 引言            > [!NOTE] 提示框\n\
| A | B |          表格表頭\n\
| :--- | ---: |    對齊列\n\
```rust            程式碼區塊\n\
$$x^2 + y^2$$      行間公式    $x^2$ 行內公式\n\
---                分隔線\n\
[^1] 註腳引用      [^1]: 註腳內容\n\
```mermaid         圖表（流程圖、時序圖等）\n\
Ctrl+1..6 標題  Ctrl+0 內文  Ctrl+= / Ctrl+- 升降級\n\
Ctrl+B/I 粗體/斜體   Ctrl+K 連結   Ctrl+Shift+K 程式碼區塊\n\
Ctrl+/ 原始碼模式   Ctrl+P 快速開啟   F8 專注  F9 打字機";

/// Open a file or folder with the system default handler
/// (explorer.exe / open / xdg-open — see `crate::util`). Failures
/// are returned so the Settings buttons can report them in the
/// status bar instead of silently doing nothing (v11, Win/Mac).
fn open_in_system(path: &std::path::Path) -> Result<(), String> {
    crate::util::open_in_system(path)
}


/// Syntax-coloured layout for the source editor: headings, fences,
/// quotes, list markers, table rows, links, inline code and
/// emphasis get theme colours; everything else is body text.
/// Line-oriented and allocation-light; very large buffers fall
/// back to a single plain section so typing never stalls.
/// Word/char/line stats for a whole document: words and chars
/// count the plain text a reader sees, not Markdown markup
/// tokens (link URLs, fence info strings, table separators);
/// lines still count source lines. Pure, so the status bar can
/// run it on a background thread for large documents.
/// Fast content hash for stats cache keys (B4).
fn hash_str(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

pub(crate) fn compute_doc_stats(text: &str) -> Stats {
    let plain = crate::util::strip_markdown_for_stats(text);
    let mut s = openmd_core::compute_stats(&plain);
    s.lines = if text.is_empty() {
        0
    } else {
        text.matches('\n').count() + 1 - usize::from(text.ends_with('\n'))
    };
    s
}

fn markdown_layout_job(
    text: &str,
    theme: &ThemeTokens,
    font: FontId,
) -> egui::text::LayoutJob {
    use egui::text::{LayoutJob, TextFormat};
    let mut job = LayoutJob::default();
    let fmt = |color: egui::Color32| TextFormat {
        font_id: font.clone(),
        color,
        ..Default::default()
    };
    if text.len() > 512 * 1024 {
        job.append(text, 0.0, fmt(theme.text));
        return job;
    }
    let mut in_fence = false;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let newline = &line[content.len()..];
        let trimmed = content.trim_start();
        let is_fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if is_fence {
            job.append(content, 0.0, fmt(theme.muted));
            in_fence = !in_fence;
        } else if in_fence {
            job.append(content, 0.0, fmt(theme.code_text));
        } else if trimmed.starts_with('#')
            && trimmed.chars().take_while(|c| *c == '#').count() <= 6
            && trimmed
                .chars()
                .nth(trimmed.chars().take_while(|c| *c == '#').count())
                .is_some_and(|c| c == ' ')
        {
            job.append(content, 0.0, fmt(theme.heading));
        } else if trimmed.starts_with('>') {
            job.append(content, 0.0, fmt(theme.muted));
        } else if trimmed.starts_with('|') {
            job.append(content, 0.0, fmt(theme.accent));
        } else if content.len() > 16 * 1024 {
            // Very long line: plain, so per-frame layout stays
            // bounded even for minified/nested-JSON lines.
            job.append(content, 0.0, fmt(theme.text));
        } else {
            // Inline scan: `code`, **bold**, [text](url), $math$.
            // Linear: once a closing marker search fails, that
            // marker cannot close anywhere later on the line either,
            // so it is marked dead instead of rescanning the rest
            // of the line for every `[` / `**` / backtick (which was
            // quadratic on lines like `[[[[…`).
            let bytes = content.as_bytes();
            let mut i = 0;
            let mut plain_start = 0;
            let mut link_dead = false;
            let mut dead = [false; 3]; // `, **, $
            let flush = |job: &mut LayoutJob, from: usize, upto: usize| {
                if upto > from {
                    job.append(&content[from..upto], 0.0, fmt(theme.text));
                }
            };
            while i < bytes.len() {
                if bytes[i] == b'[' && !link_dead {
                    match content[i..].find("](") {
                        Some(mid) => match content[i + mid..].find(')') {
                            Some(end) => {
                                let close = i + mid + end + 1;
                                flush(&mut job, plain_start, i);
                                job.append(&content[i..close], 0.0, fmt(theme.link));
                                i = close;
                                plain_start = i;
                                continue;
                            }
                            None => link_dead = true,
                        },
                        None => link_dead = true,
                    }
                }
                let (slot, marker, color): (usize, &str, egui::Color32) =
                    if bytes[i] == b'`' {
                        (0, "`", theme.code_text)
                    } else if content[i..].starts_with("**") {
                        (1, "**", theme.heading)
                    } else if bytes[i] == b'$' {
                        (2, "$", theme.accent)
                    } else {
                        i += content[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                        continue;
                    };
                if dead[slot] {
                    i += marker.len();
                    continue;
                }
                if let Some(end) = content[i + marker.len()..].find(marker) {
                    let close = i + marker.len() + end + marker.len();
                    flush(&mut job, plain_start, i);
                    job.append(&content[i..close], 0.0, fmt(color));
                    i = close;
                    plain_start = i;
                } else {
                    dead[slot] = true;
                    i += marker.len();
                }
            }
            flush(&mut job, plain_start, content.len());
        }
        if !newline.is_empty() {
            job.append(newline, 0.0, fmt(theme.text));
        }
    }
    job
}

/// Minimal percent-decoding for link targets (`%20`, UTF-8 bytes).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let decoded = if bytes[i] == b'%' && i + 2 < bytes.len() {
            u8::from_str_radix(&s[i + 1..i + 3], 16).ok()
        } else {
            None
        };
        if let Some(v) = decoded {
            out.push(v);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Rewrite/insert `{width=N}` for one Markdown image in `source`.
/// Matches images by destination `url` (bare or `<…>`, optional
/// title in `"…"`, `'…'` or `(…)`): the match whose `![` starts
/// exactly at `image_offset`, or (offset `None`) the
/// `occurrence`-th match. No fallback to a different image.
/// An existing attribute block keeps its other tokens (`height=…`,
/// classes); only `width` is replaced. `None` = no such image.
fn rewrite_image_width_in_source(
    source: &str,
    url: &str,
    image_offset: Option<usize>,
    occurrence: usize,
    width: u32,
) -> Option<String> {
    let bytes = source.as_bytes();
    // (image_start, end_of_closing_paren) for every image whose
    // destination is exactly `url`. Alt text is bracket-balanced,
    // so `![a [b] c](x.png)` is one image starting at its `![`
    // (the old nearest-`![`-without-`]` scan misattributed it).
    // Nested images (linked badge) are collected too.
    let mut matches: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        // Skip inline code spans: image syntax in code is literal.
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            let mut j = i + run;
            let mut closed = None;
            while j < bytes.len() {
                if bytes[j] == b'`' {
                    let r = bytes[j..].iter().take_while(|&&b| b == b'`').count();
                    if r == run {
                        closed = Some(j + r);
                        break;
                    }
                    j += r;
                } else {
                    j += 1;
                }
            }
            i = closed.unwrap_or(i + run);
            continue;
        }
        if bytes[i] != b'!' || bytes[i + 1] != b'[' || (i > 0 && bytes[i - 1] == b'\\') {
            i += 1;
            continue;
        }
        let img_start = i;
        i += 1; // nested images inside the alt are still scanned
        // Balanced alt.
        let mut depth = 0i32;
        let mut j = img_start + 1;
        let mut close = None;
        while j < bytes.len() {
            match bytes[j] {
                b'\\' => j += 1,
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(j);
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        let Some(close) = close else { continue };
        if bytes.get(close + 1) != Some(&b'(') {
            continue;
        }
        let mut j = close + 2;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let dest: String;
        if j < bytes.len() && bytes[j] == b'<' {
            let Some(rel) = source[j..].find('>') else { continue };
            dest = source[j + 1..j + rel].to_string();
            j += rel + 1;
        } else {
            let start = j;
            let mut depth = 0i32;
            while j < bytes.len() {
                match bytes[j] {
                    b'\\' => j += 1,
                    b'(' => depth += 1,
                    b')' if depth == 0 => break,
                    b')' => depth -= 1,
                    c if c.is_ascii_whitespace() && depth == 0 => break,
                    _ => {}
                }
                j += 1;
            }
            dest = source[start..j].replace("\\(", "(").replace("\\)", ")");
        }
        // Optional title, then the closing paren.
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < bytes.len() && matches!(bytes[j], b'"' | b'\'' | b'(') {
            let close_ch = if bytes[j] == b'(' { b')' } else { bytes[j] };
            j += 1;
            while j < bytes.len() && bytes[j] != close_ch {
                if bytes[j] == b'\\' {
                    j += 1;
                }
                j += 1;
            }
            j = (j + 1).min(bytes.len());
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
        }
        if j >= bytes.len() || bytes[j] != b')' {
            continue;
        }
        if dest == url {
            matches.push((img_start, j + 1));
        }
    }
    matches.sort_unstable();
    // Exact target or honest failure: a stale offset / out-of-range
    // occurrence must never silently rewrite a different image.
    let (_, after) = match image_offset {
        Some(off) => matches.iter().find(|(st, _)| *st == off).copied()?,
        None => matches.get(occurrence).copied()?,
    };
    let rest = &source[after..];
    let lead = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    let mut out = String::with_capacity(source.len() + 16);
    out.push_str(&source[..after]);
    if rest[lead..].starts_with('{') {
        if let Some(close) = rest[lead..].find('}') {
            let inner = &rest[lead + 1..lead + close];
            // Only an attribute block is merged into: every token
            // is `.class`, `#id` or `key=value`. A literal `{note}`
            // is prose and must survive untouched.
            let attr_like = !inner.trim().is_empty()
                && inner.split_whitespace().all(|tok| {
                    tok.starts_with('.')
                        || tok.starts_with('#')
                        || tok
                            .split_once('=')
                            .is_some_and(|(k, _)| {
                                !k.is_empty()
                                    && k.chars()
                                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                            })
                });
            if attr_like {
                let mut tokens: Vec<String> = vec![format!("width={width}")];
                for tok in inner.split_whitespace() {
                    if !tok.to_ascii_lowercase().starts_with("width=") {
                        tokens.push(tok.to_string());
                    }
                }
                out.push_str(&rest[..lead]);
                out.push('{');
                out.push_str(&tokens.join(" "));
                out.push('}');
                out.push_str(&rest[lead + close + 1..]);
                return Some(out);
            }
        }
    }
    out.push_str(&format!("{{width={width}}}"));
    out.push_str(rest);
    Some(out)
}

/// A clipboard text that is an image URL (http/https, no spaces).
pub(crate) fn image_url_has_image_extension(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let lower = path.to_ascii_lowercase();
    [
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".svgz", ".bmp",
        ".avif", ".ico",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

/// Is this IP in a range a clipboard-URL HEAD must never be
/// sent to (SSRF guard, B2): private, loopback, link-local
/// (incl. cloud metadata 169.254.169.254), CGNAT, benchmarking,
/// documentation, multicast, unspecified, reserved.
fn ip_is_non_public(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || o[0] == 0
                || (o[0] == 100 && (64..128).contains(&o[1])) // CGNAT
                || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF special
                || (o[0] == 192 && o[1] == 0 && o[2] == 2) // TEST-NET-1
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmarking
                || (o[0] == 198 && o[1] == 51 && o[2] == 100) // TEST-NET-2
                || (o[0] == 203 && o[1] == 0 && o[2] == 113) // TEST-NET-3
                || o[0] >= 240
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return ip_is_non_public(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg[0] & 0xfe00) == 0xfc00 // unique local
                || (seg[0] & 0xffc0) == 0xfe80 // link local
                || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation
        }
    }
}

/// (scheme, host, port) of an http(s) URL, for the SSRF guard.
fn url_host_port(url: &str) -> Option<(String, String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let default_port = if scheme == "https" { 443 } else { 80 };
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = tail
            .strip_prefix(':')
            .and_then(|p| p.parse().ok())
            .unwrap_or(default_port);
        return Some((scheme, host.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => Some((
            scheme,
            host.to_string(),
            port.parse().unwrap_or(default_port),
        )),
        _ if !authority.is_empty() => {
            Some((scheme, authority.to_string(), default_port))
        }
        _ => None,
    }
}

/// Reject URLs whose host is, or resolves to, a non-public
/// address. (DNS rebinding between this check and the request
/// remains theoretically possible; the check stops the direct
/// and redirect-to-metadata cases, which are the realistic
/// clipboard-paste hazards.)
fn check_url_host_public(url: &str) -> Result<(), String> {
    let (_, host, port) =
        url_host_port(url).ok_or_else(|| "unparseable URL".to_string())?;
    if host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
    {
        return Err("URL points to a local address".to_string());
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        if ip_is_non_public(ip) {
            return Err("URL points to a private address".to_string());
        }
        return Ok(());
    }
    use std::net::ToSocketAddrs;
    let addrs: Vec<std::net::SocketAddr> = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS lookup failed: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err("DNS lookup returned no addresses".to_string());
    }
    if addrs.iter().any(|a| ip_is_non_public(a.ip())) {
        return Err("URL resolves to a private address".to_string());
    }
    Ok(())
}

/// Resolve a redirect `Location` against the current URL.
fn resolve_redirect(base: &str, location: &str) -> Option<String> {
    let location = location.trim();
    if location.to_ascii_lowercase().starts_with("http://")
        || location.to_ascii_lowercase().starts_with("https://")
    {
        return Some(location.to_string());
    }
    let (scheme, rest) = base.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if let Some(path) = location.strip_prefix("//") {
        return Some(format!("{scheme}://{path}"));
    }
    if location.starts_with('/') {
        return Some(format!("{scheme}://{authority}{location}"));
    }
    // Relative to the base path's directory.
    let path = rest[authority.len()..].split(['?', '#']).next().unwrap_or("/");
    let dir = match path.rfind('/') {
        Some(i) => &path[..=i],
        None => "/",
    };
    Some(format!("{scheme}://{authority}{dir}{location}"))
}

/// Verify a clipboard URL really points at an image (B2, v17
/// fix2): known image extension passes without network;
/// otherwise a HEAD with a total timeout, manual redirect
/// following (each hop re-checked against the SSRF guard, so
/// a public URL cannot redirect into 169.254.169.254 / the
/// LAN), and honest outcomes: `Ok(true)` image, `Ok(false)`
/// answered but not an image, `Err(reason)` network/private.
/// Servers that cannot HEAD (405/501) or answer a generic
/// `application/octet-stream` are accepted — the URL was
/// explicitly pasted, and the image loader is the final judge;
/// rejecting those made valid CDN links unusable. Runs on a
/// background thread (see `insert_clipboard_image_url`).
pub(crate) fn verify_image_url(url: &str) -> Result<bool, String> {
    verify_image_url_inner(url, false)
}

fn verify_image_url_inner(
    url: &str,
    allow_private_initial: bool,
) -> Result<bool, String> {
    if image_url_has_image_extension(url) {
        // Known extension passes without a HEAD, but a literal
        // private/loopback/metadata address (or localhost) is
        // still refused (v19): the image loader would otherwise
        // fetch it unchecked. Hostnames are not resolved here,
        // so LAN image hosts keep working; DNS-rebinding via a
        // public name remains a noted residual.
        if !allow_private_initial {
            if let Some((_, host, _)) = url_host_port(url) {
                if host.eq_ignore_ascii_case("localhost")
                    || host.to_ascii_lowercase().ends_with(".localhost")
                {
                    return Err("URL points to a local address".to_string());
                }
                if let Ok(ip) = host.parse::<std::net::IpAddr>() {
                    if ip_is_non_public(ip) {
                        return Err("URL points to a private address".to_string());
                    }
                }
            }
        }
        return Ok(true);
    }
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(3))
        .timeout_read(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .redirects(0)
        .build();
    let mut current = url.to_string();
    for hop in 0..=3 {
        if !(hop == 0 && allow_private_initial) {
            check_url_host_public(&current)?;
        }
        let resp = match agent.head(&current).call() {
            Ok(resp) => resp,
            Err(ureq::Error::Status(code, resp)) => {
                // ureq surfaces 4xx/5xx (and, with redirects
                // disabled, some 3xx) as Status errors carrying
                // the response.
                if (300..400).contains(&code) {
                    resp
                } else if code == 405 || code == 501 {
                    return Ok(true);
                } else {
                    return Err(format!("server answered HTTP {code}"));
                }
            }
            Err(e) => return Err(format!("request failed: {e}")),
        };
        let status = resp.status();
        if (300..400).contains(&status) {
            let Some(location) = resp.header("Location") else {
                return Err(format!("server answered HTTP {status} without Location"));
            };
            if hop == 3 {
                return Err("too many redirects".to_string());
            }
            current = resolve_redirect(&current, location)
                .ok_or_else(|| "unparseable redirect".to_string())?;
            continue;
        }
        if status == 405 || status == 501 {
            return Ok(true);
        }
        if !(200..300).contains(&status) {
            return Err(format!("server answered HTTP {status}"));
        }
        return Ok(match resp.header("Content-Type") {
            Some(ct) => {
                let ct = ct.to_ascii_lowercase();
                ct.starts_with("image/")
                    || ct.starts_with("application/octet-stream")
                    || ct.starts_with("binary/octet-stream")
            }
            // No Content-Type: cannot disprove an image.
            None => true,
        });
    }
    Err("too many redirects".to_string())
}

pub(crate) fn clipboard_image_url(text: &str) -> Option<String> {
    let url = text.trim();
    if url.is_empty() || url.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }
    Some(url.to_string())
}

/// Byte ranges of inline code spans in one line (a run of N
/// backticks closed by a run of exactly N).
fn inline_code_spans(line: &str) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'`' || (i > 0 && bytes[i - 1] == b'\\') {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i] == b'`' {
            i += 1;
        }
        let run = i - start;
        let mut j = i;
        let mut close = None;
        while j < bytes.len() {
            if bytes[j] == b'`' {
                let cs = j;
                while j < bytes.len() && bytes[j] == b'`' {
                    j += 1;
                }
                if j - cs == run {
                    close = Some(j);
                    break;
                }
            } else {
                j += 1;
            }
        }
        match close {
            Some(end) => {
                spans.push((start, end));
                i = end;
            }
            None => break,
        }
    }
    spans
}

/// Local Markdown image destinations in `text`, as
/// (destination byte range, destination). Fenced code is skipped;
/// remote/data/anchor destinations are excluded. Angle-bracket
/// destinations keep their inner range.
pub(crate) fn find_local_image_refs(
    text: &str,
) -> Vec<(std::ops::Range<usize>, String)> {
    let mut out = Vec::new();
    let mut in_fence: Option<(u8, usize)> = None;
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let trimmed = content.trim_start();
        let run = trimmed.bytes().take_while(|b| *b == b'`' || *b == b'~').count();
        let fence_char = trimmed.as_bytes().first().copied();
        match in_fence {
            None if run >= 3 => {
                in_fence = Some((fence_char.unwrap(), run));
                offset += line.len();
                continue;
            }
            Some((ch, n)) => {
                if fence_char == Some(ch) && run >= n {
                    in_fence = None;
                }
                offset += line.len();
                continue;
            }
            _ => {}
        }
        // Inline code spans on this line are mentions, not
        // references: `![x](a.png)` in backticks must not upload.
        let code_spans = inline_code_spans(content);
        let in_code = |pos: usize| code_spans.iter().any(|(a, b)| pos >= *a && pos < *b);
        // Scan ![alt](dest) / ![alt](<dest>) / ![alt](dest "title").
        let bytes = content.as_bytes();
        let mut i = 0;
        while i + 1 < bytes.len() {
            if bytes[i] == b'!' && bytes[i + 1] == b'[' && !in_code(i) {
                if let Some(close) = content[i..].find("](") {
                    let dest_start = i + close + 2;
                    if content[dest_start..].starts_with('<') {
                        if let Some(end) = content[dest_start..].find('>') {
                            let dest = &content[dest_start + 1..dest_start + end];
                            push_local_ref(&mut out, offset + dest_start + 1, dest);
                            i = dest_start + end + 1;
                            continue;
                        }
                    } else if let Some(end) = content[dest_start..].find(')') {
                        let inner = &content[dest_start..dest_start + end];
                        let dest = inner.split_whitespace().next().unwrap_or("");
                        if !dest.is_empty() {
                            push_local_ref(&mut out, offset + dest_start, dest);
                        }
                        i = dest_start + end + 1;
                        continue;
                    }
                }
            }
            i += 1;
        }
        offset += line.len();
    }
    out
}

fn push_local_ref(
    out: &mut Vec<(std::ops::Range<usize>, String)>,
    start: usize,
    dest: &str,
) {
    let lower = dest.to_ascii_lowercase();
    if dest.is_empty()
        || dest.starts_with('#')
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:")
        || lower.starts_with("mailto:")
    {
        return;
    }
    out.push((start..start + dest.len(), dest.to_string()));
}

/// Split a command line respecting single/double quotes.
pub(crate) fn split_command(command: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has = false;
    for c in command.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                has = true;
            }
            None if c.is_whitespace() => {
                if has || !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            None => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        args.push(cur);
    }
    args
}

/// Upload via a user-configured command (any PicGo alternative:
/// `upic -u {path}`, `curl -F file=@{path} https://…`, a script…).
/// `{path}` is replaced in any argument (appended when absent);
/// the first http(s) URL in stdout is the result.
fn upload_via_custom_command(
    command: &str,
    path: &std::path::Path,
) -> Result<String, String> {
    upload_via_custom_command_timeout(command, path, Duration::from_secs(60))
}

fn upload_via_custom_command_timeout(
    command: &str,
    path: &std::path::Path,
    timeout: Duration,
) -> Result<String, String> {
    let mut args = split_command(command);
    if args.is_empty() {
        return Err("custom uploader command is empty (Settings → Image)".to_string());
    }
    let path_str = path.to_string_lossy().to_string();
    let mut replaced = false;
    for arg in args.iter_mut() {
        if arg.contains("{path}") {
            *arg = arg.replace("{path}", &path_str);
            replaced = true;
        }
    }
    if !replaced {
        args.push(path_str);
    }
    // Bounded wait: a hung uploader must not wedge Upload All
    // (or the background insert-upload thread) forever. Output is
    // drained on side threads so a chatty command cannot deadlock
    // on a full pipe while we poll.
    let mut child = std::process::Command::new(&args[0])
        .args(&args[1..])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run uploader {}: {e}", args[0]))?;
    let drain = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = pipe {
                use std::io::Read as _;
                let _ = pipe.by_ref().take(1024 * 1024).read_to_end(&mut buf);
            }
            buf
        })
    };
    let stdout_thread = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>));
    let stderr_thread = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "uploader timed out after {}s: {}",
                        timeout.as_secs(),
                        args[0]
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("cannot run uploader {}: {e}", args[0])),
        }
    };
    let stdout_bytes = stdout_thread.join().unwrap_or_default();
    let stderr_bytes = stderr_thread.join().unwrap_or_default();
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    for token in stdout.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | ',')) {
        let token = token.trim_end_matches(['.', ';']);
        if crate::images::is_http_url(token) {
            return Ok(token.to_string());
        }
    }
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    Err(format!(
        "uploader returned no URL (status {}): {}",
        status,
        stderr.trim().chars().take(200).collect::<String>()
    ))
}

/// Upload one local image through PicGo's HTTP API
/// (POST http://127.0.0.1:36677/upload, `{"list": [path]}`).
/// Returns the remote URL on success. PicGo must be running; a refused
/// connection means it is not. Runs on a background thread (see
/// `poll_picgo`); connect/read/write all have timeouts and the whole
/// exchange has a deadline, so a hung PicGo cannot wedge anything.
/// Chunked transfer-encoding responses are decoded.
fn upload_via_picgo(path: &std::path::Path) -> Result<String, String> {
    upload_via_picgo_to(
        "127.0.0.1:36677",
        path,
        Duration::from_secs(3),
        Duration::from_secs(15),
    )
}

fn upload_via_picgo_to(
    addr: &str,
    path: &std::path::Path,
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<String, String> {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    let sock_addr: std::net::SocketAddr = addr
        .parse()
        .map_err(|e| format!("PicGo address invalid: {e}"))?;
    let mut stream = TcpStream::connect_timeout(&sock_addr, connect_timeout)
        .map_err(|_| format!("PicGo is not running (cannot connect to {addr})"))?;
    stream.set_read_timeout(Some(io_timeout)).ok();
    stream.set_write_timeout(Some(io_timeout)).ok();
    let body = serde_json::to_string(&serde_json::json!({
        "list": [path.to_string_lossy()]
    }))
    .map_err(|e| e.to_string())?;
    let req = format!(
        "POST /upload HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    // Read to EOF (Connection: close) with an overall deadline and a
    // size cap; per-read timeouts alone would let a drip-feed hang.
    let deadline = Instant::now() + io_timeout;
    let mut raw: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        if Instant::now() > deadline {
            return Err("PicGo upload timed out".to_string());
        }
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > 1024 * 1024 {
                    return Err("PicGo response too large".to_string());
                }
                // Stop early once a complete body has arrived
                // (servers that ignore Connection: close).
                if http_response_complete(&raw) {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Err("PicGo upload timed out".to_string());
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let body = decode_http_body(&raw)?;
    let json: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| format!("PicGo returned an unreadable response: {e}"))?;
    if json.get("success").and_then(|v| v.as_bool()) == Some(true) {
        if let Some(url) = json
            .get("result")
            .and_then(|r| r.get(0))
            .and_then(|u| u.as_str())
        {
            return Ok(url.to_string());
        }
    }
    Err(format!(
        "PicGo upload failed: {}",
        json.get("msg").and_then(|m| m.as_str()).unwrap_or("unknown error")
    ))
}

/// Split an HTTP response into (headers lowercase, body bytes).
fn split_http_response(raw: &[u8]) -> Option<(String, &[u8])> {
    let pos = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    Some((
        String::from_utf8_lossy(&raw[..pos]).to_ascii_lowercase(),
        &raw[pos + 4..],
    ))
}

fn http_response_complete(raw: &[u8]) -> bool {
    let Some((headers, body)) = split_http_response(raw) else {
        return false;
    };
    if headers.contains("transfer-encoding: chunked") {
        return decode_chunked(body).is_some();
    }
    if let Some(len) = headers.lines().find_map(|l| {
        l.strip_prefix("content-length:")
            .and_then(|v| v.trim().parse::<usize>().ok())
    }) {
        return body.len() >= len;
    }
    false
}

/// Decode a chunked body; `None` while incomplete/malformed.
fn decode_chunked(body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut rest = body;
    loop {
        let line_end = rest.windows(2).position(|w| w == b"\r\n")?;
        let size_str = String::from_utf8_lossy(&rest[..line_end]);
        let size = usize::from_str_radix(size_str.trim().split(';').next()?.trim(), 16).ok()?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        if rest.len() < size + 2 {
            return None;
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
}

fn decode_http_body(raw: &[u8]) -> Result<String, String> {
    let (headers, body) = split_http_response(raw)
        .ok_or_else(|| "PicGo returned an unreadable response".to_string())?;
    let bytes = if headers.contains("transfer-encoding: chunked") {
        decode_chunked(body)
            .ok_or_else(|| "PicGo returned a truncated chunked response".to_string())?
    } else if let Some(len) = headers.lines().find_map(|l| {
        l.strip_prefix("content-length:")
            .and_then(|v| v.trim().parse::<usize>().ok())
    }) {
        body[..len.min(body.len())].to_vec()
    } else {
        body.to_vec()
    };
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app(text: &str) -> OpenMdApp {
        let config = Config::default();
        let lang = Lang::from_code(&config.language);
        let theme = theme::theme_by_name(&config.theme);
        let mut app = OpenMdApp::blank(config, lang, theme, load_bindings());
        app.text = text.to_string();
        app.doc = Document::new(text);
        app.saved_text = text.to_string();
        app.source_buf = text.to_string();
        app.reparse();
        app
    }

    #[test]
    fn large_file_opens_in_background_and_installs() {
        // v18: >16 MiB opens via the pending-load state machine:
        // previous document stays until the worker finishes,
        // then the parsed document installs with no source_buf
        // copy held in Preview.
        let cfg = crate::config::config_path();
        let cfg_backup = std::fs::read(&cfg).ok();
        let path = temp_md("bigfile-bg");
        let body = "a line of markdown text here\n".repeat(620_000);
        std::fs::write(&path, format!("# Big\n\n{body}")).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > crate::bigfile::LARGE_FILE_BYTES);
        let mut app = test_app("previous\n");
        app.load_file(path.clone());
        assert!(app.pending_load.is_some(), "large file must not load synchronously");
        assert_eq!(app.text, "previous\n", "old document stays while loading");
        let ctx = egui::Context::default();
        for _ in 0..2000 {
            app.poll_pending_load(&ctx);
            if app.pending_load.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.pending_load.is_none(), "load finished");
        assert_eq!(app.path.as_deref(), Some(path.as_path()));
        assert!(app.text.starts_with("# Big"));
        assert!(app.text.len() > crate::bigfile::LARGE_FILE_BYTES as usize);
        assert!(!app.parsed.blocks.is_empty());
        assert!(!app.modified);
        assert!(
            app.source_buf.is_empty(),
            "Preview must not hold a second whole-document copy"
        );
        // Stats count in the background after install.
        let mut words = 0;
        for _ in 0..2000 {
            words = app.stats().words;
            if words > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(words > 100_000, "stats landed: {words}");
        if let Some(bytes) = cfg_backup {
            let _ = std::fs::write(&cfg, bytes);
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn superseded_or_cancelled_load_never_installs() {
        let cfg = crate::config::config_path();
        let cfg_backup = std::fs::read(&cfg).ok();
        let big = temp_md("bigfile-supersede");
        let body = "a line of markdown text here\n".repeat(620_000);
        std::fs::write(&big, format!("# Big\n\n{body}")).unwrap();
        let small = big.with_file_name("small.md");
        std::fs::write(&small, "# Small\n").unwrap();
        let mut app = test_app("previous\n");
        app.load_file(big.clone());
        assert!(app.pending_load.is_some());
        // Opening another file supersedes the background load.
        app.load_file(small.clone());
        assert!(app.pending_load.is_none());
        assert_eq!(app.text, "# Small\n");
        let ctx = egui::Context::default();
        for _ in 0..50 {
            app.poll_pending_load(&ctx);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(app.text, "# Small\n", "stale load must not clobber");
        // Explicit cancel keeps the current document too.
        app.load_file(big.clone());
        assert!(app.pending_load.is_some());
        app.cancel_pending_load();
        assert!(app.pending_load.is_none());
        for _ in 0..50 {
            app.poll_pending_load(&ctx);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(app.text, "# Small\n");
        if let Some(bytes) = cfg_backup {
            let _ = std::fs::write(&cfg, bytes);
        }
        let _ = std::fs::remove_dir_all(big.parent().unwrap());
    }

    #[test]
    fn file_over_open_limit_is_refused_without_dialog() {
        let path = temp_md("bigfile-limit");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(crate::bigfile::OPEN_LIMIT_BYTES + 1).unwrap();
        drop(file);
        let mut app = test_app("previous\n");
        app.load_file(path.clone());
        assert!(app.pending_load.is_none());
        assert_eq!(app.text, "previous\n", "refused file replaces nothing");
        assert!(
            app.status_msg.contains("4.0 GiB"),
            "limit in status: {}",
            app.status_msg
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn virtual_source_cut_syncs_cursor_anchor_and_index() {
        // Regression: Ctrl+X in the virtualized editor shortened
        // source_buf but left the old selection/line index for
        // the same frame's paint, which sliced past the new end.
        let big = format!("{}\n", "x".repeat(100)).repeat(6_000);
        let mut app = test_app(&big);
        app.set_view(ViewMode::Source);
        assert!(app.source_virtual());
        let len = app.source_buf.len();
        app.vsource.anchor = Some(len - 1_000);
        app.vsource.cursor = len;
        app.source_sel = Some(len - 1_000..len);
        let cut = app.edit_cut_text().expect("selection cut");
        assert_eq!(cut.len(), 1_000);
        assert_eq!(app.source_buf.len(), len - 1_000);
        assert_eq!(app.vsource.cursor, len - 1_000);
        assert_eq!(app.vsource.anchor, None);
        assert_eq!(app.source_sel, Some(len - 1_000..len - 1_000));
        assert_eq!(app.pending_source_sel, None);
        assert_eq!(app.vsource.index_version, app.source_version);
        // Every line range the paint could slice is in-bounds.
        for line in 0..app.vsource.index.line_count() {
            let range = app.vsource.index.line_range(&app.source_buf, line);
            assert!(range.end <= app.source_buf.len(), "line {line}: {range:?}");
            let _ = &app.source_buf[range];
        }
    }

    #[test]
    fn returning_to_virtual_source_clamps_stale_selection() {
        // Regression: the anchor was restored unclamped, so a
        // stale selection past the end / inside a multi-byte
        // char reached the paint slicing.
        let text = format!("{}中文\n", "x".repeat(600_000));
        let len = text.len();
        let mut app = test_app(&text);
        app.source_sel = Some(len - 5..len + 100);
        app.set_view(ViewMode::Source);
        assert!(app.source_virtual());
        assert_eq!(app.vsource.cursor, len);
        assert_eq!(app.vsource.anchor, Some(len - 7));
        // Both ends past the end collapse to a caret at the end.
        let mut app = test_app(&text);
        app.source_sel = Some(len + 10..len + 20);
        app.set_view(ViewMode::Source);
        assert_eq!(app.vsource.cursor, len);
        assert_eq!(app.vsource.anchor, None);
    }

    #[test]
    fn clicking_next_block_after_emptying_current_opens_clicked_block() {
        // v19-a regression: emptying block A commits with the
        // separator removed too, so the document shrinks by
        // more than the edit-buffer delta. start_editing used
        // the buffer delta to re-resolve the clicked block,
        // missed, and fell back to the stale numeric index —
        // clicking B opened C, and typing would land there.
        let mut app = test_app("A\n\nB\n\nC\n");
        app.start_editing(0);
        app.edit_buf.clear();
        app.start_editing(1);
        assert_eq!(app.text, "B\n\nC\n");
        assert_eq!(app.editing, Some(0));
        assert_eq!(app.edit_buf, "B");
        // Same shape via trailing-blank normalization: heading
        // Enter appends "\n\n" to the buffer, the commit strips
        // it, and clicking the next block must still open it.
        let mut app = test_app("# H\n\nB\n\nC\n");
        app.start_editing(0);
        app.edit_buf = "# H\n\n".to_string();
        app.start_editing(1);
        assert_eq!(app.edit_buf, "B");
    }

    #[test]
    fn virtual_source_typing_matches_small_editor() {
        // v19-a: the virtualized editor's typing diverged from
        // the small Source editor at the 512 KiB threshold.
        let setup = |text: &str, cursor: usize| {
            let mut app = test_app(text);
            app.vsource.rebuild(&app.source_buf.clone(), 0);
            app.vsource.cursor = cursor;
            app
        };
        // Apostrophe inside a word is not paired: don't, not
        // don''t with a stray quote.
        let mut app = setup("don", 3);
        app.vsource_insert_text("'");
        assert_eq!(app.source_buf, "don'");
        assert_eq!(app.vsource.cursor, 4);
        // Brackets do not pair inside a fenced code block.
        let text = "```rust\nlet x = \n```\n";
        let at = text.find("let x = ").unwrap() + 8;
        let mut app = setup(text, at);
        app.vsource_insert_text("(");
        assert_eq!(app.source_buf, "```rust\nlet x = (\n```\n");
        // Outside a fence they still pair, cursor between.
        let mut app = setup("a ", 2);
        app.vsource_insert_text("(");
        assert_eq!(app.source_buf, "a ()");
        assert_eq!(app.vsource.cursor, 3);
        // Smart punctuation applies when enabled.
        let mut app = setup("a -", 3);
        app.config.smart_punctuation = true;
        app.vsource_insert_text("-");
        assert_eq!(app.source_buf, "a \u{2013}");
        let mut app = setup("wait..", 6);
        app.config.smart_punctuation = true;
        app.vsource_insert_text(".");
        assert_eq!(app.source_buf, "wait\u{2026}");
        // Enter continues a list, increments ordered items,
        // and exits an empty item.
        let mut app = setup("- item", 6);
        app.vsource_enter();
        assert_eq!(app.source_buf, "- item\n- ");
        assert_eq!(app.vsource.cursor, app.source_buf.len());
        let mut app = setup("3. item", 7);
        app.vsource_enter();
        assert_eq!(app.source_buf, "3. item\n4. ");
        let mut app = setup("- a\n- ", 6);
        app.vsource_enter();
        assert_eq!(app.source_buf, "- a\n");
        // Enter inside a fence stays literal (indent kept).
        let text = "```\n  code\n```\n";
        let at = text.find("code").unwrap() + 4;
        let mut app = setup(text, at);
        app.vsource_enter();
        assert_eq!(app.source_buf, "```\n  code\n  \n```\n");
    }

    #[test]
    fn virtual_source_dedent_clamps_selection_inside_indent() {
        // v19-a: dedenting with the selection starting inside
        // the indent moved the anchor onto the previous line.
        let mut app = test_app("prev\n    indented\nnext\n");
        app.vsource.rebuild(&app.source_buf.clone(), 0);
        let line_start = app.source_buf.find("    indented").unwrap();
        app.vsource.anchor = Some(line_start + 2);
        app.vsource.cursor = line_start + 6;
        assert!(app.vsource_dedent());
        assert_eq!(app.source_buf, "prev\nindented\nnext\n");
        // Anchor clamps to the line start, never before it.
        assert_eq!(app.vsource.anchor, Some(line_start));
        assert_eq!(app.vsource.cursor, line_start + 2);
        assert_eq!(
            &app.source_buf[app.vsource.selection()],
            "in"
        );
    }

    #[test]
    fn virtual_source_reports_ime_and_tracks_preedit() {
        // v19-a: the virtualized editor never set
        // `output.ime`, so winit never enabled IME and CJK
        // composition in a large document's Source view was
        // dead; preedit text was also dropped on the floor.
        let big = format!("{}\n", "x".repeat(100)).repeat(6_000);
        let mut app = test_app(&big);
        app.set_view(ViewMode::Source);
        assert!(app.source_virtual());
        let ctx = egui::Context::default();
        let run_frame = |app: &mut OpenMdApp, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    app.show_virtual_source_editor(ui);
                });
            })
        };
        // First frame requests focus; the next is focused and
        // must report IME output.
        let _ = run_frame(&mut app, Vec::new());
        let out = run_frame(&mut app, Vec::new());
        assert!(
            out.platform_output.ime.is_some(),
            "focused virtual editor must report IME output"
        );
        // Preedit is tracked for painting, commit inserts and
        // clears it.
        let _ = run_frame(
            &mut app,
            vec![egui::Event::Ime(egui::ImeEvent::Preedit(
                "ni".to_string(),
            ))],
        );
        assert_eq!(app.vsource_preedit, "ni");
        let _ = run_frame(
            &mut app,
            vec![egui::Event::Ime(egui::ImeEvent::Commit(
                "\u{4f60}".to_string(),
            ))],
        );
        assert!(app.vsource_preedit.is_empty());
        assert!(app.source_buf.starts_with('\u{4f60}'));
    }

    #[test]
    fn table_toolbar_rect_stale_after_scroll_out_never_hits() {
        // B-1: a table scrolled out of the virtualized viewport
        // stops refreshing its toolbar rects; clicks at the old
        // coordinates must not dispatch -Row/-Col to it. Rects
        // from this frame and the previous one (overlay over the
        // previous block, routed before the table re-renders)
        // still hit.
        assert!(table_toolbar_rect_fresh(10, 10));
        assert!(table_toolbar_rect_fresh(10, 11));
        assert!(!table_toolbar_rect_fresh(10, 12));
        assert!(!table_toolbar_rect_fresh(10, 1000));
    }

    #[cfg(unix)]
    #[test]
    fn same_file_path_sees_through_symlinks() {
        // Single-instance dedupe relies on this: a symlink to
        // an open file must not open a second editing window.
        let dir = std::env::temp_dir().join(format!(
            "openmd-same-file-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real.md");
        std::fs::write(&real, "x\n").unwrap();
        let link = dir.join("link.md");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(same_file_path(&real, &link));
        assert!(same_file_path(&dir.join("./real.md"), &real));
        assert!(!same_file_path(&real, &dir.join("other.md")));
        // A-1: identity keys dedupe symlink/hardlink/spelling
        // variants with one stat per path, not pairwise
        // canonicalization.
        let hard = dir.join("hard.md");
        std::fs::hard_link(&real, &hard).unwrap();
        assert_eq!(file_identity_key(&real), file_identity_key(&link));
        assert_eq!(file_identity_key(&real), file_identity_key(&hard));
        assert_eq!(
            file_identity_key(&dir.join("./missing.md")),
            file_identity_key(&dir.join("missing.md"))
        );
        assert_ne!(file_identity_key(&real), file_identity_key(&dir.join("other.md")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn virtual_source_find_jump_uses_flushed_offsets() {
        // v19-a: find-jump in the virtualized editor used
        // match offsets from the pre-typing text, landing the
        // selection shifted by the uncommitted typing.
        let big = format!("needle\n{}\n", "x".repeat(600_000));
        let mut app = test_app(&big);
        app.set_view(ViewMode::Source);
        assert!(app.source_virtual());
        app.search.query = "needle".to_string();
        app.search.refresh(&app.text);
        // Uncommitted typing before the match.
        app.vsource.cursor = 0;
        app.vsource.insert(&mut app.source_buf, "prefix ");
        app.jump_to_current_match();
        assert_eq!(app.source_buf, app.text, "typing flushed");
        assert_eq!(app.vsource.anchor, Some(7));
        assert_eq!(app.vsource.cursor, 13);
        assert_eq!(&app.source_buf[7..13], "needle");
        assert_eq!(app.pending_source_sel, None);
    }

    #[test]
    fn threshold_crossing_syncs_selection_both_ways() {
        // Small -> virtualized: the virtual editor inherits the
        // TextEdit selection instead of its stale cursor.
        let big = format!("{}\n", "y".repeat(100)).repeat(6_000);
        let mut app = test_app("small\n");
        app.source_buf = big;
        app.source_sel = Some(1_000..2_000);
        app.pending_source_sel = None;
        app.source_virtual_last = Some(false);
        app.sync_source_editor_threshold();
        assert_eq!(app.source_virtual_last, Some(true));
        assert_eq!(app.vsource.anchor, Some(1_000));
        assert_eq!(app.vsource.cursor, 2_000);
        assert!(app.source_focus_requested);
        assert_eq!(app.vsource.index.line_count(), 6_001);
        // Virtualized -> small: the TextEdit inherits the
        // selection as a char range (multi-byte aware).
        let mut app = test_app("中文 abc\n第二行\n");
        app.source_buf = app.text.clone();
        let start = app.source_buf.find("abc").unwrap();
        app.vsource.anchor = Some(start);
        app.vsource.cursor = start + 3;
        app.source_sel = Some(start..start + 3);
        app.source_virtual_last = Some(true);
        app.sync_source_editor_threshold();
        assert_eq!(app.source_virtual_last, Some(false));
        assert_eq!(app.pending_source_sel, Some((3, 6)));
        assert_eq!(app.source_cursor, Some(6));
        assert_eq!(app.source_sel, Some(start..start + 3));
        // No crossing: state untouched.
        app.pending_source_sel = Some((1, 1));
        app.sync_source_editor_threshold();
        assert_eq!(app.pending_source_sel, Some((1, 1)));
    }

    #[test]
    fn install_drafts_dirty_outgoing_and_loading_gates_edit_shortcuts() {
        let cfg = crate::config::config_path();
        let cfg_backup = std::fs::read(&cfg).ok();
        let old = temp_md("install-draft-old");
        std::fs::write(&old, "old\n").unwrap();
        let new = old.with_file_name("new.md");
        std::fs::write(&new, "new\n").unwrap();
        let mut app = test_app("old\n");
        app.path = Some(old.clone());
        // Edit made while the background load was in flight.
        app.text = "old edited during load\n".to_string();
        app.modified = true;
        app.reparse();
        let draft = app.own_draft_path_for(&old);
        let _ = std::fs::remove_file(&draft);
        let parsed = openmd_markdown::parse("new\n", &app.ext);
        app.install_loaded(
            new.clone(),
            crate::bigfile::LoadedDocument {
                text: "new\n".to_string(),
                encoding: crate::util::DocEncoding::default(),
                suspect: None,
                parsed,
                stamp_mtime: None,
                stamp_len: 4,
                stamp_hash: 0,
            },
        );
        assert_eq!(app.text, "new\n");
        assert_eq!(
            std::fs::read_to_string(&draft).unwrap(),
            "old edited during load\n",
            "dirty outgoing document drafted, not silently overwritten"
        );
        // While loading, editing shortcuts do not run at all.
        let mut app = test_app("hello\n");
        app.start_editing(0);
        app.edit_cursor = Some(0..5);
        app.pending_load = Some(PendingLoad {
            generation: 1,
            path: new.clone(),
            size: 1,
            progress: crate::bigfile::LoadProgress::new(1),
            rx: None,
        });
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::B,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            }],
            modifiers: egui::Modifiers::COMMAND,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| app.handle_shortcuts(ctx));
        assert_eq!(app.edit_buf, "hello", "Ctrl+B must not edit during load");
        assert_eq!(app.text, "hello\n");
        if let Some(bytes) = cfg_backup {
            let _ = std::fs::write(&cfg, bytes);
        }
        let _ = std::fs::remove_dir_all(old.parent().unwrap());
    }

    #[test]
    fn over_limit_open_cancels_pending_and_disconnected_worker_fails() {
        let huge = temp_md("bigfile-limit-cancel");
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(crate::bigfile::OPEN_LIMIT_BYTES + 1).unwrap();
        drop(file);
        let mut app = test_app("previous\n");
        let (tx, rx) = std::sync::mpsc::channel();
        app.pending_load = Some(PendingLoad {
            generation: 1,
            path: huge.with_file_name("big.md"),
            size: 1,
            progress: crate::bigfile::LoadProgress::new(1),
            rx: Some(rx),
        });
        // Refused (>4 GiB) open supersedes the pending load.
        app.load_file(huge.clone());
        assert!(app.pending_load.is_none(), "pending load cancelled");
        assert_eq!(app.text, "previous\n");
        drop(tx);
        // Inline fallback refuses the same file without reading it.
        app.load_large_inline(huge.clone());
        assert_eq!(app.text, "previous\n");
        assert!(app.status_msg.contains("4.0 GiB"), "{}", app.status_msg);
        // Worker panic (channel disconnected): Failed, cleared.
        let (tx, rx) = std::sync::mpsc::channel::<(u64, crate::bigfile::LoadOutcome)>();
        drop(tx);
        app.pending_load = Some(PendingLoad {
            generation: 2,
            path: huge.with_file_name("big.md"),
            size: 1,
            progress: crate::bigfile::LoadProgress::new(1),
            rx: Some(rx),
        });
        let ctx = egui::Context::default();
        app.poll_pending_load(&ctx);
        assert!(app.pending_load.is_none(), "loading state cleared");
        assert!(app.status_msg.contains("big.md"), "{}", app.status_msg);
        assert_eq!(app.text, "previous\n");
        let _ = std::fs::remove_dir_all(huge.parent().unwrap());
    }

    #[test]
    fn source_buf_released_in_preview_and_virtual_commit_keeps_index() {
        // Small document: Source clones, Preview releases.
        let mut app = test_app("# Hi\n\nbody\n");
        app.set_view(ViewMode::Source);
        assert_eq!(app.source_buf, app.text);
        assert!(!app.source_virtual());
        app.set_view(ViewMode::Preview);
        assert!(app.source_buf.is_empty());
        app.commit_range(0..0, "x");
        assert!(app.source_buf.is_empty(), "Preview commits stay released");

        // Large document: virtualized editor, commit keeps the
        // buffer + line index instead of re-cloning.
        let big = format!("# Big\n\n{}", "line of text\n".repeat(60_000));
        let mut app = test_app(&big);
        app.set_view(ViewMode::Source);
        assert!(app.source_virtual());
        assert_eq!(app.vsource.index.line_count(), 60_003);
        assert!(app.prev_source_buf.is_empty(), "no prev-buffer copy");
        app.vsource.set_cursor(0, false);
        app.vsource.insert(&mut app.source_buf, "X");
        app.bump_source_version();
        app.vsource.index_version = app.source_version;
        app.commit_source();
        assert!(app.text.starts_with("X# Big"));
        assert_eq!(app.source_buf, app.text, "buffer kept across commit");
        assert_eq!(app.vsource.index_version, app.source_version);
        assert_eq!(app.vsource.index.line_count(), 60_003);
        app.set_view(ViewMode::Preview);
        assert!(app.source_buf.is_empty());
        assert_eq!(app.vsource.index.line_count(), 0, "index released");
    }

    #[test]
    fn heading_enter_starts_new_paragraph_and_keeps_editing() {
        // v17-c keyboard flow: Enter at a heading's end used to exit
        // editing and drop the following keystrokes.
        let mut app = test_app("# Title\n");
        app.start_editing(0);
        app.edit_cursor = Some(app.edit_buf.len()..app.edit_buf.len());
        app.heading_enter_new_paragraph();
        assert_eq!(app.edit_buf, "# Title\n\n");
        assert_eq!(app.editing, Some(0), "still editing");
        // Typing continues into the new paragraph; commit splits.
        app.edit_buf.push_str("Body text");
        app.commit_edit();
        assert_eq!(app.text, "# Title\n\nBody text\n");
        assert_eq!(app.parsed.blocks.len(), 2);
        // Mid-heading Enter splits: tail becomes the paragraph.
        let mut app = test_app("# Hello World\n");
        app.start_editing(0);
        app.edit_cursor = Some(7..7);
        app.heading_enter_new_paragraph();
        assert_eq!(app.edit_buf, "# Hello\n\n World");
    }

    #[test]
    fn snapshot_stack_byte_budget() {
        // Small documents: the 200-entry cap binds, as before.
        let mut stack: Vec<String> = (0..250).map(|i| format!("doc{i}")).collect();
        trim_snapshot_stack(&mut stack);
        assert_eq!(stack.len(), MAX_SNAPSHOT_ENTRIES);
        assert_eq!(stack.last().unwrap(), "doc249");
        // Large documents: the byte budget binds first.
        let big = "x".repeat(5 * 1024 * 1024);
        let mut stack: Vec<String> = (0..20).map(|_| big.clone()).collect();
        trim_snapshot_stack(&mut stack);
        let bytes: usize = stack.iter().map(|s| s.len()).sum();
        assert!(bytes <= MAX_SNAPSHOT_BYTES, "bytes={bytes}");
        assert!(stack.len() >= 10, "len={}", stack.len());
        // A single snapshot larger than the budget is kept:
        // undo must always have somewhere to go.
        let mut stack = vec!["y".repeat(MAX_SNAPSHOT_BYTES + 1)];
        trim_snapshot_stack(&mut stack);
        assert_eq!(stack.len(), 1);
    }

    #[test]
    fn table_column_widths_survive_cell_edit() {
        let src = "| A | B |\n| --- | --- |\n| 1 | 2 |\n";
        let mut app = test_app(src);
        let key = OpenMdApp::table_width_key(&app.parsed.blocks[0].clone());
        app.table_col_widths.insert(key, vec![222.0, 111.0]);
        // Edit a cell: source (and hash key) changes, widths stay.
        let pos = app.text.find("| 1 |").unwrap();
        app.commit_range(pos + 2..pos + 3, "one");
        let new_key = OpenMdApp::table_width_key(&app.parsed.blocks[0].clone());
        assert_ne!(key, new_key);
        assert_eq!(
            app.table_col_widths.get(&new_key),
            Some(&vec![222.0, 111.0])
        );
        // Adding a column pads instead of resetting.
        let block = app.parsed.blocks[0].clone();
        let wider = crate::util::table_add_col(&block.source);
        app.commit_range(block.source_start..block.source_end, &wider);
        let key3 = OpenMdApp::table_width_key(&app.parsed.blocks[0].clone());
        let w = app.table_col_widths.get(&key3).unwrap();
        assert_eq!(w.len(), 3);
        assert_eq!(&w[..2], &[222.0, 111.0]);
    }

    #[test]
    fn dirty_flag_clears_when_edited_back() {
        let mut app = test_app("hello\n");
        assert!(!app.modified);
        app.commit_range(5..5, "!");
        assert!(app.modified);
        app.commit_range(5..6, "");
        assert!(!app.modified, "edited back to saved text");
        // Undo back to the saved state is clean too.
        app.commit_range(5..5, "?");
        assert!(app.modified);
        app.undo();
        assert!(!app.modified);
        app.redo();
        assert!(app.modified);
    }

    #[test]
    fn untitled_draft_scan_filters_and_orders() {
        let dir = std::env::temp_dir().join(format!(
            "openmd-draft-scan-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("untitled-draft-1.md"), "first draft\n").unwrap();
        std::fs::write(dir.join("untitled-draft-2.md"), "second draft\n").unwrap();
        // Empty/whitespace drafts and unrelated files are ignored.
        std::fs::write(dir.join("untitled-draft-3.md"), "  \n").unwrap();
        std::fs::write(dir.join("config.json"), "{}").unwrap();
        std::fs::write(dir.join("untitled-draft-4.txt"), "wrong suffix\n").unwrap();
        let found = OpenMdApp::scan_untitled_drafts_in(&dir);
        assert_eq!(found.len(), 2, "found: {:?}", found);
        let texts: Vec<&str> = found.iter().map(|(_, t)| t.as_str()).collect();
        assert!(texts.contains(&"first draft\n"));
        assert!(texts.contains(&"second draft\n"));
        // Missing directory = no drafts, no panic.
        assert!(OpenMdApp::scan_untitled_drafts_in(&dir.join("nope")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn untitled_draft_queue_and_in_place_rule() {
        let mut app = test_app("");
        assert!(app.can_restore_draft_in_place(), "empty start restores in place");
        app.untitled_draft_queue = vec![
            (PathBuf::from("/tmp/a.md"), "draft a".to_string()),
            (PathBuf::from("/tmp/b.md"), "draft b".to_string()),
        ];
        app.advance_untitled_draft_prompt();
        assert_eq!(app.untitled_draft_prompt.as_ref().unwrap().1, "draft a");
        assert_eq!(app.untitled_draft_queue.len(), 1);
        // Advancing again does not replace the current prompt.
        app.advance_untitled_draft_prompt();
        assert_eq!(app.untitled_draft_prompt.as_ref().unwrap().1, "draft a");
        app.untitled_draft_prompt = None;
        app.advance_untitled_draft_prompt();
        assert_eq!(app.untitled_draft_prompt.as_ref().unwrap().1, "draft b");
        // With a document open, restore must go to a new window.
        let mut busy = test_app("open document\n");
        busy.path = Some(PathBuf::from("/tmp/open.md"));
        assert!(!busy.can_restore_draft_in_place());
        // Restoring into a fresh window puts the text in, marked dirty.
        let mut fresh = test_app("");
        fresh.restore_draft_text("recovered\n");
        assert_eq!(fresh.text, "recovered\n");
        assert!(fresh.modified);
    }

    fn temp_md(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openmd-v11a-test-{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("doc.md")
    }

    #[test]
    fn effective_eq_matches_effective_text() {
        // Segment-wise compare must agree with materialising the
        // effective text, including multibyte-boundary traps.
        let mut app = test_app("标题\n\n正文段落。\n\n尾段。\n");
        app.start_editing(1);
        for buf in ["正文段落。", "正文段落！", "短", "更长的一段正文内容。", ""] {
            app.edit_buf = buf.to_string();
            let eff = app.effective_text();
            for other in [eff.as_str(), "标题\n\n正文段落。\n\n尾段。\n", "x", ""] {
                assert_eq!(
                    app.effective_eq(other),
                    eff == other,
                    "buf={buf:?} other={other:?}"
                );
            }
        }
        // `other` whose char boundary does not align with the
        // editing range must not panic and must not compare equal.
        app.edit_buf = "正文段落。".to_string();
        assert!(!app.effective_eq("标题\n\n正文段落。\n\n尾段"));
        let shifted = format!("x{}", app.effective_text());
        assert!(!app.effective_eq(&shifted[..shifted.len() - 1]));
    }

    #[test]
    fn save_flushes_uncommitted_block_edit_to_disk() {
        let path = temp_md("save-flush");
        std::fs::write(&path, "hello\n").unwrap();
        let mut app = test_app("hello\n");
        app.path = Some(path.clone());
        app.start_editing(0);
        app.edit_buf = "hello edited".to_string();
        assert!(app.effective_modified(), "uncommitted edit is dirty");
        assert!(app.save());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello edited\n");
        assert!(!app.modified && !app.effective_modified());
        // Editor stays open on the saved block after Ctrl+S.
        assert_eq!(app.editing, Some(0));
        assert_eq!(app.edit_buf, "hello edited");
    }

    #[test]
    fn suspect_encoding_save_blocked_until_confirmed() {
        // Regression (v14 F4): a Shift_JIS file decoded as GBK
        // mojibake must not be silently re-encoded over the
        // original bytes on save/autosave.
        // load_file_inner persists last_file; back up the config.
        let cfg = crate::config::config_path();
        let cfg_backup = std::fs::read(&cfg).ok();
        let path = temp_md("encoding-suspect");
        let (sjis_bytes, _, _) = encoding_rs::SHIFT_JIS
            .encode("# 日本語タイトル\n\nこれはテストです。日本語の文章です。\n");
        std::fs::write(&path, &sjis_bytes).unwrap();
        let mut app = test_app("");
        app.load_file_inner(path.clone());
        assert_eq!(app.doc_encoding_suspect, Some("Shift_JIS"));
        assert!(
            app.status_msg.contains("Shift_JIS"),
            "warning in status: {}",
            app.status_msg
        );
        // Manual save: blocked, dialog opens, bytes untouched.
        app.text.push_str("edited\n");
        app.modified = true;
        assert!(!app.save());
        assert!(app.encoding_save_confirm_open);
        assert_eq!(std::fs::read(&path).unwrap(), sjis_bytes.as_ref());
        // Cancel: still blocked, autosave neither writes nor pops
        // the dialog again.
        app.encoding_save_cancel();
        assert!(!app.encoding_save_confirm_open);
        assert!(!app.save_autosave());
        assert!(!app.encoding_save_confirm_open);
        assert_eq!(std::fs::read(&path).unwrap(), sjis_bytes.as_ref());
        // Regression (v14 F4 review S1): Save As picking the
        // original file itself must not bypass the encoding
        // confirmation — it reopens the dialog, flag intact,
        // bytes untouched. Same via a symlink spelling.
        assert!(!app.save_as_to(path.clone()));
        assert!(app.encoding_save_confirm_open);
        assert_eq!(app.doc_encoding_suspect, Some("Shift_JIS"));
        assert_eq!(std::fs::read(&path).unwrap(), sjis_bytes.as_ref());
        app.encoding_save_cancel();
        #[cfg(unix)]
        {
            let link = path.with_file_name("link.md");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(!app.save_as_to(link));
            assert!(app.encoding_save_confirm_open);
            assert_eq!(app.doc_encoding_suspect, Some("Shift_JIS"));
            assert_eq!(std::fs::read(&path).unwrap(), sjis_bytes.as_ref());
            app.encoding_save_cancel();
        }
        // Explicit confirmation: overwrites as UTF-8, flag clears.
        assert!(!app.save());
        assert!(app.encoding_save_confirm_open);
        app.encoding_overwrite_utf8();
        assert_eq!(app.doc_encoding_suspect, None);
        let written = std::fs::read(&path).unwrap();
        assert!(std::str::from_utf8(&written).is_ok(), "written as UTF-8");
        assert_ne!(written, sjis_bytes.as_ref());
        // Genuine GBK opens without the suspect flag and saves.
        let gbk_path = temp_md("encoding-gbk-ok");
        let gbk_bytes =
            crate::util::encode_document("# 中文标题\n\n中文正文测试。\n", crate::util::DocEncoding::Gbk);
        std::fs::write(&gbk_path, &gbk_bytes).unwrap();
        let mut app = test_app("");
        app.load_file_inner(gbk_path.clone());
        assert_eq!(app.doc_encoding_suspect, None);
        assert!(app.save());
        assert_eq!(std::fs::read(&gbk_path).unwrap(), gbk_bytes);
        match cfg_backup {
            Some(bytes) => {
                let _ = std::fs::write(&cfg, bytes);
            }
            None => {
                let _ = std::fs::remove_file(&cfg);
            }
        }
    }

    #[test]
    fn suspect_encoding_save_as_other_file_and_failure_restores_flag() {
        // Regression (v14 F4 review S1): the suspect flag used to
        // be cleared before the write, so a failed Save As /
        // overwrite left autosave free to write the mojibake.
        let cfg = crate::config::config_path();
        let cfg_backup = std::fs::read(&cfg).ok();
        let path = temp_md("encoding-save-as");
        let (sjis_bytes, _, _) = encoding_rs::SHIFT_JIS
            .encode("# 日本語タイトル\n\nこれはテストです。日本語の文章です。\n");
        std::fs::write(&path, &sjis_bytes).unwrap();
        let mut app = test_app("");
        app.load_file_inner(path.clone());
        assert_eq!(app.doc_encoding_suspect, Some("Shift_JIS"));
        // Save As to a path that cannot be written (missing dir):
        // flag, encoding and original path are all restored.
        let bad = path
            .parent()
            .unwrap()
            .join("no-such-dir")
            .join("out.md");
        assert!(!app.save_as_to(bad));
        assert_eq!(app.doc_encoding_suspect, Some("Shift_JIS"));
        assert_eq!(app.doc_encoding, crate::util::DocEncoding::Gbk);
        assert_eq!(app.path.as_ref(), Some(&path));
        assert_eq!(std::fs::read(&path).unwrap(), sjis_bytes.as_ref());
        // Save As to a different file is the safe exit: UTF-8
        // there, original bytes untouched, flag cleared.
        let other = path.with_file_name("copy.md");
        assert!(app.save_as_to(other.clone()));
        assert_eq!(app.doc_encoding_suspect, None);
        assert_eq!(app.path.as_ref(), Some(&other));
        assert_eq!(std::fs::read(&path).unwrap(), sjis_bytes.as_ref());
        assert!(std::str::from_utf8(&std::fs::read(&other).unwrap()).is_ok());
        // A failed explicit overwrite (path is a directory)
        // restores the flag instead of clearing it up front.
        let mut app = test_app("mojibake\n");
        app.path = Some(path.parent().unwrap().to_path_buf());
        app.doc_encoding = crate::util::DocEncoding::Gbk;
        app.doc_encoding_suspect = Some("Shift_JIS");
        app.encoding_overwrite_utf8();
        assert_eq!(app.doc_encoding_suspect, Some("Shift_JIS"));
        assert_eq!(app.doc_encoding, crate::util::DocEncoding::Gbk);
        match cfg_backup {
            Some(bytes) => {
                let _ = std::fs::write(&cfg, bytes);
            }
            None => {
                let _ = std::fs::remove_file(&cfg);
            }
        }
    }

    #[test]
    fn flush_gates_cover_view_undo_and_replace_paths() {
        // Preview edit -> switch to Source keeps the edit.
        let mut app = test_app("one\n\ntwo\n");
        app.start_editing(0);
        app.edit_buf = "ONE".to_string();
        app.set_view(ViewMode::Source);
        assert_eq!(app.text, "ONE\n\ntwo\n");
        assert_eq!(app.source_buf, app.text);
        // Source debounce -> switch back keeps the edit.
        app.source_buf = "ONE\n\nTWO\n".to_string();
        app.set_view(ViewMode::Preview);
        assert_eq!(app.text, "ONE\n\nTWO\n");
        // Undo with uncommitted typing undoes that typing, not more.
        let mut app = test_app("base\n");
        app.start_editing(0);
        app.edit_buf = "base typed".to_string();
        app.undo();
        assert_eq!(app.text, "base\n");
        app.redo();
        assert_eq!(app.text, "base typed\n");
        // New document with uncommitted typing drafts it first.
        let mut app = test_app("");
        app.begin_empty_edit("draft me", 8);
        app.edit_buf = "draft me please".to_string();
        let draft = app.untitled_draft_path();
        let _ = std::fs::remove_file(&draft);
        app.new_document();
        assert_eq!(app.text, "");
        assert_eq!(
            std::fs::read_to_string(&draft).unwrap(),
            "draft me please",
            "uncommitted edit survives Ctrl+N as a draft"
        );
        let _ = std::fs::remove_file(&draft);
    }

    #[test]
    fn confirm_on_exit_guards_new_close_and_open() {
        let mut app = test_app("keep me\n");
        app.config.confirm_on_exit = true;
        app.start_editing(0);
        app.edit_buf = "keep me edited".to_string();
        app.new_document();
        assert_eq!(app.pending_doc_action, Some(PendingDocAction::New));
        assert_eq!(app.text, "keep me edited\n", "document untouched while held");
        app.pending_doc_action = None;
        app.close_document();
        assert_eq!(app.pending_doc_action, Some(PendingDocAction::Close));
        app.execute_pending_doc_action();
        assert_eq!(app.text, "", "discard path proceeds");
        // Clean document: no confirmation needed.
        let mut app = test_app("clean\n");
        app.config.confirm_on_exit = true;
        app.new_document();
        assert!(app.pending_doc_action.is_none());
    }

    #[test]
    fn pending_pandoc_import_writes_only_after_confirmation() {
        // Regression: the imported .md used to be written before the
        // unsaved-changes confirmation, so Cancel left an orphan
        // file; Pandoc import warnings never reached the status bar.
        // load_file_inner persists last_file to the real config;
        // back it up and restore it.
        let cfg = crate::config::config_path();
        let cfg_backup = std::fs::read(&cfg).ok();
        let doc = temp_md("pandoc-import-pending");
        let dir = doc.parent().unwrap().to_path_buf();
        let source = dir.join("report.docx");
        let out = dir.join("report.md");
        let mut app = test_app("keep me\n");
        let pending = || PendingDocAction::ImportPandoc {
            source: source.clone(),
            md: "# Imported\n".to_string(),
            warnings: vec!["[WARNING] dropped image".to_string()],
        };
        // Held behind the confirmation: nothing on disk yet, and
        // Cancel (dropping the pending action) leaves no orphan.
        app.pending_doc_action = Some(pending());
        assert!(!out.exists(), "no .md written while held");
        app.pending_doc_action = None;
        assert!(!out.exists(), "cancel leaves no orphan .md");
        assert_eq!(app.text, "keep me\n");
        // Discard/Save path: writes, opens, warnings in status.
        app.pending_doc_action = Some(pending());
        app.execute_pending_doc_action();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "# Imported\n");
        assert_eq!(app.text, "# Imported\n");
        assert!(
            app.status_msg.contains("[WARNING] dropped image"),
            "warnings surfaced: {}",
            app.status_msg
        );
        match cfg_backup {
            Some(bytes) => {
                let _ = std::fs::write(&cfg, bytes);
            }
            None => {
                let _ = std::fs::remove_file(&cfg);
            }
        }
    }

    #[test]
    fn empty_document_shortcuts_and_placeholder() {
        let mut app = test_app("");
        assert!(app.is_empty_document());
        assert!(!app.effective_modified(), "placeholder does not dirty");
        app.set_heading(1);
        assert_eq!(app.text, "# ");
        assert_eq!(app.editing, Some(0));
        // Typing into the heading editor then saving keeps it.
        app.edit_buf = "# 标题".to_string();
        app.flush_pending_edits();
        assert_eq!(app.text, "# 标题");
        // List / quote / format on empty documents.
        let mut app = test_app("");
        app.toggle_list(false);
        assert_eq!(app.text, "- ");
        let mut app = test_app("");
        app.quote_current_block();
        assert_eq!(app.text, "> ");
        let mut app = test_app("");
        app.apply_format(FormatKind::Bold);
        assert_eq!(app.text, "****");
        assert_eq!(app.edit_cursor, Some(2..2));
        // Placeholder whitespace stays uncommitted until flushed.
        let mut app = test_app("");
        app.editing_placeholder = true;
        app.edit_buf = "  \n".to_string();
        app.flush_pending_edits();
        assert_eq!(app.text, "  \n");
        assert!(!app.editing_placeholder);
    }


    #[test]
    fn insert_without_editing_anchors_to_focus_block() {
        // Ctrl+Shift+K with no block being edited: new code block
        // after the last focused block, opened for editing — not a
        // "click to edit first" dead end, not appended at the end.
        let mut app = test_app("# T\n\npara one\n\npara two\n");
        app.focus_block = Some(1);
        app.insert_codeblock_snippet();
        let kinds: Vec<String> = app
            .parsed
            .blocks
            .iter()
            .map(|b| format!("{:?}", b.kind))
            .collect();
        assert_eq!(app.parsed.blocks.len(), 4, "{kinds:?} text={:?}", app.text);
        assert!(app.text.find("para one").unwrap() < app.text.find("```").unwrap());
        assert!(app.text.find("```").unwrap() < app.text.find("para two").unwrap());
        assert_eq!(app.editing, Some(2));
        assert_eq!(app.edit_cursor, Some(4..4));
        // Math block, same anchoring.
        let mut app = test_app("one\n\ntwo\n");
        app.focus_block = Some(0);
        app.insert_mathblock_snippet();
        assert!(app.text.find("$$").unwrap() < app.text.find("two").unwrap());
        assert_eq!(app.editing, Some(1));
        assert_eq!(app.edit_cursor, Some(3..3), "buf={:?} text={:?}", app.edit_buf, app.text);
    }

    #[test]
    fn insert_without_focus_falls_back_to_document_end() {
        let mut app = test_app("one\n\ntwo\n");
        assert_eq!(app.focus_block, None);
        app.insert_codeblock_snippet();
        assert!(app.text.find("two").unwrap() < app.text.find("```").unwrap());
        assert_eq!(app.editing, Some(app.parsed.blocks.len() - 1));
        // Empty document: snippet becomes the document, in edit mode.
        let mut app = test_app("");
        app.insert_mathblock_snippet();
        assert!(app.text.contains("$$"));
        assert_eq!(app.editing, Some(0));
    }

    #[test]
    fn table_picker_opens_and_inserts_chosen_size() {
        let mut app = test_app("one\n\ntwo\n");
        app.focus_block = Some(0);
        // Ctrl+T opens the picker without touching the document.
        app.insert_table_snippet();
        assert!(app.table_picker_open);
        assert_eq!(app.text, "one\n\ntwo\n");
        // Choosing 4 rows (incl. header) × 3 cols inserts after the
        // focused block and edits the first header cell.
        app.insert_table_with_size(4, 3);
        assert!(!app.table_picker_open);
        assert_eq!(app.parsed.blocks.len(), 3, "text={:?}", app.text);
        let table = &app.parsed.blocks[1];
        assert!(matches!(table.kind, openmd_markdown::BlockKind::Table), "kind={:?} src={:?} text={:?}", table.kind, table.source, app.text);
        assert_eq!(table.source.lines().count(), 5); // header+sep+3 body
        assert_eq!(table.rows.len(), 4);
        assert!(table.rows.iter().all(|r| r.len() == 3));
        assert!(app.text.find("| Header").unwrap() < app.text.find("two").unwrap());
        assert_eq!(app.editing, Some(1));
        assert_eq!(app.edit_cursor, Some(2..2));
        // Snippet clamps absurd sizes.
        assert_eq!(table_snippet(1, 0).lines().count(), 3);
        assert_eq!(table_snippet(999, 999).lines().count(), 51);
    }

    #[test]
    fn insert_image_without_editing_after_focus_block() {
        let dir = std::env::temp_dir().join(format!(
            "openmd-insert-img-{}-{}",
            std::process::id(),
            crate::util::random_suffix()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let pic = dir.join("pic.png");
        std::fs::write(&pic, b"png").unwrap();
        let mut app = test_app("one\n\ntwo\n");
        app.focus_block = Some(0);
        app.insert_image_file(pic.clone());
        // Image paragraph between the two, opened for editing.
        assert_eq!(app.parsed.blocks.len(), 3, "text={:?}", app.text);
        assert!(app.parsed.blocks[1].source.contains("![pic]"));
        assert_eq!(app.editing, Some(1));
        // A second image starts its own paragraph after the first.
        app.insert_image_file(pic);
        assert_eq!(app.parsed.blocks.len(), 4, "text={:?}", app.text);
        assert!(app.parsed.blocks[2].source.contains("![pic]"));
        assert_eq!(app.editing, Some(2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_as_name_and_window_title_from_first_h1() {
        let app = test_app("# My Doc: A/B?\n\ntext\n");
        assert_eq!(app.save_as_default_name(), "My Doc- A-B.md");
        assert_eq!(app.window_title(), "My Doc: A/B? - OpenMD");
        assert_eq!(app.title(), "My Doc: A/B?");
        // No H1: Untitled.md, plain OpenMD window title.
        let app = test_app("just text\n\n## Sub only\n");
        assert_eq!(app.save_as_default_name(), "Untitled.md");
        assert_eq!(app.window_title(), "OpenMD");
        // Inline markup is stripped, illegal chars cleaned, length capped.
        let long = format!("# **{}**\n", "x".repeat(200));
        let app = test_app(&long);
        let name = app.save_as_default_name();
        assert_eq!(name.chars().count(), 83, "{name}"); // 80 + ".md"
        assert!(!name.contains('*'));
        assert_eq!(sanitize_file_stem("a:/b*c?d\"e<f>g|h\\i"), Some("a-b-c-d-e-f-g-h-i".into()));
        assert_eq!(sanitize_file_stem("..."), None);
        assert_eq!(sanitize_file_stem("  hello   world  "), Some("hello world".into()));
        // Titled document: current file name wins.
        let mut app = test_app("# Heading\n");
        app.path = Some(PathBuf::from("/tmp/somewhere/real-name.markdown"));
        assert_eq!(app.save_as_default_name(), "real-name.markdown");
        assert_eq!(app.window_title(), "real-name - OpenMD");
        // Unsaved dot appears while modified, clears when saved.
        app.modified = true;
        assert_eq!(app.window_title(), "● real-name - OpenMD");
        app.modified = false;
        assert_eq!(app.window_title(), "real-name - OpenMD");
    }

    #[test]
    fn paragraph_insert_actions_task_toc_yaml_hr() {
        // Task list converts the focused paragraph, in edit mode.
        let mut app = test_app("buy milk\n\nother\n");
        app.focus_block = Some(0);
        app.insert_task_list();
        assert!(app.text.starts_with("- [ ] buy milk"), "{:?}", app.text);
        assert_eq!(app.editing, Some(0));
        // Toggling again (now editing the task list) removes boxes.
        app.insert_task_list();
        assert!(app.edit_buf.starts_with("- buy milk"), "{:?}", app.edit_buf);
        // TOC and HR insert after the focused block and take focus.
        let mut app = test_app("one\n\ntwo\n");
        app.focus_block = Some(0);
        app.insert_toc();
        assert_eq!(app.parsed.blocks.len(), 3, "{:?}", app.text);
        assert!(matches!(
            app.parsed.blocks[1].kind,
            openmd_markdown::BlockKind::Toc
        ));
        assert_eq!(app.focus_block, Some(1));
        app.insert_horizontal_rule();
        assert!(matches!(
            app.parsed.blocks[2].kind,
            openmd_markdown::BlockKind::Hr
        ));
        assert_eq!(app.focus_block, Some(2));
        // YAML front matter prepends once, cursor on the title value.
        let mut app = test_app("# Title\n\nbody\n");
        app.insert_yaml_front_matter();
        assert!(app.text.starts_with("---\ntitle: \n---\n\n# Title"), "{:?}", app.text);
        assert!(matches!(
            app.parsed.blocks[0].kind,
            openmd_markdown::BlockKind::Yaml
        ));
        assert_eq!(app.editing, Some(0));
        assert_eq!(app.edit_cursor, Some(11..11));
        let before = app.text.clone();
        app.insert_yaml_front_matter();
        assert_eq!(app.text, before, "second YAML insert must not duplicate");
    }

    #[test]
    fn title_for_path_sanitizes_first_h1() {
        // Display title stays verbatim; anything used as a path
        // goes through the sanitised stem, so `../` and `/` in a
        // first H1 cannot steer export/print/image paths.
        let app = test_app("# ../etc/passwd\n\ntext\n");
        assert_eq!(app.title(), "../etc/passwd");
        assert_eq!(app.title_for_path(), "etc-passwd");
        assert_eq!(
            app.export_default_path("html"),
            PathBuf::from("etc-passwd.html")
        );
        let app = test_app("# a/b\\c:d\n\ntext\n");
        assert_eq!(app.title_for_path(), "a-b-c-d");
        assert_eq!(
            app.export_default_path("pdf").file_name().unwrap(),
            "a-b-c-d.pdf"
        );
        // Nothing usable left: Untitled, never a bare `..` stem.
        let app = test_app("# ../..\n\ntext\n");
        assert_eq!(app.title_for_path(), "Untitled");
        // `${filename}` copy-images folder: same sanitised stem.
        let mut app = test_app("start\n");
        app.path = Some(PathBuf::from("/tmp/docdir/a:b.md"));
        app.config.image_copy_to_folder = Some("${filename}.assets".to_string());
        let (_folder, target) = app.copy_images_target().unwrap();
        assert_eq!(target.file_name().unwrap(), "a-b.assets", "{target:?}");
    }

    #[test]
    fn source_insert_after_structural_block_not_inside() {
        use openmd_markdown::BlockKind::*;
        // Code fence: Ctrl+T table lands after the fence, not in it.
        let mut app = test_app("intro\n\n```rust\nlet x = 1;\n```\n\nafter\n");
        app.view = ViewMode::Source;
        app.source_cursor = Some(app.text.find("let x").unwrap() + 2);
        app.insert_table_with_size(2, 2);
        assert!(
            app.source_buf.contains("```\n\n| Header"),
            "{}",
            app.source_buf
        );
        assert!(app.source_buf.contains("let x = 1;\n```"), "{}", app.source_buf);
        app.commit_source();
        let kinds: Vec<_> = app.parsed.blocks.iter().map(|b| &b.kind).collect();
        assert!(
            matches!(kinds[..], [Paragraph, CodeBlock { .. }, Table, Paragraph]),
            "{kinds:?} text={:?}",
            app.text
        );
        // YAML front matter: snippet after the closing fence.
        let mut app = test_app("---\ntitle: hi\n---\n\nbody\n");
        app.view = ViewMode::Split;
        app.source_cursor = Some(app.text.find("title:").unwrap() + 2);
        app.insert_toc();
        assert!(
            app.source_buf.starts_with("---\ntitle: hi\n---\n\n[toc]\n\nbody"),
            "{}",
            app.source_buf
        );
        // Table / math / raw HTML: after the whole block.
        for (src, needle) in [
            ("| A |\n| --- |\n| 1 |\n\ntail\n", "| 1 |"),
            ("<div>\nhello\n</div>\n\ntail\n", "hello"),
        ] {
            let mut app = test_app(src);
            app.view = ViewMode::Source;
            app.source_cursor = Some(src.find(needle).unwrap() + 1);
            app.insert_toc();
            assert!(
                app.source_buf.contains("\n\n[toc]\n\ntail"),
                "{src:?} -> {:?}",
                app.source_buf
            );
            assert!(
                app.source_buf.find("[toc]").unwrap() > app.source_buf.find(needle).unwrap(),
                "{:?}",
                app.source_buf
            );
        }
        let mut app = test_app("$$\nx^2\n$$\n\ntail\n");
        app.ext.inline_math = true;
        app.reparse();
        assert!(matches!(app.parsed.blocks[0].kind, Math { .. }));
        app.view = ViewMode::Source;
        app.source_cursor = Some(app.text.find("x^2").unwrap() + 1);
        app.insert_toc();
        assert!(
            app.source_buf.contains("$$\n\n[toc]\n\ntail"),
            "{}",
            app.source_buf
        );
        // Uncommitted source typing inside the fence survives and
        // the snippet still lands after the (edited) block.
        let mut app = test_app("```\ncode\n```\n\ntail\n");
        app.view = ViewMode::Source;
        app.source_buf = "```\ncode edited\n```\n\ntail\n".to_string();
        app.source_cursor = Some(6);
        app.insert_toc();
        assert!(
            app.source_buf.contains("code edited\n```\n\n[toc]"),
            "{}",
            app.source_buf
        );
        // Non-structural paragraph: still after the cursor line.
        let mut app = test_app("one\ntwo\n\nthree\n");
        app.view = ViewMode::Source;
        app.source_cursor = Some(1);
        app.insert_toc();
        assert!(
            app.source_buf.starts_with("one\n\n[toc]\n\ntwo"),
            "{}",
            app.source_buf
        );
    }

    #[test]
    fn editing_insert_after_callout_and_definition_list() {
        use openmd_markdown::BlockKind::*;
        // Callout being edited: snippet becomes the next block,
        // not unquoted lines inside the callout.
        let mut app = test_app("> [!NOTE]\n> body text\n\nafter\n");
        app.ext.callouts = true;
        app.reparse();
        assert!(matches!(app.parsed.blocks[0].kind, Callout { .. }));
        app.start_editing(0);
        app.insert_toc();
        let kinds: Vec<_> = app.parsed.blocks.iter().map(|b| &b.kind).collect();
        assert!(
            matches!(kinds[..], [Callout { .. }, Toc, Paragraph]),
            "{kinds:?} text={:?}",
            app.text
        );
        assert!(app.text.contains("> body text\n\n[toc]\n\nafter"), "{:?}", app.text);
        // Definition list being edited: same treatment. (A plain
        // paragraph after the list would be absorbed as another
        // definition, so the tail is a heading.)
        let mut app = test_app("Apple\n:   A fruit\n\n# Head\n");
        assert!(matches!(app.parsed.blocks[0].kind, DefinitionList));
        app.start_editing(0);
        app.insert_toc();
        let kinds: Vec<_> = app.parsed.blocks.iter().map(|b| &b.kind).collect();
        assert!(
            matches!(kinds[..], [DefinitionList, Toc, Heading(1)]),
            "{kinds:?} text={:?}",
            app.text
        );
    }

    #[test]
    fn task_list_source_checked_without_trailing_space() {
        // `- [x]` at end of line is already a task item: no second
        // checkbox when converting a mixed list.
        assert_eq!(task_list_source("- [x]\nplain"), "- [x]\n- [ ] plain");
        assert_eq!(task_list_source("- [X]\nplain"), "- [X]\n- [ ] plain");
        // All-task list toggles back to plain bullets.
        assert_eq!(task_list_source("- [x]\n- [ ]"), "- \n- ");
        assert_eq!(task_list_source("- [x] done\nplain"), "- [x] done\n- [ ] plain");
    }

    #[test]
    fn extension_format_markers() {
        assert_eq!(FormatKind::Highlight.markers(), ("==", "=="));
        assert_eq!(FormatKind::Superscript.markers(), ("^", "^"));
        assert_eq!(FormatKind::Subscript.markers(), ("~", "~"));
        let mut app = test_app("hello world\n");
        app.ext.highlight = true;
        app.start_editing(0);
        app.edit_cursor = Some(0..5);
        app.apply_format(FormatKind::Highlight);
        assert_eq!(app.edit_buf, "==hello== world");
    }

    #[test]
    fn replace_all_respects_whole_word() {
        let mut app = test_app("cat concatenate cat\n");
        app.search.query = "cat".to_string();
        app.search.replace = "dog".to_string();
        app.search.whole_word = true;
        app.replace_all();
        assert_eq!(app.text, "dog concatenate dog\n");
    }

    #[test]
    fn task_toggle_commits_dirty_and_undoes() {
        let mut app = test_app("- [ ] first\n- [x] second\n");
        let item = app.parsed.blocks[0].items[0].clone();
        app.toggle_task_range(item.source_start..item.source_end);
        assert_eq!(app.text, "- [x] first\n- [x] second\n");
        assert!(app.modified);
        app.undo();
        assert_eq!(app.text, "- [ ] first\n- [x] second\n");
        // Toggling while another block is being edited keeps the edit.
        let mut app = test_app("intro\n\n- [ ] task\n");
        app.start_editing(0);
        app.edit_buf = "intro longer".to_string();
        let list = app.parsed.blocks[1].clone();
        let item = list.items[0].clone();
        app.toggle_task_range(item.source_start..item.source_end);
        assert_eq!(app.text, "intro longer\n\n- [x] task\n");
    }

    #[test]
    fn gbk_and_utf16_files_open_and_save_in_place() {
        // load_file persists last_file to the real config; back it up
        // and restore it so the test leaves no trace.
        let cfg = crate::config::config_path();
        let cfg_backup = std::fs::read(&cfg).ok();
        for (name, enc) in [
            ("gbk", crate::util::DocEncoding::Gbk),
            ("utf16", crate::util::DocEncoding::Utf16Le),
            ("bom", crate::util::DocEncoding::Utf8 { bom: true }),
        ] {
            let path = temp_md(name);
            let src = "# 中文标题\n\n正文内容。\n";
            std::fs::write(&path, crate::util::encode_document(src, enc)).unwrap();
            let mut app = test_app("");
            app.load_file(path.clone());
            assert_eq!(app.text, src, "{name} opens decoded");
            assert_eq!(app.doc_encoding, enc);
            assert!(!app.modified);
            assert_eq!(app.parsed.blocks.len(), 2, "{name} heading parsed");
            // Edit + save: bytes stay in the original encoding.
            app.start_editing(1);
            app.edit_buf = "正文内容，已修改。".to_string();
            assert!(app.save());
            let (round, round_enc) =
                crate::util::decode_document(&std::fs::read(&path).unwrap());
            assert_eq!(round, "# 中文标题\n\n正文内容，已修改。\n");
            assert_eq!(round_enc, enc, "{name} encoding preserved on save");
        }
        match cfg_backup {
            Some(bytes) => {
                let _ = std::fs::write(&cfg, bytes);
            }
            None => {
                let _ = std::fs::remove_file(&cfg);
            }
        }
    }

    #[test]
    fn task_toggle_anchors_to_line_start_marker() {
        // Regression: checked item whose text contains "[ ]" —
        // clicking the checkbox must uncheck the marker, not
        // rewrite the bracket in the text.
        let mut app = test_app("- [x] done see [ ] example\n- [ ] todo see [x] note\n");
        let item = app.parsed.blocks[0].items[0].clone();
        app.toggle_task_range(item.source_start..item.source_end);
        assert_eq!(app.text, "- [ ] done see [ ] example\n- [ ] todo see [x] note\n");
        let item = app.parsed.blocks[0].items[1].clone();
        app.toggle_task_range(item.source_start..item.source_end);
        assert_eq!(app.text, "- [ ] done see [ ] example\n- [x] todo see [x] note\n");
        // Nested indent and */+ bullets anchor the same way.
        let mut app = test_app("- [ ] outer\n  * [X] nested [ ] text\n");
        let nested = app.parsed.blocks[0].items[0].children[0].items[0].clone();
        app.toggle_task_range(nested.source_start..nested.source_end);
        assert_eq!(app.text, "- [ ] outer\n  * [ ] nested [ ] text\n");
        let mut app = test_app("+ [ ] plus [x] text\n");
        let item = app.parsed.blocks[0].items[0].clone();
        app.toggle_task_range(item.source_start..item.source_end);
        assert_eq!(app.text, "+ [x] plus [x] text\n");
        // Marker offset unit checks: no bullet, no toggle.
        assert_eq!(task_marker_offset("- [ ] a"), Some((2, false)));
        assert_eq!(task_marker_offset("  - [x] a"), Some((4, true)));
        assert_eq!(task_marker_offset("see [ ] a"), None);
        assert_eq!(task_marker_offset("-foo [ ] a"), None);
    }

    #[test]
    fn table_and_image_edits_relocate_after_flush_split() {
        // Editing block 0 splits it in two on flush; the table
        // (old index 1) must still be the edit target, not the
        // new paragraph that took its index.
        let mut app = test_app("intro\n\n| A |\n| --- |\n| 1 |\n");
        app.start_editing(0);
        app.edit_buf = "intro\n\nmore".to_string();
        app.table_edit(1, |src| crate::util::table_insert_row_at(src, 1));
        assert!(
            app.text.contains("more\n\n| A |"),
            "split kept: {:?}",
            app.text
        );
        assert_eq!(
            app.text.matches("|  |").count(),
            1,
            "row added to table: {:?}",
            app.text
        );
        // Same for image width.
        let mut app = test_app("intro\n\n![x](a.png)\n");
        app.start_editing(0);
        app.edit_buf = "intro\n\nmore".to_string();
        let start = app.parsed.blocks[1].spans.iter()
            .find(|sp| sp.image.is_some()).map(|sp| sp.source_start).unwrap();
        assert!(app.set_image_width(1, "a.png", start, 300));
        assert_eq!(app.text, "intro\n\nmore\n\n![x](a.png){width=300}\n");
    }

    #[test]
    fn picgo_chunked_response_and_timeouts() {
        use std::io::{Read, Write};
        // Chunked response server.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let payload = r#"{"success":true,"result":["https://img.example/x.png"]}"#;
            let half = payload.len() / 2;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                half, &payload[..half], payload.len() - half, &payload[half..]
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });
        let url = upload_via_picgo_to(
            &addr,
            std::path::Path::new("/tmp/x.png"),
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(url, "https://img.example/x.png");
        server.join().unwrap();
        // Hung server: read timeout fires, no indefinite block.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_millis(1500));
        });
        let started = Instant::now();
        let err = upload_via_picgo_to(
            &addr,
            std::path::Path::new("/tmp/x.png"),
            Duration::from_millis(500),
            Duration::from_millis(300),
        )
        .unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(2));
        server.join().unwrap();
        // Not running: fast refusal.
        let err = upload_via_picgo_to(
            "127.0.0.1:1",
            std::path::Path::new("/tmp/x.png"),
            Duration::from_millis(500),
            Duration::from_millis(500),
        )
        .unwrap_err();
        assert!(err.contains("not running"), "{err}");
    }

    #[test]
    fn picgo_rewrite_only_image_destinations() {
        // Review probe: prose, links, .bak and x-prefixed
        // neighbours were all rewritten by substring replacement.
        let src = "see assets/a.png here\n[link](assets/a.png)\n![old](assets/a.png.bak)\n![x](xassets/a.png)\n![pic](assets/a.png)\n![angle](<assets/a.png> \"T\")\n<img src=\"assets/a.png\">\n`![code](assets/a.png)`\n";
        let (out, n) = replace_reference_outside_code(src, "assets/a.png", "https://cdn.example/a.png");
        assert_eq!(n, 3, "{out}");
        assert!(out.contains("see assets/a.png here"), "{out}");
        assert!(out.contains("[link](assets/a.png)"), "{out}");
        assert!(out.contains("![old](assets/a.png.bak)"), "{out}");
        assert!(out.contains("![x](xassets/a.png)"), "{out}");
        assert!(out.contains("![pic](https://cdn.example/a.png)"), "{out}");
        assert!(out.contains("![angle](<https://cdn.example/a.png> \"T\")"), "{out}");
        assert!(out.contains("<img src=\"https://cdn.example/a.png\">"), "{out}");
        assert!(out.contains("`![code](assets/a.png)`"), "{out}");
        // Prefix reference must not eat a longer destination.
        let (out, n) = replace_reference_outside_code("![a](a.png2)\n", "a.png", "https://cdn/a.png");
        assert_eq!(n, 0, "{out}");
        assert_eq!(out, "![a](a.png2)\n");
    }

    #[test]
    fn picgo_job_from_other_document_dropped() {
        let dir = std::env::temp_dir().join(format!("openmd-picgo-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cleanup = dir.join("pasted.png");
        std::fs::write(&cleanup, b"png").unwrap();
        let mut app = test_app("![pic](assets/a.png)\n");
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok("https://cdn.example/a.png".to_string())).unwrap();
        app.picgo_jobs.push(PicGoJob {
            rx,
            reference: "assets/a.png".to_string(),
            cleanup: Some(cleanup.clone()),
            // Started in a different document than the current one.
            doc_identity: app.doc_identity.wrapping_add(1),
        });
        app.poll_picgo(&egui::Context::default());
        assert_eq!(app.text, "![pic](assets/a.png)\n", "new document untouched");
        assert!(cleanup.exists(), "local file not deleted");
        // Same-document job still rewrites + cleans up.
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok("https://cdn.example/a.png".to_string())).unwrap();
        app.picgo_jobs.push(PicGoJob {
            rx,
            reference: "assets/a.png".to_string(),
            cleanup: Some(cleanup.clone()),
            doc_identity: app.doc_identity,
        });
        app.poll_picgo(&egui::Context::default());
        assert_eq!(app.text, "![pic](https://cdn.example/a.png)\n");
        assert!(!cleanup.exists(), "cleanup after successful rewrite");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_width_writeback_exact_target_only() {
        // Nested brackets in alt: first image is the target.
        let src = "![a [b] c](x.png) ![d](x.png)\n";
        assert_eq!(
            rewrite_image_width_in_source(src, "x.png", Some(0), 0, 200).unwrap(),
            "![a [b] c](x.png){width=200} ![d](x.png)\n"
        );
        // Stale offset / out-of-range occurrence: honest failure,
        // never a silent rewrite of a different image.
        assert!(rewrite_image_width_in_source(src, "x.png", Some(999), 0, 200).is_none());
        assert!(rewrite_image_width_in_source(src, "x.png", None, 5, 200).is_none());
        // Literal {note} prose is preserved, width inserted before it.
        assert_eq!(
            rewrite_image_width_in_source("![a](x.png){note}\n", "x.png", Some(0), 0, 200).unwrap(),
            "![a](x.png){width=200}{note}\n"
        );
    }

    #[test]
    fn image_width_writeback_title_second_and_height() {
        // Title image: previously silent failure + fake success.
        let src = "![x](a.png \"My Title\")\n";
        assert_eq!(
            rewrite_image_width_in_source(src, "a.png", Some(0), 0, 300).unwrap(),
            "![x](a.png \"My Title\"){width=300}\n"
        );
        // Angle dest + single-quote title.
        let src = "![x](<my pic.png> 'T')\n";
        assert_eq!(
            rewrite_image_width_in_source(src, "my pic.png", Some(0), 0, 200).unwrap(),
            "![x](<my pic.png> 'T'){width=200}\n"
        );
        // Same URL twice: second occurrence only.
        let src = "![a](x.png) ![b](x.png)\n";
        let second = src.rfind("![").unwrap();
        assert_eq!(
            rewrite_image_width_in_source(src, "x.png", Some(second), 1, 111).unwrap(),
            "![a](x.png) ![b](x.png){width=111}\n"
        );
        assert_eq!(
            rewrite_image_width_in_source(src, "x.png", None, 1, 111).unwrap(),
            "![a](x.png) ![b](x.png){width=111}\n"
        );
        // Existing {width height}: height preserved; % width replaced.
        assert_eq!(
            rewrite_image_width_in_source("![a](x.png){width=300 height=200}\n", "x.png", Some(0), 0, 150).unwrap(),
            "![a](x.png){width=150 height=200}\n"
        );
        assert_eq!(
            rewrite_image_width_in_source("![a](x.png){width=50% .cls}\n", "x.png", Some(0), 0, 150).unwrap(),
            "![a](x.png){width=150 .cls}\n"
        );
        // Missing image: honest failure.
        assert!(rewrite_image_width_in_source("![a](y.png)\n", "x.png", Some(0), 0, 150).is_none());
        // End-to-end through the app with a title image.
        let mut app = test_app("![x](a.png \"T\") ![y](a.png \"T\")\n");
        let starts: Vec<usize> = app.parsed.blocks[0].spans.iter()
            .filter(|sp| sp.image.is_some()).map(|sp| sp.source_start).collect();
        assert_eq!(starts.len(), 2);
        assert!(app.set_image_width(0, "a.png", starts[1], 222));
        assert_eq!(app.text, "![x](a.png \"T\") ![y](a.png \"T\"){width=222}\n");
    }

    #[test]
    fn source_debounce_flushed_before_format_and_copy() {
        // Uncommitted source typing must survive format/list/
        // clear/copy actions during the debounce window.
        for action in ["bold", "list", "clear", "copy_md", "copy_html"] {
            let mut app = test_app("hello\n");
            app.view = ViewMode::Source;
            app.focus_block = Some(0);
            app.source_buf = "hello typed\n".to_string();
            match action {
                "bold" => app.apply_format(FormatKind::Bold),
                "list" => app.toggle_list(false),
                "clear" => app.clear_format(),
                "copy_md" => app.copy_markdown(),
                _ => app.copy_html(),
            }
            assert!(
                app.text.contains("hello typed"),
                "{action} kept source typing: {:?}",
                app.text
            );
            assert_eq!(app.source_buf, app.text, "{action} buffers in sync");
        }
        // Split view, same guarantee.
        let mut app = test_app("hello\n");
        app.view = ViewMode::Split;
        app.focus_block = Some(0);
        app.source_buf = "hello split\n".to_string();
        app.apply_format(FormatKind::Bold);
        assert!(app.text.contains("hello split"), "{:?}", app.text);
    }

    #[test]
    fn confirm_modal_ignores_new_doc_actions() {
        let mut app = test_app("keep me\n");
        app.config.confirm_on_exit = true;
        app.start_editing(0);
        app.edit_buf = "keep me edited".to_string();
        app.new_document();
        assert_eq!(app.pending_doc_action, Some(PendingDocAction::New));
        // Further actions must not overwrite the pending one.
        app.close_document();
        assert_eq!(app.pending_doc_action, Some(PendingDocAction::New));
        app.load_file(PathBuf::from("/tmp/whatever.md"));
        assert_eq!(app.pending_doc_action, Some(PendingDocAction::New));
        assert_eq!(app.text, "keep me edited\n");
        assert!(app.confirm_modal_open());
        // Exit confirmation likewise blocks doc actions.
        app.pending_doc_action = None;
        app.exit_confirm_open = true;
        app.new_document();
        assert!(app.pending_doc_action.is_none());
        assert_eq!(app.text, "keep me edited\n");
    }

    #[test]
    fn placeholder_cursor_diff_tracks_batched_typing() {
        // Batched "aut" in one frame: cursor after the batch,
        // not after the first character.
        assert_eq!(placeholder_cursor_after_change("", "aut"), 3);
        assert_eq!(placeholder_cursor_after_change("  ", "  a"), 3);
        assert_eq!(placeholder_cursor_after_change("a", "aut"), 3);
        // Mid-buffer insertion and deletion.
        assert_eq!(placeholder_cursor_after_change("ac", "abc"), 2);
        assert_eq!(placeholder_cursor_after_change("abc", "ac"), 1);
        // Multi-byte.
        assert_eq!(placeholder_cursor_after_change("", "中文"), 6);
        assert_eq!(placeholder_cursor_after_change("中", "中文"), 6);
    }
    // -- v12 track E: paste orphan / migration, copy-to-folder ------

    #[test]
    fn pasted_image_migrates_on_first_save() {
        let doc = temp_md("paste-migrate");
        let dir = doc.parent().unwrap().to_path_buf();
        // Stage a pasted PNG the way paste into an unsaved doc does.
        let staging = OpenMdApp::pasted_staging_dir();
        std::fs::create_dir_all(&staging).unwrap();
        let staged = staging.join(format!("pasted-test-{}.png", std::process::id()));
        let img = image::RgbaImage::from_fn(2, 2, |_, _| image::Rgba([255, 0, 0, 255]));
        img.save(&staged).unwrap();
        let staged_ref = staged.to_string_lossy().to_string();

        let mut app = test_app(&format!("hello\n\n![pasted]({staged_ref})\n"));
        app.config.image_use_relative_path = true;
        app.config.image_copy_to_folder = Some("assets".to_string());
        app.pending_pasted_images
            .push((staged.clone(), staged_ref.clone()));
        app.path = Some(doc.clone());
        assert!(app.save());
        // Reference rewritten to the assets copy and the document
        // on disk points at a file that exists. The staging file
        // stays (tracked) so undo can restore a resolvable ref.
        assert!(app.text.contains("assets/"), "text: {}", app.text);
        assert!(!app.text.contains(&staged_ref), "text: {}", app.text);
        let on_disk = std::fs::read_to_string(&doc).unwrap();
        assert!(on_disk.contains("assets/"), "disk: {on_disk}");
        let migrated = dir.join("assets").join(staged.file_name().unwrap());
        assert!(migrated.exists(), "migrated image exists");
        assert!(staged.exists(), "staging file kept for undo");
        assert_eq!(app.pending_pasted_images.len(), 1);
        let _ = std::fs::remove_file(&staged);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn insert_image_copy_folder_safety_and_filename_var() {
        let doc = temp_md("copy-safety");
        let dir = doc.parent().unwrap().to_path_buf();
        let assets = dir.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        let inside = assets.join("pic.png");
        std::fs::write(&inside, b"inside-bytes").unwrap();

        let mut app = test_app("start\n");
        app.path = Some(doc.clone());
        app.config.image_use_relative_path = true;
        app.config.image_copy_to_folder = Some("assets".to_string());
        // Inserting the image already in assets/: no self-copy
        // truncation, reference points at it.
        app.insert_image_file(inside.clone());
        assert_eq!(std::fs::read(&inside).unwrap(), b"inside-bytes");
        assert!(app.text.contains("assets/pic.png"), "text: {}", app.text);
        // Same name, different bytes from outside: renamed copy,
        // existing assets/pic.png untouched.
        let outside = dir.join("pic.png");
        std::fs::write(&outside, b"outside-bytes!").unwrap();
        app.insert_image_file(outside);
        assert_eq!(std::fs::read(&inside).unwrap(), b"inside-bytes");
        assert_eq!(
            std::fs::read(assets.join("pic-1.png")).unwrap(),
            b"outside-bytes!"
        );
        assert!(app.text.contains("assets/pic-1.png"), "text: {}", app.text);
        // ${filename} expands to the document stem (doc.md -> doc).
        // Fresh app: the inserts above wrote `typora-copy-images-to:
        // assets` into the front matter, which (correctly) wins over
        // the config folder.
        let mut app = test_app("start\n");
        app.path = Some(doc.clone());
        app.config.image_use_relative_path = true;
        app.config.image_copy_to_folder = Some("./${filename}.assets".to_string());
        let other = dir.join("other.png");
        std::fs::write(&other, b"other").unwrap();
        app.insert_image_file(other);
        assert!(
            dir.join("doc.assets").join("other.png").exists(),
            "${{filename}} folder created"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extension_toggle_reparses_live() {
        // New-install defaults have highlight on; start from off
        // to exercise the toggle in both directions.
        let mut app = test_app("a ==marked== word\n");
        app.config.extensions.highlight = false;
        let ctx = Context::default();
        app.apply_config_live_persist(&ctx, false);
        assert!(
            !app.parsed.blocks[0].spans.iter().any(|s| s.hl),
            "highlight off: literal"
        );
        app.config.extensions.highlight = true;
        app.apply_config_live_persist(&ctx, false);
        assert!(
            app.parsed.blocks[0].spans.iter().any(|s| s.hl && s.text == "marked"),
            "toggling Highlight in settings reparses immediately: {:?}",
            app.parsed.blocks[0].spans
        );
        app.config.extensions.highlight = false;
        app.apply_config_live_persist(&ctx, false);
        assert!(!app.parsed.blocks[0].spans.iter().any(|s| s.hl));
    }

    #[test]
    fn edit_commands_source_surface() {
        let mut app = test_app("alpha\nbeta\ngamma\n");
        app.view = ViewMode::Source;
        app.edit_surface = EditSurface::Source;
        app.source_buf = app.text.clone();
        // Select All selects the whole source buffer.
        app.edit_select_all();
        assert_eq!(app.source_sel, Some(0..app.source_buf.len()));
        assert_eq!(app.edit_copy_text().as_deref(), Some("alpha\nbeta\ngamma\n"));
        // Cut a selection, paste it back elsewhere.
        app.source_sel = Some(6..10); // "beta"
        assert_eq!(app.edit_cut_text().as_deref(), Some("beta"));
        assert_eq!(app.source_buf, "alpha\n\ngamma\n");
        app.edit_paste_text("BETA");
        assert_eq!(app.source_buf, "alpha\nBETA\ngamma\n");
        // No selection: Copy takes the cursor line (fallback kept),
        // Cut is a no-op and deletes nothing.
        app.source_sel = None;
        app.source_cursor = Some(2);
        assert_eq!(app.edit_copy_text().as_deref(), Some("alpha"));
        assert_eq!(app.edit_cut_text(), None);
        assert_eq!(app.source_buf, "alpha\nBETA\ngamma\n");
    }

    #[test]
    fn edit_commands_preview_surface() {
        let mut app = test_app("# Title\n\nfirst para\n\nsecond para\n");
        app.focus_block = Some(1);
        // Copy = focused block's rendered text.
        assert_eq!(app.edit_copy_text().as_deref(), Some("first para"));
        // Select All + Copy = whole document; Cut empties it.
        app.edit_select_all();
        assert!(app.preview_select_all);
        assert_eq!(app.edit_copy_text().as_deref(), Some(app.text.as_str()));
        let cut = app.edit_cut_text().unwrap();
        assert!(cut.contains("second para"));
        assert_eq!(app.text, "");
        assert!(!app.preview_select_all);
        // Paste into the empty document, then after the focused block.
        app.edit_paste_text("hello\n");
        assert_eq!(app.text, "hello\n");
        app.focus_block = Some(0);
        app.edit_paste_text("world");
        assert_eq!(app.text, "hello\n\nworld\n");
        // Editing a block: selection cut/paste operate on edit_buf.
        app.start_editing(0);
        app.edit_cursor = Some(0..5);
        assert_eq!(app.edit_copy_text().as_deref(), Some("hello"));
        assert_eq!(app.edit_cut_text().as_deref(), Some("hello"));
        app.edit_paste_text("HELLO");
        assert_eq!(app.edit_buf, "HELLO");
    }

    #[test]
    fn preview_copy_selection_markdown_and_rich_html() {
        let mut app = test_app("# Title\n\nfirst **para**\n\nsecond para\n");
        // Focused block: Markdown is its source, rich copy is
        // rendered HTML + rendered plain text.
        app.focus_block = Some(1);
        assert_eq!(app.selection_markdown().as_deref(), Some("first **para**"));
        let (html, plain) = app.selection_rich().unwrap();
        assert!(html.contains("<strong>para</strong>"), "html: {html}");
        assert_eq!(plain, "first para");
        // Select All: whole document both ways.
        app.edit_select_all();
        assert!(app.selection_markdown().unwrap().contains("second para"));
        let (html, plain) = app.selection_rich().unwrap();
        assert!(html.contains("<h1"), "html: {html}");
        assert!(plain.contains("Title") && plain.contains("second para"));
        assert!(!plain.contains("**"), "plain is rendered: {plain}");
        // Editing selection wins over the block.
        app.preview_select_all = false;
        app.start_editing(1);
        app.edit_cursor = Some(6..14); // "**para**"
        assert_eq!(app.selection_markdown().as_deref(), Some("**para**"));
    }


    #[test]
    fn cross_block_selection_copy_semantics() {
        // Typora sample (v17-a): drag from inside bold in para 1
        // to inside para 3, across a list and a quote. Copy as
        // Markdown is the source slice with the start snapped
        // over the bold markers; rich copy renders the slice and
        // its plain alternative is rendered text, blocks joined
        // by blank lines.
        let src = "First has **bold words** and a [link](https://x.com).\n\n- item one\n- item two\n\n> quoted text\n\nThird para here.\n";
        let mut app = test_app(src);
        let start = src.find("bold").unwrap() + 2; // inside "bold"
        let end = src.find("Third para").unwrap() + 5; // "Third"
        app.doc_sel = Some(crate::docsel::DocSelection {
            anchor: start,
            focus: end,
        });
        assert_eq!(
            app.selection_markdown().as_deref(),
            Some(
                "**bold words** and a [link](https://x.com).\n\n- item one\n- item two\n\n> quoted text\n\nThird"
            )
        );
        let (html, plain) = app.selection_rich().unwrap();
        assert!(html.contains("<strong>bold words</strong>"), "html: {html}");
        assert!(html.contains("<li>"), "html: {html}");
        assert!(html.contains("<blockquote"), "html: {html}");
        assert_eq!(
            plain,
            "bold words and a link.\n\nitem one\nitem two\n\nquoted text\n\nThird"
        );
        // Plain Copy text is the rendered plain alternative.
        assert_eq!(app.edit_copy_text().as_deref(), Some(plain.as_str()));
        // Reverse orientation copies the same range.
        app.doc_sel = Some(crate::docsel::DocSelection {
            anchor: end,
            focus: start,
        });
        assert_eq!(
            app.selection_markdown().as_deref(),
            Some(
                "**bold words** and a [link](https://x.com).\n\n- item one\n- item two\n\n> quoted text\n\nThird"
            )
        );
    }

    /// Synthetic block-editor geometry for multi-click tests:
    /// a galley of the current edit buffer at the origin.
    fn fake_editor_geom(app: &OpenMdApp) -> crate::docsel::EditorGeom {
        let ctx = Context::default();
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        let galley = ctx.fonts(|fonts| {
            let mut job = egui::text::LayoutJob::default();
            job.text = app.edit_buf.clone();
            job.sections.push(egui::text::LayoutSection {
                leading_space: 0.0,
                byte_range: 0..app.edit_buf.len(),
                format: egui::text::TextFormat {
                    font_id: egui::FontId::proportional(15.0),
                    ..Default::default()
                },
            });
            job.wrap.max_width = 800.0;
            fonts.layout_job(job)
        });
        crate::docsel::EditorGeom {
            galley,
            galley_pos: egui::Pos2::ZERO,
            rect: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 200.0)),
            src_start: app.editing_range.start,
            block_idx: app.editing.unwrap(),
        }
    }

    fn multi_click_drag(
        count: u8,
        granularity: crate::docsel::SelGranularity,
        anchor: Range<usize>,
    ) -> crate::docsel::SelDrag {
        crate::docsel::SelDrag {
            press_pos: egui::pos2(10.0, 8.0),
            anchor,
            granularity,
            moved: false,
            click_count: count,
            multi_click_select: true,
            from_editor: true,
            pending_anchor: false,
            press_offset: None,
        }
    }

    #[test]
    fn paragraph_range_at_units() {
        use crate::docsel::SelGranularity;
        let src = "# Title words\n\nFirst paragraph here.\n\n- item one words\n- item two words\n\n> quoted para one\n>\n> quoted para two\n\n| A | B |\n|---|---|\n| cell one | cell two |\n\n```rust\nlet a = 1;\nlet b = 2;\n```\n";
        let app = test_app(src);
        let para = |needle: &str| {
            let at = src.find(needle).unwrap();
            let r = app.anchor_range_at(at + 1, SelGranularity::Paragraph);
            src[r].to_string()
        };
        assert_eq!(para("Title"), "# Title words");
        assert_eq!(para("First"), "First paragraph here.");
        // List: the item, not the whole list.
        assert_eq!(para("item two"), "- item two words");
        // Quote: the inner paragraph.
        assert!(para("quoted para two").contains("quoted para two"));
        assert!(!para("quoted para two").contains("para one"));
        // Table: the cell content.
        assert_eq!(para("cell two"), "cell two");
        // Code: the line.
        assert_eq!(para("let b"), "let b = 2;");
    }

    #[test]
    fn double_click_selects_word_triple_selects_paragraph() {
        use crate::docsel::SelGranularity;
        let src = "Hello brave new world.\n\nSecond paragraph here.\n";
        let mut app = test_app(src);
        // Click 1 entered the block editor immediately (the
        // no-delay model); click 2 release converts to a word
        // document selection and leaves the document untouched.
        app.start_editing(0);
        app.editor_geom = Some(fake_editor_geom(&app));
        let drag = multi_click_drag(2, SelGranularity::Word, 0..0);
        assert!(app.finish_multi_click(&drag));
        assert!(app.editing.is_none());
        assert_eq!(app.text, src);
        assert!(!app.modified);
        assert!(app.sel_suppress_click);
        assert_eq!(app.doc_sel_range(), Some(0..5)); // "Hello"
        // Copy semantics are the v17 selection semantics.
        assert_eq!(app.selection_markdown().as_deref(), Some("Hello"));
        let (_html, plain) = app.selection_rich().unwrap();
        assert_eq!(plain, "Hello");
        // Click 3 (now in Preview, anchor resolved at press)
        // selects the paragraph.
        let anchor = app.anchor_range_at(2, SelGranularity::Paragraph);
        let mut drag = multi_click_drag(3, SelGranularity::Paragraph, anchor);
        drag.from_editor = false;
        assert!(app.finish_multi_click(&drag));
        assert_eq!(
            app.doc_sel_range().map(|r| src[r].to_string()),
            Some("Hello brave new world.".to_string())
        );
        assert_eq!(
            app.selection_markdown().as_deref(),
            Some("Hello brave new world.")
        );
    }

    #[test]
    fn triple_click_from_editor_selects_list_item() {
        use crate::docsel::SelGranularity;
        let src = "- item one words\n- item two words\n";
        let mut app = test_app(src);
        app.start_editing(0);
        app.editor_geom = Some(fake_editor_geom(&app));
        // Press on the second line of the editor.
        let mut drag = multi_click_drag(3, SelGranularity::Paragraph, 0..0);
        drag.press_pos = egui::pos2(60.0, 30.0);
        assert!(app.finish_multi_click(&drag));
        assert_eq!(
            app.doc_sel_range().map(|r| src[r].to_string()),
            Some("- item two words".to_string())
        );
        assert_eq!(app.text, src);
        assert!(!app.modified);
    }

    #[test]
    fn double_click_first_word_not_shifted_by_markers() {
        use crate::docsel::SelGranularity;
        // v18 review (blocking): the first click expands the
        // block's inline markers in the editor, shifting glyphs
        // right; reverse-mapping the second press through that
        // galley landed on the marker, so double-clicking the
        // first word of a heading/list/quote or a short bold
        // word selected `#` / `-` / `**` instead of the word.
        // The range must come from the first click's recorded
        // source landing point (press_offset snapshot).
        for (src, word) in [
            ("# Hi there\n", "Hi"),
            ("- item one\n", "item"),
            ("> quoted words\n", "quoted"),
            // Left-edge click on a short bold word.
            ("Para **bold** end\n", "bold"),
        ] {
            let mut app = test_app(src);
            let at = src.find(word).unwrap();
            app.start_editing(0);
            // First click placed the cursor on the word (render
            // click placement); the second press snapshots it
            // into press_offset before the TextEdit can move
            // the cursor to the marker-shifted galley position.
            app.edit_cursor = Some(at..at);
            let press_offset = app.first_click_source_offset();
            assert_eq!(press_offset, Some(at), "src {src:?}");
            app.editor_geom = Some(fake_editor_geom(&app));
            // Simulate the TextEdit having already moved the
            // cursor onto the marker by release time.
            app.edit_cursor = Some(0..0);
            let mut drag = multi_click_drag(2, SelGranularity::Word, 0..0);
            // Second-press coordinates at the far left of the
            // expanded editor: the old galley reverse-map
            // resolved these onto the marker.
            drag.press_pos = egui::pos2(2.0, 8.0);
            drag.press_offset = press_offset;
            assert!(app.finish_multi_click(&drag), "src {src:?}");
            assert_eq!(
                app.doc_sel_range().map(|r| src[r].to_string()),
                Some(word.to_string()),
                "src {src:?}"
            );
            assert_eq!(app.text, src);
            assert!(!app.modified);
        }
        // Triple-click on the heading's first word selects the
        // heading paragraph, anchored from the same snapshot.
        let src = "# Hi there\n";
        let mut app = test_app(src);
        app.start_editing(0);
        app.edit_cursor = Some(2..2);
        let press_offset = app.first_click_source_offset();
        app.editor_geom = Some(fake_editor_geom(&app));
        let mut drag = multi_click_drag(3, SelGranularity::Paragraph, 0..0);
        drag.press_pos = egui::pos2(2.0, 8.0);
        drag.press_offset = press_offset;
        assert!(app.finish_multi_click(&drag));
        assert_eq!(
            app.doc_sel_range().map(|r| src[r].to_string()),
            Some("# Hi there".to_string())
        );
    }

    #[test]
    fn first_click_offset_snapshot_sources() {
        // Code blocks open with the cursor at the block end
        // (no click placement), so the snapshot must come from
        // the recorded first-press hit offset, not edit_cursor.
        let src = "```\nhello world\n```\n";
        let mut app = test_app(src);
        app.start_editing(0);
        app.edit_cursor = Some(app.edit_buf.len()..app.edit_buf.len());
        app.sel_click.first_rel_offset = Some(4); // "hello"
        assert_eq!(app.first_click_source_offset(), Some(4));
        // Inline-expansion blocks prefer the click-placed
        // cursor even when a stale hit offset disagrees.
        let src = "# Hi there\n";
        let mut app = test_app(src);
        app.start_editing(0);
        app.edit_cursor = Some(2..2);
        app.sel_click.first_rel_offset = Some(0);
        assert_eq!(app.first_click_source_offset(), Some(2));
    }

    #[test]
    fn double_click_drag_anchor_not_shifted_by_markers() {
        use crate::docsel::SelGranularity;
        // Double-click then drag out of the editor: the word
        // anchor converts from the first click's landing point,
        // not the marker-shifted second-press coordinates.
        let src = "# Hi there\n\nSecond para here.\n";
        let mut app = test_app(src);
        app.start_editing(0);
        app.editor_geom = Some(fake_editor_geom(&app));
        app.sel_segments = vec![crate::docsel::TextSegment {
            rect: egui::Rect::from_min_size(
                egui::pos2(0.0, 40.0),
                egui::vec2(200.0, 20.0),
            ),
            display: "Second para here.".into(),
            logical: "Second para here.".into(),
            font: egui::FontId::proportional(15.0),
            italics: false,
            line_height: 24.0,
            src: 12..29,
        }];
        let mut drag = multi_click_drag(2, SelGranularity::Word, 0..0);
        drag.press_pos = egui::pos2(2.0, 8.0);
        drag.press_offset = Some(2); // "Hi"
        let ctx = Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                app.convert_editor_drag(ui, &mut drag, egui::pos2(190.0, 50.0));
            });
        });
        assert_eq!(drag.anchor, 2..4, "anchor is the word Hi");
        let sel = app.doc_sel.expect("selection established");
        assert_eq!(sel.range().start, 2);
        assert_eq!(app.text, src);
    }

    #[test]
    fn multi_click_guards_keep_old_behaviour() {
        use crate::docsel::SelGranularity;
        let src = "Hello brave new world.\n";
        // Single click: never converts (editor entry stands).
        let mut app = test_app(src);
        app.start_editing(0);
        app.editor_geom = Some(fake_editor_geom(&app));
        assert!(!app.finish_multi_click(&multi_click_drag(
            1,
            SelGranularity::Char,
            0..0
        )));
        assert!(app.editing.is_some());
        // Sequence started inside an already-open editor (or a
        // special target / modifier click): native editor
        // word selection keeps the editor open.
        let mut drag = multi_click_drag(2, SelGranularity::Word, 0..0);
        drag.multi_click_select = false;
        assert!(!app.finish_multi_click(&drag));
        assert!(app.editing.is_some());
        assert!(app.doc_sel.is_none());
        // A drag that moved is a drag selection, not a click.
        let mut drag = multi_click_drag(2, SelGranularity::Word, 0..5);
        drag.moved = true;
        assert!(!app.finish_multi_click(&drag));
        assert!(app.editing.is_some());
    }

    #[test]
    fn double_click_chinese_word() {
        use crate::docsel::SelGranularity;
        if !crate::wordbreak::icu_available() {
            eprintln!("no system ICU, skipping");
            return;
        }
        // Typora sampling: double-clicking 段落 selects 段落.
        let src = "你好世界这是一个中文段落测试文本。\n";
        let mut app = test_app(src);
        let at = src.find("段落").unwrap();
        let anchor = app.anchor_range_at(at + 3, SelGranularity::Word);
        let mut drag = multi_click_drag(2, SelGranularity::Word, anchor);
        drag.from_editor = false;
        assert!(app.finish_multi_click(&drag));
        assert_eq!(app.selection_markdown().as_deref(), Some("段落"));
    }

    #[test]
    fn cross_block_selection_cut_type_paste() {
        let src = "Alpha paragraph one.\n\nBeta paragraph two.\n\nGamma three.\n";
        // Cut: clipboard payload is the Markdown slice, the exact
        // range is deleted, caret lands in the block editor.
        let mut app = test_app(src);
        let start = src.find("paragraph one").unwrap();
        let end = src.find("Gamma").unwrap();
        app.doc_sel = Some(crate::docsel::DocSelection {
            anchor: start,
            focus: end,
        });
        let cut = app.edit_cut_text().unwrap();
        assert_eq!(cut, "paragraph one.\n\nBeta paragraph two.\n\n");
        assert_eq!(app.text, "Alpha Gamma three.\n");
        assert!(app.doc_sel.is_none());
        assert!(app.editing.is_some(), "caret continues in editor");
        // Undo restores the cut in one step.
        app.undo();
        assert_eq!(app.text, src);

        // Typing over a cross-block selection replaces it.
        let mut app = test_app(src);
        app.doc_sel = Some(crate::docsel::DocSelection {
            anchor: start,
            focus: end,
        });
        let caret = app.replace_doc_selection("X").unwrap();
        assert_eq!(app.text, "Alpha XGamma three.\n");
        assert_eq!(caret, start + 1);
        assert!(app.editing.is_some());

        // Paste over the selection replaces it too.
        let mut app = test_app(src);
        app.doc_sel = Some(crate::docsel::DocSelection {
            anchor: start,
            focus: end,
        });
        app.edit_paste_text("pasted **md**");
        assert_eq!(app.text, "Alpha pasted **md**Gamma three.\n");

        // Collapsed caret: paste inserts at the caret.
        let mut app = test_app(src);
        app.doc_sel = Some(crate::docsel::DocSelection {
            anchor: 5,
            focus: 5,
        });
        app.edit_paste_text("!");
        assert_eq!(app.text, "Alpha! paragraph one.\n\nBeta paragraph two.\n\nGamma three.\n");

        // No selection: Cut stays a no-op (existing contract).
        let mut app = test_app(src);
        app.focus_block = Some(0);
        assert_eq!(app.edit_cut_text(), None);
        assert_eq!(app.text, src);
    }

    #[test]
    fn cross_block_selection_table_and_code_plain() {
        let src = "Intro para.\n\n```rust\nfn main() {}\n```\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\nTail para.\n";
        let mut app = test_app(src);
        let start = src.find("Intro").unwrap() + 2;
        let end = src.find("Tail").unwrap() + 4;
        app.doc_sel = Some(crate::docsel::DocSelection {
            anchor: start,
            focus: end,
        });
        let md = app.selection_markdown().unwrap();
        assert!(md.contains("```rust\nfn main() {}\n```"), "md: {md}");
        assert!(md.contains("| A | B |"), "md: {md}");
        let (_html, plain) = app.selection_rich().unwrap();
        assert!(plain.contains("fn main() {}"), "plain: {plain}");
        assert!(!plain.contains("```"), "plain has no fences: {plain}");
        assert!(plain.contains("A\tB"), "table cells tab-joined: {plain}");
        assert!(plain.contains("1\t2"), "plain: {plain}");
    }

    #[test]
    fn smart_paste_dual_target_and_html_only() {
        // Browser copy offers text+html: HTML converts to
        // Markdown (formatting kept), plain text is not used.
        let md = smart_paste_markdown(Some(
            "<p>hello <strong>world</strong></p><ul><li>one</li></ul>",
        ))
        .unwrap();
        assert!(md.contains("**world**"), "md: {md}");
        assert!(md.contains("- one"), "md: {md}");
        // HTML-only clipboard: same conversion (no silent no-op).
        let mut app = test_app("start\n");
        app.focus_block = Some(0);
        app.edit_paste_text(&md);
        assert!(app.text.contains("**world**"), "text: {}", app.text);
        // Text-only / empty HTML: fall back to plain paste.
        assert_eq!(smart_paste_markdown(None), None);
        assert_eq!(smart_paste_markdown(Some("  ")), None);
        assert_eq!(smart_paste_markdown(Some("<p></p>")), None);
    }

    #[test]
    fn ime_composition_lifecycle() {
        use egui::{Event, ImeEvent};
        assert!(!ime_composing_after(false, &[]));
        assert!(ime_composing_after(
            false,
            &[Event::Ime(ImeEvent::Preedit("ni".into()))]
        ));
        assert!(ime_composing_after(
            true,
            &[Event::Ime(ImeEvent::Preedit("nih".into()))]
        ));
        // Commit ends composition (the committed text itself is
        // inserted by the focused TextEdit / transition buffer).
        assert!(!ime_composing_after(
            true,
            &[Event::Ime(ImeEvent::Commit("你".into()))]
        ));
        assert!(!ime_composing_after(
            true,
            &[Event::Ime(ImeEvent::Preedit(String::new()))]
        ));
        assert!(!ime_composing_after(
            true,
            &[Event::Ime(ImeEvent::Disabled)]
        ));
        // Ordinary typing does not disturb the state.
        assert!(ime_composing_after(true, &[Event::Text("x".into())]));
    }

    #[test]
    fn spell_menu_add_and_ignore_click_path_persists() {
        // The context-menu buttons call exactly these app methods
        // with the menu target word; verify they persist to the
        // per-language files and clear the cached error count.
        let dir = std::env::temp_dir().join(format!(
            "openmd-spell-click-{}-{}",
            std::process::id(),
            crate::util::random_suffix()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = test_app("teh wurld\n");
        app.spell = crate::spell::SpellChecker::with_user_dir("en_US", &dir);
        app.spell_menu_target = Some((0, "teh".to_string(), 0, 3));
        app.spell_err_count = Some((0, 2));
        let word = app.spell_menu_target.clone().unwrap().1;
        app.spell_add_to_dictionary(&word);
        app.spell_menu_target = None;
        assert!(app.spell.in_user_dictionary("teh"));
        assert!(app.spell_err_count.is_none());
        assert_eq!(
            std::fs::read_to_string(dir.join("user.dic")).unwrap().trim(),
            "teh"
        );
        app.spell_ignore("wurld");
        assert_eq!(
            std::fs::read_to_string(dir.join("ignored.txt"))
                .unwrap()
                .trim(),
            "wurld"
        );
        // A fresh checker for the language reloads both.
        let mut reloaded = crate::spell::SpellChecker::with_user_dir("en_US", &dir);
        assert!(reloaded.in_user_dictionary("teh"));
        assert!(reloaded.check_word("wurld"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_paste_without_editing_inserts_after_focus() {
        // Non-editing Preview paste (Ctrl+V routing target):
        // after the focused block, or appended with no focus.
        let mut app = test_app("one\n\ntwo\n");
        app.focus_block = Some(0);
        app.edit_paste_text("pasted");
        assert_eq!(app.text, "one\n\npasted\n\ntwo\n");
        let mut app = test_app("one\n");
        app.focus_block = None;
        app.edit_paste_text("tail");
        assert_eq!(app.text, "one\n\ntail");
    }

    #[test]
    fn external_change_clean_reloads_dirty_prompts() {
        let path = temp_md("external");
        std::fs::write(&path, "version one\n").unwrap();
        let mut app = test_app("version one\n");
        app.path = Some(path.clone());
        app.disk_stamp = DiskStamp::read(&path);
        // Clean + external rewrite -> automatic reload.
        std::fs::write(&path, "version two\n").unwrap();
        app.check_external_change(true);
        assert_eq!(app.text, "version two\n");
        assert!(!app.modified);
        assert!(app.external_conflict.is_none());
        // Dirty + external rewrite -> prompt, my text untouched.
        app.commit_whole("my edit\n");
        std::fs::write(&path, "version three\n").unwrap();
        app.check_external_change(true);
        assert!(app.external_conflict.is_some());
        assert_eq!(app.text, "my edit\n");
        // Cancel dismisses until the file changes again.
        app.external_cancel();
        app.check_external_change(true);
        assert!(app.external_conflict.is_none());
        // Keep mine acknowledges the disk stamp: save overwrites
        // without a second prompt.
        std::fs::write(&path, "version four\n").unwrap();
        app.check_external_change(true);
        assert!(app.external_conflict.is_some());
        app.external_keep_mine();
        assert!(app.save());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "my edit\n");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn heartbeat_interval_idle_power() {
        assert_eq!(heartbeat_interval(true, true, false), Duration::from_secs(2));
        assert_eq!(heartbeat_interval(false, true, true), Duration::from_secs(2));
        assert_eq!(heartbeat_interval(false, true, false), Duration::from_secs(15));
        assert_eq!(heartbeat_interval(false, false, true), Duration::from_secs(20));
    }

    #[test]
    fn external_delete_flags_and_holds_close() {
        // v19-c: a clean document whose file is deleted externally
        // is the only copy — it must flag, keep a recovery draft,
        // and hold document-replacing actions behind confirmation
        // instead of closing silently as "Saved".
        let path = temp_md("external-delete");
        std::fs::write(&path, "only copy\n").unwrap();
        let mut app = test_app("only copy\n");
        app.path = Some(path.clone());
        app.disk_stamp = DiskStamp::read(&path);
        app.config.confirm_on_exit = false;
        std::fs::remove_file(&path).unwrap();
        app.check_external_change(true);
        assert!(app.file_deleted_on_disk);
        assert_eq!(app.text, "only copy\n");
        // Recovery draft holds the content.
        let draft = app.own_draft_path_for(&path);
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "only copy\n");
        // New-document is held for confirmation even with
        // confirm_on_exit off; cancelling keeps the document.
        app.new_document();
        assert!(app.pending_doc_action.is_some());
        app.pending_doc_action = None;
        // Save recreates the file and clears the flag.
        assert!(app.save());
        assert!(!app.file_deleted_on_disk);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "only copy\n");
        // Reappearing identical file clears the flag too.
        std::fs::remove_file(&path).unwrap();
        app.check_external_change(true);
        assert!(app.file_deleted_on_disk);
        std::fs::write(&path, "only copy\n").unwrap();
        app.check_external_change(true);
        assert!(!app.file_deleted_on_disk);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn close_and_replace_check_external_change_first() {
        // v19 fix2 I1: deletion/external change since the last
        // heartbeat (flag still false) must be seen by the close
        // decision and by guard_doc_replace, not after discarding.
        let path = temp_md("external-close-race");
        std::fs::write(&path, "only copy\n").unwrap();
        let mut app = test_app("only copy\n");
        app.path = Some(path.clone());
        app.disk_stamp = DiskStamp::read(&path);
        app.config.confirm_on_exit = false;
        std::fs::remove_file(&path).unwrap();
        assert!(!app.file_deleted_on_disk, "heartbeat has not run yet");
        assert!(!app.prepare_close(), "close held for deleted file");
        assert!(app.file_deleted_on_disk);
        assert!(app.exit_confirm_open);
        assert!(!app.close_requested);
        // Save recreates; a later close may proceed.
        app.exit_confirm_open = false;
        assert!(app.save());
        assert!(app.prepare_close());
        // Same race through New: held as pending, text intact.
        std::fs::remove_file(&path).unwrap();
        app.file_deleted_on_disk = false; // heartbeat lag again
        app.new_document();
        assert_eq!(app.pending_doc_action, Some(PendingDocAction::New));
        assert_eq!(app.text, "only copy\n");
        app.pending_doc_action = None;
        assert!(app.save());
        // Dirty + external change at guard time: conflict dialog
        // first, held action executes on reload.
        app.commit_whole("mine\n");
        std::fs::write(&path, "theirs\n").unwrap();
        app.new_document();
        assert!(app.external_conflict.is_some());
        assert_eq!(app.pending_doc_action, Some(PendingDocAction::New));
        assert_eq!(app.text, "mine\n");
        app.external_reload();
        assert!(app.external_conflict.is_none());
        assert!(app.pending_doc_action.is_none());
        assert_eq!(app.text, "", "held New executed after reload");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn close_held_behind_external_conflict_then_reload_closes() {
        let path = temp_md("external-close-conflict");
        std::fs::write(&path, "base\n").unwrap();
        let mut app = test_app("base\n");
        app.path = Some(path.clone());
        app.disk_stamp = DiskStamp::read(&path);
        app.config.confirm_on_exit = false;
        app.commit_whole("mine\n");
        std::fs::write(&path, "theirs\n").unwrap();
        assert!(!app.prepare_close());
        assert!(app.external_conflict.is_some());
        assert!(app.exit_confirm_open);
        app.external_reload();
        assert!(app.close_requested, "clean after reload: close proceeds");
        assert!(!app.exit_confirm_open);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn deleted_file_draft_not_rewritten_when_unchanged() {
        // v19 fix2 I2: clean-but-deleted document must not
        // re-clone + rewrite its recovery draft every 2 s.
        let path = temp_md("external-delete-draft");
        std::fs::write(&path, "only copy\n").unwrap();
        let mut app = test_app("only copy\n");
        app.path = Some(path.clone());
        app.disk_stamp = DiskStamp::read(&path);
        std::fs::remove_file(&path).unwrap();
        app.check_external_change(true);
        assert!(app.file_deleted_on_disk);
        let draft = app.own_draft_path_for(&path);
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "only copy\n");
        // Unchanged: a sentinel in the draft survives write_draft.
        std::fs::write(&draft, "sentinel").unwrap();
        app.write_draft();
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "sentinel");
        // Missing draft is rewritten once.
        std::fs::remove_file(&draft).unwrap();
        app.write_draft();
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "only copy\n");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn deleted_flag_clears_when_file_reappears_same_stamp() {
        // v19 fix2 I5: reappearing with identical length+mtime
        // hits the fast path, which must still clear the flag.
        let path = temp_md("external-delete-reappear");
        std::fs::write(&path, "only copy\n").unwrap();
        let mut app = test_app("only copy\n");
        app.path = Some(path.clone());
        app.disk_stamp = DiskStamp::read(&path);
        std::fs::remove_file(&path).unwrap();
        app.check_external_change(true);
        assert!(app.file_deleted_on_disk);
        std::fs::write(&path, "only copy\n").unwrap();
        // Simulate same mtime+length as the known stamp.
        app.disk_stamp = DiskStamp::read(&path);
        app.last_external_check = Instant::now() - Duration::from_secs(2);
        app.check_external_change(false);
        assert!(!app.file_deleted_on_disk, "fast path cleared the flag");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn save_conflict_prompts_instead_of_silent_overwrite() {
        let path = temp_md("save-conflict");
        std::fs::write(&path, "base\n").unwrap();
        let mut app = test_app("base\n");
        app.path = Some(path.clone());
        app.disk_stamp = DiskStamp::read(&path);
        // Another window/editor saves first; then I edit and save.
        std::fs::write(&path, "theirs\n").unwrap();
        app.commit_whole("mine\n");
        assert!(!app.save(), "conflicting save must not go through");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "theirs\n",
            "external version not silently overwritten"
        );
        let conflict = app.external_conflict.expect("conflict dialog state");
        assert!(conflict.pending_save);
        // Overwrite completes the save deliberately.
        app.external_overwrite();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine\n");
        assert!(app.external_conflict.is_none());
        // Reload path: external wins, document clean.
        std::fs::write(&path, "theirs again\n").unwrap();
        app.commit_whole("mine again\n");
        assert!(!app.save());
        app.external_reload();
        assert_eq!(app.text, "theirs again\n");
        assert!(!app.modified);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn reload_from_disk_clears_stale_selection() {
        // v17 review B1: an external reload replaced the text but
        // kept doc_sel/sel_drag, so typing replaced a stale range
        // in the new document.
        let path = temp_md("reload-sel");
        std::fs::write(&path, "brand new content here\n").unwrap();
        let mut app = test_app("old text\n");
        app.path = Some(path.clone());
        app.doc_sel = Some(crate::docsel::DocSelection {
            anchor: 0,
            focus: 3,
        });
        app.sel_drag = Some(crate::docsel::SelDrag {
            press_pos: egui::pos2(10.0, 10.0),
            anchor: 0..3,
            granularity: crate::docsel::SelGranularity::Char,
            moved: true,
            click_count: 1,
            multi_click_select: false,
            from_editor: false,
            pending_anchor: false,
            press_offset: None,
        });
        app.sel_suppress_click = true;
        assert!(app.reload_from_disk());
        assert_eq!(app.text, "brand new content here\n");
        assert!(app.doc_sel.is_none(), "stale selection cleared");
        assert!(app.sel_drag.is_none(), "stale drag cleared");
        assert!(!app.sel_suppress_click);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Run one egui frame carrying `events`, calling `f` inside it
    /// (the keyboard handlers read `ctx.input`).
    fn run_with_events(
        app: &mut OpenMdApp,
        events: Vec<egui::Event>,
        f: impl FnOnce(&mut OpenMdApp, &Context),
    ) {
        let ctx = Context::default();
        let mut f = Some(f);
        let _ = ctx.run(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ctx| {
                if let Some(f) = f.take() {
                    f(app, ctx);
                }
            },
        );
    }

    fn key_press(key: Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        }
    }

    #[test]
    fn modal_dialog_typing_does_not_replace_doc_selection() {
        // v17 review B3: rename/delete/new-file/draft/table-picker
        // (and the confirm dialogs) autofocus, which made the
        // other-text-field guard false, so typing behind the dialog
        // replaced the document selection.
        let src = "Alpha paragraph.\n\nBeta paragraph.\n";
        let dialogs: Vec<(&str, fn(&mut OpenMdApp))> = vec![
            ("rename", |app| {
                app.rename_target = Some(PathBuf::from("/tmp/x.md"))
            }),
            ("delete", |app| {
                app.delete_target = Some(PathBuf::from("/tmp/x.md"))
            }),
            ("new-file", |app| app.new_file_open = true),
            ("draft", |app| {
                app.draft_prompt =
                    Some((PathBuf::from("/tmp/draft"), "draft".into()))
            }),
            ("untitled-draft", |app| {
                app.untitled_draft_prompt =
                    Some((PathBuf::from("/tmp/draft"), "draft".into()))
            }),
            ("table-picker", |app| app.table_picker_open = true),
            ("save-as-encoding", |app| {
                app.save_as_encoding_prompt = Some(PathBuf::from("/tmp/x.md"))
            }),
            ("exit", |app| app.exit_confirm_open = true),
            ("encoding", |app| app.encoding_save_confirm_open = true),
            ("link", |app| {
                app.pending_link_open =
                    Some((PathBuf::from("/tmp/x.md"), None))
            }),
        ];
        for (name, open) in dialogs {
            let mut app = test_app(src);
            app.doc_sel = Some(crate::docsel::DocSelection {
                anchor: 0,
                focus: 5,
            });
            open(&mut app);
            let mut consumed = true;
            run_with_events(
                &mut app,
                vec![egui::Event::Text("X".into())],
                |app, ctx| consumed = app.handle_doc_sel_keys(ctx),
            );
            assert!(!consumed, "{name}: keys not consumed by selection");
            assert_eq!(app.text, src, "{name}: typing must not edit the doc");
            assert!(app.doc_sel.is_some(), "{name}: selection kept");
        }
        // Control: no dialog, typing replaces the selection.
        let mut app = test_app(src);
        app.doc_sel = Some(crate::docsel::DocSelection {
            anchor: 0,
            focus: 5,
        });
        run_with_events(
            &mut app,
            vec![egui::Event::Text("X".into())],
            |app, ctx| {
                assert!(app.handle_doc_sel_keys(ctx));
            },
        );
        assert!(app.text.starts_with("X paragraph."), "text: {}", app.text);
    }

    #[test]
    fn table_picker_keys_do_not_reach_block_editor() {
        // v17 review I2: picker arrows/Enter also acted on the
        // still-focused block editor (cursor moved, newline
        // inserted before the table).
        let src = "Alpha paragraph.\n";
        let mut app = test_app(src);
        app.start_editing(0);
        let buf_before = app.edit_buf.clone();
        app.table_picker_open = true;
        app.table_picker_hover = (2, 2);
        run_with_events(
            &mut app,
            vec![
                key_press(Key::ArrowRight),
                key_press(Key::ArrowDown),
                egui::Event::Text("x".into()),
            ],
            |app, ctx| {
                app.handle_shortcuts(ctx);
                // Events consumed: the editor (rendered after
                // handle_shortcuts) never sees them.
                let left = ctx.input(|i| i.events.len());
                assert_eq!(left, 0, "picker consumed its keys");
            },
        );
        assert_eq!(app.table_picker_hover, (3, 3), "grid resized");
        assert_eq!(app.edit_buf, buf_before, "editor untouched");
        assert_eq!(app.text, src);
        // Enter inserts the table only — no stray newline first.
        run_with_events(&mut app, vec![key_press(Key::Enter)], |app, ctx| {
            app.handle_shortcuts(ctx);
        });
        assert!(!app.table_picker_open);
        assert!(app.text.contains("| --- |"), "table inserted: {}", app.text);
        assert!(
            !app.text.contains("Alpha paragraph.\n\n\n"),
            "no extra blank paragraph from a leaked Enter: {:?}",
            app.text
        );
        // Escape cancels without touching the document.
        let mut app = test_app(src);
        app.start_editing(0);
        app.table_picker_open = true;
        run_with_events(&mut app, vec![key_press(Key::Escape)], |app, ctx| {
            app.handle_shortcuts(ctx);
        });
        assert!(!app.table_picker_open);
        assert_eq!(app.text, src);
        assert_eq!(app.edit_buf, buf_before);
    }

    #[test]
    fn fast_drag_from_other_block_while_editing_keeps_selection() {
        // v17 review I1: press in another block while editing ->
        // move (commits the edit, anchor pending) -> release before
        // any down-frame resolves the anchor: the selection was
        // never established and the drag vanished.
        let src = "Alpha paragraph.\n\nBeta paragraph.\n";
        let mut app = test_app(src);
        app.start_editing(0);
        let seg = |text: &str, src: std::ops::Range<usize>, y: f32| {
            crate::docsel::TextSegment {
                rect: egui::Rect::from_min_size(
                    egui::pos2(0.0, y),
                    egui::vec2(200.0, 20.0),
                ),
                display: text.into(),
                logical: text.into(),
                font: egui::FontId::proportional(15.0),
                italics: false,
                line_height: 24.0,
                src,
            }
        };
        app.sel_segments = vec![
            seg("Alpha paragraph.", 0..16, 0.0),
            seg("Beta paragraph.", 18..33, 40.0),
        ];
        app.sel_drag = Some(crate::docsel::SelDrag {
            press_pos: egui::pos2(10.0, 50.0),
            anchor: 0..0,
            granularity: crate::docsel::SelGranularity::Char,
            moved: true,
            click_count: 1,
            multi_click_select: false,
            from_editor: false,
            pending_anchor: true,
            press_offset: None,
        });
        let ctx = Context::default();
        let release = egui::Event::PointerButton {
            pos: egui::pos2(190.0, 50.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        };
        let _ = ctx.run(
            egui::RawInput {
                events: vec![release],
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(800.0, 600.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let clip = egui::Rect::from_min_size(
                        egui::pos2(0.0, 0.0),
                        egui::vec2(800.0, 600.0),
                    );
                    app.doc_sel_pointer(ui, clip);
                });
            },
        );
        let sel = app.doc_sel.expect("selection established on release");
        let range = sel.range();
        assert!(
            range.start >= 18 && range.end <= 33 && range.start < range.end,
            "selection inside Beta paragraph: {range:?}"
        );
        assert!(app.editing.is_none(), "edit committed by the drag");
        assert!(app.sel_drag.is_none());
    }

    #[test]
    fn heading_enter_commit_without_typing_stays_clean() {
        // v17 review I3: heading Enter appended a blank paragraph
        // to edit_buf; committing without typing dirtied the doc.
        let mut app = test_app("# Title\n\nBody.\n");
        app.start_editing(0);
        app.edit_cursor = Some(app.edit_buf.len()..app.edit_buf.len());
        app.heading_enter_new_paragraph();
        app.commit_edit();
        assert_eq!(app.text, "# Title\n\nBody.\n");
        assert!(!app.modified, "no change, not dirty");
        // Edited heading + trailing blank paragraph: only the
        // edit lands, no extra blank lines.
        let mut app = test_app("# Title\n\nBody.\n");
        app.start_editing(0);
        app.edit_buf = "# Renamed\n\n".to_string();
        app.commit_edit();
        assert_eq!(app.text, "# Renamed\n\nBody.\n");
        assert!(app.modified);
        // Paragraph with typed trailing blank lines: same rule.
        let mut app = test_app("Para.\n\nNext.\n");
        app.start_editing(0);
        app.edit_buf = "Para.\n\n\n".to_string();
        app.commit_edit();
        assert_eq!(app.text, "Para.\n\nNext.\n");
        assert!(!app.modified);
        // Verbatim block: trailing blank inside an unclosed fence
        // is content and survives the commit.
        let mut app = test_app("```\ncode\n");
        app.start_editing(0);
        app.edit_buf = "```\ncode\n\n".to_string();
        app.commit_edit();
        // The block range excludes the document's final newline,
        // so the preserved blank line shows as "code\n\n" + "\n".
        assert_eq!(app.text, "```\ncode\n\n\n");
    }

    #[test]
    fn rich_copy_plain_keeps_literal_markers_in_code_and_middle_blocks() {
        // v17 review I4: the plain alternative globally deleted
        // **/__/~~, corrupting code like `a ** b`.
        let src = "Intro **bold** text.\n\n```\na ** b __ c ~~ d\n```\n\nMiddle ** literal here.\n\nTail para.\n";
        let mut app = test_app(src);
        app.doc_sel = Some(crate::docsel::DocSelection {
            anchor: 0,
            focus: src.len(),
        });
        let (_html, plain) = app.selection_rich().unwrap();
        assert!(
            plain.contains("a ** b __ c ~~ d"),
            "code markers kept: {plain}"
        );
        assert!(
            plain.contains("Middle ** literal here."),
            "middle-block literal kept: {plain}"
        );
        assert!(plain.contains("Intro bold text."), "rendered: {plain}");
        // Code block as the whole selection (first == last) is
        // verbatim too.
        let code_start = src.find("```").unwrap();
        let code_end = src.find("```\n\nMiddle").unwrap() + 3;
        app.doc_sel = Some(crate::docsel::DocSelection {
            anchor: code_start,
            focus: code_end,
        });
        let (_html, plain) = app.selection_rich().unwrap();
        assert_eq!(plain, "a ** b __ c ~~ d");
    }

    #[test]
    fn rename_and_new_file_reject_path_traversal_and_clobber() {
        // v17 review I5: ../ and absolute names escaped the folder;
        // dangling symlinks were overwritten; case-only renames on
        // case-insensitive filesystems were refused as "exists".
        for bad in [
            "../evil.md",
            "..",
            ".",
            "a/b.md",
            "/abs/path.md",
            "a\\b.md",
            "",
            "   ",
        ] {
            assert_eq!(valid_file_name(bad), None, "rejected: {bad:?}");
        }
        assert_eq!(valid_file_name(" notes.md "), Some("notes.md"));
        assert_eq!(valid_file_name("..hidden.md"), Some("..hidden.md"));

        let path = temp_md("rename-clobber");
        let dir = path.parent().unwrap().to_path_buf();
        std::fs::write(&path, "mine\n").unwrap();
        // Free destination: no clobber.
        assert!(!rename_would_clobber(&path, &dir.join("other.md")));
        // Existing file: clobber.
        std::fs::write(dir.join("other.md"), "theirs\n").unwrap();
        assert!(rename_would_clobber(&path, &dir.join("other.md")));
        // Same path / same inode via hard link: not a clobber
        // (the case-only-rename situation).
        assert!(!rename_would_clobber(&path, &path));
        std::fs::hard_link(&path, dir.join("alias.md")).unwrap();
        assert!(same_file(&path, &dir.join("alias.md")));
        assert!(!rename_would_clobber(&path, &dir.join("alias.md")));
        // Dangling symlink at destination: clobber (exists()
        // returned false and the link was silently replaced).
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                dir.join("no-such-target.md"),
                dir.join("dangling.md"),
            )
            .unwrap();
            assert!(!dir.join("dangling.md").exists());
            assert!(rename_would_clobber(&path, &dir.join("dangling.md")));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn source_to_preview_auto_edit_only_from_keyboard() {
        // v17 review I8: menu/status-bar switch back to Preview
        // popped the last block's editor open; only Ctrl+/ should.
        let mut app = test_app("one\n\ntwo\n");
        app.set_view(ViewMode::Source);
        app.set_view(ViewMode::Preview);
        assert!(app.editing.is_none(), "menu click: no editor");
        // Status-bar toggle (mouse) likewise.
        app.toggle_source_mode();
        assert_eq!(app.view, ViewMode::Source);
        app.toggle_source_mode();
        assert_eq!(app.view, ViewMode::Preview);
        assert!(app.editing.is_none(), "status-bar click: no editor");
        // Keyboard toggle reopens the editor for typing.
        app.toggle_source_mode_keyboard();
        assert_eq!(app.view, ViewMode::Source);
        app.toggle_source_mode_keyboard();
        assert_eq!(app.view, ViewMode::Preview);
        assert!(app.editing.is_some(), "Ctrl+/: editor reopened");
    }

    #[test]
    fn format_cross_block_selection_formats_per_block() {
        // v19: Ctrl+B over two paragraphs bolds each block
        // (Typora), instead of the old refusal / broken
        // `**Alpha\n\nBeta**` wrap.
        let src = "Alpha one.\n\nBeta two.\n";
        let mut app = test_app(src);
        app.doc_sel = Some(crate::docsel::DocSelection {
            anchor: 0,
            focus: src.len() - 1,
        });
        app.apply_format(FormatKind::Bold);
        assert_eq!(app.text, "**Alpha one.**\n\n**Beta two.**\n");
        assert!(app.modified);
        // Toggling again (selection kept over the new range)
        // unwraps both blocks.
        app.apply_format(FormatKind::Bold);
        assert_eq!(app.text, src, "per-block toggle off");
        // Single-block selection still wraps.
        app.doc_sel = Some(crate::docsel::DocSelection {
            anchor: 0,
            focus: 5,
        });
        app.apply_format(FormatKind::Bold);
        assert_eq!(app.text, "**Alpha** one.\n\nBeta two.\n");
    }

    #[test]
    fn preview_keyboard_entry_plants_caret_and_enter_edits() {
        // v19: no mouse needed — ArrowDown plants a caret in
        // Preview, Enter opens the block editor.
        let mut app = test_app("Alpha one.\n\nBeta two.\n");
        assert!(app.doc_sel.is_none() && app.editing.is_none());
        let ctx = egui::Context::default();
        let key = |k: egui::Key| egui::RawInput {
            events: vec![egui::Event::Key {
                key: k,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let _ = ctx.run(key(egui::Key::ArrowRight), |ctx| app.handle_shortcuts(ctx));
        let sel = app.doc_sel.expect("caret planted by arrow key");
        assert_eq!(sel.anchor, sel.focus, "collapsed caret");
        assert!(sel.focus > 0, "same event moved the caret: {sel:?}");
        // Escape clears the caret; Enter then edits the focus block.
        let _ = ctx.run(key(egui::Key::Escape), |ctx| app.handle_shortcuts(ctx));
        assert!(app.doc_sel.is_none());
        let _ = ctx.run(key(egui::Key::Enter), |ctx| app.handle_shortcuts(ctx));
        assert_eq!(app.editing, Some(0), "Enter opens block editor");
    }

    #[test]
    fn menu_keyboard_alt_mnemonic_and_arrows() {
        // v19: Alt+F opens File, ArrowRight switches to Edit.
        let mut app = test_app("Alpha.\n");
        let ctx = egui::Context::default();
        let render_bar = |app: &mut OpenMdApp, ctx: &egui::Context| {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::TopBottomPanel::top("menu-test").show(ctx, |ui| {
                    crate::menus::show_menu_bar(app, ctx, ui);
                });
            });
        };
        render_bar(&mut app, &ctx);
        assert_eq!(app.menu_button_ids.len(), 7);
        let key = |k: egui::Key, modifiers: egui::Modifiers| egui::RawInput {
            events: vec![egui::Event::Key {
                key: k,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }],
            ..Default::default()
        };
        let open_item = |app: &OpenMdApp, ctx: &egui::Context| {
            app.menu_button_ids
                .iter()
                .position(|id| egui::Popup::is_id_open(ctx, id.with("popup")))
        };
        let _ = ctx.run(key(egui::Key::F, egui::Modifiers::ALT), |ctx| {
            app.handle_shortcuts(ctx)
        });
        assert_eq!(open_item(&app, &ctx), Some(0), "Alt+F opens File");
        render_bar(&mut app, &ctx);
        let _ = ctx.run(key(egui::Key::ArrowRight, egui::Modifiers::NONE), |ctx| {
            app.handle_shortcuts(ctx)
        });
        assert_eq!(
            open_item(&app, &ctx),
            Some(1),
            "ArrowRight switches to Edit"
        );
    }

    #[test]
    fn menu_keys_and_shortcuts_gated_by_text_and_settings() {
        // B-5: Alt+F while editing / in a modal / bound to a
        // custom command, and Shift+F10, must not open menus.
        // B-6: shortcuts behind Settings must not edit, Esc
        // still closes Settings.
        let key = |k: egui::Key, modifiers: egui::Modifiers| egui::RawInput {
            events: vec![egui::Event::Key {
                key: k,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }],
            modifiers,
            ..Default::default()
        };
        let setup = |app: &mut OpenMdApp, ctx: &egui::Context| {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::TopBottomPanel::top("menu-test").show(ctx, |ui| {
                    crate::menus::show_menu_bar(app, ctx, ui);
                });
            });
        };
        let open_item = |app: &OpenMdApp, ctx: &egui::Context| {
            app.menu_button_ids
                .iter()
                .position(|id| egui::Popup::is_id_open(ctx, id.with("popup")))
        };
        // Editing: Option+F is character input, not a mnemonic.
        let mut app = test_app("Alpha.\n");
        let ctx = egui::Context::default();
        setup(&mut app, &ctx);
        app.start_editing(0);
        let _ = ctx.run(key(egui::Key::F, egui::Modifiers::ALT), |ctx| {
            app.handle_shortcuts(ctx)
        });
        assert_eq!(open_item(&app, &ctx), None, "Alt+F while editing");
        // Modal (Quick Open): Alt+F stays with the dialog.
        let mut app = test_app("Alpha.\n");
        let ctx = egui::Context::default();
        setup(&mut app, &ctx);
        app.qo_open = true;
        let _ = ctx.run(key(egui::Key::F, egui::Modifiers::ALT), |ctx| {
            app.handle_shortcuts(ctx)
        });
        assert_eq!(open_item(&app, &ctx), None, "Alt+F in Quick Open");
        // Shift+F10 is not F10.
        let mut app = test_app("Alpha.\n");
        let ctx = egui::Context::default();
        setup(&mut app, &ctx);
        let _ = ctx.run(key(egui::Key::F10, egui::Modifiers::SHIFT), |ctx| {
            app.handle_shortcuts(ctx)
        });
        assert_eq!(open_item(&app, &ctx), None, "Shift+F10");
        // A custom Alt+F binding wins over the mnemonic.
        let mut app = test_app("Alpha.\n");
        let ctx = egui::Context::default();
        setup(&mut app, &ctx);
        app.bindings.insert(
            "save".to_string(),
            egui::KeyboardShortcut::new(egui::Modifiers::ALT, egui::Key::F),
        );
        let _ = ctx.run(key(egui::Key::F, egui::Modifiers::ALT), |ctx| {
            app.handle_shortcuts(ctx)
        });
        assert_eq!(open_item(&app, &ctx), None, "custom Alt+F binding");
        // Settings open: Ctrl+B does not edit behind it; Esc closes.
        let mut app = test_app("Alpha.\n");
        app.focus_block = Some(0);
        app.settings_open = true;
        let ctx = egui::Context::default();
        let _ = ctx.run(key(egui::Key::B, egui::Modifiers::COMMAND), |ctx| {
            app.handle_shortcuts(ctx)
        });
        assert_eq!(app.text, "Alpha.\n", "Ctrl+B behind Settings");
        let _ = ctx.run(key(egui::Key::Escape, egui::Modifiers::NONE), |ctx| {
            app.handle_shortcuts(ctx)
        });
        assert!(!app.settings_open, "Esc closes Settings");
    }

    #[test]
    fn drag_selection_stays_within_footnote_zone() {
        // B-8: body <-> footnote-area drags do not extend.
        let notes = vec![100..120, 200..220];
        // Body anchor, focus inside a footnote definition.
        assert!(OpenMdApp::drag_crosses_footnote_zone(&notes, &(10..10), &(105..105)));
        // Body anchor, body focus: fine, even past a definition
        // in source order.
        assert!(!OpenMdApp::drag_crosses_footnote_zone(&notes, &(10..10), &(150..150)));
        // Footnote anchor, focus in body or another definition.
        assert!(OpenMdApp::drag_crosses_footnote_zone(&notes, &(105..105), &(50..50)));
        assert!(OpenMdApp::drag_crosses_footnote_zone(&notes, &(105..105), &(205..205)));
        // Within one definition, including its boundaries.
        assert!(!OpenMdApp::drag_crosses_footnote_zone(&notes, &(105..105), &(100..120)));
        // Word-granularity focus range overlapping a definition.
        assert!(OpenMdApp::drag_crosses_footnote_zone(&notes, &(10..10), &(98..104)));
    }

    #[test]
    fn context_menu_retarget_commits_other_block_first() {
        // B-3: editing block A, right-clicking block B and
        // choosing Heading/Bold from the submenu used to rewrite
        // A. The right-click retarget commits A and focuses B.
        let mut app = test_app("Alpha.\n\nBeta.\n");
        app.start_editing(0);
        app.edit_buf = "Alpha edited.".to_string();
        let resolved = app.retarget_block(1);
        assert_eq!(resolved, Some(1));
        assert!(app.editing.is_none(), "edit committed");
        assert_eq!(app.focus_block, Some(1));
        assert!(app.text.contains("Alpha edited."), "{}", app.text);
        // Submenu actions now land on B, not A.
        app.apply_format(FormatKind::Bold);
        assert!(app.text.contains("**Beta.**"), "{}", app.text);
        assert!(!app.text.contains("**Alpha"), "{}", app.text);
        app.set_heading(2);
        assert!(app.text.contains("## **Beta.**"), "{}", app.text);
    }

    #[test]
    fn binary_file_refused_and_rename_followed_and_status_ttl() {
        // Binary: refused, current document kept.
        let dir = std::env::temp_dir().join(format!("openmd-v19-bin-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let bin = dir.join("pic.png");
        std::fs::write(&bin, [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13]).unwrap();
        let mut app = test_app("keep me\n");
        app.load_file_inner(bin.clone());
        assert_eq!(app.text, "keep me\n", "binary not opened");
        assert!(app.status_msg.contains("binary"), "{}", app.status_msg);
        // B-4: the large-file inline fallback refuses binary
        // too, and an external replacement by a binary file is
        // not reloaded over the current document.
        let mut app = test_app("keep me\n");
        app.load_large_inline(bin.clone());
        assert_eq!(app.text, "keep me\n", "inline fallback refuses binary");
        let note = dir.join("note2.md");
        std::fs::write(&note, "hello\n").unwrap();
        let mut app = test_app("");
        app.load_file_inner(note.clone());
        std::fs::write(&note, [0x89, b'P', b'N', b'G', 0, 0, 0, 0, 1, 2]).unwrap();
        assert!(!app.reload_from_disk(), "binary reload refused");
        assert_eq!(app.text, "hello\n", "document kept");
        assert!(app.external_dismissed.is_some(), "warned once, then quiet");
        assert!(crate::util::looks_binary(b"a\0b"));
        assert!(!crate::util::looks_binary("标题\n正文\n".as_bytes()));
        assert!(!crate::util::looks_binary(&[0xFF, 0xFE, b'a', 0, b'\n', 0]));
        // External rename within the folder is followed.
        #[cfg(unix)]
        {
            let orig = dir.join("note.md");
            std::fs::write(&orig, "hello\n").unwrap();
            let mut app = test_app("");
            app.load_file_inner(orig.clone());
            assert_eq!(app.path.as_deref(), Some(orig.as_path()));
            let renamed = dir.join("renamed.md");
            std::fs::rename(&orig, &renamed).unwrap();
            app.check_external_change(true);
            assert_eq!(app.path.as_deref(), Some(renamed.as_path()), "rename followed");
        }
        let _ = std::fs::remove_dir_all(&dir);
        // Transient status TTLs.
        assert_eq!(status_ttl("Opened /tmp/a.md"), Duration::from_secs(6));
        assert_eq!(status_ttl("Save failed: x"), Duration::from_secs(30));
        assert_eq!(status_ttl("保存失败：x"), Duration::from_secs(30));
        // Image URL literal private address refused even with a
        // known image extension.
        assert!(verify_image_url("http://169.254.169.254/latest.png").is_err());
        assert!(verify_image_url("http://localhost:8080/a.png").is_err());
        assert_eq!(verify_image_url("https://example.com/a.png"), Ok(true));
    }

    #[test]
    fn context_menu_outside_selection_clears_it_inside_keeps_it() {
        let src = "Alpha one.\n\nBeta two.\n";
        let mut app = test_app(src);
        let sel = crate::docsel::DocSelection {
            anchor: 0,
            focus: 5,
        };
        app.doc_sel = Some(sel);
        app.clear_doc_sel_for_context_menu(Some(3));
        assert_eq!(app.doc_sel, Some(sel), "inside: selection menu");
        app.clear_doc_sel_for_context_menu(Some(15));
        assert!(app.doc_sel.is_none(), "outside: block menu reachable");
        app.doc_sel = Some(sel);
        app.clear_doc_sel_for_context_menu(None);
        assert!(app.doc_sel.is_none(), "unresolved click: block menu");
    }

    #[test]
    fn atomic_write_replaces_without_temp_residue() {
        let path = temp_md("atomic");
        std::fs::write(&path, "old content that is longer\n").unwrap();
        write_atomic(&path, b"new\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("openmd-tmp"))
            .collect();
        assert!(leftovers.is_empty(), "no temp files left: {leftovers:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn closed_files_stack_and_reopen_missing() {
        let mut app = test_app("doc\n");
        app.path = Some(PathBuf::from("/tmp/openmd-closed-a.md"));
        app.push_closed_current(Some(std::path::Path::new("/tmp/openmd-closed-b.md")));
        // Reopening the same file does not push it.
        app.push_closed_current(Some(std::path::Path::new("/tmp/openmd-closed-a.md")));
        assert_eq!(app.closed_files.len(), 1);
        // All closed files vanished: reopen reports, does not panic,
        // and drains the stack.
        app.reopen_closed_file();
        assert!(app.closed_files.is_empty());
        assert_eq!(app.status_msg, app.t("msg.no_closed_file"));
    }

    #[test]
    fn link_classification_and_anchor_jump() {
        assert_eq!(
            classify_link("#my-heading"),
            LinkAction::Anchor("my-heading".to_string())
        );
        assert_eq!(
            classify_link("https://example.com/x"),
            LinkAction::External("https://example.com/x".to_string())
        );
        assert_eq!(
            classify_link("mailto:a@b.io"),
            LinkAction::External("mailto:a@b.io".to_string())
        );
        assert_eq!(
            classify_link("notes/other.md"),
            LinkAction::Relative("notes/other.md".to_string())
        );
        assert!(matches!(
            classify_link("javascript:alert(1)"),
            LinkAction::Blocked(_)
        ));
        assert!(matches!(classify_link("data:text/html,x"), LinkAction::Blocked(_)));
        assert_eq!(openmd_markdown::heading_slug("Hello, World! 你好"), "hello-world-你好");

        let mut app = test_app("# Intro\n\ntext\n\n## My Heading!\n\nmore\n\n## My Heading!\n");
        assert!(app.jump_to_anchor("my-heading"));
        assert_eq!(app.scroll_to, Some(2));
        // Duplicate heading gets the GitHub -1 suffix.
        assert!(app.jump_to_anchor("my-heading-1"));
        assert_eq!(app.scroll_to, Some(4));
        assert!(!app.jump_to_anchor("no-such-heading"));
    }

    #[test]
    fn draft_written_within_seconds_of_edit() {
        // The autosave check writes the draft once 2 s have passed
        // since the last check (and the update heartbeat wakes the
        // frame at least every 2 s while dirty), so an idle edit is
        // on disk within ~4 s instead of the old ~20 s.
        let path = temp_md("draft-timing");
        std::fs::write(&path, "base\n").unwrap();
        let mut app = test_app("base\n");
        app.path = Some(path.clone());
        app.commit_whole("edited\n");
        app.last_draft_check = Instant::now() - Duration::from_secs(3);
        let ctx = Context::default();
        app.check_autosave(&ctx);
        let draft = app.own_draft_path_for(&path);
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "edited\n");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    // ---- v12 review-3 regressions (E images) ----
    #[test]
    fn insert_image_while_editing_preserves_typing_and_cursor() {
        let doc = temp_md("insert-editing");
        let dir = doc.parent().unwrap().to_path_buf();
        let pic = dir.join("pic.png");
        std::fs::write(&pic, b"pngbytes").unwrap();
        let mut app = test_app("first block\n\nsecond block\n");
        app.path = Some(doc.clone());
        app.config.image_use_relative_path = true;
        app.config.image_copy_to_folder = Some("assets".to_string());
        app.start_editing(0);
        app.edit_buf = "first block TYPED".to_string();
        app.edit_cursor = Some(app.edit_buf.len()..app.edit_buf.len());
        app.insert_image_file(pic);
        let all = format!("{}|{:?}", app.text, app.edit_buf);
        assert!(all.contains("TYPED"), "uncommitted typing lost: {all}");
        assert!(app.editing.is_some(), "editor kicked out: {}", app.text);
        // Image lands at the cursor in the edited block, not the end.
        assert!(
            app.edit_buf.contains("TYPED![pic](assets/pic.png)"),
            "image not at cursor: {:?}",
            app.edit_buf
        );
        assert!(app.text.contains("typora-copy-images-to: assets"), "{}", app.text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn staged_pasted_app(name: &str, text: &str) -> (OpenMdApp, PathBuf, PathBuf, String) {
        let doc = temp_md(name);
        let staging = OpenMdApp::pasted_staging_dir();
        std::fs::create_dir_all(&staging).unwrap();
        let staged = staging.join(format!("pasted-{name}-{}.png", std::process::id()));
        image::RgbaImage::from_fn(2, 2, |_, _| image::Rgba([255, 0, 0, 255]))
            .save(&staged)
            .unwrap();
        let staged_ref = staged.to_string_lossy().to_string();
        let mut app = test_app(&text.replace("{STAGED}", &staged_ref));
        app.config.image_use_relative_path = true;
        app.config.image_copy_to_folder = Some("assets".to_string());
        app.pending_pasted_images
            .push((staged.clone(), staged_ref.clone()));
        app.path = Some(doc.clone());
        (app, doc, staged, staged_ref)
    }

    #[test]
    fn migrate_then_undo_keeps_image_resolvable() {
        let (mut app, doc, staged, staged_ref) =
            staged_pasted_app("migrate-undo", "hello\n\n![p]({STAGED})\n");
        assert!(app.save());
        assert!(app.text.contains("assets/"), "not migrated: {}", app.text);
        app.undo();
        assert!(
            !app.text.contains(&staged_ref) || staged.exists(),
            "undo restored staging ref but file deleted: {} exists={}",
            app.text,
            staged.exists()
        );
        // Saving again after the undo re-migrates cleanly.
        assert!(app.save());
        assert!(app.text.contains("assets/"), "re-migrate failed: {}", app.text);
        let _ = std::fs::remove_file(&staged);
        let _ = std::fs::remove_dir_all(doc.parent().unwrap());
    }

    #[test]
    fn migrate_does_not_rewrite_code_mentions() {
        let (mut app, doc, staged, staged_ref) = staged_pasted_app(
            "migrate-code",
            "![p]({STAGED})\n\n```\nlog line mentions {STAGED} end\n```\n\ninline `{STAGED}` mention\n",
        );
        assert!(app.save());
        assert!(
            app.text.contains(&format!("log line mentions {staged_ref} end")),
            "code block mention rewritten: {}",
            app.text
        );
        assert!(
            app.text.contains(&format!("inline `{staged_ref}` mention")),
            "inline code mention rewritten: {}",
            app.text
        );
        assert!(app.text.contains("![p](assets/"), "real ref not migrated: {}", app.text);
        let _ = std::fs::remove_file(&staged);
        let _ = std::fs::remove_dir_all(doc.parent().unwrap());
    }

    #[test]
    fn save_with_migration_keeps_editor_open() {
        let (mut app, doc, staged, _) =
            staged_pasted_app("migrate-editor", "hello\n\n![p]({STAGED})\n");
        app.start_editing(0);
        assert!(app.save());
        assert_eq!(app.editing, Some(0), "save+migrate kicked editor out");
        let _ = std::fs::remove_file(&staged);
        let _ = std::fs::remove_dir_all(doc.parent().unwrap());
    }

    #[test]
    fn export_target_source_and_busy_guards() {
        let doc = temp_md("export-guard");
        std::fs::write(&doc, "hello\n").unwrap();
        let mut app = test_app("hello\n");
        app.path = Some(doc.clone());
        // Same file via a different spelling is refused.
        let alias = doc.parent().unwrap().join("./doc.md");
        assert!(app.check_export_target(&alias, true).is_none());
        // A claimed target refuses a second claim until released.
        let out = doc.parent().unwrap().join("out.pdf");
        let guard = app.check_export_target(&out, true).expect("first claim");
        assert!(app.check_export_target(&out, true).is_none(), "busy target claimed twice");
        drop(guard);
        assert!(app.check_export_target(&out, true).is_some());
        let _ = std::fs::remove_dir_all(doc.parent().unwrap());
    }

    #[test]
    fn link_risk_blocks_executables_confirms_outside_and_html() {
        let base = std::env::temp_dir().join(format!(
            "openmd-link-risk-{}-{}",
            std::process::id(),
            crate::util::random_suffix()
        ));
        let docs = base.join("docs");
        std::fs::create_dir_all(docs.join("sub")).unwrap();
        for name in ["note.md", "pic.png", "page.html", "evil.sh", "setup.exe", "x.svg"] {
            std::fs::write(docs.join(name), "x").unwrap();
        }
        std::fs::write(base.join("outside.md"), "x").unwrap();
        let risk = |raw: &str, target: PathBuf| link_open_risk(raw, &target, Some(&docs));
        // Normal relative Markdown / images inside the tree: safe.
        assert_eq!(risk("note.md", docs.join("note.md")), LinkRisk::Safe);
        assert_eq!(risk("pic.png", docs.join("pic.png")), LinkRisk::Safe);
        assert_eq!(risk("sub/../note.md", docs.join("sub/../note.md")), LinkRisk::Safe);
        // Executables blocked, however spelled.
        assert_eq!(risk("evil.sh", docs.join("evil.sh")), LinkRisk::Blocked);
        assert_eq!(risk("setup.exe", docs.join("setup.exe")), LinkRisk::Blocked);
        assert_eq!(risk("../../evil.sh", docs.join("../../evil.sh")), LinkRisk::Blocked);
        // HTML/SVG confirm; outside-tree and absolute confirm.
        assert_eq!(risk("page.html", docs.join("page.html")), LinkRisk::Confirm);
        assert_eq!(risk("x.svg", docs.join("x.svg")), LinkRisk::Confirm);
        assert_eq!(
            risk("../outside.md", docs.join("../outside.md")),
            LinkRisk::Confirm
        );
        let abs = base.join("outside.md");
        assert_eq!(
            risk(&abs.display().to_string(), abs.clone()),
            LinkRisk::Confirm
        );
        assert_eq!(
            risk("//server/share/note.md", docs.join("note.md")),
            LinkRisk::Confirm
        );
        assert_eq!(
            risk("C:/Users/u/note.md", docs.join("note.md")),
            LinkRisk::Confirm
        );
        // Symlink inside the tree pointing outside: confirm.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(base.join("outside.md"), docs.join("link.md"))
                .unwrap();
            assert_eq!(risk("link.md", docs.join("link.md")), LinkRisk::Confirm);
            // Extensionless executable-bit file: blocked.
            let prog = docs.join("prog");
            std::fs::write(&prog, "#!/bin/sh\n").unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755))
                .unwrap();
            assert_eq!(risk("prog", prog), LinkRisk::Blocked);
        }
        // Classify: C0-prefixed scheme blocked; drive path relative.
        assert!(matches!(
            classify_link("\u{1}javascript:alert(1)"),
            LinkAction::Blocked(_)
        ));
        assert!(matches!(
            classify_link("C:/Users/u/evil.exe"),
            LinkAction::Relative(_)
        ));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cut_without_selection_is_noop_on_every_surface() {
        // Preview: focused block is not a selection.
        let mut app = test_app("# Title\n\nfirst para\n\nsecond para\n");
        app.focus_block = Some(1);
        assert_eq!(app.edit_copy_text().as_deref(), Some("first para"));
        assert_eq!(app.edit_cut_text(), None);
        assert!(app.text.contains("first para"), "cut deleted a block");
        // Editing a block with only a cursor: no-op.
        app.start_editing(1);
        app.edit_cursor = Some(2..2);
        let buf = app.edit_buf.clone();
        assert_eq!(app.edit_cut_text(), None);
        assert_eq!(app.edit_buf, buf);
        // Source with only a cursor: no-op (covered in
        // edit_commands_source_surface too).
        let mut app = test_app("alpha\nbeta\n");
        app.view = ViewMode::Source;
        app.edit_surface = EditSurface::Source;
        app.source_buf = app.text.clone();
        app.source_sel = Some(3..3);
        assert_eq!(app.edit_cut_text(), None);
        assert_eq!(app.source_buf, "alpha\nbeta\n");
    }

    #[test]
    fn draft_ids_unique_and_undo_to_clean_deletes_draft() {
        let ids: std::collections::HashSet<u64> =
            (0..1000).map(|_| OpenMdApp::fresh_draft_id(0)).collect();
        assert_eq!(ids.len(), 1000, "draft ids must not collide");

        let path = temp_md("draft-undo");
        std::fs::write(&path, "saved\n").unwrap();
        let mut app = test_app("saved\n");
        app.path = Some(path.clone());
        app.commit_whole("dirty\n");
        app.write_draft();
        let own = app.own_draft_path_for(&path);
        assert!(own.is_file(), "dirty draft written: {}", own.display());
        assert_eq!(std::fs::read_to_string(&own).unwrap(), "dirty\n");
        // Undo back to the saved text: draft deleted, not left to
        // prompt on next open.
        app.undo();
        assert_eq!(app.text, "saved\n");
        assert!(!own.exists(), "stale draft survived undo-to-clean");
        // Redo to dirty recreates it.
        app.redo();
        assert_eq!(app.text, "dirty\n");
        assert!(own.is_file(), "redo did not refresh draft");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn draft_multi_window_same_file_isolated() {
        let path = temp_md("draft-multi");
        std::fs::write(&path, "base\n").unwrap();
        let mut a = test_app("base\n");
        a.path = Some(path.clone());
        let mut b = test_app("base\n");
        b.path = Some(path.clone());
        assert_ne!(a.own_draft_path_for(&path), b.own_draft_path_for(&path));
        a.commit_whole("from a\n");
        a.write_draft();
        b.commit_whole("from b\n");
        b.write_draft();
        // Neither overwrote the other.
        assert_eq!(
            std::fs::read_to_string(a.own_draft_path_for(&path)).unwrap(),
            "from a\n"
        );
        assert_eq!(
            std::fs::read_to_string(b.own_draft_path_for(&path)).unwrap(),
            "from b\n"
        );
        // A live sibling's draft is not offered as recovery here.
        assert!(OpenMdApp::find_draft_for(&path).is_none());
        // Saving in one window deletes only its own draft.
        assert!(a.save());
        assert!(!a.own_draft_path_for(&path).exists());
        assert!(b.own_draft_path_for(&path).is_file());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
    #[test]
    fn heading_keys_work_without_editing() {
        // Ctrl+number on a focused (non-editing) block retitles it.
        let mut app = test_app("hello\n");
        app.focus_block = Some(0);
        app.set_heading(2);
        assert_eq!(app.text, "## hello\n");
        // Ctrl+= promotes, Ctrl+- demotes.
        app.focus_block = Some(0);
        app.adjust_heading(-1);
        assert_eq!(app.text, "# hello\n");
        app.focus_block = Some(0);
        app.adjust_heading(1);
        assert_eq!(app.text, "## hello\n");
    }

    #[test]
    fn list_indent_and_select_line_word() {
        let mut app = test_app("- a\n- b\n");
        app.focus_block = Some(0);
        app.indent_list(false);
        assert_eq!(app.text, "  - a\n  - b\n");
        app.focus_block = Some(0);
        app.indent_list(true);
        assert_eq!(app.text, "- a\n- b\n");
        // Select word/line in the block editor.
        let mut app = test_app("hello world\n");
        app.editing = Some(0);
        app.edit_buf = "hello world".to_string();
        app.edit_cursor = Some(8..8);
        app.select_line_or_word(true);
        assert_eq!(app.edit_cursor, Some(6..11));
        app.select_line_or_word(false);
        assert_eq!(app.edit_cursor, Some(0..11));
    }

    #[test]
    fn stats_ignore_markup_tokens() {
        let mut app = test_app("# Title\n\nSee [docs](https://example.com/a/b) now.\n");
        let s = app.stats();
        // Title, See, docs, now, plus the destination the way
        // Typora counts it: https + example.com/a/b.
        assert_eq!(s.words, 6, "{s:?}");
    }

    #[test]
    fn stats_match_typora_sampling() {
        // Word counts read off the Typora reference build's
        // status bar for these exact documents (v18 sampling).
        let cases: &[(&str, usize)] = &[
            ("Hello world\n", 2),
            ("Hello, world! Hello-world don't 3.14 100%\n", 6),
            ("你好，世界。测试！\n", 8),
            ("你好 world 世界 test\n", 6),
            // Code content counts, and so does the fence language.
            (
                "before\n\n```rust\nlet hello_world = compute_value(x);\n```\n\nafter\n",
                9,
            ),
            (
                "before\n\n```\nlet hello_world = compute_value(x);\n```\n\nafter\n",
                8,
            ),
            ("before\n\n```\na = b + c;\n```\n\nafter\n", 5),
            ("before\n\n```rust\nalpha beta\n```\n\nafter\n", 5),
            // Display + inline math content counts.
            (
                "before\n\n$$\nE = mc^2 + alpha\n$$\n\nafter $x + y$ end\n",
                9,
            ),
            ("run `cargo test now` please\n", 5),
            ("123 45.6 7,890\n", 4),
            // Link destination and image alt + destination count.
            ("A [link text](https://example.com/some/path) here.\n", 6),
            (
                "# Heading words\n\nA [link text](https://example.com/some/path) and ![alt text](img.png) here.\n",
                12,
            ),
            ("A ![alt text](img.png) here.\n", 5),
            // YAML front matter and table cells count.
            (
                "---\ntitle: My Doc\nauthor: someone\n---\n\nbody text\n",
                7,
            ),
            (
                "| Name | Value |\n| --- | --- |\n| alpha | beta |\n\nbody text\n",
                6,
            ),
            // Quote/list markers do not count.
            (
                "> quoted words here\n\n- list item one\n- item two\n\n1. ordered item\n",
                10,
            ),
            // Diagram fence: info string + source count like code.
            (
                "before\n\n```mermaid\nflowchart LR\n    A[Write] --> B[Save]\n```\n\nafter\n",
                9,
            ),
        ];
        for (doc, words) in cases {
            assert_eq!(compute_doc_stats(doc).words, *words, "{doc:?}");
        }
    }

    #[test]
    fn esc_completion_emoji_and_math() {
        let mut app = test_app("hello\n");
        app.start_editing(0);
        app.edit_buf = "hi :smi".to_string();
        app.edit_cursor = Some(7..7);
        assert!(app.try_open_completion());
        let comp = app.completion.clone().unwrap();
        assert!(comp.items.iter().any(|(l, _)| l.contains("smile")), "{comp:?}");
        let i = comp
            .items
            .iter()
            .position(|(l, _)| l.contains(":smile:"))
            .unwrap();
        app.apply_completion(i);
        assert_eq!(app.edit_buf, "hi \u{1f60a}");
        // Math command completion.
        app.edit_buf = "$\\alp".to_string();
        app.edit_cursor = Some(5..5);
        assert!(app.try_open_completion());
        app.apply_completion(0);
        assert_eq!(app.edit_buf, "$\\alpha");
        // Nothing to complete: Escape keeps its cancel meaning.
        app.edit_buf = "plain text".to_string();
        app.edit_cursor = Some(10..10);
        assert!(!app.try_open_completion());
    }

    #[test]
    fn esc_completion_trigger_surface_and_validation() {
        // B1: 12:30 does not offer clock emoji; a colon glued
        // to a word does not trigger; code blocks do not.
        let mut app = test_app("hello\n");
        app.start_editing(0);
        for buf in ["at 12:30", "a:smi", "x :smi y"] {
            app.edit_buf = buf.to_string();
            app.edit_cursor = Some(buf.len()..buf.len());
            if buf.ends_with('y') {
                app.edit_cursor = Some(6..6); // after :smi, before space
            }
            let opened = app.try_open_completion();
            if buf == "x :smi y" {
                assert!(opened, "boundary colon opens");
            } else {
                assert!(!opened, "{buf} must not open completion");
            }
            app.completion = None;
        }
        // Stale popup: cursor moved after opening -> apply is
        // a no-op, text untouched.
        app.edit_buf = "hi :smi".to_string();
        app.edit_cursor = Some(7..7);
        assert!(app.try_open_completion());
        app.edit_cursor = Some(2..2);
        app.apply_completion(0);
        assert_eq!(app.edit_buf, "hi :smi");
        // Code block: no completion.
        let mut app = test_app("```\n:smi\n```\n");
        app.start_editing(0);
        app.edit_buf = ":smi".to_string();
        app.edit_cursor = Some(4..4);
        assert!(!app.try_open_completion());
    }

    #[test]
    fn context_menu_cut_copy_paste_semantics() {
        // D1: Cut only with a real selection.
        let mut app = test_app("alpha\n\nbravo\n\ncharlie\n");
        assert!(!app.context_can_cut());
        app.preview_select_all = true;
        assert!(app.context_can_cut());
        app.preview_select_all = false;
        app.start_editing(0);
        app.edit_cursor = Some(0..5);
        assert!(app.context_can_cut(), "editing selection cuts");
        app.edit_cursor = Some(5..5);
        assert!(!app.context_can_cut());
        // Paste landing: editing A, right-click paste on B
        // flushes A and lands after B, not inside A and not
        // replacing the document under Select All.
        app.edit_buf = "ALPHA".to_string();
        app.preview_select_all = true;
        app.context_paste_prepare(1);
        assert!(app.editing.is_none(), "edit flushed");
        assert!(!app.preview_select_all);
        app.edit_paste_text("pasted");
        assert_eq!(app.text, "ALPHA\n\nbravo\n\npasted\n\ncharlie\n");
        // Select All from the menu flushes an in-progress edit.
        app.start_editing(0);
        app.edit_buf = "ALPHA2".to_string();
        app.context_select_all();
        assert!(app.preview_select_all);
        assert!(app.text.starts_with("ALPHA2"));
    }

    #[test]
    fn stats_detail_shares_status_bar_basis() {
        // B4: detail counts the uncommitted edit buffer, like
        // the status bar, and repeated calls hit the cache.
        let mut app = test_app("# Head\n\none two\n");
        let (stats, chars, paras, heads) = app.word_count_detail();
        assert_eq!(stats.words, app.stats().words);
        assert_eq!(heads, 1);
        assert_eq!(paras, 1);
        assert!(chars > 0);
        app.start_editing(1);
        app.edit_buf = "one two three four".to_string();
        let (stats2, _, _, _) = app.word_count_detail();
        assert_eq!(stats2.words, stats.words + 2, "edit buffer counted");
        assert_eq!(stats2.words, app.stats().words);
        let cached = app.word_count_cache;
        let _ = app.word_count_detail();
        assert_eq!(app.word_count_cache, cached, "cache stable");
    }

    #[test]
    fn save_as_encoding_prompt_modal_and_resume() {
        // B5: the encoding prompt holds the document, and a
        // completed save resumes the held action / exit.
        let mut app = test_app("hello\n");
        app.save_as_encoding_prompt = Some(PathBuf::from("/tmp/x.md"));
        assert!(app.confirm_modal_open());
        app.save_as_encoding_prompt = None;
        assert!(!app.confirm_modal_open());
        app.exit_confirm_open = true;
        assert!(app.resume_after_save());
        assert!(app.exit_confirmed && app.close_requested);
        assert!(!app.exit_confirm_open);
    }

    #[test]
    fn table_pad_flushes_before_computing() {
        // B8: an uncommitted edit above the table is flushed
        // first; the pad is computed from the flushed source
        // and does not overwrite the edit.
        let mut app = test_app("intro\n\n| a | b |\n| --- | --- |\n| 1 |\n");
        let table_idx = app
            .parsed
            .blocks
            .iter()
            .position(|b| matches!(b.kind, openmd_markdown::BlockKind::Table))
            .expect("table block");
        app.start_editing(0);
        app.edit_buf = "INTRO EDITED LONGER".to_string();
        app.table_pad_and_edit(table_idx, 1, 1, 2);
        assert!(app.text.contains("INTRO EDITED LONGER"), "{}", app.text);
        assert!(app.text.contains("| 1 |  |"), "padded: {}", app.text);
    }

    #[test]
    fn clipboard_image_url_verification() {
        assert_eq!(verify_image_url("https://example.com/a.png"), Ok(true));
        assert_eq!(verify_image_url("https://example.com/a.JPG?w=100"), Ok(true));
        // B2: private / loopback / metadata targets are refused
        // before any request is sent.
        for url in [
            "http://127.0.0.1:1/nope",
            "http://169.254.169.254/latest/meta-data",
            "http://10.0.0.5/img",
            "http://[::1]/img",
            "http://localhost/img",
        ] {
            assert!(verify_image_url(url).is_err(), "{url}");
        }
        // Local test server: 405 and octet-stream are accepted,
        // text/html is not, and a redirect into a private
        // address is blocked at the redirect hop.
        use std::io::{Read, Write};
        let serve = |response: &'static str| -> String {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 2048];
                    let _ = stream.read(&mut buf);
                    let _ = stream.write_all(response.as_bytes());
                }
            });
            format!("http://{addr}/img")
        };
        let url = serve("HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n");
        assert_eq!(verify_image_url_inner(&url, true), Ok(true), "405 accepted");
        let url = serve(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 0\r\n\r\n",
        );
        assert_eq!(verify_image_url_inner(&url, true), Ok(true), "octet-stream");
        let url = serve(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 0\r\n\r\n",
        );
        assert_eq!(verify_image_url_inner(&url, true), Ok(false), "html rejected");
        let url = serve(
            "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest\r\nContent-Length: 0\r\n\r\n",
        );
        assert!(
            verify_image_url_inner(&url, true).is_err(),
            "redirect to metadata blocked"
        );
    }

    #[test]
    fn deleting_block_text_eats_one_separator() {
        let mut app = test_app("alpha\n\nbravo\n\ncharlie\n");
        app.start_editing(1);
        app.edit_buf = String::new();
        app.commit_edit();
        assert_eq!(app.text, "alpha\n\ncharlie\n", "no triple blank line");
        // Last block: preceding separator eaten.
        let mut app = test_app("alpha\n\nbravo\n");
        app.start_editing(1);
        app.edit_buf = "  ".to_string();
        app.commit_edit();
        assert_eq!(app.text, "alpha\n");
        // Non-empty edit untouched.
        let mut app = test_app("alpha\n\nbravo\n\ncharlie\n");
        app.start_editing(1);
        app.edit_buf = "BRAVO".to_string();
        app.commit_edit();
        assert_eq!(app.text, "alpha\n\nBRAVO\n\ncharlie\n");
    }

    #[test]
    fn stats_include_uncommitted_edit_and_source_buffers() {
        // Block edit in progress: status bar counts edit_buf,
        // not the committed text.
        let mut app = test_app("one two\n\nthree four five\n");
        assert_eq!(app.stats().words, 5);
        app.start_editing(0);
        app.edit_buf = "one two three four".to_string();
        assert_eq!(app.stats().words, 7, "edit_buf delta counted");
        app.edit_buf = String::new();
        assert_eq!(app.stats().words, 3, "cleared block drops its words");
        app.editing = None;
        // Source mode: counts source_buf while it differs.
        app.set_view(ViewMode::Source);
        app.set_source_buf("alpha beta gamma delta epsilon zeta\n".to_string());
        assert_eq!(app.stats().words, 6, "source_buf counted");
        // Placeholder (empty document typing): counts edit_buf.
        let mut app = test_app("");
        app.editing_placeholder = true;
        app.edit_buf = "hello brave new world".to_string();
        assert_eq!(app.stats().words, 4);
    }

    #[test]
    fn stats_large_document_counts_in_background() {
        // >256 KiB: the first call must not block on a full
        // recount — it returns the previous (here: no) stats
        // and spawns the background count; polling lands the
        // exact numbers.
        let text = "hello world\n".repeat(30_000);
        assert!(text.len() > 256 * 1024);
        let mut app = test_app(&text);
        let first = app.stats();
        assert_eq!(first.words, 0, "stale/empty while counting: {first:?}");
        assert!(app.stats_job.is_some());
        let mut landed = None;
        for _ in 0..200 {
            let s = app.stats();
            if app.stats_job.is_none() && s.words > 0 {
                landed = Some(s);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let s = landed.expect("background stats land");
        assert_eq!(s.words, 60_000, "{s:?}");
        assert_eq!(s.lines, 30_000, "{s:?}");
        // Cached now: same numbers, no new job.
        assert_eq!(app.stats().words, 60_000);
        assert!(app.stats_job.is_none());
    }

    #[test]
    fn zoom_config_roundtrip() {
        // Old configs without zoom load as 1.0; a stored zoom is
        // honoured (clamped) at startup. (set_zoom itself writes
        // the real config file, so it is not exercised here.)
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value.as_object_mut().unwrap().remove("zoom");
        let cfg: Config = serde_json::from_value(value).unwrap();
        assert_eq!(cfg.zoom, 1.0);
        let mut cfg = Config::default();
        cfg.zoom = 1.5;
        let text = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(back.zoom, 1.5);
    }

    #[test]
    fn local_image_refs_clipboard_url_and_command_split() {
        let text = "![a](pic.png) ![b](https://x/y.png) ![c](<my pic.png> \"t\")\n\n```\n![d](code.png)\n```\n";
        let refs = find_local_image_refs(text);
        let dests: Vec<&str> = refs.iter().map(|(_, d)| d.as_str()).collect();
        assert_eq!(dests, vec!["pic.png", "my pic.png"]);
        for (range, dest) in &refs {
            assert_eq!(&text[range.clone()], dest);
        }
        assert_eq!(
            clipboard_image_url(" https://example.com/a.png "),
            Some("https://example.com/a.png".to_string())
        );
        assert_eq!(clipboard_image_url("not a url"), None);
        assert_eq!(
            split_command("upic -u {path} --name 'a b'"),
            vec!["upic", "-u", "{path}", "--name", "a b"]
        );
    }

    #[test]
    fn upload_all_local_images_with_custom_uploader() {
        let dir = std::env::temp_dir().join(format!(
            "openmd-v13g-upload-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pic.png"), b"\x89PNG\r\n\x1a\nrest").unwrap();
        let script = dir.join("upload.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\necho \"uploaded https://cdn.example.com/$(basename \"$1\")\"\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut app = test_app("# T\n\n![a](pic.png) and ![b](pic.png)\n");
        app.path = Some(dir.join("doc.md"));
        app.config.image_uploader = "custom".into();
        app.config.image_uploader_command = format!("{} {{path}}", script.display());
        app.upload_all_local_images();
        assert!(
            app.text.contains("![a](https://cdn.example.com/pic.png)"),
            "{} / {}",
            app.text,
            app.status_msg
        );
        assert!(app.text.contains("![b](https://cdn.example.com/pic.png)"), "{}", app.text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn heading_indent_guards_and_cursor_preservation() {
        // Focused list/code/table blocks are never retitled.
        for (doc, block) in [
            ("- a\n- b\n", 0),
            ("```rust\ncode\n```\n", 0),
            ("| A |\n| --- |\n| 1 |\n", 0),
            ("> quote\n", 0),
        ] {
            let mut app = test_app(doc);
            app.focus_block = Some(block);
            app.adjust_heading(-1);
            app.set_heading(2);
            assert_eq!(app.text, doc, "retitle refused for {doc:?}");
        }
        // Editing a code block: heading/indent are no-ops and the
        // edit session + cursor survive.
        let mut app = test_app("```rust\n- code\n```\n");
        app.start_editing(0);
        app.edit_cursor = Some(10..10);
        app.adjust_heading(-1);
        app.indent_list(false);
        assert_eq!(app.editing, Some(0));
        assert_eq!(app.edit_cursor, Some(10..10));
        assert!(app.edit_buf.contains("- code"));
        // Editing a paragraph: retitle in place, cursor stays on
        // the same character, still editing.
        let mut app = test_app("hello world\n");
        app.start_editing(0);
        app.edit_cursor = Some(6..11);
        app.set_heading(2);
        assert_eq!(app.editing, Some(0));
        assert_eq!(app.edit_buf, "## hello world");
        assert_eq!(app.edit_cursor, Some(9..14));
        app.adjust_heading(1);
        assert_eq!(app.edit_buf, "### hello world");
        assert_eq!(app.edit_cursor, Some(10..15));
        // Editing a list: indent in place with cursor preserved.
        let mut app = test_app("- a\n- b\n");
        app.start_editing(0);
        app.edit_cursor = Some(6..6); // on 'b'
        app.indent_list(false);
        assert_eq!(app.editing, Some(0));
        assert_eq!(app.edit_buf, "  - a\n  - b");
        assert_eq!(app.edit_cursor, Some(10..10));
    }

    #[test]
    fn heading_indent_source_cursor_line() {
        // Source view: acts on the cursor line, not a stale focus
        // block, and does not clobber uncommitted source typing.
        let mut app = test_app("para one\n\n- item\n\n```\ncode\n```\n");
        app.view = ViewMode::Source;
        app.focus_block = Some(2); // stale: code block
        app.source_buf = "para one edited\n\n- item\n\n```\ncode\n```\n".to_string();
        app.source_cursor = Some(4); // in "para"
        app.adjust_heading(-1);
        assert!(
            app.source_buf.starts_with("###### para one edited"),
            "{}",
            app.source_buf
        );
        // Cursor in the code block: refused.
        let mut app = test_app("para\n\n```\ncode\n```\n");
        app.view = ViewMode::Source;
        app.source_cursor = Some(12); // inside fence
        app.adjust_heading(-1);
        app.set_heading(1);
        assert_eq!(app.source_buf, "para\n\n```\ncode\n```\n");
        // Indent on the list cursor line in Split.
        let mut app = test_app("para\n\n- a\n- b\n");
        app.view = ViewMode::Split;
        app.source_cursor = Some(11); // "- b" line
        app.indent_list(false);
        assert_eq!(app.source_buf, "para\n\n- a\n  - b\n");
    }

    #[test]
    fn paste_release_fallback_cycles() {
        // Long hold: Paste event already handled -> no re-paste.
        assert!(!paste_release_fallback(true));
        // No Paste event: fallback fires, and rapid re-presses
        // (each its own cycle) are not suppressed.
        assert!(paste_release_fallback(false));
        assert!(paste_release_fallback(false));
    }

    #[test]
    fn floating_toolbar_clamped_to_screen() {
        let screen = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(800.0, 600.0));
        // Selection at the very bottom: toolbar stays on screen.
        let sel = egui::Rect::from_min_max(egui::pos2(300.0, 580.0), egui::pos2(400.0, 596.0));
        let pos = floating_toolbar_pos(sel, screen);
        assert!(pos.y >= 0.0 && pos.y + 44.0 <= 600.0 + 0.1, "{pos:?}");
        // Mid-screen selection: toolbar below it, not covering
        // the previous line.
        let sel = egui::Rect::from_min_max(egui::pos2(300.0, 200.0), egui::pos2(400.0, 220.0));
        let pos = floating_toolbar_pos(sel, screen);
        assert!(pos.y >= sel.max.y, "below selection: {pos:?}");
        assert!(pos.x >= 0.0 && pos.x + 224.0 <= 800.0 + 0.1, "{pos:?}");
    }

    #[test]
    fn source_layouter_long_bracket_line() {
        // Quadratic-scan regression: 100k unmatched `[` plus
        // unmatched markers must lay out as one plain section set
        // whose text is preserved verbatim.
        let theme = theme::theme_by_name("Github");
        let text = format!("{} ** ` $", "[".repeat(100_000));
        let job = markdown_layout_job(&text, &theme, FontId::monospace(14.0));
        assert_eq!(job.text, text);
        // Normal inline colouring still splits sections.
        let job = markdown_layout_job(
            "a **b** [c](https://x) `d`\n",
            &theme,
            FontId::monospace(14.0),
        );
        assert_eq!(job.text, "a **b** [c](https://x) `d`\n");
        assert!(job.sections.len() > 3, "{:?}", job.sections.len());
    }

    #[test]
    fn selection_rich_plain_is_rendered_not_markdown() {
        let mut app = test_app("first **para**\n");
        app.start_editing(0);
        app.edit_cursor = Some(6..14); // "**para**"
        let (html, plain) = app.selection_rich().unwrap();
        assert!(html.contains("<strong>para</strong>"), "{html}");
        assert_eq!(plain, "para");
    }

    #[test]
    fn find_local_image_refs_skips_inline_code() {
        let refs = find_local_image_refs(
            "![a](real.png) and `![b](code.png)` and ``![c](code2.png)``\n```\n![d](fenced.png)\n```\n![e](HTTP://example.com/x.png)\n",
        );
        let dests: Vec<&str> = refs.iter().map(|(_, d)| d.as_str()).collect();
        assert_eq!(dests, vec!["real.png"], "{refs:?}");
    }

    #[cfg(unix)]
    #[test]
    fn custom_uploader_times_out() {
        let dir = std::env::temp_dir().join(format!(
            "openmd-v13-fix3-upload-timeout-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("slow.sh");
        std::fs::write(&script, "#!/bin/sh\nsleep 5\necho https://x/y.png\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let start = Instant::now();
        let err = upload_via_custom_command_timeout(
            &format!("{} {{path}}", script.display()),
            &dir.join("pic.png"),
            Duration::from_millis(300),
        )
        .unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_previous_repeats_html_export() {
        let dir = std::env::temp_dir().join(format!(
            "openmd-v13g-prev-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("doc.html");
        let mut app = test_app("# Hello\n");
        app.path = Some(dir.join("doc.md"));
        app.export_html_to(&out, false);
        assert!(out.is_file());
        assert_eq!(app.config.last_export_kind.as_deref(), Some("html-plain"));
        std::fs::remove_file(&out).unwrap();
        app.text = "# Changed\n".into();
        app.reparse();
        app.do_export_previous();
        let html = std::fs::read_to_string(&out).unwrap();
        assert!(html.contains("Changed"), "{html}");
        assert!(!html.contains("<style>"), "{html}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Regression (v15 B1): wholesale `source_buf` replacement
    /// (load / undo / new) must bump `source_version`, or the
    /// frame-top `prev_source_buf` sync never fires and the
    /// first keystroke in Source mode diffs against the previous
    /// document — losing auto-pair / smart punctuation / Tab /
    /// list continuation, and retaining the old document.
    #[test]
    fn source_first_key_transform_after_load_undo_and_new() {
        // Load a different file while in Source mode.
        let cfg = crate::config::config_path();
        let cfg_backup = std::fs::read(&cfg).ok();
        let path = temp_md("b1-load");
        std::fs::write(&path, "new doc").unwrap();
        let mut app = test_app("old document\n");
        app.view = ViewMode::Source;
        app.sync_prev_source_buf();
        let v = app.source_version;
        app.load_file_inner(path);
        assert_ne!(app.source_version, v, "load bumps source_version");
        // Next frame's sync, then the first keystroke: "(" pairs.
        app.sync_prev_source_buf_if_stale();
        assert_eq!(app.prev_source_buf, "new doc");
        assert_eq!(
            app.typing_transform_source(&app.prev_source_buf.clone(), "new doc("),
            Some(("new doc()".to_string(), 8)),
            "first key after load keeps its typing transform"
        );
        match cfg_backup {
            Some(bytes) => {
                let _ = std::fs::write(&cfg, bytes);
            }
            None => {
                let _ = std::fs::remove_file(&cfg);
            }
        }

        // Undo back to the previous text while in Source mode.
        let mut app = test_app("alpha\n");
        app.view = ViewMode::Source;
        app.commit_whole("beta longer\n");
        app.sync_prev_source_buf_if_stale();
        assert_eq!(app.prev_source_buf, "beta longer\n");
        let v = app.source_version;
        app.undo();
        assert_ne!(app.source_version, v, "undo bumps source_version");
        app.sync_prev_source_buf_if_stale();
        assert_eq!(app.prev_source_buf, "alpha\n");
        assert_eq!(
            app.typing_transform_source(&app.prev_source_buf.clone(), "alpha(\n"),
            Some(("alpha()\n".to_string(), 6)),
            "first key after undo keeps its typing transform"
        );

        // New document: the old buffer (and its prev copy) go away.
        let v = app.source_version;
        app.new_document_inner();
        assert_ne!(app.source_version, v, "new bumps source_version");
        app.sync_prev_source_buf_if_stale();
        assert!(app.source_buf.is_empty() && app.prev_source_buf.is_empty());
    }

    /// Regression (v15 B1): `adjust_heading` on an empty Source
    /// document replaces 7 saved spaces with "###### " — same
    /// byte length, so a length-keyed `effective_modified` cache
    /// without a version bump kept reporting "saved" and
    /// autosave never fired.
    #[test]
    fn adjust_heading_empty_source_dirties_effective_modified() {
        let mut app = test_app("       ");
        app.view = ViewMode::Source;
        assert!(!app.effective_modified(), "saved spaces are clean (primes cache)");
        app.adjust_heading(-1);
        assert_eq!(app.source_buf, "###### ");
        assert!(
            app.effective_modified(),
            "same-length heading prefix is a modification"
        );
    }

}
