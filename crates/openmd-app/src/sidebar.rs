//! Sidebar: Files tree (natural sort, new/rename/delete) and Outline.

use crate::app::{OpenMdApp, SidebarTab, TextFieldOwner};
use crate::util::natural_cmp;
use egui::{RichText, Sense, Ui};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// One row of the file tree.
#[derive(Debug, Clone)]
pub struct TreeEntry {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
}

const MD_EXTS: [&str; 10] = crate::fileindex::MARKDOWN_EXTS;

/// Would egui show the vertical bar for this content?
/// Same criterion as its `content_is_too_large`.
pub fn sidebar_bar_show(content_h: f32, inner_h: f32) -> bool {
    inner_h < content_h
}

/// Snap a sidebar ScrollArea's bar-visibility animation
/// (R15 D-146): egui fades the handle in over the 0.15 s
/// style animation time when the panel content first
/// appears at the end of the open slide, which read as
/// an ~8 px right-edge overshoot-and-settle
/// (239 -> 237 -> 236 -> 234 -> 231) and kept the
/// content width growing after the slide finished.
/// Pre-seeding the same animation ids with a zero
/// duration, in the same `ui` the ScrollArea will use,
/// lands the handle (and the allocated bar width) in
/// one frame.
///
/// The snapped value must be the *real* show state
/// (dyn4 F R4-02): forcing `v = true` every frame made
/// short content oscillate forever — the ScrollArea
/// animated the factor back toward false (requesting a
/// repaint each frame, so the sidebar never idled) and
/// the snap reset it to true next frame, allocating a
/// phantom bar width over content that fits. The real
/// state is measured from the previous frame's
/// ScrollArea output (`store_sidebar_bar_show`); before
/// the first measurement it defaults to shown, keeping
/// the D-146 first-frame behaviour for long content,
/// and a short list is corrected on its second frame.
fn snap_sidebar_bars(ui: &Ui, salt: &str) {
    let id = ui.make_persistent_id(egui::Id::new(salt));
    let show = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(id.with("openmd-bar-show")))
        .unwrap_or(true);
    ui.ctx().animate_bool_with_time(id.with("v"), show, 0.0);
    ui.ctx().animate_bool_with_time(id.with("h"), false, 0.0);
}

/// Record the measured bar-visibility for the next
/// frame's `snap_sidebar_bars` (see above). Content
/// height here is row-count driven, independent of the
/// allocated bar width, so the measured value is stable
/// and cannot flip-flop against the snap.
fn store_sidebar_bar_show<R>(
    ui: &Ui,
    salt: &str,
    out: &egui::scroll_area::ScrollAreaOutput<R>,
) {
    let id = ui.make_persistent_id(egui::Id::new(salt));
    let show = sidebar_bar_show(out.content_size.y, out.inner_rect.height());
    ui.ctx()
        .data_mut(|d| d.insert_temp(id.with("openmd-bar-show"), show));
}

fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| MD_EXTS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

/// Sidebar name order (Typora, r2): letter-starting names
/// first in natural order, digit-starting names after them
/// (alpha/beta/empty/gamma/long, then 01…05), case-folded.
pub fn name_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let digit = |s: &str| s.chars().next().is_some_and(|c| c.is_ascii_digit());
    digit(a)
        .cmp(&digit(b))
        .then_with(|| natural_cmp(&a.to_lowercase(), &b.to_lowercase()))
        .then_with(|| a.cmp(b))
}

/// Walk `folder` (depth-first, natural sort) into display-order
/// entries. Hidden files/dirs (`.`-prefixed) are skipped.
#[cfg(test)]
pub fn scan_folder(folder: &Path, expanded: &HashSet<PathBuf>) -> Vec<TreeEntry> {
    scan_folder_opts(folder, expanded, false, "")
}

/// `scan_folder` (test helper) with the file-tree options: `show_hidden`
/// includes dot-prefixed entries; a non-empty `glob` filter
/// (see `fileindex::glob_match`) walks the whole tree and keeps
/// matching files plus their ancestor directories, ignoring the
/// expanded set so matches in collapsed folders are found.
pub fn scan_folder_opts(
    folder: &Path,
    expanded: &HashSet<PathBuf>,
    show_hidden: bool,
    glob: &str,
) -> Vec<TreeEntry> {
    let mut out = Vec::new();
    let filtering = !glob.trim().is_empty();
    // Hard budget: a glob filter re-walks the tree per keystroke,
    // so visited entries and returned rows are both capped.
    let mut budget = MAX_SCAN_VISITED;
    scan_dir(
        folder,
        folder,
        0,
        expanded,
        show_hidden,
        if filtering { Some(glob.trim()) } else { None },
        &mut out,
        &mut budget,
    );
    out.truncate(MAX_TREE_ENTRIES);
    out
}

/// Caps for file-tree scans (glob filtering re-walks per keystroke).
pub const MAX_SCAN_VISITED: usize = 20_000;
pub const MAX_TREE_ENTRIES: usize = 5_000;

fn scan_dir(
    root: &Path,
    dir: &Path,
    depth: usize,
    expanded: &HashSet<PathBuf>,
    show_hidden: bool,
    glob: Option<&str>,
    out: &mut Vec<TreeEntry>,
    budget: &mut usize,
) {
    if *budget == 0 || out.len() >= MAX_TREE_ENTRIES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            show_hidden
                || !p
                    .file_name()
                    .map(|n| n.to_string_lossy().starts_with('.'))
                    .unwrap_or(false)
        })
        .collect();
    paths.sort_by(|a, b| {
        let ad = a.is_dir();
        let bd = b.is_dir();
        bd.cmp(&ad).then_with(|| {
            name_cmp(
                &a.file_name().unwrap_or_default().to_string_lossy(),
                &b.file_name().unwrap_or_default().to_string_lossy(),
            )
        })
    });
    for p in paths {
        if *budget == 0 || out.len() >= MAX_TREE_ENTRIES {
            return;
        }
        *budget -= 1;
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let is_dir = p.is_dir();
        // Never descend through a symlinked directory: cycles
        // would loop/branch the walk. The link itself is listed.
        let is_symlink = std::fs::symlink_metadata(&p)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        match glob {
            None => {
                out.push(TreeEntry {
                    path: p.clone(),
                    name,
                    depth,
                    is_dir,
                });
                if is_dir && !is_symlink && expanded.contains(&p) && depth < 8 {
                    scan_dir(root, &p, depth + 1, expanded, show_hidden, None, out, budget);
                }
            }
            Some(pat) => {
                if is_dir {
                    if depth >= 8 || is_symlink {
                        continue;
                    }
                    // Keep the directory only when a descendant
                    // matches (scan into a scratch list first).
                    let mut sub = Vec::new();
                    scan_dir(root, &p, depth + 1, expanded, show_hidden, Some(pat), &mut sub, budget);
                    if !sub.is_empty() {
                        out.push(TreeEntry {
                            path: p.clone(),
                            name,
                            depth,
                            is_dir,
                        });
                        out.extend(sub);
                    }
                } else {
                    let rel = p
                        .strip_prefix(root)
                        .map(|r| r.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_else(|_| name.clone());
                    if crate::fileindex::glob_match(pat, &rel) {
                        out.push(TreeEntry {
                            path: p.clone(),
                            name,
                            depth,
                            is_dir,
                        });
                    }
                }
            }
        }
    }
}

/// Next keyboard selection in the file tree: move `delta` rows
/// from `current` (clamped, no wrap); with no/stale selection,
/// Down picks the first row and Up the last.
pub fn next_tree_selection(
    entries: &[TreeEntry],
    current: Option<&Path>,
    delta: isize,
) -> Option<PathBuf> {
    if entries.is_empty() {
        return None;
    }
    let idx = current.and_then(|c| entries.iter().position(|e| e.path == c));
    let next = match idx {
        Some(i) => (i as isize + delta).clamp(0, entries.len() as isize - 1) as usize,
        None => {
            if delta < 0 {
                entries.len() - 1
            } else {
                0
            }
        }
    };
    Some(entries[next].path.clone())
}

/// Outline filter: case-insensitive substring; empty matches all.
pub fn outline_matches(heading: &str, filter: &str) -> bool {
    let f = filter.trim().to_lowercase();
    f.is_empty() || heading.to_lowercase().contains(&f)
}

/// Middle-truncate `text` to at most `max_chars` characters with
/// an ellipsis, keeping the head and tail (paths keep their file
/// name visible). Short strings pass through unchanged.
pub fn truncate_middle(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars || max_chars < 5 {
        return text.to_string();
    }
    let head = (max_chars - 1) / 2;
    let tail = max_chars - 1 - head;
    let h: String = text.chars().take(head).collect();
    let t: String = text.chars().skip(count - tail).collect();
    format!("{h}…{t}")
}

/// One sidebar row: single line, ellipsis-truncated to the
/// sidebar width (a long heading / file name must never widen
/// the panel), full text on hover, highlight on hover/selection.
/// Returns the click response.

/// Files-tab display mode. Typora's sidebar has two tabs
/// (Files / Outline); the Files tab itself switches between
/// the article list (Ctrl+Shift+2), the file tree
/// (Ctrl+Shift+3) and in-folder search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilesMode {
    Articles,
    Tree,
    Search,
}

/// One article-list entry: a Markdown/text file anywhere under
/// the open folder, with the title/excerpt Typora shows.
#[derive(Debug, Clone)]
pub struct ArticleEntry {
    pub path: PathBuf,
    pub parent_name: String,
    pub stem: String,
    pub ext: String,
    pub title: String,
    pub excerpt: String,
    pub modified: Option<std::time::SystemTime>,
}

/// Scan `folder` recursively for article-list entries
/// (Markdown/text only, like the tree). Order is breadth by
/// depth then path, matching the reference list: root files
/// first, then subfolder files level by level.
pub fn scan_articles(folder: &Path, show_hidden: bool) -> Vec<ArticleEntry> {
    scan_articles_limit(folder, show_hidden, MAX_TREE_ENTRIES)
}

pub fn scan_articles_limit(
    folder: &Path,
    show_hidden: bool,
    limit: usize,
) -> Vec<ArticleEntry> {
    let mut found: Vec<(usize, PathBuf)> = Vec::new();
    let mut budget = MAX_SCAN_VISITED;
    scan_articles_dir(folder, 0, show_hidden, &mut found, &mut budget);
    found.sort_by(|a, b| {
        a.0.cmp(&b.0).then_with(|| {
            name_cmp(
                &a.1.file_name().unwrap_or_default().to_string_lossy(),
                &b.1.file_name().unwrap_or_default().to_string_lossy(),
            )
        })
    });
    found.truncate(limit.max(1));
    found
        .into_iter()
        .map(|(_, path)| article_entry(folder, path))
        .collect()
}

fn scan_articles_dir(
    dir: &Path,
    depth: usize,
    show_hidden: bool,
    out: &mut Vec<(usize, PathBuf)>,
    budget: &mut usize,
) {
    if *budget == 0 || depth > 8 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.filter_map(|e| e.ok()) {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let p = e.path();
        let hidden = p
            .file_name()
            .map(|n| n.to_string_lossy().starts_with('.'))
            .unwrap_or(false);
        if hidden && !show_hidden {
            continue;
        }
        let is_symlink = std::fs::symlink_metadata(&p)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        if p.is_dir() {
            if !is_symlink {
                scan_articles_dir(&p, depth + 1, show_hidden, out, budget);
            }
        } else if is_markdown(&p) {
            out.push((depth, p));
        }
    }
}

fn article_entry(root: &Path, path: PathBuf) -> ArticleEntry {
    let parent_name = path
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| root.display().to_string());
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    // Title/excerpt from the head of the file only; a huge file
    // must not be read whole for a list row.
    let head = read_head(&path, 8192);
    let (title, excerpt) = title_excerpt(&head);
    ArticleEntry {
        path,
        parent_name,
        stem,
        ext,
        title,
        excerpt,
        modified,
    }
}

fn read_head(path: &Path, max: usize) -> String {
    use std::io::Read;
    let mut buf = Vec::new();
    if let Ok(f) = std::fs::File::open(path) {
        let _ = f.take(max as u64).read_to_end(&mut buf);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// (title, excerpt) for an article row: the first heading is
/// the title, the first following prose line the excerpt.
/// Without a heading the first prose line is the title.
pub fn title_excerpt(text: &str) -> (String, String) {
    let mut title = String::new();
    let mut excerpt = String::new();
    let mut lines = text.lines().peekable();
    // YAML front matter: Typora's excerpt shows the `title:`
    // value, never the raw YAML (D-02).
    if lines.peek().is_some_and(|l| l.trim() == "---") {
        lines.next();
        for line in lines.by_ref() {
            let t = line.trim();
            if t == "---" || t == "..." {
                break;
            }
            if let Some(v) = t.strip_prefix("title:") {
                title = v.trim().trim_matches(['"', '\'']).to_string();
            }
        }
    }
    for line in lines {
        let t = line.trim();
        if t.is_empty() || t.starts_with("```") || t.starts_with("~~~") {
            continue;
        }
        // Table separator / horizontal rule rows carry no text.
        let bare = t.trim_matches('|').trim();
        if !bare.is_empty()
            && bare.chars().all(|c| matches!(c, '-' | ':' | '|' | ' '))
        {
            continue;
        }
        let body = t.trim_start_matches('>').trim_start();
        let clean = if let Some(h) = body.strip_prefix('#') {
            strip_markup(h.trim_start_matches('#').trim())
        } else {
            // List markers are not excerpt text.
            let mut s = body;
            for marker in ["- [ ] ", "- [x] ", "- [X] ", "- ", "* ", "+ "] {
                if let Some(rest) = s.strip_prefix(marker) {
                    s = rest;
                    break;
                }
            }
            strip_markup(s)
        };
        if clean.is_empty() {
            continue;
        }
        if title.is_empty() {
            title = clean;
        } else if excerpt.is_empty() {
            excerpt = clean;
            break;
        }
    }
    (title, excerpt)
}

/// Plain-text form of one excerpt line, Typora-style: emphasis
/// and code markers drop, link/image destinations drop (the
/// visible text stays), HTML tags drop, `$…$` math delimiters
/// drop but the TeX stays, and `[toc]` / table pipes stay
/// literal, as Typora's article list shows them.
fn strip_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut in_math = false;
    while i < bytes.len() {
        match bytes[i] {
            // [text](dest) / ![alt](dest) -> text / alt;
            // a bare [toc] has no destination and stays.
            b'[' => {
                if let Some(close) = s[i..].find("](") {
                    if let Some(end) = s[i + close..].find(')') {
                        out.push_str(&strip_markup(&s[i + 1..i + close]));
                        i += close + end + 1;
                        continue;
                    }
                }
                out.push('[');
                i += 1;
            }
            b'<' => {
                // HTML tag: drop through '>'; a lone '<' stays.
                let rest = &s[i + 1..];
                let tag_like = rest
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '/');
                if tag_like {
                    if let Some(end) = rest.find('>') {
                        i += end + 2;
                        continue;
                    }
                }
                out.push('<');
                i += 1;
            }
            b'*' | b'`' | b'~' => {
                i += 1;
            }
            b'$' => {
                in_math = !in_math;
                i += 1;
            }
            // Typora's excerpt drops the `=` inside
            // inline math (`$E=mc^2$` shows as `E mc^2`,
            // D-02); braces stay.
            b'=' if in_math => {
                out.push(' ');
                i += 1;
            }
            b'=' if bytes.get(i + 1) == Some(&b'=') => {
                i += 2;
            }
            _ => {
                let ch_len = s[i..].chars().next().unwrap().len_utf8();
                out.push_str(&s[i..i + ch_len]);
                i += ch_len;
            }
        }
    }
    out.trim().to_string()
}

/// Relative mtime label for article rows ("1 minutes ago",
/// "3 hours ago", "2 days ago"); `None` when unknown.
pub fn relative_time(
    modified: Option<std::time::SystemTime>,
    now: std::time::SystemTime,
) -> Option<(u64, &'static str)> {
    let m = modified?;
    let secs = now.duration_since(m).map(|d| d.as_secs()).unwrap_or(0);
    Some(if secs < 3600 {
        ((secs / 60).max(1), "sidebar.minutes_ago")
    } else if secs < 86_400 {
        (secs / 3600, "sidebar.hours_ago")
    } else {
        (secs / 86_400, "sidebar.days_ago")
    })
}

// ---- Typora-measured sidebar metrics (1400x900 sampling) ----
const TAB_BAR_H: f32 = 45.0;
const TREE_ROW_H: f32 = 29.0;
const OUTLINE_ROW_H: f32 = 26.0;
const ARTICLE_ROW_H: f32 = 86.0;
const BOTTOM_BAR_H: f32 = 28.0;
const CONTENT_TOP_PAD: f32 = 9.0;

/// Sidebar palette derived from the theme tokens so every
/// theme keeps the same relationships Typora's github theme
/// shows: resting text is a mid grey, hover/selected text is
/// the full text colour, the selected row is a faint wash of
/// the text colour over the panel (github: #eeeeee on #fafafa).
struct Palette {
    rest: egui::Color32,
    strong: egui::Color32,
    faint: egui::Color32,
    selected_bg: egui::Color32,
    line: egui::Color32,
}

fn palette(app: &OpenMdApp) -> Palette {
    let panel = app.theme.panel;
    let text = app.theme.text;
    Palette {
        rest: crate::theme::blend(panel, text, 0.55),
        strong: crate::theme::blend(panel, text, 0.88),
        faint: crate::theme::blend(panel, text, 0.38),
        selected_bg: crate::theme::blend(panel, text, 0.06),
        line: crate::theme::blend(panel, text, 0.08),
    }
}

fn text_galley(
    ui: &Ui,
    text: &str,
    size: f32,
    strong: bool,
    color: egui::Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let family = if strong {
        egui::FontFamily::Name(crate::cjk_fonts::BOLD_FAMILY.into())
    } else {
        egui::FontFamily::Proportional
    };
    let mut job = egui::text::LayoutJob::simple(
        text.to_string(),
        egui::FontId::new(size, family),
        color,
        max_width.max(8.0),
    );
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    ui.fonts(|f| f.layout_job(job))
}

fn paint_text(
    ui: &Ui,
    pos: egui::Pos2,
    text: &str,
    size: f32,
    strong: bool,
    color: egui::Color32,
    max_width: f32,
) -> f32 {
    let galley = text_galley(ui, text, size, strong, color, max_width);
    let w = galley.size().x;
    ui.painter().galley(pos, galley, color);
    w
}

/// Like [`paint_text`] but clips at the edge instead of
/// ellipsising (Typora's article summary lines, D-02).
fn paint_text_clip(
    ui: &Ui,
    pos: egui::Pos2,
    text: &str,
    size: f32,
    color: egui::Color32,
    max_width: f32,
) {
    let mut job = egui::text::LayoutJob::simple(
        text.to_string(),
        egui::FontId::proportional(size),
        color,
        max_width.max(8.0),
    );
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = None;
    let galley = ui.fonts(|f| f.layout_job(job));
    ui.painter().galley(pos, galley, color);
}

/// Allocate one full-width sidebar row and register it for
/// screen readers / keyboard focus, like the old row helper.
fn row(ui: &mut Ui, height: f32, label: &str, selected: bool) -> (egui::Rect, egui::Response) {
    let width = ui.available_width().max(40.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), Sense::click());
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, label)
    });
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect.shrink(0.5),
            0.0,
            egui::Stroke::new(1.5_f32, ui.visuals().selection.stroke.color),
            egui::StrokeKind::Inside,
        );
    }
    (rect, resp)
}

/// Filled folder icon (own drawing): tab + body.
fn draw_folder(ui: &Ui, rect: egui::Rect, color: egui::Color32) {
    let p = ui.painter();
    let tab = egui::Rect::from_min_size(
        egui::pos2(rect.left(), rect.top() + 1.0),
        egui::vec2(rect.width() * 0.45, 3.0),
    );
    let body = egui::Rect::from_min_max(
        egui::pos2(rect.left(), rect.top() + 3.0),
        rect.max,
    );
    p.rect_filled(tab, 1.0, color);
    p.rect_filled(body, 1.5, color);
}

/// Outlined document icon with a folded corner (own drawing).
fn draw_doc(ui: &Ui, rect: egui::Rect, color: egui::Color32) {
    let p = ui.painter();
    let stroke = egui::Stroke::new(1.0_f32, color);
    let fold = 3.5;
    let pts = vec![
        rect.left_top(),
        egui::pos2(rect.right() - fold, rect.top()),
        egui::pos2(rect.right(), rect.top() + fold),
        rect.right_bottom(),
        rect.left_bottom(),
    ];
    p.add(egui::Shape::closed_line(pts, stroke));
    p.line_segment(
        [
            egui::pos2(rect.right() - fold, rect.top()),
            egui::pos2(rect.right() - fold, rect.top() + fold),
        ],
        stroke,
    );
    p.line_segment(
        [
            egui::pos2(rect.right() - fold, rect.top() + fold),
            egui::pos2(rect.right(), rect.top() + fold),
        ],
        stroke,
    );
    // Text lines inside the page (D-34: Typora's file icon is a
    // lined page, not a hollow outline).
    for dy in [5.5, 8.5, 11.0] {
        if rect.top() + dy < rect.bottom() - 1.0 {
            p.line_segment(
                [
                    egui::pos2(rect.left() + 2.0, rect.top() + dy),
                    egui::pos2(rect.right() - 2.0, rect.top() + dy),
                ],
                stroke,
            );
        }
    }
}

/// May file-tree arrow/Enter navigation respond this frame? Only
/// while the sidebar itself is focused and no other panel/dialog
/// (QuickOpen, find, settings, rename/new-file, confirm, IME
/// composition) or document editor owns the keyboard — otherwise
/// Preview scrolling and panel navigation keep their keys.
#[allow(clippy::too_many_arguments)]
pub fn tree_keyboard_active(
    sidebar_focused: bool,
    sidebar_text_focused: bool,
    edit_focused: bool,
    source_focused: bool,
    editing: bool,
    other_panel_open: bool,
    ime_composing: bool,
) -> bool {
    sidebar_focused
        && !sidebar_text_focused
        && !edit_focused
        && !source_focused
        && !editing
        && !other_panel_open
        && !ime_composing
}

pub fn show_sidebar(app: &mut OpenMdApp, ui: &mut Ui) {
    app.sidebar_text_focused = false;
    app.sidebar_rect = Some(ui.max_rect());
    // Click-focus tracking: a click inside the sidebar focuses it
    // (tree keys respond), a click anywhere else unfocuses it
    // (Preview/panels keep arrow/Enter keys).
    if ui.input(|i| i.pointer.primary_clicked())
        && !crate::menus::menu_press_swallowed(ui.ctx())
    {
        if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
            app.sidebar_focused = ui.max_rect().contains(pos);
        }
    }
    // No item spacing: rows below carry their own measured
    // heights and must stack flush (full-bleed selection).
    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
    // Right border (Typora: 1px #e8e8e8 on the github theme).
    let r = ui.max_rect();
    ui.painter().line_segment(
        [
            egui::pos2(r.right() - 0.5, r.top()),
            egui::pos2(r.right() - 0.5, r.bottom()),
        ],
        egui::Stroke::new(1.0_f32, palette(app).line),
    );
    show_tab_bar(app, ui);
    // Tab transition (R12 D-167): outline -> files fades in
    // over ~290 ms (blank first, then the list), while
    // files -> outline is instant in Typora.
    if app.sidebar_tab != app.sidebar_prev_tab {
        let from_outline = app.sidebar_prev_tab == SidebarTab::Outline;
        app.sidebar_prev_tab = app.sidebar_tab;
        app.sidebar_tab_fade = if from_outline && app.sidebar_tab == SidebarTab::Files {
            Some(std::time::Instant::now())
        } else {
            None
        };
    }
    if let Some(start) = app.sidebar_tab_fade {
        let t = start.elapsed().as_secs_f32() / 0.29;
        if t >= 1.0 {
            app.sidebar_tab_fade = None;
        } else {
            // Hold blank briefly, then fade (measured: still
            // blank at ~100 ms, list present by ~200 ms).
            let opacity = ((t - 0.3) / 0.7).clamp(0.0, 1.0);
            ui.set_opacity(opacity);
            ui.ctx().request_repaint();
        }
    }
    match app.sidebar_tab {
        SidebarTab::Files | SidebarTab::Search => show_files(app, ui),
        SidebarTab::Outline => show_outline(app, ui),
    }
    ui.set_opacity(1.0);
}

/// Files / Outline text tabs: each half the sidebar width,
/// centred 14px label, active tab bold with a 4px underline.
fn show_tab_bar(app: &mut OpenMdApp, ui: &mut Ui) {
    let pal = palette(app);
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, TAB_BAR_H), Sense::hover());
    // Search mode swaps the Outline tab for 查找 (Typora
    // Ctrl+Shift+F: 文件 / 查找, D-33).
    let searching = app.sidebar_tab == SidebarTab::Search
        || app.files_mode == FilesMode::Search;
    let files_active = app.sidebar_tab != SidebarTab::Outline && !searching;
    for (i, (label, active)) in [
        (app.t("sidebar.files"), files_active),
        (
            if searching {
                app.t("sidebar.find")
            } else {
                app.t("sidebar.outline")
            },
            !files_active,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let half = egui::Rect::from_min_size(
            egui::pos2(rect.left() + i as f32 * width / 2.0, rect.top()),
            egui::vec2(width / 2.0, TAB_BAR_H),
        );
        let resp = ui.interact(
            half,
            ui.id().with(("sidebar-tab", i)),
            Sense::click(),
        );
        resp.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::SelectableLabel,
                true,
                active,
                &label,
            )
        });
        let color = if active || resp.hovered() {
            pal.strong
        } else {
            pal.rest
        };
        let galley = text_galley(ui, &label, 14.0, active, color, half.width());
        let pos = egui::pos2(
            half.center().x - galley.size().x / 2.0,
            half.top() + 15.0,
        );
        ui.painter().galley(pos, galley, color);
        if active {
            let uw = 84.0_f32.min(half.width());
            let underline = egui::Rect::from_min_size(
                egui::pos2(half.center().x - uw / 2.0, half.bottom() - 4.0),
                egui::vec2(uw, 4.0),
            );
            ui.painter().rect_filled(underline, 0.0, pal.strong);
        }
        if resp.clicked() {
            if searching {
                if i == 0 {
                    app.sidebar_tab = SidebarTab::Files;
                    app.files_mode = FilesMode::Articles;
                }
                // Clicking 查找 while searching is a no-op.
            } else {
                app.sidebar_tab = if i == 0 {
                    SidebarTab::Files
                } else {
                    SidebarTab::Outline
                };
            }
            app.sidebar_focused = true;
        }
    }
}

/// Split the remaining sidebar area into the scrollable list
/// and the 28px bottom bar (Files modes with a folder open).
fn list_and_bottom(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    show_bottom: bool,
    list: impl FnOnce(&mut OpenMdApp, &mut Ui),
) {
    let avail = ui.available_rect_before_wrap();
    let bottom_h = if show_bottom { BOTTOM_BAR_H } else { 0.0 };
    let list_rect = egui::Rect::from_min_max(
        avail.min,
        egui::pos2(avail.max.x, avail.max.y - bottom_h),
    );
    let mut list_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(list_rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    list_ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
    list(app, &mut list_ui);
    if show_bottom {
        let bar_rect = egui::Rect::from_min_max(
            egui::pos2(avail.min.x, avail.max.y - BOTTOM_BAR_H),
            avail.max,
        );
        let mut bar_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(bar_rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        bar_ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
        show_bottom_bar(app, &mut bar_ui, bar_rect);
    }
    ui.allocate_exact_size(avail.size(), Sense::hover());
}

/// Sidebar bottom bar: `+` new file on the left; the folder
/// name centred and the ⋮ menu + list/tree toggle on the
/// right appear while the pointer is over the sidebar.
fn show_bottom_bar(app: &mut OpenMdApp, ui: &mut Ui, rect: egui::Rect) {
    let pal = palette(app);
    ui.painter().line_segment(
        [rect.left_top(), rect.right_top()],
        egui::Stroke::new(1.0_f32, pal.line),
    );
    let hovered = ui
        .input(|i| i.pointer.hover_pos())
        .map(|p| {
            app.sidebar_rect
                .map(|r| r.contains(p))
                .unwrap_or_else(|| rect.contains(p))
        })
        .unwrap_or(false);
    // + (new file), always visible.
    let plus_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 14.0, rect.center().y),
        egui::vec2(22.0, BOTTOM_BAR_H),
    );
    let resp = ui.interact(plus_rect, ui.id().with("sidebar-new"), Sense::click());
    let color = if resp.hovered() { pal.strong } else { pal.rest };
    let c = plus_rect.center();
    let stroke = egui::Stroke::new(1.4_f32, color);
    ui.painter()
        .line_segment([egui::pos2(c.x - 5.0, c.y), egui::pos2(c.x + 5.0, c.y)], stroke);
    ui.painter()
        .line_segment([egui::pos2(c.x, c.y - 5.0), egui::pos2(c.x, c.y + 5.0)], stroke);
    if resp.on_hover_text(app.t("sidebar.new_file")).clicked() {
        if app.folder.is_some() {
            app.new_file_open = true;
        } else {
            app.status_msg = app.t("sidebar.open_folder_first");
        }
    }
    if !hovered {
        return;
    }
    if let Some(folder) = app.folder.clone() {
        let name = folder
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| folder.display().to_string());
        let galley = text_galley(ui, &name, 12.0, false, pal.rest, rect.width() - 110.0);
        let pos = egui::pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        );
        ui.painter().galley(pos, galley, pal.rest);
    }
    // Mode toggle icon (list <-> tree) at the right edge.
    let toggle_rect = egui::Rect::from_center_size(
        egui::pos2(rect.right() - 16.0, rect.center().y),
        egui::vec2(24.0, BOTTOM_BAR_H),
    );
    let resp = ui.interact(toggle_rect, ui.id().with("sidebar-mode"), Sense::click());
    let color = if resp.hovered() { pal.strong } else { pal.rest };
    draw_mode_icon(ui, toggle_rect.center(), app.files_mode, color);
    if resp.clicked() {
        app.files_mode = match app.files_mode {
            FilesMode::Articles => FilesMode::Tree,
            _ => FilesMode::Articles,
        };
        if app.sidebar_tab == SidebarTab::Search {
            app.sidebar_tab = SidebarTab::Files;
        }
    }
    // ⋮ menu.
    let menu_rect = egui::Rect::from_center_size(
        egui::pos2(rect.right() - 42.0, rect.center().y),
        egui::vec2(24.0, BOTTOM_BAR_H),
    );
    let resp = ui.interact(menu_rect, ui.id().with("sidebar-menu"), Sense::click());
    let color = if resp.hovered() { pal.strong } else { pal.rest };
    for dy in [-5.0, 0.0, 5.0] {
        ui.painter().circle_filled(
            egui::pos2(menu_rect.center().x, menu_rect.center().y + dy),
            1.6,
            color,
        );
    }
    egui::Popup::menu(&resp).show(|ui| {
        sidebar_menu(app, ui, None);
    });
}

fn draw_mode_icon(ui: &Ui, c: egui::Pos2, mode: FilesMode, color: egui::Color32) {
    let p = ui.painter();
    let stroke = egui::Stroke::new(1.3_f32, color);
    match mode {
        // Currently articles: offer the tree (hierarchy lines).
        FilesMode::Articles => {
            for (i, indent) in [0.0, 4.0, 4.0].into_iter().enumerate() {
                let y = c.y - 5.0 + i as f32 * 5.0;
                p.line_segment(
                    [egui::pos2(c.x - 6.0 + indent, y), egui::pos2(c.x + 6.0, y)],
                    stroke,
                );
            }
        }
        // Currently tree/search: offer the article list.
        _ => {
            for i in 0..3 {
                let y = c.y - 5.0 + i as f32 * 5.0;
                p.circle_filled(egui::pos2(c.x - 5.5, y), 1.3, color);
                p.line_segment(
                    [egui::pos2(c.x - 2.0, y), egui::pos2(c.x + 6.0, y)],
                    stroke,
                );
            }
        }
    }
}

/// The ⋮ / row context menu, mirroring Typora's sidebar menu:
/// New File, Search, Articles/File Tree (✓ = current),
/// then file actions when a row is the target. Rows use the
/// shared context-menu style (`menus::ctx_style`) so the sidebar
/// popup matches the editor right-click menu.
fn sidebar_menu(app: &mut OpenMdApp, ui: &mut Ui, target: Option<&TreeEntry>) {
    use crate::menus::{row, sep, Row};
    // Press-to-close applies to context menus (D-179);
    // register the popup id for the targeted close.
    crate::menus::register_ctx_popup(ui);
    let st = crate::menus::ctx_style(app);
    let (k, w) = ("ctx-sidebar", 210.0);
    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
    if let Some(entry) = target {
        if !entry.is_dir
            && row(ui, &st, k, w, Row::new(&app.t("sidebar.open_new_window"))).clicked()
        {
            app.window_requests
                .push(crate::app::WindowRequest::OpenFile(entry.path.clone()));
            ui.close();
        }
        sep(ui, &st, k, w);
    }
    if row(ui, &st, k, w, Row::new(&app.t("sidebar.new_file_plain"))).clicked() {
        if app.folder.is_some() {
            app.new_file_open = true;
        } else {
            app.status_msg = app.t("sidebar.open_folder_first");
        }
        ui.close();
    }
    if row(ui, &st, k, w, Row::new(&app.t("sidebar.search"))).clicked() {
        app.files_mode = FilesMode::Search;
        app.sidebar_tab = SidebarTab::Files;
        ui.close();
    }
    sep(ui, &st, k, w);
    for (mode, key) in [
        (FilesMode::Articles, "sidebar.articles_list"),
        (FilesMode::Tree, "sidebar.file_tree_view"),
    ] {
        if row(
            ui,
            &st,
            k,
            w,
            Row::new(&app.t(key)).checked(app.files_mode == mode),
        )
        .clicked()
        {
            app.files_mode = mode;
            app.sidebar_tab = SidebarTab::Files;
            ui.close();
        }
    }
    sep(ui, &st, k, w);
    if row(
        ui,
        &st,
        k,
        w,
        Row::new(&app.t("sidebar.show_hidden")).checked(app.config.show_hidden_files),
    )
    .clicked()
    {
        app.config.show_hidden_files = !app.config.show_hidden_files;
        app.persist_config();
        if let Some(f) = app.folder.clone() {
            app.load_folder_contents(f);
        }
    }
    if row(ui, &st, k, w, Row::new(&app.t("sidebar.filter_toggle"))).clicked() {
        app.tree_filter_visible = !app.tree_filter_visible;
        ui.close();
    }
    if row(ui, &st, k, w, Row::new(&app.t("sidebar.open_folder"))).clicked() {
        app.open_folder_dialog();
        ui.close();
    }
    if let Some(entry) = target {
        sep(ui, &st, k, w);
        if row(ui, &st, k, w, Row::new(&app.t("sidebar.rename"))).clicked() {
            app.rename_target = Some(entry.path.clone());
            app.rename_buf = entry.name.clone();
            ui.close();
        }
        if row(ui, &st, k, w, Row::new(&app.t("sidebar.delete"))).clicked() {
            app.delete_target = Some(entry.path.clone());
            ui.close();
        }
        sep(ui, &st, k, w);
        if row(ui, &st, k, w, Row::new(&app.t("sidebar.copy_path"))).clicked() {
            ui.ctx().copy_text(entry.path.display().to_string());
            ui.close();
        }
    }
}
fn show_files(app: &mut OpenMdApp, ui: &mut Ui) {
    // Search tab (menu/shortcut entry) is the Files tab in
    // search mode.
    if app.sidebar_tab == SidebarTab::Search {
        app.files_mode = FilesMode::Search;
        app.sidebar_tab = SidebarTab::Files;
    }
    tree_keyboard(app, ui);
    // Search mode has no file-tree footer (+ / folder name /
    // ⋮ / ☰) in Typora (D-114); the results list takes the
    // full height instead.
    let show_bottom = app.folder.is_some() && app.files_mode != FilesMode::Search;
    list_and_bottom(app, ui, show_bottom, |app, ui| {
        if app.tree_filter_visible && app.files_mode == FilesMode::Tree {
            show_filter_row(app, ui);
        }
        match app.files_mode {
            FilesMode::Tree => show_tree(app, ui),
            FilesMode::Articles => show_articles(app, ui),
            FilesMode::Search => show_search(app, ui),
        }
    });
}

fn show_filter_row(app: &mut OpenMdApp, ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        ui.label(app.t("sidebar.filter"));
        let resp = egui::TextEdit::singleline(&mut app.tree_filter)
            .hint_text("*.md")
            .desired_width(140.0)
            .show(ui)
            .response;
        app.register_other_text_field(resp.id, TextFieldOwner::Sidebar);
        if resp.has_focus() {
            app.sidebar_text_focused = true;
            app.sidebar_focused = true;
        }
        if resp.changed() {
            if let Some(f) = app.folder.clone() {
                app.load_folder_contents(f);
            }
        }
    });
}

fn tree_keyboard(app: &mut OpenMdApp, ui: &mut Ui) {
    if app.files_mode != FilesMode::Tree {
        return;
    }
    // Keyboard navigation (when the filter field is not being
    // typed in): Up/Down move, Right/Left expand/collapse a
    // directory, Enter opens the file / toggles the directory.
    if tree_keyboard_active(
        app.sidebar_focused,
        app.sidebar_text_focused,
        app.edit_focused,
        app.source_focused,
        app.editing.is_some(),
        app.qo_open
            || app.search.open
            || app.settings_open
            || app.rename_target.is_some()
            || app.new_file_open
            || app.confirm_modal_open(),
        app.ime_composing,
    ) && app.folder.is_some()
    {
        let (down, up, right, left, enter) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::Enter),
            )
        });
        if down || up {
            app.tree_selected = next_tree_selection(
                &app.tree_entries.clone(),
                app.tree_selected.as_deref(),
                if down { 1 } else { -1 },
            );
        }
        if right || left || enter {
            if let Some(sel) = app.tree_selected.clone() {
                if let Some(entry) = app
                    .tree_entries
                    .iter()
                    .find(|e| e.path == sel)
                    .cloned()
                {
                    if entry.is_dir {
                        let open = app.expanded.contains(&entry.path);
                        if (right && !open) || (enter && !open) {
                            app.expanded.insert(entry.path.clone());
                        } else if (left && open) || (enter && open) {
                            app.expanded.remove(&entry.path);
                        }
                        if let Some(f) = app.folder.clone() {
                            app.load_folder_contents(f);
                        }
                    } else if enter {
                        if is_markdown(&entry.path) {
                            app.load_file(entry.path.clone());
                        } else {
                            app.status_msg = app.t("sidebar.only_markdown");
                        }
                    }
                }
            }
        }
    }
}

fn show_tree(app: &mut OpenMdApp, ui: &mut Ui) {
    let pal = palette(app);
    let Some(folder) = app.folder.clone() else {
        // Typora shows a blank sidebar with no folder open.
        empty_area_menu(app, ui);
        return;
    };
    snap_sidebar_bars(ui, "file-tree");
    let out = egui::ScrollArea::vertical()
        .id_salt("file-tree")
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            ui.add_space(CONTENT_TOP_PAD);
            // Root folder row.
            let root_name = folder
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| folder.display().to_string());
            let (rect, resp) = row(ui, TREE_ROW_H, &root_name, false);
            let color = if resp.hovered() { pal.strong } else { pal.rest };
            draw_folder(
                ui,
                egui::Rect::from_min_size(
                    egui::pos2(rect.left() + 16.0, rect.center().y - 5.0),
                    egui::vec2(12.0, 10.0),
                ),
                color,
            );
            paint_text(
                ui,
                egui::pos2(rect.left() + 34.0, rect.center().y - 7.5),
                &root_name,
                13.0,
                false,
                color,
                rect.width() - 40.0,
            );
            crate::menus::with_instant_menus(&ui.ctx().clone(), || {
                resp.context_menu(|ui| sidebar_menu(app, ui, None))
            });
            if app.tree_entries.is_empty() && !app.tree_filter.trim().is_empty() {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(16.0);
                    ui.label(
                        RichText::new(app.t("sidebar.no_files_match"))
                            .color(app.theme.muted),
                    );
                });
                return;
            }
            let entries = app.tree_entries.clone();
            for entry in entries {
                tree_row(app, ui, &pal, &entry);
            }
        });
    store_sidebar_bar_show(ui, "file-tree", &out);
}

fn tree_row(app: &mut OpenMdApp, ui: &mut Ui, pal: &Palette, entry: &TreeEntry) {
    // Typora hides non-Markdown files in the tree (the glob
    // filter can still surface them when explicitly used).
    if !entry.is_dir && app.tree_filter.trim().is_empty() {
        let ext = entry.path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let show = match app.config.file_tree_filter.as_str() {
            "all" => true,
            "markdown" => is_markdown(&entry.path)
                && !matches!(ext.to_ascii_lowercase().as_str(), "txt" | "text"),
            _ => is_markdown(&entry.path),
        };
        if !show {
            return;
        }
    }
    let selected = app.path.as_ref() == Some(&entry.path)
        || app.tree_selected.as_ref() == Some(&entry.path);
    let (rect, resp) = row(ui, TREE_ROW_H, &entry.name, selected);
    if selected {
        // Typora: #eeeeee full-width wash plus a 4px #777777
        // indicator bar at the left edge (D-34).
        ui.painter().rect_filled(rect, 0.0, pal.selected_bg);
        ui.painter().rect_filled(
            egui::Rect::from_min_size(rect.min, egui::vec2(4.0, rect.height())),
            0.0,
            crate::theme::blend(app.theme.panel, app.theme.text, 0.66),
        );
    }
    let color = if selected || resp.hovered() {
        pal.strong
    } else {
        pal.rest
    };
    // Measured geometry: depth-0 folder icon at x32, text x49;
    // each deeper level shifts 9px. Files align icon with the
    // folder icon of their depth.
    let indent = entry.depth as f32 * 9.0;
    let icon_x = rect.left() + 32.0 + indent;
    if entry.is_dir {
        // Typora shows no disclosure triangle in the tree;
        // the folder row itself toggles on click.
        draw_folder(
            ui,
            egui::Rect::from_min_size(
                egui::pos2(icon_x, rect.center().y - 5.0),
                egui::vec2(12.0, 10.0),
            ),
            color,
        );
    } else {
        draw_doc(
            ui,
            egui::Rect::from_min_size(
                egui::pos2(icon_x + 1.0, rect.center().y - 6.0),
                // R6 D-34: icon ink 13px tall vs Typora's 14
                // (same top); 13px tall lands the bottom too.
                egui::vec2(10.0, 13.0),
            ),
            color,
        );
    }
    let text_x = icon_x + 17.0;
    // R6 D-34: file-row ink union measured 17px vs Typora's
    // 14 at the same row tops — the icon top already
    // aligned, but the file text sat 3px lower than
    // Typora's (ascender top +3, descender bottom +3).
    // Folder-row text already aligns, so only file rows
    // shift up.
    let text_dy = if entry.is_dir { 7.5 } else { 10.5 };
    paint_text(
        ui,
        egui::pos2(text_x, rect.center().y - text_dy),
        &entry.name,
        13.0,
        false,
        color,
        rect.right() - text_x - 6.0,
    );
    if resp.clicked() {
        app.tree_selected = Some(entry.path.clone());
        app.sidebar_focused = true;
        if entry.is_dir {
            if app.expanded.contains(&entry.path) {
                app.expanded.remove(&entry.path);
            } else {
                app.expanded.insert(entry.path.clone());
            }
            if let Some(f) = app.folder.clone() {
                app.load_folder_contents(f);
            }
        } else if is_markdown(&entry.path) {
            app.load_file(entry.path.clone());
        } else {
            app.status_msg = app.t("sidebar.only_markdown");
        }
    }
    // No filename tooltip on hover (R12 D-171): Typora only
    // highlights the row; ours popped a clipped tooltip
    // over the next row after ~600 ms.
    crate::menus::with_instant_menus(&ui.ctx().clone(), || {
        resp.context_menu(|ui| sidebar_menu(app, ui, Some(entry)))
    });
}

fn show_articles(app: &mut OpenMdApp, ui: &mut Ui) {
    // Lazy articles scan (mode toggles in this module assign
    // files_mode directly, bypassing show_files_mode).
    app.ensure_articles();
    let pal = palette(app);
    if app.folder.is_none() {
        empty_area_menu(app, ui);
        return;
    }
    let now = std::time::SystemTime::now();
    snap_sidebar_bars(ui, "article-list");
    let out = egui::ScrollArea::vertical()
        .id_salt("article-list")
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            ui.add_space(CONTENT_TOP_PAD);
            let articles = app.articles.clone();
            let markdown_only = app.config.articles_filter == "markdown";
            for a in articles.iter().filter(|a| {
                !markdown_only
                    || !matches!(
                        a.path.extension().and_then(|e| e.to_str()).unwrap_or(""),
                        "txt" | "text"
                    )
            }) {
                article_row(app, ui, &pal, a, now);
            }
        });
    store_sidebar_bar_show(ui, "article-list", &out);
}

fn article_row(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    pal: &Palette,
    a: &ArticleEntry,
    now: std::time::SystemTime,
) {
    let selected = app.path.as_ref() == Some(&a.path);
    let (rect, resp) = row(ui, ARTICLE_ROW_H, &a.stem, selected);
    if selected {
        ui.painter().rect_filled(rect, 0.0, pal.selected_bg);
    }
    // Separator under every item, inset to the text column.
    ui.painter().line_segment(
        [
            egui::pos2(rect.left() + 24.0, rect.bottom() - 0.5),
            egui::pos2(rect.right() - 24.0, rect.bottom() - 0.5),
        ],
        egui::Stroke::new(1.0_f32, pal.line),
    );
    let x = rect.left() + 24.0;
    let right = rect.right() - 24.0;
    let name_color = if selected || resp.hovered() {
        pal.strong
    } else {
        crate::theme::blend(app.theme.panel, app.theme.text, 0.75)
    };
    // Typora's article row is three lines only — bold stem +
    // faint extension, then title and excerpt. No folder /
    // relative-time meta line (D-02/D-76).
    let _ = now;
    // Typora-measured (D-76/D-97): 86px row, 14px bold stem,
    // 13px summary lines on an 18px pitch.
    let stem_w = paint_text(ui, egui::pos2(x, rect.top() + 11.0), &a.stem, 14.0, true, name_color, right - x);
    if !a.ext.is_empty() {
        paint_text(
            ui,
            egui::pos2(x + stem_w + 1.0, rect.top() + 13.0),
            &a.ext,
            13.0,
            false,
            pal.faint,
            right - x - stem_w,
        );
    }
    // Summary lines run wider than the separator inset
    // (Typora clips them near the panel edge, D-02).
    if !a.title.is_empty() {
        paint_text_clip(ui, egui::pos2(x, rect.top() + 34.0), &a.title, 13.0, pal.rest, rect.right() - 8.0 - x);
    }
    if !a.excerpt.is_empty() {
        paint_text_clip(ui, egui::pos2(x, rect.top() + 52.0), &a.excerpt, 13.0, pal.rest, rect.right() - 8.0 - x);
    }
    if resp.clicked() {
        app.tree_selected = Some(a.path.clone());
        app.sidebar_focused = true;
        app.load_file(a.path.clone());
    }
    let entry = TreeEntry {
        path: a.path.clone(),
        name: format!("{}{}", a.stem, a.ext),
        depth: 0,
        is_dir: false,
    };
    crate::menus::with_instant_menus(&ui.ctx().clone(), || {
        resp.context_menu(|ui| sidebar_menu(app, ui, Some(&entry)))
    });
}

/// Blank sidebar area (no folder): right-click still offers
/// the menu so Open Folder stays reachable, as in Typora.
fn empty_area_menu(app: &mut OpenMdApp, ui: &mut Ui) {
    let avail = ui.available_rect_before_wrap();
    let resp = ui.interact(
        avail,
        ui.id().with("sidebar-empty"),
        Sense::click(),
    );
    crate::menus::with_instant_menus(&ui.ctx().clone(), || {
        resp.context_menu(|ui| sidebar_menu(app, ui, None))
    });
}

fn show_outline(app: &mut OpenMdApp, ui: &mut Ui) {
    let pal = palette(app);
    if app.parsed.headings.is_empty() {
        // Typora: blank outline for a heading-less document.
        return;
    }
    // Filtered heading indices (no per-frame clone of every
    // heading: this runs on every animation frame while the
    // sidebar is open, R13 D-178).
    let filtered: Vec<usize> = app
        .parsed
        .headings
        .iter()
        .enumerate()
        .filter(|(_, h)| outline_matches(&h.text, &app.outline_filter))
        .map(|(i, _)| i)
        .collect();
    if filtered.is_empty() {
        ui.add_space(CONTENT_TOP_PAD);
        ui.horizontal(|ui| {
            ui.add_space(18.0);
            ui.label(
                RichText::new(app.t("sidebar.no_headings_match")).color(app.theme.muted),
            );
        });
        return;
    }
    // Current heading: the last heading at or before the
    // focused/editing block; the first heading when reading
    // from the top (Typora bolds it).
    let anchor_offset = app
        .editing
        .is_some()
        .then_some(app.editing_range.start)
        .or_else(|| {
            app.focus_block
                .and_then(|bi| app.parsed.blocks.get(bi))
                .map(|b| b.source_start)
        });
    let current = anchor_offset
        .and_then(|off| {
            app.parsed
                .headings
                .iter()
                .rposition(|h| h.source_start <= off)
        })
        .unwrap_or(0);
    let current_start = app.parsed.headings.get(current).map(|h| h.source_start);
    // Outline collapse (File settings): collapsed heading
    // source offsets live in egui temp memory. Resolve the
    // visible row list up front so the scroll area can
    // window-render only the rows on screen (a 60-heading
    // outline used to lay out every row on every frame of
    // a scroll/sidebar animation, R13 D-178).
    let collapse_id = egui::Id::new("outline-collapsed");
    let mut collapsed: std::collections::HashSet<usize> =
        ui.data(|d| d.get_temp(collapse_id).unwrap_or_default());
    let collapsible = app.config.outline_collapsible;
    let mut visible: Vec<(usize, bool)> = Vec::with_capacity(filtered.len());
    let mut hide_below: Option<u8> = None;
    for (pos, &hi) in filtered.iter().enumerate() {
        let h = &app.parsed.headings[hi];
        if let Some(level) = hide_below {
            if h.level > level {
                continue;
            }
            hide_below = None;
        }
        if collapsible && collapsed.contains(&h.source_start) {
            hide_below = Some(h.level);
        }
        let has_children = filtered
            .get(pos + 1)
            .is_some_and(|&n| app.parsed.headings[n].level > h.level);
        visible.push((hi, has_children));
    }
    let total = visible.len();
    snap_sidebar_bars(ui, "outline");
    let out = egui::ScrollArea::vertical()
        .id_salt("outline")
        .show_viewport(ui, |ui, viewport| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            let first = (((viewport.min.y - CONTENT_TOP_PAD) / OUTLINE_ROW_H).floor()
                .max(0.0) as usize)
                .min(total);
            let last = (((viewport.max.y - CONTENT_TOP_PAD) / OUTLINE_ROW_H).ceil()
                .max(0.0) as usize
                + 1)
                .min(total);
            ui.add_space(CONTENT_TOP_PAD + first as f32 * OUTLINE_ROW_H);
            for &(hi, has_children) in &visible[first..last] {
                let (level, source_start) = {
                    let h = &app.parsed.headings[hi];
                    (h.level, h.source_start)
                };
                let is_collapsed = collapsed.contains(&source_start);
                let is_current = Some(source_start) == current_start;
                let (rect, resp) = row(
                    ui,
                    OUTLINE_ROW_H,
                    &app.parsed.headings[hi].text,
                    is_current,
                );
                let color = if is_current || resp.hovered() {
                    pal.strong
                } else {
                    pal.rest
                };
                let x = rect.left() + 18.0 + (level.saturating_sub(1)) as f32 * 14.0;
                paint_text(
                    ui,
                    egui::pos2(x, rect.center().y - 8.0),
                    &app.parsed.headings[hi].text,
                    14.0,
                    is_current,
                    color,
                    rect.right() - x - 6.0,
                );
                if collapsible && has_children {
                    let arrow = if is_collapsed { "▸" } else { "▾" };
                    paint_text(
                        ui,
                        egui::pos2(rect.left() + 4.0 + (level.saturating_sub(1)) as f32 * 14.0, rect.center().y - 8.0),
                        arrow,
                        11.0,
                        false,
                        pal.rest,
                        14.0,
                    );
                }
                if resp.clicked() {
                    let toggle_x = rect.left() + 18.0 + (level.saturating_sub(1)) as f32 * 14.0;
                    if collapsible
                        && has_children
                        && resp.interact_pointer_pos().is_some_and(|p| p.x < toggle_x)
                    {
                        if is_collapsed {
                            collapsed.remove(&source_start);
                        } else {
                            collapsed.insert(source_start);
                        }
                        ui.data_mut(|d| d.insert_temp(collapse_id, collapsed.clone()));
                        continue;
                    }
                    let map = app.parsed.source_map();
                    if let Some(bi) = map.block_index_at_offset(source_start) {
                        if app.view != crate::app::ViewMode::Preview {
                            app.set_view(crate::app::ViewMode::Preview);
                        }
                        app.jump_to_block_smooth(bi);
                    }
                }
            }
            if last < total {
                ui.add_space((total - last) as f32 * OUTLINE_ROW_H);
            }
        });
    store_sidebar_bar_show(ui, "outline", &out);
}

/// Bounded height of the sidebar search results panel
/// (R5 D-33/D-84): header row + 5 match rows at the
/// measured pitches (13 pad + 28 header + 5*25 rows),
/// bottom rule at y281 in the 1400x900 measurement.
const SEARCH_RESULTS_MAX_H: f32 = 169.0;

/// In-folder full-text search (ripgrep-style, respects .gitignore):
/// query, results grouped by file, click a result to open the file
/// and jump to the match (via the find/replace state, so Ctrl+F and
/// this search are connected).

fn show_search(app: &mut OpenMdApp, ui: &mut Ui) {
    let pal = palette(app);
    // Typora (D-33): a full-width 查找 input under the tabs
    // (x16, 24px tall) with Aa / whole-word / (.*) toggles
    // inside its right end; Enter runs the in-folder search.
    ui.add_space(CONTENT_TOP_PAD);
    let avail = ui.available_rect_before_wrap();
    let input_rect = egui::Rect::from_min_size(
        egui::pos2(avail.left() + 16.0, avail.top()),
        egui::vec2((avail.width() - 34.0).max(80.0), 24.0),
    );
    ui.allocate_exact_size(egui::vec2(avail.width(), 24.0), Sense::hover());
    // White input fill (D-33): the panel is #FAFAFA, Typora's
    // search box is white.
    ui.painter().rect_filled(input_rect, 2.0, app.theme.bg);
    let toggle_w = 76.0;
    let mut edit_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(egui::Rect::from_min_max(
                input_rect.min + egui::vec2(4.0, 1.0),
                egui::pos2(input_rect.right() - toggle_w, input_rect.bottom()),
            ))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    edit_ui.spacing_mut().interact_size.y = 22.0;
    let hint = app.t("sidebar.find");
    let resp = egui::TextEdit::singleline(&mut app.fs_query)
        .hint_text(hint)
        .frame(false)
        .desired_width((input_rect.width() - toggle_w - 8.0).max(40.0))
        .show(&mut edit_ui)
        .response;
    app.register_other_text_field(resp.id, TextFieldOwner::Sidebar);
    if resp.has_focus() {
        app.sidebar_text_focused = true;
        app.sidebar_focused = true;
    }
    if resp.changed() && app.fs_query.trim().is_empty() {
        app.fs_searched = false;
        app.fs_results.clear();
        app.fs_regex_error = false;
    }
    if resp.lost_focus() && !app.ime_composing && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        app.run_file_search();
        // Typora keeps the blue focus frame after Enter (D-33).
        resp.request_focus();
    }
    // Input frame over the borderless edit. Focused border
    // is Typora's deeper blue #428BCA here (R5 D-33/D-84),
    // unlike the find bar's pale #66AFE9 (D-36, unchanged).
    let border = if resp.has_focus() {
        if app.theme.dark {
            crate::theme::blend(app.theme.accent, egui::Color32::WHITE, 0.25)
        } else {
            egui::Color32::from_rgb(0x42, 0x8b, 0xca)
        }
    } else {
        pal.line
    };
    ui.painter().rect_stroke(
        input_rect,
        2.0,
        egui::Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );
    // Toggles inside the input's right end.
    let toggles: [(&str, bool, &str); 3] = [
        ("Aa", app.fs_case, "search.case_sensitive"),
        ("W", app.fs_whole, "search.whole_word"),
        ("(.*)", app.fs_regex, "search.regex"),
    ];
    let mut tx = input_rect.right() - toggle_w;
    for (i, (label, active, tip)) in toggles.iter().enumerate() {
        let w = [24.0, 20.0, 30.0][i];
        let trect = egui::Rect::from_min_size(
            egui::pos2(tx, input_rect.top() + 3.0),
            egui::vec2(w, 18.0),
        );
        let tresp = ui.interact(trect, ui.id().with(("fs-toggle", i)), Sense::click());
        if *active {
            ui.painter()
                .rect_filled(trect, 3.0, pal.selected_bg);
        }
        let color = if *active || tresp.hovered() {
            pal.strong
        } else {
            pal.faint
        };
        if *label == "W" {
            // Typora's whole-word icon (D-33): three vertical
            // bars between side ticks over an underline bracket,
            // not a "W" letter.
            crate::app::draw_whole_word_icon(ui.painter(), trect.center(), color);
        } else {
            let galley = text_galley(ui, label, 11.0, *active, color, w);
            ui.painter().galley(
                egui::pos2(
                    trect.center().x - galley.size().x / 2.0,
                    trect.center().y - galley.size().y / 2.0,
                ),
                galley,
                color,
            );
        }
        if tresp.on_hover_text(app.t(tip)).clicked() {
            match i {
                0 => app.fs_case = !app.fs_case,
                1 => app.fs_whole = !app.fs_whole,
                _ => app.fs_regex = !app.fs_regex,
            }
            if app.fs_searched {
                app.run_file_search();
            }
        }
        tx += w + 1.0;
    }
    if app.folder.is_none() {
        return;
    }
    // Empty state (D-84): the article list fills the panel,
    // exactly as Typora shows it under the 查找 input.
    if !app.fs_searched {
        app.ensure_articles();
        let now = std::time::SystemTime::now();
        snap_sidebar_bars(ui, "search-article-list");
        let out = egui::ScrollArea::vertical()
            .id_salt("search-article-list")
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                ui.add_space(CONTENT_TOP_PAD);
                let articles = app.articles.clone();
                for a in &articles {
                    article_row(app, ui, &pal, a, now);
                }
            });
        store_sidebar_bar_show(ui, "search-article-list", &out);
        return;
    }
    if app.fs_regex_error {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.label(
                RichText::new(app.t("search.invalid_regex"))
                    .color(egui::Color32::from_rgb(0xcb, 0x44, 0x3a)),
            );
        });
        return;
    }
    if app.fs_results.is_empty() {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.label(RichText::new(app.t("sidebar.no_results")).color(app.theme.muted));
        });
        return;
    }
    // Grouped results (D-84): bold file header with a count
    // badge, then one row per matching line with the matched
    // text highlighted peach, as Typora shows them.
    let collapse_id = egui::Id::new("fs-collapsed");
    let mut collapsed: std::collections::HashSet<PathBuf> =
        ui.data(|d| d.get_temp(collapse_id).unwrap_or_default());
    let results = app.fs_results.clone();
    // Typora's results list is a bounded panel, not the
    // whole sidebar: header + 5 match rows, then a bottom
    // rule (y281 at 1400x900), scrolling inside (R5
    // D-33/D-84: OpenMD showed a 6th row). Cap the scroll
    // area at the measured height and rule it off below.
    let results_resp = egui::ScrollArea::vertical()
        .id_salt("file-search-results")
        // R6 D-23: Typora shows no slider on this bounded
        // results panel (the 6th match scrolls into view
        // with the wheel); OpenMD's 7px #BEBEBE slider was
        // the only one on either side.
        .scroll_bar_visibility(
            egui::containers::scroll_area::ScrollBarVisibility::AlwaysHidden,
        )
        .max_height(SEARCH_RESULTS_MAX_H)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            // Typora's first result header sits 7px lower
            // (ink y131 vs 124, R4 D-33); row pitch is 25px
            // on both sides.
            ui.add_space(13.0);
            let mut i = 0;
            while i < results.len() {
                let path = results[i].path.clone();
                let mut j = i;
                while j < results.len() && results[j].path == path {
                    j += 1;
                }
                let count = j - i;
                let is_collapsed = collapsed.contains(&path);
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let (stem, ext) = match name.rfind('.') {
                    Some(dot) if dot > 0 => (name[..dot].to_string(), name[dot..].to_string()),
                    _ => (name.clone(), String::new()),
                };
                let (rect, resp) = row(ui, 28.0, &name, false);
                paint_text(
                    ui,
                    egui::pos2(rect.left() + 10.0, rect.center().y - 7.0),
                    if is_collapsed { "▸" } else { "▾" },
                    10.0,
                    false,
                    pal.rest,
                    14.0,
                );
                let stem_w = paint_text(
                    ui,
                    egui::pos2(rect.left() + 24.0, rect.center().y - 8.0),
                    &stem,
                    13.0,
                    true,
                    pal.strong,
                    rect.width() - 90.0,
                );
                if !ext.is_empty() {
                    paint_text(
                        ui,
                        egui::pos2(rect.left() + 24.0 + stem_w + 1.0, rect.center().y - 7.0),
                        &ext,
                        12.0,
                        false,
                        pal.faint,
                        60.0,
                    );
                }
                // Count badge at the right edge.
                let badge_text = count.to_string();
                let bg = text_galley(ui, &badge_text, 11.0, false, pal.rest, 40.0);
                let badge = egui::Rect::from_min_size(
                    egui::pos2(rect.right() - 18.0 - bg.size().x - 8.0, rect.center().y - 8.0),
                    egui::vec2(bg.size().x + 8.0, 16.0),
                );
                ui.painter().rect_filled(badge, 2.0, pal.selected_bg);
                ui.painter().galley(
                    egui::pos2(badge.left() + 4.0, badge.center().y - bg.size().y / 2.0),
                    bg,
                    pal.rest,
                );
                if resp.clicked() {
                    if is_collapsed {
                        collapsed.remove(&path);
                    } else {
                        collapsed.insert(path.clone());
                    }
                    ui.data_mut(|d| d.insert_temp(collapse_id, collapsed.clone()));
                }
                if !is_collapsed {
                    for m in &results[i..j] {
                        let (rect, resp) = row(ui, 25.0, &m.line_text, false);
                        if resp.hovered() {
                            ui.painter().rect_filled(rect, 0.0, pal.selected_bg);
                        }
                        paint_highlighted(
                            ui,
                            egui::pos2(rect.left() + 24.0, rect.center().y - 8.0),
                            &m.line_text,
                            &m.ranges,
                            13.0,
                            pal.rest,
                            rect.width() - 40.0,
                        );
                        if resp.clicked() {
                            app.jump_to_file_match(m);
                        }
                    }
                }
                i = j;
            }
        });
    let rule_y = results_resp.inner_rect.bottom();
    ui.painter().line_segment(
        [
            egui::pos2(ui.min_rect().left(), rule_y),
            egui::pos2(ui.min_rect().right(), rule_y),
        ],
        egui::Stroke::new(1.0_f32, pal.line),
    );
}

/// Paint one line with match ranges highlighted (Typora's pale
/// peach, same as the find bar's other-match colour).
fn paint_highlighted(
    ui: &Ui,
    pos: egui::Pos2,
    text: &str,
    ranges: &[(usize, usize)],
    size: f32,
    color: egui::Color32,
    max_width: f32,
) {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = max_width.max(8.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let plain = egui::text::TextFormat {
        font_id: egui::FontId::proportional(size),
        color,
        ..Default::default()
    };
    let (hit_bg, hit_fg) = crate::render::match_colors(false);
    let mut cursor = 0usize;
    for &(s, e) in ranges {
        let (s, e) = (s.min(text.len()), e.min(text.len()));
        if s > cursor {
            job.append(&text[cursor..s], 0.0, plain.clone());
        }
        if e > s.max(cursor) {
            job.append(
                &text[s.max(cursor)..e],
                0.0,
                egui::text::TextFormat {
                    background: hit_bg,
                    color: hit_fg,
                    ..plain.clone()
                },
            );
        }
        cursor = cursor.max(e);
    }
    if cursor < text.len() {
        job.append(&text[cursor..], 0.0, plain.clone());
    }
    if job.sections.is_empty() {
        job.append(text, 0.0, plain);
    }
    let galley = ui.fonts(|f| f.layout_job(job));
    ui.painter().galley(pos, galley, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_tree(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openmd-sidebar-{tag}-{}-{}",
            std::process::id(),
            crate::util::random_suffix()
        ));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::create_dir_all(dir.join(".hidden-dir")).unwrap();
        std::fs::write(dir.join("a.md"), "# A").unwrap();
        std::fs::write(dir.join(".hidden.md"), "# H").unwrap();
        std::fs::write(dir.join("sub/b.txt"), "b").unwrap();
        std::fs::write(dir.join("sub/c.md"), "# C").unwrap();
        std::fs::write(dir.join(".hidden-dir/d.md"), "# D").unwrap();
        dir
    }

    #[test]
    fn scan_hidden_toggle_and_glob_filter() {
        let dir = tmp_tree("scan");
        let expanded: HashSet<PathBuf> = [dir.join("sub")].into_iter().collect();
        let names = |v: &[TreeEntry]| {
            v.iter().map(|e| e.name.clone()).collect::<Vec<_>>()
        };
        // Default: hidden skipped, collapsed dirs not descended.
        let v = scan_folder(&dir, &HashSet::new());
        assert_eq!(names(&v), vec!["sub", "a.md"]);
        // Show hidden.
        let v = scan_folder_opts(&dir, &HashSet::new(), true, "");
        assert!(names(&v).contains(&".hidden.md".to_string()));
        assert!(names(&v).contains(&".hidden-dir".to_string()));
        // Glob finds matches in collapsed folders, keeps ancestors.
        let v = scan_folder_opts(&dir, &expanded, false, "*.md");
        assert_eq!(names(&v), vec!["sub", "c.md", "a.md"]);
        let v = scan_folder_opts(&dir, &expanded, false, "sub/*.txt");
        assert_eq!(names(&v), vec!["sub", "b.txt"]);
        assert!(scan_folder_opts(&dir, &expanded, false, "*.png").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_keyboard_selection_moves_and_clamps() {
        let mk = |n: &str| TreeEntry {
            path: PathBuf::from(n),
            name: n.to_string(),
            depth: 0,
            is_dir: false,
        };
        let entries = vec![mk("a.md"), mk("b.md"), mk("c.md")];
        assert_eq!(
            next_tree_selection(&entries, None, 1),
            Some(PathBuf::from("a.md"))
        );
        assert_eq!(
            next_tree_selection(&entries, None, -1),
            Some(PathBuf::from("c.md"))
        );
        assert_eq!(
            next_tree_selection(&entries, Some(Path::new("a.md")), -1),
            Some(PathBuf::from("a.md"))
        );
        assert_eq!(
            next_tree_selection(&entries, Some(Path::new("b.md")), 1),
            Some(PathBuf::from("c.md"))
        );
        assert_eq!(next_tree_selection(&[], None, 1), None);
    }

    #[cfg(unix)]
    #[test]
    fn scan_does_not_follow_symlink_cycle() {
        let dir = tmp_tree("link");
        // sub/loop -> dir (cycle) and linkdir -> sub.
        std::os::unix::fs::symlink(&dir, dir.join("sub/loop")).unwrap();
        std::os::unix::fs::symlink(dir.join("sub"), dir.join("linkdir")).unwrap();
        let expanded: HashSet<PathBuf> = [
            dir.join("sub"),
            dir.join("sub/loop"),
            dir.join("linkdir"),
        ]
        .into_iter()
        .collect();
        let v = scan_folder(&dir, &expanded);
        let names: Vec<_> = v.iter().map(|e| e.name.clone()).collect();
        // Links listed once, never descended (no repeated c.md).
        assert_eq!(names.iter().filter(|n| *n == "c.md").count(), 1, "{names:?}");
        let v = scan_folder_opts(&dir, &expanded, false, "*.md");
        let names: Vec<_> = v.iter().map(|e| e.name.clone()).collect();
        assert_eq!(names.iter().filter(|n| *n == "c.md").count(), 1, "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_keyboard_guard() {
        // Sidebar focused, nothing else: active.
        assert!(tree_keyboard_active(true, false, false, false, false, false, false));
        // Preview (sidebar not focused), QuickOpen/find/settings
        // open, filter typing, editing, IME: all inactive.
        assert!(!tree_keyboard_active(false, false, false, false, false, false, false));
        assert!(!tree_keyboard_active(true, false, false, false, false, true, false));
        assert!(!tree_keyboard_active(true, true, false, false, false, false, false));
        assert!(!tree_keyboard_active(true, false, false, false, true, false, false));
        assert!(!tree_keyboard_active(true, false, false, false, false, false, true));
    }

    #[test]
    fn truncate_middle_keeps_head_and_tail() {
        assert_eq!(truncate_middle("short", 20), "short");
        let long = "/home/user/very/long/path/to/document.md";
        let t = truncate_middle(long, 21);
        assert_eq!(t.chars().count(), 21);
        assert!(t.starts_with("/home/use"));
        assert!(t.ends_with("cument.md"));
        assert!(t.contains('…'));
        // CJK counts by chars, not bytes.
        let cjk = truncate_middle("这是一个非常非常长的标题用来测试", 9);
        assert_eq!(cjk.chars().count(), 9);
    }

    #[test]
    fn outline_filter_matches() {
        assert!(outline_matches("Getting Started", ""));
        assert!(outline_matches("Getting Started", "start"));
        assert!(outline_matches("中文标题", "标题"));
        assert!(!outline_matches("Getting Started", "xyz"));
    }

    #[test]
    fn articles_scan_breadth_order_and_title_excerpt() {
        let dir = tmp_tree("articles");
        std::fs::write(dir.join("a.md"), "# Alpha Title\n\nFirst paragraph here.").unwrap();
        std::fs::write(dir.join("sub/c.md"), "Plain first line\nSecond line").unwrap();
        std::fs::write(dir.join("sub/pic.png"), "x").unwrap();
        let v = scan_articles(&dir, false);
        let names: Vec<_> = v.iter().map(|a| a.stem.clone()).collect();
        // Root file first, then subfolder files; png/hidden excluded.
        assert_eq!(names, vec!["a", "b", "c"]);
        assert_eq!(v[0].title, "Alpha Title");
        assert_eq!(v[0].excerpt, "First paragraph here.");
        assert_eq!(v[0].ext, ".md");
        assert_eq!(v[2].title, "Plain first line");
        assert_eq!(v[2].excerpt, "Second line");
        assert_eq!(v[2].parent_name, "sub");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn excerpt_math_drops_equals_like_typora() {
        // D-02 residual: Typora shows `E mc^2 and \frac{a+b}{c}`.
        let (title, excerpt) = title_excerpt(
            "# Math Diagrams Callouts\n\nInline math $E=mc^2$ and $\\frac{a+b}{c}$ in a paragraph.\n",
        );
        assert_eq!(title, "Math Diagrams Callouts");
        assert_eq!(
            excerpt,
            "Inline math E mc^2 and \\frac{a+b}{c} in a paragraph."
        );
    }

    #[test]
    fn relative_time_buckets() {
        let now = std::time::SystemTime::now();
        let ago = |s: u64| Some(now - std::time::Duration::from_secs(s));
        assert_eq!(relative_time(ago(30), now), Some((1, "sidebar.minutes_ago")));
        assert_eq!(relative_time(ago(600), now), Some((10, "sidebar.minutes_ago")));
        assert_eq!(relative_time(ago(7200), now), Some((2, "sidebar.hours_ago")));
        assert_eq!(relative_time(ago(172800), now), Some((2, "sidebar.days_ago")));
        assert_eq!(relative_time(None, now), None);
    }

    #[test]
    fn dyn4_snap_short_content_does_not_spin() {
        // R4-02: forcing v=true every frame made short
        // content oscillate against the ScrollArea's own
        // bar-visibility animation, requesting a repaint
        // forever (and allocating a phantom bar). With
        // the measured show state the frame chain must
        // settle: no repaint requested once measured, for
        // both short (no bar) and long (bar) content.
        assert!(!sidebar_bar_show(100.0, 400.0));
        assert!(sidebar_bar_show(800.0, 400.0));
        assert!(!sidebar_bar_show(400.0, 400.0));
        for rows in [2usize, 40] {
            let ctx = egui::Context::default();
            let mut delays = Vec::new();
            for frame in 0..8 {
                let out = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::pos2(0.0, 0.0),
                            egui::vec2(300.0, 400.0),
                        )),
                        time: Some(frame as f64 / 60.0),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            snap_sidebar_bars(ui, "dyn4-test");
                            let out = egui::ScrollArea::vertical()
                                .id_salt("dyn4-test")
                                .show(ui, |ui| {
                                    for _ in 0..rows {
                                        ui.allocate_exact_size(
                                            egui::vec2(200.0, 20.0),
                                            egui::Sense::hover(),
                                        );
                                    }
                                });
                            store_sidebar_bar_show(ui, "dyn4-test", &out);
                        });
                    },
                );
                delays.push(
                    out.viewport_output
                        .get(&egui::ViewportId::ROOT)
                        .expect("root viewport output")
                        .repaint_delay,
                );
            }
            assert_eq!(
                delays.last(),
                Some(&std::time::Duration::MAX),
                "rows {rows} still requesting repaints: {delays:?}"
            );
        }
    }
}
