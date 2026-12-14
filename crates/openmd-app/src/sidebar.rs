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

const MD_EXTS: [&str; 6] = ["md", "markdown", "mdown", "mkd", "txt", "text"];

fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| MD_EXTS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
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
            natural_cmp(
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
fn row_label(ui: &mut Ui, text: &str, color: egui::Color32, selected: bool) -> egui::Response {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let width = ui.available_width().max(40.0);
    let height = font.size + 7.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), Sense::click());
    // Screen-reader identity + visible keyboard focus (v19-c): the
    // row is custom-painted, so it had neither an accesskit label
    // nor any focus indication — Tabbing through the file tree /
    // outline was invisible and unreadable.
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, text)
    });
    if selected || resp.hovered() {
        let fill = if selected {
            ui.visuals().selection.bg_fill
        } else {
            ui.visuals().widgets.hovered.weak_bg_fill
        };
        ui.painter().rect_filled(rect, 3.0, fill);
    }
    let mut job = egui::text::LayoutJob::simple(text.to_string(), font, color, width - 8.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let galley = ui.fonts(|f| f.layout_job(job));
    ui.painter().galley(
        egui::pos2(rect.left() + 4.0, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect.shrink(0.5),
            3.0,
            egui::Stroke::new(1.5_f32, ui.visuals().selection.stroke.color),
            egui::StrokeKind::Inside,
        );
    }
    resp.on_hover_text(text.to_string())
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
    if ui.input(|i| i.pointer.primary_clicked()) {
        if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
            app.sidebar_focused = ui.max_rect().contains(pos);
        }
    }
    ui.horizontal(|ui| {
        if ui
            .selectable_label(app.sidebar_tab == SidebarTab::Files, app.t("sidebar.files"))
            .clicked()
        {
            app.sidebar_tab = SidebarTab::Files;
        }
        if ui
            .selectable_label(app.sidebar_tab == SidebarTab::Outline, app.t("sidebar.outline"))
            .clicked()
        {
            app.sidebar_tab = SidebarTab::Outline;
        }
        if ui
            .selectable_label(app.sidebar_tab == SidebarTab::Search, app.t("sidebar.search"))
            .clicked()
        {
            app.sidebar_tab = SidebarTab::Search;
        }
    });
    ui.separator();
    match app.sidebar_tab {
        SidebarTab::Files => show_files(app, ui),
        SidebarTab::Outline => show_outline(app, ui),
        SidebarTab::Search => show_search(app, ui),
    }
}

fn show_files(app: &mut OpenMdApp, ui: &mut Ui) {
    ui.horizontal(|ui| {
        if ui.small_button(app.t("sidebar.new_file")).clicked() {
            if app.folder.is_some() {
                app.new_file_open = true;
            } else {
                app.status_msg = app.t("sidebar.open_folder_first");
            }
        }
        if ui.small_button(app.t("sidebar.open_folder")).clicked() {
            app.open_folder_dialog();
        }
    });
    ui.horizontal(|ui| {
        let mut show_hidden = app.config.show_hidden_files;
        if ui
            .checkbox(&mut show_hidden, app.t("sidebar.show_hidden"))
            .changed()
        {
            app.config.show_hidden_files = show_hidden;
            app.persist_config();
            if let Some(f) = app.folder.clone() {
                app.load_folder_contents(f);
            }
        }
    });
    ui.horizontal(|ui| {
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
    let Some(folder) = app.folder.clone() else {
        ui.label(RichText::new(app.t("sidebar.no_folder")).color(app.theme.muted));
        ui.label(RichText::new(app.t("sidebar.no_folder_hint")).small());
        return;
    };
    ui.add(
        egui::Label::new(
            RichText::new(folder.display().to_string())
                .small()
                .color(app.theme.muted),
        )
        .truncate(),
    )
    .on_hover_text(folder.display().to_string());
    ui.separator();
    if app.tree_entries.is_empty() {
        let key = if app.tree_filter.trim().is_empty() {
            "qo.no_results"
        } else {
            "sidebar.no_files_match"
        };
        ui.label(RichText::new(app.t(key)).color(app.theme.muted));
        return;
    }
    egui::ScrollArea::vertical()
        .id_salt("file-tree")
        .show(ui, |ui| {
            let entries = app.tree_entries.clone();
            for entry in entries {
                let indent = entry.depth as f32 * 14.0;
                ui.horizontal(|ui| {
                    ui.add_space(indent);
                    if entry.is_dir {
                        let open = app.expanded.contains(&entry.path);
                        let label = if open {
                            format!("▾ {}", entry.name)
                        } else {
                            format!("▸ {}", entry.name)
                        };
                        let sel = app.tree_selected.as_ref() == Some(&entry.path);
                        if row_label(ui, &label, app.theme.text, sel).clicked() {
                            app.tree_selected = Some(entry.path.clone());
                            if open {
                                app.expanded.remove(&entry.path);
                            } else {
                                app.expanded.insert(entry.path.clone());
                            }
                            if let Some(f) = app.folder.clone() {
                                app.load_folder_contents(f);
                            }
                        }
                    } else {
                        let selected = app.path.as_ref() == Some(&entry.path)
                            || app.tree_selected.as_ref() == Some(&entry.path);
                        let resp = row_label(
                            ui,
                            &entry.name,
                            if is_markdown(&entry.path) {
                                app.theme.text
                            } else {
                                app.theme.muted
                            },
                            selected,
                        );
                        if resp.clicked() {
                            app.tree_selected = Some(entry.path.clone());
                            if is_markdown(&entry.path) {
                                app.load_file(entry.path.clone());
                            } else {
                                app.status_msg = app.t("sidebar.only_markdown");
                            }
                        }
                        resp.context_menu(|ui| {
                            if ui.button(app.t("sidebar.rename")).clicked() {
                                app.rename_target = Some(entry.path.clone());
                                app.rename_buf = entry.name.clone();
                                ui.close();
                            }
                            if ui.button(app.t("sidebar.delete")).clicked() {
                                app.delete_target = Some(entry.path.clone());
                                ui.close();
                            }
                        });
                    }
                });
            }
        });
}

fn show_outline(app: &mut OpenMdApp, ui: &mut Ui) {
    if app.parsed.headings.is_empty() {
        // No headings at all: a filter box over an empty list
        // is dead chrome; just say so.
        ui.label(RichText::new(app.t("sidebar.no_headings")).color(app.theme.muted));
        return;
    }
    ui.horizontal(|ui| {
        ui.label(app.t("sidebar.filter"));
        let resp = egui::TextEdit::singleline(&mut app.outline_filter)
            .desired_width(150.0)
            .show(ui)
            .response;
        app.register_other_text_field(resp.id, TextFieldOwner::Sidebar);
        if resp.has_focus() {
            app.sidebar_text_focused = true;
            app.sidebar_focused = true;
        }
    });
    let headings: Vec<_> = app
        .parsed
        .headings
        .iter()
        .filter(|h| outline_matches(&h.text, &app.outline_filter))
        .cloned()
        .collect();
    if headings.is_empty() {
        // Headings exist but the filter hides them all — the
        // old message ("no headings in this document") was
        // simply wrong in this state.
        ui.label(
            RichText::new(app.t("sidebar.no_headings_match")).color(app.theme.muted),
        );
        return;
    }
    egui::ScrollArea::vertical()
        .id_salt("outline")
        .show(ui, |ui| {
            for h in headings {
                let indent = (h.level.saturating_sub(1)) as f32 * 14.0;
                ui.horizontal(|ui| {
                    ui.add_space(indent);
                    if row_label(ui, &h.text, app.theme.text, false).clicked() {
                        let map = app.parsed.source_map();
                        if let Some(bi) = map.block_index_at_offset(h.source_start) {
                            app.scroll_to = Some(bi);
                            if app.view != crate::app::ViewMode::Preview {
                                app.set_view(crate::app::ViewMode::Preview);
                                app.scroll_to = Some(bi);
                            }
                        }
                    }
                });
            }
        });
}

/// In-folder full-text search (ripgrep-style, respects .gitignore):
/// query, results with file + line, click a result to open the file
/// and jump to the match (via the find/replace state, so Ctrl+F and
/// this search are connected).
fn show_search(app: &mut OpenMdApp, ui: &mut Ui) {
    ui.label(RichText::new(app.t("sidebar.search_hint")).small().color(app.theme.muted));
    ui.horizontal(|ui| {
        ui.label(app.t("sidebar.search_in_files"));
        let resp = egui::TextEdit::singleline(&mut app.fs_query)
            .desired_width(150.0)
            .show(ui)
            .response;
        app.register_other_text_field(resp.id, TextFieldOwner::Sidebar);
        if resp.has_focus() {
            app.sidebar_text_focused = true;
            app.sidebar_focused = true;
        }
        if resp.lost_focus() && !app.ime_composing && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            app.run_file_search();
        }
        if ui.small_button(app.t("sidebar.search_button")).clicked() {
            app.run_file_search();
        }
    });
    if app.folder.is_none() {
        ui.label(RichText::new(app.t("sidebar.no_folder")).color(app.theme.muted));
        return;
    }
    if !app.fs_searched {
        return;
    }
    ui.label(
        RichText::new(app.tf("sidebar.matches", &[&app.fs_results.len().to_string()]))
            .small()
            .color(app.theme.muted),
    );
    if app.fs_results.is_empty() {
        ui.label(RichText::new(app.t("sidebar.no_results")).color(app.theme.muted));
        return;
    }
    egui::ScrollArea::vertical()
        .id_salt("file-search-results")
        .show(ui, |ui| {
            for m in app.fs_results.clone() {
                let label = format!(
                    "{}:{}  {}",
                    m.path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default(),
                    m.line_no,
                    m.line_text
                );
                if row_label(ui, &label, app.theme.text, false).clicked() {
                    app.jump_to_file_match(&m);
                }
            }
        });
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
}
