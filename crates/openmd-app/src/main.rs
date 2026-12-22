//! OpenMD entry point: `openmd [file-or-folder]`.

// Windows release builds are GUI-subsystem: double-clicking the exe
// opens the editor with no console black window behind it. Debug
// builds keep the console for logs. (Trade-off: headless
// --export-html/--export-pdf in a Windows release build prints
// nothing to a terminal; exit codes still report success/failure.)
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod bigfile;
mod instance;
mod vsource;
mod cjk_fonts;
mod cliphtml;
mod config;
mod docsel;
mod emoji;
mod diagram_draw;
mod export;
mod fileindex;
mod i18n;
mod images;
mod inline_edit;
mod keybindings;
mod menu_ops;
mod menus;
mod pandoc;
mod pdf_svg;
mod pdf_tex;
mod render;
mod search;
mod settings;
mod shaping;
mod sidebar;
mod spell;
mod startup_prof;
mod tex_draw;
mod theme;
mod user_themes;
mod util;
mod virtual_list;
mod welcome;
mod wordbreak;

use app::{OpenMdApp, WindowRequest};
use std::path::PathBuf;

/// One native window: an OpenMdApp plus its viewport id. Every
/// document window is an immediate viewport; the root viewport is
/// an invisible host that only drives them (v8). That is what makes
/// "close the first window, keep the others" work: previously the
/// first window WAS the root viewport, and closing it exited the
/// whole app even with other windows open. Now the app exits only
/// when the last document window closes, at which point the root
/// asks its own (invisible) viewport to close.
struct WindowState {
    id: egui::ViewportId,
    #[allow(dead_code)] // kept for debugging window identity
    uid: u64,
    app: OpenMdApp,
    closed: bool,
}

/// Multi-window root (Typora §10): each window has its own
/// document, sidebar and outline; Ctrl+Shift+N opens another,
/// Ctrl+Tab cycles focus. Windows are removed when their close
/// button is clicked (their draft is written first). macOS tabs
/// are not done (see README known gaps).
struct RootApp {
    windows: Vec<WindowState>,
    next_uid: u64,
    root_hidden: bool,
    /// Root frames rendered so far (startup profiling marks).
    frames: u64,
    /// Single-instance launches handed over by later `openmd`
    /// processes (v18): (paths, answer channel). `None` when
    /// this process is not the receiving instance
    /// (`--new-instance`, or the handoff was refused).
    instance_rx: Option<
        std::sync::mpsc::Receiver<(Vec<PathBuf>, std::sync::mpsc::Sender<bool>)>,
    >,
    /// Kept alive for the process lifetime: dropping either
    /// stops receiving / releases the instance role.
    _instance_listener: Option<instance::Listener>,
    _app_lock: Option<instance::AppLock>,
    /// GL clear colour for the viewport about to paint
    /// (dyn6 A D-178): eframe asks the *root* app for one
    /// clear colour per paint, but each document window
    /// has its own theme bg, and the central panel no
    /// longer paints an opaque ground fill over the clear
    /// (that full-window rect was ~1/3 of the software-GL
    /// frame CPU). `update` records the bg of the window
    /// it is about to drive; immediate viewports paint
    /// inside `show_viewport_immediate`, before the next
    /// window is driven, so the recorded value is the
    /// painting window's.
    clear_bg: std::cell::Cell<[f32; 4]>,
}

impl RootApp {
    /// First window plus one window per extra command-line file
    /// (`openmd a.md b.md c.md` opens all three).
    fn with_extra(first: OpenMdApp, extra: Vec<OpenMdApp>) -> Self {
        let mut windows = vec![WindowState {
            id: egui::ViewportId::from_hash_of("openmd-window-0"),
            uid: 0,
            app: first,
            closed: false,
        }];
        for (i, mut app) in extra.into_iter().enumerate() {
            let uid = (i + 1) as u64;
            app.window_uid = uid;
            windows.push(WindowState {
                id: egui::ViewportId::from_hash_of(format!("openmd-window-{uid}")),
                uid,
                app,
                closed: false,
            });
        }
        let next_uid = windows.len() as u64;
        Self {
            windows,
            next_uid,
            root_hidden: false,
            frames: 0,
            instance_rx: None,
            _instance_listener: None,
            _app_lock: None,
            clear_bg: std::cell::Cell::new(
                egui::Color32::WHITE.to_normalized_gamma_f32(),
            ),
        }
    }

    fn open_window(&mut self) {
        let uid = self.next_uid;
        self.next_uid += 1;
        let mut app = OpenMdApp::new_blank();
        app.window_uid = uid;
        self.windows.push(WindowState {
            id: egui::ViewportId::from_hash_of(format!("openmd-window-{uid}")),
            uid,
            app,
            closed: false,
        });
    }

    /// A later `openmd` process handed us its files (v18
    /// single-instance): open each in a new window (focusing
    /// the existing window when the file is already open), or
    /// just come to the front for an empty launch.
    fn handle_launch(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        if paths.is_empty() {
            if let Some(win) = self.windows.first() {
                ctx.send_viewport_cmd_to(win.id, egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd_to(win.id, egui::ViewportCommand::Focus);
            } else {
                self.open_window();
            }
            return;
        }
        // Dedupe within the launch too: the same file named
        // twice (or via two spellings) opens once, even when
        // the first open failed and left no path to match.
        // One identity key per path (A-1): the old pairwise
        // same_file_path canonicalized both sides of every
        // comparison — O(n²) filesystem walks on a multi-file
        // launch — and hard links (same inode, different name)
        // still opened two windows.
        let mut seen: std::collections::HashSet<crate::app::FileIdentity> =
            std::collections::HashSet::new();
        for path in paths {
            let wanted = instance::absolute(&path);
            let wanted_key = crate::app::file_identity_key(&wanted);
            if !seen.insert(wanted_key.clone()) {
                continue;
            }
            // Same-file test is by identity, not lexical:
            // opening a symlink, hard link, or `..` spelling of
            // an already-open file used to open a second window
            // editing the same file, and the two windows then
            // overwrote each other's saves (v19-a).
            let same = |p: &PathBuf| {
                *p == wanted || crate::app::file_identity_key(p) == wanted_key
            };
            let existing = self.windows.iter().find(|win| {
                win.app.path.as_ref().is_some_and(&same)
                    || win
                        .app
                        .pending_load
                        .as_ref()
                        .is_some_and(|p| same(&p.path))
                    // A folder window (no document path; a
                    // file window's `folder` is just its
                    // parent directory and must not match).
                    || (win.app.path.is_none()
                        && win.app.folder.as_ref().is_some_and(&same))
            });
            if let Some(win) = existing {
                ctx.send_viewport_cmd_to(win.id, egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd_to(win.id, egui::ViewportCommand::Focus);
                continue;
            }
            self.open_window();
            if let Some(win) = self.windows.last_mut() {
                if path.is_dir() {
                    win.app.load_folder(path);
                } else {
                    win.app.load_file(path);
                }
                let id = win.id;
                ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Focus);
            }
        }
    }

    fn handle_request(&mut self, req: WindowRequest, from_idx: usize, ctx: &egui::Context) {
        match req {
            WindowRequest::NewWindow => self.open_window(),
            WindowRequest::OpenDraft(text) => {
                // Recovered untitled draft while a document is open:
                // it gets its own window, the open one is untouched.
                self.open_window();
                if let Some(win) = self.windows.last_mut() {
                    win.app.restore_draft_text(&text);
                }
            }
            WindowRequest::OpenFile(path) => {
                self.open_window();
                if let Some(win) = self.windows.last_mut() {
                    win.app.load_file(path);
                }
            }
            WindowRequest::ImportFile(path) => {
                self.open_window();
                if let Some(win) = self.windows.last_mut() {
                    win.app.do_import_pandoc_path(path);
                }
            }
            WindowRequest::SaveAll => {
                for win in &mut self.windows {
                    if win.app.path.is_some() && win.app.effective_modified() {
                        win.app.save();
                    }
                }
            }
            WindowRequest::FocusNext => {
                let n = self.windows.len();
                if n > 1 {
                    let next = (from_idx + 1) % n;
                    let id = self.windows[next].id;
                    ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Focus);
                }
            }
        }
    }
}

impl eframe::App for RootApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // dyn6 A D-178: the painting window's theme bg
        // (recorded in `update`); see `clear_bg`.
        self.clear_bg.get()
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if self.frames == 0 {
            startup_prof::mark("root_first_update");
        } else if self.frames == 1 {
            // The first frame has been presented and the event
            // loop has cycled: the window is editable from here.
            startup_prof::mark("second_root_update");
        }
        // Linux/macOS: hide the root host (see NativeOptions).
        // Windows: root IS the first document window — do not hide.
        if !self.root_hidden && !cfg!(target_os = "windows") {
            self.root_hidden = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(1.0, 1.0)));
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                -10000.0, -10000.0,
            )));
        }
        // Single-instance launches first, so their windows
        // render in this same frame. Answering `true` lets the
        // sending process exit; it only falls back to its own
        // window when we never answer (busy/exiting).
        if let Some(rx) = &self.instance_rx {
            let mut launches = Vec::new();
            while let Ok(launch) = rx.try_recv() {
                launches.push(launch);
            }
            for (paths, answer) in launches {
                self.handle_launch(paths, ctx);
                let _ = answer.send(true);
            }
        }
        // Drive document windows. On Windows the first document
        // paints on the root viewport (menus/dialogs work); other
        // platforms keep every document as an immediate viewport.
        let mut windows = std::mem::take(&mut self.windows);
        let mut pending: Vec<(usize, WindowRequest)> = Vec::new();
        for (i, win) in windows.iter_mut().enumerate() {
            // dyn6 A D-178: this window's ground colour
            // for the paint that follows its update.
            self.clear_bg
                .set(win.app.theme.bg.to_normalized_gamma_f32());
            let host_on_root = cfg!(target_os = "windows") && i == 0;
            if host_on_root {
                win.app.update(ctx, frame);
            } else {
                let id = win.id;
                let title = win.app.window_title();
                // Window restore (v19-c): size/position/maximized from
                // the persisted config (sanitised on load); extra
                // windows cascade so they do not stack exactly.
                let cfg = &win.app.config;
                let mut builder = egui::ViewportBuilder::default()
                    .with_title(title)
                    .with_inner_size([
                        cfg.window_width.unwrap_or(1100.0),
                        cfg.window_height.unwrap_or(750.0),
                    ])
                    .with_min_inner_size([480.0, 320.0])
                    .with_maximized(cfg.window_maximized);
                if let Some(icon) = load_app_icon() {
                    builder = builder.with_icon(icon);
                }
                if let (Some(x), Some(y)) = (cfg.window_x, cfg.window_y) {
                    let cascade = (win.uid.min(8) as f32) * 28.0;
                    builder = builder.with_position([x + cascade, y + cascade]);
                }
                // Frame-cost diagnostic (D-174): the
                // immediate-viewport call includes the
                // document update, tessellation, paint
                // and swap, which FRAME_PROFILE (update
                // only) cannot see.
                static PROFILE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                let profile = *PROFILE
                    .get_or_init(|| std::env::var_os("OPENMD_PROFILE_FRAMES").is_some());
                let prof_t0 = profile.then(std::time::Instant::now);
                ctx.show_viewport_immediate(
                    id,
                    builder,
                    |vctx, _class| {
                        win.app.update(vctx, frame);
                    },
                );
                if let Some(t0) = prof_t0 {
                    eprintln!(
                        "ROOT_FRAME doc_ms={:.3}",
                        t0.elapsed().as_secs_f64() * 1000.0
                    );
                }
            }
            if win.app.close_requested {
                win.closed = true;
            }
            for req in win.app.take_window_requests() {
                pending.push((i, req));
            }
        }
        if self.frames == 0 {
            // Document window(s) created (winit window + GL
            // surface on the shared context) and first document
            // frame rendered, not yet presented.
            startup_prof::mark("doc_viewports_shown");
            if startup_prof::enabled() {
                // Measurement only: guarantee a second frame so
                // second_root_update (first frame presented,
                // editable) is observable. No effect normally.
                ctx.request_repaint();
            }
        }
        self.frames += 1;
        // The root viewport paints after this update: on
        // Windows it hosts the first document, so its
        // clear colour must be that window's bg, not the
        // last immediate window driven above (dyn6 A).
        if cfg!(target_os = "windows") {
            if let Some(first) = windows.first() {
                self.clear_bg
                    .set(first.app.theme.bg.to_normalized_gamma_f32());
            }
        }
        self.windows = windows;
        for (i, req) in pending {
            self.handle_request(req, i, ctx);
        }
        // Remove closed windows (draft written first) — including
        // the first one; the app only exits when none are left.
        let mut kept = Vec::new();
        let mut removed = Vec::new();
        for w in std::mem::take(&mut self.windows) {
            if w.closed {
                removed.push(w);
            } else {
                kept.push(w);
            }
        }
        self.windows = kept;
        for mut w in removed {
            eframe::App::on_exit(&mut w.app, None);
        }
        if self.windows.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        for win in &mut self.windows {
            eframe::App::on_exit(&mut win.app, None);
        }
    }
}

/// Parsed command line. Pure (no IO) so it is unit-testable.
#[derive(Debug, PartialEq)]
enum Cli {
    Help,
    Version,
    CheckUpdate,
    Export {
        html: Option<PathBuf>,
        pdf: Option<PathBuf>,
        png: Option<PathBuf>,
        /// Pandoc exports: (writer, extension, output path).
        pandoc: Vec<(String, String, PathBuf)>,
        /// Input file, or `-` for stdin.
        file: PathBuf,
    },
    Open {
        files: Vec<PathBuf>,
        /// `-n` / `--new-instance`: do not hand the files to a
        /// running OpenMD, and do not receive later launches.
        new_instance: bool,
    },
}

const HELP: &str = "OpenMD — Typora-style WYSIWYG Markdown editor

Usage:
  openmd [OPTIONS] [FILE|FOLDER]...

Arguments:
  [FILE|FOLDER]...  Markdown files (or a folder) to open. Each
                    file opens in its own window. With no argument
                    the last session is restored, or a blank
                    document opens. Use `--` before a file name
                    that starts with a dash.

Options:
  -n, --new-instance   Open in a new process instead of handing
                       the files to the running OpenMD (by
                       default a second launch opens its files
                       in the existing process and exits)
  -h, --help           Print this help and exit
  -V, --version        Print the version and exit
      --check-update   Check GitHub Releases for a newer version
                       and exit (0 = up to date, 1 = update
                       available, 2 = check failed)
      --export-html <OUT>  Export the input file to HTML and exit
      --export-pdf <OUT>   Export the input file to PDF and exit
      --export-png <OUT>   Export the input file to PNG and exit
      --export-docx <OUT>  Export via Pandoc (also --export-odt,
                       --export-rtf, --export-epub, --export-tex,
                       --export-wiki; requires Pandoc >= 2.0 on
                       PATH or $OPENMD_PANDOC)
                       (the --export-html=<OUT> form is also
                       accepted; --help/--version/--check-update
                       cannot be combined with other arguments;
                       input `-` reads Markdown from stdin and an
                       output `-` writes to stdout, e.g.
                       `cat a.md | openmd --export-html=- -`)

Examples:
  openmd notes.md              Open a file
  openmd a.md b.md             Open each file in its own window
  openmd ~/notes               Open a folder (file tree in the
                               sidebar)
  openmd --export-pdf=out.pdf in.md
                               Export in.md to PDF and exit
  cat in.md | openmd --export-html=- -
                               Convert Markdown on stdin to HTML
                               on stdout
  openmd --check-update        Ask GitHub for the latest release

Environment:
  OPENMD_PANDOC            Path to the pandoc binary (default:
                           `pandoc` on PATH)
  OPENMD_IMAGE_CACHE_DIR   Directory for the remote-image disk
                           cache
  OPENMD_HUNSPELL_LIB      Path to the libhunspell shared library
                           for spellcheck
  OPENMD_CJK_FONT_DIRS     Extra directories to scan for CJK
                           fonts (`:`-separated, `;` on Windows)
  HTTPS_PROXY, HTTP_PROXY  Proxy for the update check, remote
                           images and dictionary downloads
                           (lowercase https_proxy/http_proxy
                           also honoured; NO_PROXY/no_proxy
                           lists hosts that bypass the proxy)

  Debugging (not needed in normal use):
  OPENMD_PROFILE_STARTUP=1 Print startup phase timings to stderr
  OPENMD_PROFILE_FRAMES=1  Print per-frame update timings to stderr
  OPENMD_PDF_PROFILE=1     Print PDF export phase timings
  OPENMD_VIRT_DEBUG=1      Log virtualized-rendering decisions
  OPENMD_TYPEWRITER_DEBUG=1
                           Log typewriter-mode cursor geometry
  OPENMD_PREP_NO_NICE=1    Do not lower the startup prep
                           thread's scheduling priority (Linux)
  OPENMD_NO_SYSTEM_CJK=1   Skip the system CJK font scan
  OPENMD_PDF_NO_SYSTEM_FONTS=1
                           PDF export: embedded fonts only
";

/// Parse the command line from `args_os` values: file names need
/// not be valid UTF-8 (`env::args()` would panic on them), so only
/// recognised option spellings are matched as text and everything
/// else is kept as a path verbatim. `--help` / `--version` /
/// `--check-update` are validated against the whole command line
/// instead of returning immediately: combined with files, export
/// flags, each other, or an unknown option they are an error, not
/// a silent swallow of the rest of the arguments.
/// Pandoc export flags: `--export-<name>` -> (pandoc writer, file
/// extension). The writer names `--export-latex` / `--export-mediawiki`
/// are accepted as aliases of the extension spellings.
const PANDOC_EXPORT_FLAGS: &[(&str, &str, &str)] = &[
    ("docx", "docx", "docx"),
    ("odt", "odt", "odt"),
    ("rtf", "rtf", "rtf"),
    ("epub", "epub", "epub"),
    ("tex", "latex", "tex"),
    ("latex", "latex", "tex"),
    ("wiki", "mediawiki", "wiki"),
    ("mediawiki", "mediawiki", "wiki"),
];

fn parse_cli(args: &[std::ffi::OsString]) -> Result<Cli, String> {
    #[derive(Clone, Copy, PartialEq)]
    enum Special {
        Help,
        Version,
        CheckUpdate,
    }
    let mut special: Option<Special> = None;
    let mut export_html: Option<PathBuf> = None;
    let mut export_pdf: Option<PathBuf> = None;
    let mut export_png: Option<PathBuf> = None;
    let mut export_pandoc: Vec<(String, String, PathBuf)> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();
    let mut new_instance = false;
    let mut i = 0;
    let mut positional_only = false;
    while i < args.len() {
        let arg = &args[i];
        if positional_only {
            files.push(PathBuf::from(arg));
            i += 1;
            continue;
        }
        // Non-UTF-8 arguments cannot be options: they are paths.
        let text = arg.to_str();
        match text {
            Some("--") => positional_only = true,
            Some("-n" | "--new-instance") => new_instance = true,
            Some("-h" | "--help") | Some("-V" | "--version") | Some("--check-update") => {
                let this = match text {
                    Some("-h" | "--help") => Special::Help,
                    Some("-V" | "--version") => Special::Version,
                    _ => Special::CheckUpdate,
                };
                if let Some(prev) = special {
                    if prev != this {
                        return Err(
                            "--help, --version and --check-update cannot be combined"
                                .to_string(),
                        );
                    }
                }
                special = Some(this);
            }
            Some(other) if is_export_flag(other) => {
                let flag = other;
                let Some(out) = args.get(i + 1) else {
                    return Err(format!("{flag} needs an output path"));
                };
                // `--export-html --help in.md` used to write HTML
                // to a file literally named `--help`. A dash-led
                // output path must use the `=` form (`-` alone is
                // stdout and is fine).
                if out
                    .to_str()
                    .is_some_and(|o| o.starts_with('-') && o.len() > 1)
                {
                    return Err(format!(
                        "{flag} needs an output path (got `{}`; use {flag}=<OUT> for a dash-led name)",
                        out.to_string_lossy()
                    ));
                }
                set_export(
                    &mut export_html,
                    &mut export_pdf,
                    &mut export_png,
                    &mut export_pandoc,
                    flag,
                    PathBuf::from(out),
                )?;
                i += 1;
            }
            Some(other)
                if other
                    .split_once('=')
                    .is_some_and(|(flag, _)| is_export_flag(flag)) =>
            {
                let (flag, out) = other.split_once('=').unwrap();
                if out.is_empty() {
                    return Err(format!("{flag} needs an output path"));
                }
                set_export(
                    &mut export_html,
                    &mut export_pdf,
                    &mut export_png,
                    &mut export_pandoc,
                    flag,
                    PathBuf::from(out),
                )?;
            }
            Some(other) if other.starts_with('-') && other.len() > 1 => {
                return Err(format!(
                    "unknown option: {other} (try `openmd --help`; use `--` before a file name starting with a dash)"
                ));
            }
            _ => files.push(PathBuf::from(arg)),
        }
        i += 1;
    }
    fn is_export_flag(flag: &str) -> bool {
        matches!(flag, "--export-html" | "--export-pdf" | "--export-png")
            || flag
                .strip_prefix("--export-")
                .is_some_and(|name| PANDOC_EXPORT_FLAGS.iter().any(|(n, _, _)| *n == name))
    }
    fn set_export(
        html: &mut Option<PathBuf>,
        pdf: &mut Option<PathBuf>,
        png: &mut Option<PathBuf>,
        pandoc: &mut Vec<(String, String, PathBuf)>,
        flag: &str,
        out: PathBuf,
    ) -> Result<(), String> {
        let slot = match flag {
            "--export-html" => html,
            "--export-pdf" => pdf,
            "--export-png" => png,
            _ => {
                let name = flag.strip_prefix("--export-").unwrap_or("");
                let (_, writer, ext) = PANDOC_EXPORT_FLAGS
                    .iter()
                    .find(|(n, _, _)| *n == name)
                    .unwrap();
                if pandoc.iter().any(|(w, _, _)| w == writer) {
                    return Err(format!("{flag} given more than once"));
                }
                pandoc.push((writer.to_string(), ext.to_string(), out));
                return Ok(());
            }
        };
        if slot.is_some() {
            return Err(format!("{flag} given more than once"));
        }
        *slot = Some(out);
        Ok(())
    }
    let exporting = export_html.is_some()
        || export_pdf.is_some()
        || export_png.is_some()
        || !export_pandoc.is_empty();
    if let Some(special) = special {
        if exporting || !files.is_empty() || new_instance {
            return Err(
                "--help, --version and --check-update cannot be combined with files or export options"
                    .to_string(),
            );
        }
        return Ok(match special {
            Special::Help => Cli::Help,
            Special::Version => Cli::Version,
            Special::CheckUpdate => Cli::CheckUpdate,
        });
    }
    if exporting {
        if new_instance {
            return Err("--new-instance cannot be combined with export options".to_string());
        }
        if files.len() != 1 {
            return Err(
                "headless export takes exactly one input file (or `-` for stdin)"
                    .to_string(),
            );
        }
        // At most one output may be stdout, or the formats would
        // interleave into one unusable stream.
        let stdout_outputs = [&export_html, &export_pdf, &export_png]
            .into_iter()
            .flatten()
            .filter(|out| out.as_os_str() == "-")
            .count()
            + export_pandoc
                .iter()
                .filter(|(_, _, out)| out.as_os_str() == "-")
                .count();
        if stdout_outputs > 1 {
            return Err("only one export output can be `-` (stdout)".to_string());
        }
        return Ok(Cli::Export {
            html: export_html,
            pdf: export_pdf,
            png: export_png,
            pandoc: export_pandoc,
            file: files.into_iter().next().unwrap(),
        });
    }
    if files.iter().any(|f| f.as_os_str() == "-") {
        return Err(
            "`-` (stdin) needs an export flag, e.g. `openmd --export-html=- -`"
                .to_string(),
        );
    }
    Ok(Cli::Open {
        files,
        new_instance,
    })
}

/// Compare dotted numeric versions ("13.0.0" vs "v13.1.0"): is
/// `latest` strictly newer than `current`? Non-numeric components
/// compare as 0, so a malformed tag never claims an update.
fn version_is_newer(latest: &str, current: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        v.trim()
            .strip_prefix(['v', 'V'])
            .unwrap_or_else(|| v.trim())
            .split(['.', '-'])
            .map(|p| {
                p.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse()
                    .unwrap_or(0)
            })
            .collect()
    }
    let (a, b) = (parts(latest), parts(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// The release tag from a GitHub "latest release" response.
/// Missing, non-string, empty, or non-version tags are an error:
/// the caller reports a failed check instead of claiming the
/// current version is the latest.
fn release_tag(json: &serde_json::Value) -> Result<&str, String> {
    let tag = json
        .get("tag_name")
        .and_then(|t| t.as_str())
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| "bad response: no tag_name".to_string())?;
    let body = tag.trim().strip_prefix(['v', 'V']).unwrap_or(tag.trim());
    let valid = body.split(['.', '-']).all(|part| {
        !part.is_empty()
            && part
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit())
            && part.chars().all(|c| c.is_ascii_alphanumeric())
    }) && body.chars().next().is_some_and(|c| c.is_ascii_digit());
    if !valid {
        return Err(format!("bad response: unrecognised tag_name {tag:?}"));
    }
    Ok(tag)
}

/// `openmd --check-update`: one HTTPS request to the GitHub
/// Releases API, compare tags, print, exit. Never downloads or
/// installs anything (see packaging/UPDATE.md).
fn check_update() -> ! {
    const API: &str =
        "https://api.github.com/repos/xiaoyangtx996/OpenMD/releases/latest";
    let current = env!("CARGO_PKG_VERSION");
    let response = util::http_agent(API)
        .get(API)
        .set("User-Agent", concat!("openmd/", env!("CARGO_PKG_VERSION")))
        .set("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(10))
        .call();
    let body = match response {
        Ok(r) => match r.into_string() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("openmd: update check failed: {e}");
                std::process::exit(2);
            }
        },
        Err(e) => {
            eprintln!("openmd: update check failed: {}", util::http_error(&e));
            std::process::exit(2);
        }
    };
    let json: serde_json::Value = match serde_json::from_str(&body) {
        Ok(j) => j,
        Err(e) => {
            eprintln!("openmd: update check failed: bad response: {e}");
            std::process::exit(2);
        }
    };
    // A response without a usable tag is a failed check (exit
    // 2), never "you are up to date".
    let tag = match release_tag(&json) {
        Ok(tag) => tag,
        Err(e) => {
            eprintln!("openmd: update check failed: {e}");
            std::process::exit(2);
        }
    };
    let url = json
        .get("html_url")
        .and_then(|t| t.as_str())
        .unwrap_or("https://github.com/xiaoyangtx996/OpenMD/releases");
    if version_is_newer(tag, current) {
        println!(
            "OpenMD {} is available (you have {current}):\n{url}",
            tag.strip_prefix(['v', 'V']).unwrap_or(tag)
        );
        std::process::exit(1);
    }
    println!("OpenMD {current} is the latest release.");
    std::process::exit(0);
}

/// Window / taskbar icon from `packaging/openmd.png` (new brand logo).
fn load_app_icon() -> Option<std::sync::Arc<egui::IconData>> {
    static ICON: std::sync::OnceLock<Option<std::sync::Arc<egui::IconData>>> =
        std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        let bytes = include_bytes!("../../../packaging/openmd.png");
        let img = image::load_from_memory(bytes).ok()?.into_rgba8();
        let (width, height) = img.dimensions();
        Some(std::sync::Arc::new(egui::IconData {
            rgba: img.into_raw(),
            width,
            height,
        }))
    })
    .clone()
}

fn main() -> eframe::Result<()> {
    startup_prof::init();
    startup_prof::mark("main_enter");
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let (mut files, app_lock, receive_launches) = match parse_cli(&args) {
        Ok(Cli::Help) => {
            print!("{HELP}");
            return Ok(());
        }
        Ok(Cli::Version) => {
            println!("openmd {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Ok(Cli::CheckUpdate) => check_update(),
        Ok(Cli::Export {
            html,
            pdf,
            png,
            pandoc,
            file,
        }) => {
            return run_headless_export(file, html, pdf, png, pandoc);
        }
        Ok(Cli::Open {
            files,
            new_instance,
        }) => {
            // Single-instance handoff (v18): hand the files to
            // the running OpenMD and exit, unless --new-instance
            // (or the env opt-out used by tests/benchmarks that
            // deliberately run isolated copies). Any failure —
            // refused, busy, unreachable past the claim window —
            // falls through to opening our own window: a handoff
            // must never lose a file. See instance.rs.
            let mut app_lock = None;
            let mut receive_launches = false;
            if !new_instance && std::env::var_os("OPENMD_NO_SINGLE_INSTANCE").is_none() {
                let launch: Vec<PathBuf> =
                    files.iter().map(|f| instance::absolute(f)).collect();
                match instance::forward_to_app(&launch) {
                    instance::Handoff::Accepted => return Ok(()),
                    instance::Handoff::Refused => {}
                    instance::Handoff::Unreachable => {
                        match instance::claim(|| instance::forward_to_app(&launch)) {
                            instance::Claim::Forwarded => return Ok(()),
                            instance::Claim::Own(lock) => {
                                receive_launches = lock.is_some();
                                app_lock = lock;
                            }
                        }
                    }
                }
            }
            // Stash for the creation callback via thread-locals
            // would be ugly; return them with the files instead
            // through the tuple below.
            (files, app_lock, receive_launches)
        }
        Err(e) => {
            eprintln!("openmd: {e}");
            std::process::exit(2);
        }
    };
    // First file (or folder) goes to the first window; the rest
    // each get their own window, in argument order.
    let arg = if files.is_empty() {
        None
    } else {
        Some(files.remove(0))
    };
    let extra_files = files;
    startup_prof::mark("args_parsed");
    // Windows: the invisible root + immediate-document viewport
    // pattern (used on Linux to avoid a black flash and to keep
    // multi-window after closing the first window) breaks menu
    // popups and dialogs on Win32 — clicks look dead. Host the
    // first document on a normal visible root instead; extra
    // windows still use immediate viewports.
    // Linux/macOS: keep the invisible 1x1 off-screen host.
    let options = eframe::NativeOptions {
        viewport: {
            let mut vb = egui::ViewportBuilder::default().with_title("OpenMD");
            if let Some(icon) = load_app_icon() {
                vb = vb.with_icon(icon);
            }
            if cfg!(target_os = "windows") {
                vb.with_inner_size([1100.0, 750.0])
                    .with_min_inner_size([480.0, 320.0])
            } else {
                vb.with_inner_size([1.0, 1.0])
                    .with_position([-10000.0, -10000.0])
                    .with_visible(false)
                    .with_transparent(true)
                    .with_decorations(false)
                    .with_taskbar(false)
            }
        },
        // Repainting is request-driven (no idle spin), and
        // animation frames are paced to ~60 fps by
        // `request_anim_repaint` (dyn4 F R4-01: the delay
        // compensates egui's predicted_dt subtraction, so
        // the pacing is real and vsync-off no longer
        // means back-to-back spins); a swap-interval wait
        // on top of that only coarsened animation steps
        // on software GL (R15 D-178: ~90 ms frame gaps,
        // intermediates 1/3-2/3 of Typora's). Measured
        // +25% animation frames with vsync off in Xvfb.
        vsync: false,
        ..Default::default()
    };
    // Startup prep (v14): everything the first frame needs that
    // does not need a window or GL context — the font scan,
    // config/keybindings, the initial file/folder (or session
    // restore) read + parse, extra windows, draft scan — runs on
    // a prep thread while eframe creates the window, GL context
    // and painter on this thread. Previously all of it ran
    // serially in the creation callback, after GL init, so cold
    // start paid GL + fonts + config + file parse in sequence;
    // now it pays roughly max(GL, prep). The creation callback
    // only joins the thread, registers the fonts and applies
    // the theme, still before the first frame, so a Chinese
    // document never renders a fallback-glyph frame that swaps.
    // (Same shape as Winc loading its themes directory on a
    // thread while it opens files and builds the event loop.)
    /// Lower the calling thread's scheduling priority (Linux
    /// per-thread nice). No-op elsewhere: on macOS/BSD nice is
    /// per-process — the same call would permanently
    /// deprioritize the whole app, UI thread included, which is
    /// the opposite of the intent; Windows has no equivalent
    /// here either.
    fn deprioritize_current_thread(nice: i32) {
        #[cfg(target_os = "linux")]
        {
            // SAFETY: setpriority(PRIO_PROCESS, 0, nice) lowers
            // the calling thread's priority on Linux; failure
            // (e.g. a restricted sandbox) just leaves it
            // unchanged.
            unsafe {
                extern "C" {
                    fn setpriority(which: i32, who: u32, prio: i32) -> i32;
                }
                let _ = setpriority(0, 0, nice);
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = nice;
    }

    /// Nice value for deprioritized startup threads.
    /// `OPENMD_PREP_NICE=<0..=19>` overrides it (0 = no
    /// deprioritization; A/B measurement knob, like
    /// `OPENMD_PREP_NO_NICE` which it supersedes when set).
    ///
    /// Default is adaptive (v16): nice 10 on an idle machine,
    /// where yielding to GL creation wins (v15: GL segment
    /// 139 ms alone vs 318 ms under prep contention), but no
    /// deprioritization when the machine is already saturated.
    /// Prep is joined before the first frame, so under load
    /// (e.g. launching while a build runs) nice 10 starves the
    /// critical path: interleaved A/B under load measured
    /// small-file editable ~2x slower niced, while the GL
    /// segment only gained ~10%. The asymmetry (bounded GL
    /// gain, unbounded prep starvation) favours skipping the
    /// nice under heavy saturation (see `system_saturated`).
    fn prep_nice(has_initial_doc: bool) -> i32 {
        if let Ok(v) = std::env::var("OPENMD_PREP_NICE") {
            if let Ok(n) = v.trim().parse::<i32>() {
                return n.clamp(0, 19);
            }
        }
        if std::env::var_os("OPENMD_PREP_NO_NICE").is_some() {
            return 0;
        }
        // Empty start is the exception: prep is then only the
        // font scan, which finishes well before GL even niced,
        // and interleaved A/B under saturation measured empty
        // editable ~24% *worse* un-niced (GL contention with
        // nothing to gain). With a document to parse/prewarm,
        // prep is the long pole and starvation dominates.
        if has_initial_doc && system_saturated() {
            0
        } else {
            10
        }
    }

    /// Is the machine already CPU-saturated? Linux
    /// `/proc/loadavg` gives the 1-minute load and the
    /// instantaneous runnable-thread count; either far exceeding
    /// the CPU count means a niced critical-path thread would
    /// queue behind unrelated work. Elsewhere (or unreadable)
    /// assume idle and keep the v15 behaviour.
    fn system_saturated() -> bool {
        let Ok(text) = std::fs::read_to_string("/proc/loadavg") else {
            return false;
        };
        let mut fields = text.split_whitespace();
        let load1: f64 = fields.next().and_then(|f| f.parse().ok()).unwrap_or(0.0);
        // Fourth field is "runnable/total".
        let runnable: usize = fields
            .nth(2)
            .and_then(|f| f.split('/').next())
            .and_then(|f| f.parse().ok())
            .unwrap_or(0);
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        // Twice the CPU count, not once: at moderate load
        // (load1 ~ cores) interleaved A/B still favoured the
        // nice (GL segment gain outweighs prep delay, prep
        // finishing around GL anyway); only under heavy
        // saturation (load1/runnable ~2-4x cores, e.g. four
        // parallel builds) did prep starvation dominate.
        runnable > 2 * cores || load1 > 2.0 * cores as f64
    }

    fn prepare(
        arg: Option<PathBuf>,
        extra_files: Vec<PathBuf>,
        on_prep_thread: bool,
    ) -> Prepared {
        startup_prof::mark("prep_start");
        // Priority grading (v15). Yielding CPU to the main
        // thread's window/GL creation matters on a software GL
        // stack (llvmpipe), where context creation is itself
        // multi-threaded CPU work: measured GL segment 139 ms
        // alone vs 318 ms under prep contention on 4 vCPU.
        // But for a large initial document prep is the critical
        // path (parse + stats + prewarm outlast GL), and nicing
        // the whole prep thread just stretches first frame.
        // So: small/empty start — nice the prep thread (font
        // scan and parse chunks inherit it); large document
        // (>= 132 KiB, where prep starts exceeding GL) — prep
        // keeps normal priority and only the font-scan thread
        // (pure background, ~20-80 ms) is niced.
        // OPENMD_PREP_NO_NICE=1 forces no deprioritization
        // anywhere (A/B measurement knob).
        let (large_doc, has_initial_doc) = {
            const LARGE_DOC_BYTES: u64 = 132 * 1024;
            let file_large = |path: &std::path::Path| {
                std::fs::metadata(path)
                    .map(|m| m.is_file() && m.len() >= LARGE_DOC_BYTES)
                    .unwrap_or(false)
            };
            let (initial_large, initial_doc) = match &arg {
                // A nonexistent path or a folder is not a document
                // prep load (load fails fast / only scans a tree),
                // so it keeps the empty-start nice behaviour.
                Some(path) => (file_large(path), path.is_file()),
                // Session restore may reopen a large last file —
                // only when restore is actually enabled.
                None => {
                    let cfg = config::load_config();
                    let last = cfg.restore_session.then_some(cfg.last_file).flatten();
                    let large = last
                        .as_deref()
                        .map(|f| file_large(std::path::Path::new(f)))
                        .unwrap_or(false);
                    let doc = last
                        .as_deref()
                        .map(|f| std::path::Path::new(f).is_file())
                        .unwrap_or(false);
                    (large, doc)
                }
            };
            (
                initial_large || extra_files.iter().any(|p| file_large(p)),
                initial_doc || extra_files.iter().any(|p| p.is_file()),
            )
        };
        let nice = prep_nice(has_initial_doc);
        startup_prof::mark(&format!("prep_nice {nice}"));
        if on_prep_thread && !large_doc && nice > 0 {
            // Only on the prep thread — the inline fallback
            // runs on the UI thread and must not deprioritize it.
            deprioritize_current_thread(nice);
        }
        // The font scan and the app construction are independent,
        // so they run side by side: with a large initial file the
        // app side (read + parse + stats) outlasts GL creation,
        // and serialising the ~20 ms font scan in front of it
        // would add straight onto the first frame. Spawn failure
        // falls back to scanning inline after the app is built.
        // A scan panic (malformed font file, exotic directory
        // tree) degrades to the embedded subsets instead of
        // taking the whole startup down with it.
        fn scan_fonts_or_empty() -> cjk_fonts::ScannedFonts {
            match std::panic::catch_unwind(cjk_fonts::scan_fonts) {
                Ok(fonts) => fonts,
                Err(_) => {
                    eprintln!(
                        "openmd: font scan failed; continuing with embedded fonts"
                    );
                    cjk_fonts::ScannedFonts::empty()
                }
            }
        }
        let font_scan = std::thread::Builder::new()
            .name("openmd-font-scan".to_string())
            // Match the main thread's 8 MiB: font parsing walks
            // collection tables recursively, and the 2 MiB default
            // for spawned threads is a needless overflow risk.
            .stack_size(8 << 20)
            .spawn(move || {
                // Large document: prep itself keeps normal
                // priority (it is the critical path), but the
                // font scan is background work that must not
                // starve GL creation — nice only this thread.
                // (Small start: it inherits the prep thread's
                // lowered priority already.)
                if large_doc && nice > 0 {
                    deprioritize_current_thread(nice);
                }
                scan_fonts_or_empty()
            })
            .ok();
        let mut app = OpenMdApp::new_prepared(arg);
        let mut extra: Vec<OpenMdApp> = extra_files
            .into_iter()
            .map(|path| {
                let mut win = OpenMdApp::new_blank();
                if path.is_dir() {
                    win.load_folder(path);
                } else {
                    win.load_file(path);
                }
                win
            })
            .collect();
        let fonts = match font_scan {
            Some(handle) => match handle.join() {
                Ok(fonts) => fonts,
                // scan_fonts_or_empty already catches scan panics;
                // anything escaping to here still degrades to the
                // embedded subsets rather than aborting startup.
                Err(_) => {
                    eprintln!(
                        "openmd: font scan thread failed; continuing with embedded fonts"
                    );
                    cjk_fonts::ScannedFonts::empty()
                }
            },
            None => scan_fonts_or_empty(),
        };
        // Highlight the first code blocks into the cache while
        // GL creation is still running on the main thread: the
        // first syntect highlight for a language costs ~40 ms
        // and used to land on the first frame. Only for
        // documents up to 1 MB — there prep finishes well
        // before GL, so this is free; for a large document prep
        // is the critical path and the first viewport is
        // virtualized (code may not even be visible), so it
        // keeps the lazy load.
        if app.text.len() <= 1024 * 1024 {
            render::prewarm_code_highlights(&mut app);
        }
        for win in &mut extra {
            if win.text.len() <= 1024 * 1024 {
                render::prewarm_code_highlights(win);
            }
        }
        startup_prof::mark("prep_done");
        Prepared { fonts, app, extra }
    }
    struct Prepared {
        fonts: cjk_fonts::ScannedFonts,
        app: OpenMdApp,
        extra: Vec<OpenMdApp>,
    }
    // Clone the paths for the thread so a spawn failure can
    // still prepare inline in the creation callback.
    let prep = std::thread::Builder::new()
        .name("openmd-startup-prep".to_string())
        // Match the main thread's 8 MiB stack: the initial file
        // parse (deeply nested lists/quotes/TeX recurses) used to
        // run there, and the 2 MiB spawned-thread default would
        // overflow — an abort resume_unwind cannot catch — on
        // documents the main thread handled fine.
        .stack_size(8 << 20)
        .spawn({
            let arg = arg.clone();
            let extra_files = extra_files.clone();
            move || prepare(arg, extra_files, true)
        })
        .ok();
    // D-70: on Linux/X11, winit loads libxkbcommon-x11 via
    // xkbcommon-dl and panics when it is missing. Detect that
    // up front and exit with a readable message instead.
    // Wayland sessions do not need the X11 library.
    #[cfg(target_os = "linux")]
    {
        let wayland = std::env::var_os("WAYLAND_DISPLAY")
            .is_some_and(|v| !v.is_empty());
        let x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
        if x11 && !wayland {
            let loadable = ["libxkbcommon-x11.so.0", "libxkbcommon-x11.so"]
                .iter()
                .any(|name| spell::dlopen_library(name).is_some());
            if !loadable {
                eprintln!(
                    "openmd: cannot start: libxkbcommon-x11.so.0 was not found.\n\
                     OpenMD needs it for keyboard handling on X11.\n\
                     Install it (Debian/Ubuntu: sudo apt install libxkbcommon-x11-0; \
                     Fedora: sudo dnf install libxkbcommon-x11; \
                     Arch: sudo pacman -S libxkbcommon-x11), \
                     or run under Wayland."
                );
                std::process::exit(1);
            }
        }
    }
    startup_prof::mark("before_run_native");
    let result = eframe::run_native(
        "OpenMD",
        options,
        Box::new(move |cc| {
            // Reached only after winit window + GL context + painter init.
            startup_prof::mark("create_enter");
            let Prepared {
                fonts,
                mut app,
                extra,
            } = match prep {
                Some(handle) => match handle.join() {
                    Ok(prepared) => prepared,
                    // A prep panic is a startup bug either way;
                    // surface it exactly as the old inline code
                    // would have.
                    Err(panic) => std::panic::resume_unwind(panic),
                },
                None => prepare(arg, extra_files, false),
            };
            startup_prof::mark("prep_join_done");
            cjk_fonts::install_scanned(&cc.egui_ctx, fonts);
            app.apply_startup_theme(&cc.egui_ctx);
            startup_prof::mark("app_new_done");
            let mut root = RootApp::with_extra(app, extra);
            // Become the receiving instance (v18): later
            // launches hand their files to this process. The
            // listener callback only queues + wakes the UI; the
            // answer goes back after the windows are opened.
            if receive_launches {
                let (tx, rx) = std::sync::mpsc::channel();
                let ctx = cc.egui_ctx.clone();
                root._instance_listener = instance::Listener::bind_app(move |paths, answer| {
                    let _ = tx.send((paths, answer));
                    ctx.request_repaint();
                });
                if root._instance_listener.is_some() {
                    root.instance_rx = Some(rx);
                }
            }
            // Bind failure releases the instance lock: holding
            // it with no listener would make every later launch
            // wait out the claim budget forwarding to nobody.
            root._app_lock = instance::retain_lock_if_listening(
                app_lock,
                root._instance_listener.is_some(),
            );
            Ok(Box::new(root) as Box<dyn eframe::App>)
        }),
    );
    match result {
        Ok(()) => Ok(()),
        Err(e) => {
            eprintln!("openmd: cannot start the GUI: {e}");
            std::process::exit(1);
        }
    }
}

/// True when an export target is stdout (`-`).
fn is_stdout_target(out: &std::path::Path) -> bool {
    out.as_os_str() == "-"
}

/// True when any requested export writes to stdout. In a combined
/// export (`--export-html=- --export-pdf=out.pdf`) the file
/// outputs' "Exported …" notices must then go to stderr, or they
/// land inside the HTML/PDF stream on stdout.
fn any_stdout_output(
    html: Option<&PathBuf>,
    pdf: Option<&PathBuf>,
    png: Option<&PathBuf>,
    pandoc: &[(String, String, PathBuf)],
) -> bool {
    [html, pdf, png]
        .into_iter()
        .flatten()
        .any(|out| is_stdout_target(out))
        || pandoc.iter().any(|(_, _, out)| is_stdout_target(out))
}

/// Write one "Exported …" notice: stdout normally, stderr when
/// any output in the run targets stdout (see `any_stdout_output`).
/// Write errors are ignored — a notice must never panic the
/// export (the `println!` this replaced panicked on EPIPE).
fn write_exported_notice(
    stdout: &mut dyn std::io::Write,
    stderr: &mut dyn std::io::Write,
    any_stdout: bool,
    label: &str,
    out: &std::path::Path,
) {
    let sink: &mut dyn std::io::Write = if any_stdout { stderr } else { stdout };
    let _ = writeln!(sink, "Exported {label} to {}", out.display());
}

/// Outcome of writing an export payload to stdout.
#[derive(Debug)]
enum StdoutWrite {
    Ok,
    /// The reader closed the pipe early (`| head`): a clean exit,
    /// not an error — and never the `print!` panic (exit 101).
    BrokenPipe,
    Failed(std::io::Error),
}

fn write_stdout_to<W: std::io::Write>(sink: &mut W, data: &[u8]) -> StdoutWrite {
    match sink.write_all(data).and_then(|()| sink.flush()) {
        Ok(()) => StdoutWrite::Ok,
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => StdoutWrite::BrokenPipe,
        Err(e) => StdoutWrite::Failed(e),
    }
}

/// Write an export payload to the real stdout, exiting cleanly
/// (0) on a broken pipe and 1 on any other write failure.
fn write_stdout_or_exit(data: &[u8]) {
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    match write_stdout_to(&mut lock, data) {
        StdoutWrite::Ok => {}
        StdoutWrite::BrokenPipe => std::process::exit(0),
        StdoutWrite::Failed(e) => {
            eprintln!("openmd: cannot write to stdout: {e}");
            std::process::exit(1);
        }
    }
}

/// Headless export: read the input (file, or stdin for `-`), parse
/// it, write the requested outputs (files, or stdout for an output
/// of `-`), and exit without opening a window.
fn run_headless_export(
    path: PathBuf,
    export_html: Option<PathBuf>,
    export_pdf: Option<PathBuf>,
    export_png: Option<PathBuf>,
    export_pandoc: Vec<(String, String, PathBuf)>,
) -> eframe::Result<()> {
    use std::io::Read;
    let stdin_input = path.as_os_str() == "-";
    // Fail fast on a missing Pandoc, before writing any other
    // output, with instructions the user can act on.
    if !export_pandoc.is_empty() && !pandoc::pandoc_available() {
        eprintln!(
            "openmd: Pandoc is not installed (needed for {}). \
             Install Pandoc >= 2.0 — Ubuntu/Debian: `sudo apt install pandoc`, \
             macOS: `brew install pandoc`, Windows: `choco install pandoc`, \
             or https://pandoc.org/installing.html — or set \
             OPENMD_PANDOC=/path/to/pandoc, then retry.",
            export_pandoc
                .iter()
                .map(|(_, ext, _)| format!("--export-{ext}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        std::process::exit(1);
    }
    // Same decoding as the GUI: UTF-8 / BOM / UTF-16 / GBK input
    // exports instead of failing with a UTF-8 error.
    let bytes = if stdin_input {
        let mut buf = Vec::new();
        match std::io::stdin().lock().read_to_end(&mut buf) {
            Ok(_) => buf,
            Err(e) => {
                eprintln!("openmd: cannot read stdin: {e}");
                std::process::exit(2);
            }
        }
    } else {
        match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) => {
                eprintln!("openmd: cannot read {}: {}", path.display(), e);
                std::process::exit(2);
            }
        }
    };
    let (text, _enc, warning) = crate::util::decode_document_report(&bytes);
    if let Some(w) = warning {
        // Never silently export mojibake: a legacy file in an
        // unsupported encoding (Shift_JIS/Big5/EUC-KR/Latin-1 …)
        // fell through to GB18030 decoding.
        eprintln!(
            "openmd: warning: {} looks like {} encoding, which OpenMD does not support; decoded as GBK, the export may contain garbled text",
            if stdin_input { "stdin".to_string() } else { path.display().to_string() },
            w.suspected
        );
    }
    // Headless export honours the saved theme. Extension syntax
    // always renders (R3 F-34): the editor's new-install default
    // is all six on (D-01), and a legacy config file that omits
    // the switches deserializes them off, which made CLI exports
    // print ==highlight== / H~2~O / E=mc^2^ literally while the
    // editor rendered them.
    let config = config::load_config();
    let ext = openmd_markdown::Extensions::all_enabled();
    let parsed = openmd_markdown::parse(&text, &ext);
    let title = if stdin_input {
        // No file name: the first H1 names the document, like the
        // GUI's untitled-document title.
        parsed
            .blocks
            .iter()
            .find(|b| matches!(b.kind, openmd_markdown::BlockKind::Heading(1)))
            .map(|b| {
                b.spans
                    .iter()
                    .map(|sp| sp.text.as_str())
                    .collect::<String>()
                    .trim()
                    .to_string()
            })
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "Untitled".to_string())
    } else {
        path.file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Untitled".to_string())
    };
    // Relative images resolve against the document directory; for
    // stdin that is the working directory the pipe was launched in.
    let doc_dir: Option<PathBuf> = if stdin_input {
        std::env::current_dir().ok()
    } else {
        path.parent().map(|p| p.to_path_buf())
    };
    let tokens = theme::theme_by_name(&config.theme);
    let is_stdout = |out: &PathBuf| is_stdout_target(out);
    // Decided up front, before any output is written: in a
    // combined export the file outputs' notices go to stderr so
    // they cannot pollute the one stdout stream, whichever order
    // the outputs run in.
    let any_stdout = any_stdout_output(
        export_html.as_ref(),
        export_pdf.as_ref(),
        export_png.as_ref(),
        &export_pandoc,
    );
    let check_target = |out: &PathBuf| {
        if !stdin_input && !is_stdout(out) && export::same_file_path(&path, out) {
            eprintln!("openmd: export target {} is the source document itself", out.display());
            std::process::exit(1);
        }
    };
    // Binary outputs to stdout go through a temp file (the export
    // engines write files), then stream to stdout; the usual
    // "Exported …" line is suppressed so stdout stays pure.
    let emit_file = |out: &PathBuf, label: &str, produce: &dyn Fn(&PathBuf) -> Result<Vec<String>, String>| {
        if is_stdout(out) {
            let dir = config::private_temp_dir("openmd-export");
            let _ = std::fs::create_dir_all(&dir);
            let tmp = dir.join(format!(
                "stdout-{}-{}.{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0),
                label.to_ascii_lowercase()
            ));
            match produce(&tmp) {
                Ok(warnings) => {
                    for w in warnings {
                        eprintln!("openmd: warning: {w}");
                    }
                    let data = std::fs::read(&tmp).unwrap_or_default();
                    let _ = std::fs::remove_file(&tmp);
                    write_stdout_or_exit(&data);
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    eprintln!("openmd: {label} export failed: {e}");
                    std::process::exit(1);
                }
            }
        } else {
            match produce(out) {
                Ok(warnings) => {
                    for w in warnings {
                        eprintln!("openmd: warning: {w}");
                    }
                    write_exported_notice(
                        &mut std::io::stdout(),
                        &mut std::io::stderr(),
                        any_stdout,
                        label,
                        out,
                    );
                }
                Err(e) => {
                    eprintln!("openmd: {label} export failed: {e}");
                    std::process::exit(1);
                }
            }
        }
    };
    if let Some(out) = export_html {
        check_target(&out);
        let opts = openmd_markdown::HtmlExportOptions {
            sanitize_html: config.html_sanitize,
            lang: config.language.clone(),
            viewport: true,
            // CLI export is the styled path: MathML, with
            // auto-numbering per the Math setting.
            math_svg: false,
            math_auto_number: config.math_auto_number == "auto",
        };
        let css = export::html_export_css(&tokens, &config);
        if is_stdout(&out) {
            let html = export::export_html_doc_with_options(
                &title, &text, &ext, &css, &opts, &tokens, true,
            );
            // Nominal output path for image rewriting (assets /
            // relative srcs resolve against the working directory).
            // The stem is sanitised: for stdin input `title` is the
            // first H1 verbatim and may contain `/` or `../`, which
            // must not steer the nominal path (or the assets folder
            // derived from it) outside the working directory.
            let stem =
                app::sanitize_file_stem(&title).unwrap_or_else(|| "Untitled".to_string());
            let nominal = doc_dir
                .clone()
                .unwrap_or_default()
                .join(format!("{stem}.html"));
            let (html, warnings) = export::rewrite_html_images(
                &html,
                doc_dir.as_deref(),
                parsed.front_matter.root_url.as_deref(),
                &nominal,
                export::HtmlImageMode::from_config(&config.html_image_mode),
            );
            for w in warnings {
                eprintln!("openmd: warning: {w}");
            }
            write_stdout_or_exit(html.as_bytes());
        } else {
            match export::export_html_file(
                &title, &text, &ext, &css, &parsed,
                doc_dir.as_deref(), &out,
                export::HtmlImageMode::from_config(&config.html_image_mode), &opts, &tokens, true,
            ) {
                Ok(warnings) => {
                    for w in warnings {
                        eprintln!("openmd: warning: {w}");
                    }
                }
                Err(e) => {
                    eprintln!("openmd: cannot write {}: {}", out.display(), e);
                    std::process::exit(1);
                }
            }
            write_exported_notice(
                &mut std::io::stdout(),
                &mut std::io::stderr(),
                any_stdout,
                "HTML",
                &out,
            );
        }
    }
    if let Some(out_path) = export_pdf {
        check_target(&out_path);
        let opts = export::PdfOptions {
            doc_dir: doc_dir.clone(),
            theme: tokens.clone(),
            include_styles: config.pdf_include_styles,
            page_size: config.pdf_page_size.clone(),
            margin_mm: config.pdf_margin_mm,
            page_numbers: config.pdf_page_numbers,
            header: config.pdf_header.clone(),
            footer: config.pdf_footer.clone(),
            ..Default::default()
        };
        emit_file(&out_path, "PDF", &|target| {
            export::export_pdf_doc_cancellable(&title, &parsed, target, &opts, None, None)
                .map(|w| w.into_iter().collect())
        });
    }
    if let Some(out_path) = export_png {
        check_target(&out_path);
        emit_file(&out_path, "PNG", &|target| {
            export::export_png_doc(&parsed, target, doc_dir.as_deref(), &tokens).map(|_| Vec::new())
        });
    }
    for (writer, ext_name, out_path) in &export_pandoc {
        check_target(out_path);
        let label = ext_name.to_ascii_uppercase();
        emit_file(out_path, &label, &|target| {
            pandoc::export_via_pandoc_with_options(
                &parsed,
                &title,
                writer,
                target,
                doc_dir.as_deref(),
                config.html_sanitize,
            )
        });
    }
    Ok(())
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<std::ffi::OsString> {
        v.iter().map(|s| std::ffi::OsString::from(s)).collect()
    }

    #[test]
    fn help_and_version() {
        assert_eq!(parse_cli(&args(&["--help"])), Ok(Cli::Help));
        assert_eq!(parse_cli(&args(&["-h"])), Ok(Cli::Help));
        assert_eq!(parse_cli(&args(&["--version"])), Ok(Cli::Version));
        assert_eq!(parse_cli(&args(&["-V"])), Ok(Cli::Version));
        assert_eq!(parse_cli(&args(&["--check-update"])), Ok(Cli::CheckUpdate));
    }

    #[test]
    fn multiple_files_all_kept_in_order() {
        assert_eq!(
            parse_cli(&args(&["a.md", "b.md", "c.md"])),
            Ok(Cli::Open {
                files: vec![
                    PathBuf::from("a.md"),
                    PathBuf::from("b.md"),
                    PathBuf::from("c.md"),
                ],
                new_instance: false,
            })
        );
        assert_eq!(parse_cli(&args(&[])), Ok(Cli::Open { files: Vec::new(), new_instance: false }));
        // `--` lets a dash-named file through as a positional.
        assert_eq!(
            parse_cli(&args(&["--", "--weird.md"])),
            Ok(Cli::Open {
                files: vec![PathBuf::from("--weird.md")],
                new_instance: false,
            })
        );
    }

    #[test]
    fn new_instance_flag() {
        assert_eq!(
            parse_cli(&args(&["-n", "a.md"])),
            Ok(Cli::Open {
                files: vec![PathBuf::from("a.md")],
                new_instance: true,
            })
        );
        assert_eq!(
            parse_cli(&args(&["--new-instance"])),
            Ok(Cli::Open {
                files: Vec::new(),
                new_instance: true,
            })
        );
        // Not combinable with exports or the special modes.
        assert!(parse_cli(&args(&["-n", "--export-html", "o.html", "in.md"])).is_err());
        assert!(parse_cli(&args(&["-n", "--help"])).is_err());
        // After `--` it is a file name again.
        assert_eq!(
            parse_cli(&args(&["--", "-n"])),
            Ok(Cli::Open {
                files: vec![PathBuf::from("-n")],
                new_instance: false,
            })
        );
    }

    #[test]
    fn unknown_option_is_an_error_not_a_filename() {
        let err = parse_cli(&args(&["--frobnicate"])).unwrap_err();
        assert!(err.contains("unknown option"), "{err}");
        assert!(parse_cli(&args(&["--export-html"])).is_err());
    }

    #[test]
    fn export_mode() {
        assert_eq!(
            parse_cli(&args(&["--export-html", "out.html", "in.md"])),
            Ok(Cli::Export {
                html: Some(PathBuf::from("out.html")),
                pdf: None,
                png: None,
                pandoc: Vec::new(),
                file: PathBuf::from("in.md"),
            })
        );
        // Two inputs with an export flag is an error, not a silent drop.
        assert!(parse_cli(&args(&["--export-pdf", "o.pdf", "a.md", "b.md"])).is_err());
        assert_eq!(
            parse_cli(&args(&["--export-png", "out.png", "in.md"])),
            Ok(Cli::Export {
                html: None,
                pdf: None,
                png: Some(PathBuf::from("out.png")),
                pandoc: Vec::new(),
                file: PathBuf::from("in.md"),
            })
        );
        assert!(parse_cli(&args(&["--export-png"])).is_err());
    }

    #[test]
    fn version_comparison() {
        assert!(version_is_newer("v13.1.0", "13.0.0"));
        assert!(version_is_newer("13.0.1", "13.0.0"));
        assert!(version_is_newer("v14.0.0", "13.9.9"));
        assert!(!version_is_newer("v13.0.0", "13.0.0"));
        assert!(!version_is_newer("v12.9.9", "13.0.0"));
        assert!(!version_is_newer("", "13.0.0"));
        assert!(!version_is_newer("garbage", "13.0.0"));
        // Uppercase V prefix is a version prefix too.
        assert!(version_is_newer("V13.1.0", "13.0.0"));
        assert!(!version_is_newer("V13.0.0", "13.0.0"));
    }

    #[test]
    fn special_flags_reject_combinations() {
        // Used to return immediately, swallowing the rest.
        assert!(parse_cli(&args(&["a.md", "--check-update"])).is_err());
        assert!(parse_cli(&args(&["--check-update", "a.md"])).is_err());
        assert!(parse_cli(&args(&["--check-update", "--frobnicate"])).is_err());
        assert!(parse_cli(&args(&["--help", "--version"])).is_err());
        assert!(parse_cli(&args(&["--version", "--check-update"])).is_err());
        assert!(parse_cli(&args(&["--help", "a.md"])).is_err());
        assert!(parse_cli(&args(&["--export-html", "o.html", "--help", "in.md"])).is_err());
        // Repeating the same flag is harmless.
        assert_eq!(parse_cli(&args(&["--help", "--help"])), Ok(Cli::Help));
    }

    #[test]
    fn export_value_validation_and_equals_form() {
        // `--help` is not silently taken as the output file name.
        assert!(parse_cli(&args(&["--export-html", "--help", "in.md"])).is_err());
        assert!(parse_cli(&args(&["--export-html", "--frobnicate", "in.md"])).is_err());
        // Equals form, including a dash-led output name.
        assert_eq!(
            parse_cli(&args(&["--export-html=out.html", "in.md"])),
            Ok(Cli::Export {
                html: Some(PathBuf::from("out.html")),
                pdf: None,
                png: None,
                pandoc: Vec::new(),
                file: PathBuf::from("in.md"),
            })
        );
        assert!(parse_cli(&args(&["--export-html=", "in.md"])).is_err());
        assert!(parse_cli(&args(&["--export-html=-x.html", "in.md"])).is_ok());
        // Duplicate export flag and missing input are errors.
        assert!(parse_cli(&args(&[
            "--export-html", "a.html", "--export-html", "b.html", "in.md"
        ]))
        .is_err());
        assert!(parse_cli(&args(&["--export-html", "a.html"])).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_filename_is_a_path_not_a_panic() {
        use std::os::unix::ffi::OsStringExt;
        let name = std::ffi::OsString::from_vec(vec![b'b', 0xFF, b'.', b'm', b'd']);
        assert_eq!(
            parse_cli(std::slice::from_ref(&name)),
            Ok(Cli::Open {
                files: vec![PathBuf::from(&name)],
                new_instance: false,
            })
        );
        // Also as an export output path.
        let cli = parse_cli(&[
            std::ffi::OsString::from("--export-html"),
            name.clone(),
            std::ffi::OsString::from("in.md"),
        ])
        .unwrap();
        assert!(
            matches!(cli, Cli::Export { html: Some(ref h), .. } if h == &PathBuf::from(&name))
        );
    }

    #[test]
    fn pandoc_export_flags() {
        assert_eq!(
            parse_cli(&args(&["--export-docx", "out.docx", "in.md"])),
            Ok(Cli::Export {
                html: None,
                pdf: None,
                png: None,
                pandoc: vec![(
                    "docx".to_string(),
                    "docx".to_string(),
                    PathBuf::from("out.docx")
                )],
                file: PathBuf::from("in.md"),
            })
        );
        // Extension and writer spellings both work; combining with
        // HTML and using the = form works too.
        let cli = parse_cli(&args(&[
            "--export-html=o.html",
            "--export-tex=o.tex",
            "--export-mediawiki=o.wiki",
            "in.md",
        ]))
        .unwrap();
        assert!(matches!(
            cli,
            Cli::Export { ref pandoc, .. }
                if pandoc.len() == 2 && pandoc[0].0 == "latex" && pandoc[1].0 == "mediawiki"
        ));
        // Same writer twice (even via the alias) is an error.
        assert!(parse_cli(&args(&[
            "--export-tex=a.tex", "--export-latex=b.tex", "in.md"
        ]))
        .is_err());
        assert!(parse_cli(&args(&["--export-docx"])).is_err());
        assert!(parse_cli(&args(&["--export-frobnicate", "o.x", "in.md"])).is_err());
    }

    #[test]
    fn stdin_stdout_export() {
        // Input `-` = stdin, output `-` = stdout.
        assert_eq!(
            parse_cli(&args(&["--export-html=-", "-"])),
            Ok(Cli::Export {
                html: Some(PathBuf::from("-")),
                pdf: None,
                png: None,
                pandoc: Vec::new(),
                file: PathBuf::from("-"),
            })
        );
        assert!(parse_cli(&args(&["--export-docx", "-", "-"])).is_ok());
        // Two stdout outputs would interleave: error.
        assert!(parse_cli(&args(&["--export-html=-", "--export-pdf=-", "in.md"])).is_err());
        // Stdin without an export flag is an actionable error.
        let err = parse_cli(&args(&["-"])).unwrap_err();
        assert!(err.contains("stdin"), "{err}");
    }

    #[test]
    fn combined_export_notices_avoid_stdout() {
        // `--export-html=- --export-pdf=out.pdf`: the PDF notice
        // must not land in the HTML stream on stdout, whichever
        // output runs first.
        let html = PathBuf::from("-");
        let pdf = PathBuf::from("out.pdf");
        assert!(any_stdout_output(Some(&html), Some(&pdf), None, &[]));
        assert!(any_stdout_output(None, None, None, &[(
            "docx".into(),
            "docx".into(),
            PathBuf::from("-"),
        )]));
        assert!(!any_stdout_output(
            Some(&PathBuf::from("out.html")),
            Some(&pdf),
            None,
            &[]
        ));
        assert!(!any_stdout_output(None, None, None, &[]));

        // Combined run: stdout carries only the payload.
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        assert!(matches!(
            write_stdout_to(&mut stdout, b"<html>doc</html>"),
            StdoutWrite::Ok
        ));
        write_exported_notice(&mut stdout, &mut stderr, true, "PDF", &pdf);
        assert_eq!(stdout, b"<html>doc</html>");
        assert_eq!(stderr, b"Exported PDF to out.pdf\n");
        // File-only run: the notice stays on stdout as before.
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        write_exported_notice(&mut stdout, &mut stderr, false, "PDF", &pdf);
        assert_eq!(stdout, b"Exported PDF to out.pdf\n");
        assert!(stderr.is_empty());
    }

    #[test]
    fn stdout_broken_pipe_is_clean_not_panic() {
        struct BrokenPipe;
        impl std::io::Write for BrokenPipe {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        // `openmd --export-html=- in.md | head -c 10`: classified
        // as a clean exit, where `print!` used to panic (101).
        assert!(matches!(
            write_stdout_to(&mut BrokenPipe, b"<html>..."),
            StdoutWrite::BrokenPipe
        ));
        struct Failing;
        impl std::io::Write for Failing {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(matches!(
            write_stdout_to(&mut Failing, b"x"),
            StdoutWrite::Failed(_)
        ));
    }

    #[test]
    fn release_tag_validation() {
        let ok = serde_json::json!({"tag_name": "v13.1.0"});
        assert_eq!(release_tag(&ok), Ok("v13.1.0"));
        let ok = serde_json::json!({"tag_name": "V13.1.0"});
        assert_eq!(release_tag(&ok), Ok("V13.1.0"));
        // Missing / malformed tags are a failed check, not "latest".
        assert!(release_tag(&serde_json::json!({})).is_err());
        assert!(release_tag(&serde_json::json!({"tag_name": ""})).is_err());
        assert!(release_tag(&serde_json::json!({"tag_name": 13})).is_err());
        assert!(release_tag(&serde_json::json!({"tag_name": "garbage"})).is_err());
        assert!(release_tag(&serde_json::json!({"message": "Not Found"})).is_err());
    }
}
