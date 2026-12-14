//! Menu bar: File / Edit / Paragraph / Format / View / Themes / Help.
//!
//! Visual model follows Typora's (native) menus, observed by running
//! the reference copy: generous row height, a check-mark gutter on the
//! left of every row (so labels align whether or not an item is
//! checked), the shortcut right-aligned in muted grey, a full-row
//! accent fill with contrasting text on hover, hairline separators
//! between groups, a chevron for submenus, and greyed-out disabled
//! items. egui's stock `ui.button("Label\tCtrl+S")` gives none of
//! that (shortcut glued to the label, checkbox/radio glyphs shifting
//! labels, pale hover), so menu rows are drawn by [`row`] here.
//!
//! All labels go through the i18n table (`app.t(...)`), so switching
//! the language in Settings re-labels the menus immediately. Shortcut
//! labels show the *effective* binding from `conf.user.json` (via
//! `app.bindings`), so a remapped shortcut shows its new key.

use crate::app::{FormatKind, OpenMdApp, ViewMode};
use crate::keybindings::format_shortcut;
use egui::containers::menu::{MenuConfig, SubMenu};
use egui::{Align2, Color32, Context, FontFamily, FontId, Id, Pos2, Response, Sense, Stroke, Ui};

const ROW_H: f32 = 29.0;
const LEFT_PAD: f32 = 10.0;
const GUTTER: f32 = 22.0; // check-mark column; labels start after it
const RIGHT_PAD: f32 = 12.0;
const SHORTCUT_GAP: f32 = 30.0; // min space between label and shortcut

#[derive(Clone, Copy)]
pub(crate) struct MenuStyle {
    text: Color32,
    muted: Color32,
    accent: Color32,
    border: Color32,
    panel_alt: Color32,
    bg: Color32,
    font: f32,
}

pub(crate) fn style_of(app: &OpenMdApp) -> MenuStyle {
    let t = &app.theme;
    MenuStyle {
        text: t.text,
        muted: t.muted,
        accent: t.accent,
        border: t.border,
        panel_alt: t.panel_alt,
        bg: t.bg,
        // Typora's menu text is a touch smaller than body text.
        font: (app.config.font_size - 1.0).clamp(12.5, 15.0),
    }
}

/// Text colour that stays readable on the accent hover fill
/// (white on the light themes' blue, dark on the dark themes'
/// pale accents).
fn on_accent(accent: Color32) -> Color32 {
    let lum = 0.2126 * accent.r() as f32 + 0.7152 * accent.g() as f32 + 0.0722 * accent.b() as f32;
    if lum > 150.0 {
        Color32::from_rgb(0x1a, 0x1d, 0x21)
    } else {
        Color32::WHITE
    }
}

/// Effective shortcut label for a command, if it has a binding.
pub(crate) fn sc(app: &OpenMdApp, command: &str) -> Option<String> {
    app.bindings.get(command).map(format_shortcut)
}

pub(crate) struct Row<'a> {
    label: &'a str,
    shortcut: Option<String>,
    /// `Some(true)` draws a check in the gutter; `Some(false)` and
    /// `None` leave it empty (the gutter is always reserved).
    checked: Option<bool>,
    enabled: bool,
    submenu: bool,
}

impl<'a> Row<'a> {
    pub(crate) fn new(label: &'a str) -> Self {
        Row { label, shortcut: None, checked: None, enabled: true, submenu: false }
    }
    pub(crate) fn shortcut(mut self, shortcut: Option<String>) -> Self {
        self.shortcut = shortcut;
        self
    }
    fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }
    pub(crate) fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

/// Width of this menu popup: at least `min_w`, at least the widest
/// row seen so far (remembered across frames, so every row — and its
/// hover fill — spans the full popup width, and long EN/繁體 labels
/// widen the menu instead of clipping their shortcut).
fn menu_width(ui: &Ui, key: &str, min_w: f32, needed: f32) -> f32 {
    let id = Id::new(("openmd-menu-width", key));
    // Remembered width only within one opening: after a frame
    // gap (menu closed) it resets, so switching UI language or
    // font size does not leave menus stuck at the widest width
    // they ever needed.
    let frame = ui.ctx().cumulative_frame_nr();
    let (stored_frame, stored) = ui
        .data(|d| d.get_temp::<(u64, f32)>(id))
        .unwrap_or((0, 0.0));
    let stored = if frame.saturating_sub(stored_frame) <= 1 {
        stored
    } else {
        0.0
    };
    let w = stored.max(min_w).max(needed);
    ui.data_mut(|d| d.insert_temp(id, (frame, w)));
    w
}

fn text_width(ui: &Ui, text: &str, font: FontId) -> f32 {
    ui.painter().layout_no_wrap(text.to_owned(), font, Color32::WHITE).size().x
}

/// Draw one menu row; the caller acts on `response.clicked()`.
pub(crate) fn row(ui: &mut Ui, st: &MenuStyle, key: &str, min_w: f32, r: Row<'_>) -> Response {
    let font = FontId::new(st.font, FontFamily::Proportional);
    let sc_font = FontId::new(st.font - 0.5, FontFamily::Proportional);
    let label_w = text_width(ui, r.label, font.clone());
    let right_w = match (&r.shortcut, r.submenu) {
        (Some(s), _) => SHORTCUT_GAP + text_width(ui, s, sc_font.clone()),
        (None, true) => 24.0,
        (None, false) => 0.0,
    };
    let needed = LEFT_PAD + GUTTER + label_w + right_w + RIGHT_PAD;
    let w = menu_width(ui, key, min_w, needed);
    let sense = if r.enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, ROW_H), sense);
    // Menu opened from the keyboard (Alt+mnemonic / F10 /
    // Left-Right switch): focus its first enabled row so
    // Up/Down/Enter work immediately.
    if r.enabled
        && ui
            .data(|d| d.get_temp::<bool>(Id::new("openmd-menu-focus-first")))
            .unwrap_or(false)
    {
        ui.data_mut(|d| d.insert_temp(Id::new("openmd-menu-focus-first"), false));
        resp.request_focus();
    }
    // Screen-reader identity (v19-c): the row is custom-painted, so
    // without widget_info its accesskit node is an unnamed unknown
    // and a reader cannot tell "Save" from "Quit". Checked rows
    // report their state; the shortcut rides along in the label.
    {
        let label = match &r.shortcut {
            Some(s) => format!("{} ({s})", r.label),
            None => r.label.to_string(),
        };
        match r.checked {
            Some(checked) => resp.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::SelectableLabel,
                    r.enabled,
                    checked,
                    &label,
                )
            }),
            None => resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, r.enabled, &label)
            }),
        }
    }

    // A submenu parent stays highlighted while the pointer is inside
    // the submenu (recorded last frame by `submenu`).
    let open_id = resp.id.with("submenu-open");
    let submenu_open = ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    let highlighted = r.enabled && (resp.hovered() || resp.has_focus() || submenu_open);

    let painter = ui.painter();
    let (fg, sc_fg) = if highlighted {
        painter.rect_filled(rect, 4.0, st.accent);
        let fg = on_accent(st.accent);
        (fg, fg.gamma_multiply(0.85))
    } else if r.enabled {
        (st.text, st.muted)
    } else {
        (st.muted.gamma_multiply(0.65), st.muted.gamma_multiply(0.55))
    };

    if r.checked == Some(true) {
        // Check mark drawn as two strokes (font glyphs for ✓ vary
        // across the bundled/CJK fonts).
        let c = Pos2::new(rect.left() + LEFT_PAD + 6.0, rect.center().y);
        let stroke = Stroke::new(1.7_f32, fg);
        painter.line_segment([c + egui::vec2(-4.5, 0.5), c + egui::vec2(-1.5, 3.5)], stroke);
        painter.line_segment([c + egui::vec2(-1.5, 3.5), c + egui::vec2(5.0, -4.0)], stroke);
    }
    painter.text(
        Pos2::new(rect.left() + LEFT_PAD + GUTTER, rect.center().y),
        Align2::LEFT_CENTER,
        r.label,
        font,
        fg,
    );
    if let Some(s) = &r.shortcut {
        painter.text(
            Pos2::new(rect.right() - RIGHT_PAD, rect.center().y),
            Align2::RIGHT_CENTER,
            s,
            sc_font,
            sc_fg,
        );
    } else if r.submenu {
        let c = Pos2::new(rect.right() - RIGHT_PAD - 2.0, rect.center().y);
        let stroke = Stroke::new(1.6_f32, sc_fg);
        painter.line_segment([c + egui::vec2(-2.5, -4.5), c + egui::vec2(2.5, 0.0)], stroke);
        painter.line_segment([c + egui::vec2(2.5, 0.0), c + egui::vec2(-2.5, 4.5)], stroke);
    }
    resp
}

/// Hairline group separator with breathing room above/below.
pub(crate) fn sep(ui: &mut Ui, st: &MenuStyle, key: &str, min_w: f32) {
    let w = menu_width(ui, key, min_w, 0.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 11.0), Sense::hover());
    ui.painter().line_segment(
        [
            Pos2::new(rect.left() + 4.0, rect.center().y),
            Pos2::new(rect.right() - 4.0, rect.center().y),
        ],
        Stroke::new(1.0_f32, st.border),
    );
}

/// A submenu row plus its popup (opens on hover, like Typora).
pub(crate) fn submenu<R>(
    ui: &mut Ui,
    st: &MenuStyle,
    key: &str,
    min_w: f32,
    label: &str,
    content: impl FnOnce(&mut Ui) -> R,
) {
    let mut r = Row::new(label);
    r.submenu = true;
    let resp = row(ui, st, key, min_w, r);
    let inner = SubMenu::new().show(ui, &resp, content);
    if inner.is_some() {
        // Menu keyboard navigation (Left/Right between top-level
        // menus) must not steal arrows from an open submenu.
        ui.data_mut(|d| {
            d.insert_temp(
                Id::new("openmd-submenu-open-frame"),
                ui.ctx().cumulative_frame_nr(),
            )
        });
    }
    let pointer_in_popup = inner
        .as_ref()
        .is_some_and(|i| ui.ctx().pointer_hover_pos().is_some_and(|p| i.response.rect.contains(p)));
    ui.data_mut(|d| d.insert_temp(resp.id.with("submenu-open"), resp.hovered() || pointer_in_popup));
}

/// Ignore item clicks for the first frames after a top-level menu
/// opens so the click that opened File cannot also fire Open/Save
/// (which used to block the UI thread inside rfd and freeze the app).
fn menu_clicks_allowed(ui: &Ui) -> bool {
    let id = Id::new("openmd-menu-click-guard");
    let frame = ui.ctx().cumulative_frame_nr();
    let (prev_frame, opened_at) = ui
        .data(|d| d.get_temp::<(u64, u64)>(id))
        .unwrap_or((0, frame));
    let opened_at = if frame.saturating_sub(prev_frame) > 1 {
        frame
    } else {
        opened_at
    };
    ui.data_mut(|d| d.insert_temp(id, (frame, opened_at)));
    frame.saturating_sub(opened_at) >= 2
}

/// Style applied inside menu popups (and inherited by submenus).
fn popup_config(st: MenuStyle) -> MenuConfig {
    MenuConfig::new().style(move |style: &mut egui::Style| {
        style.spacing.item_spacing = egui::vec2(0.0, 0.0);
        style.spacing.menu_margin = egui::Margin::same(5);
        style.visuals.menu_corner_radius = egui::CornerRadius::same(8);
        style.visuals.window_fill = st.bg;
        style.visuals.window_stroke = Stroke::new(1.0_f32, st.border);
        style.visuals.popup_shadow = egui::Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(48),
        };
    })
}

/// Open a top-level menu by index (keyboard navigation, v19).
/// egui's MenuButton is a memory popup keyed by
/// `button_id.with("popup")` (SubMenu/MenuState is only for
/// nested submenu buttons).
pub(crate) fn open_top_menu(app: &OpenMdApp, ctx: &Context, idx: usize) {
    for (i, id) in app.menu_button_ids.iter().enumerate() {
        if i == idx {
            egui::Popup::open_id(ctx, id.with("popup"));
        } else {
            egui::Popup::close_id(ctx, id.with("popup"));
        }
    }
    ctx.request_repaint();
}

pub fn show_menu_bar(app: &mut OpenMdApp, ctx: &Context, ui: &mut Ui) {
    let st = style_of(app);
    app.menu_button_ids.clear();
    egui::MenuBar::new()
        .config(popup_config(st))
        .style(move |style: &mut egui::Style| {
            style.spacing.button_padding = egui::vec2(9.0, 4.0);
            style.spacing.item_spacing.x = 2.0;
            style.spacing.interact_size.y = 27.0;
            let v = &mut style.visuals.widgets;
            v.inactive.weak_bg_fill = Color32::TRANSPARENT;
            v.inactive.bg_stroke = Stroke::NONE;
            v.inactive.fg_stroke.color = st.text;
            v.hovered.weak_bg_fill = crate::theme::blend(st.panel_alt, st.accent, 0.20);
            v.hovered.bg_stroke = Stroke::NONE;
            v.hovered.fg_stroke.color = st.text;
            v.open.weak_bg_fill = crate::theme::blend(st.panel_alt, st.accent, 0.26);
            v.open.bg_stroke = Stroke::NONE;
            v.open.fg_stroke.color = st.text;
            v.active.weak_bg_fill = crate::theme::blend(st.panel_alt, st.accent, 0.26);
            v.active.bg_stroke = Stroke::NONE;
            v.active.fg_stroke.color = st.text;
        })
        .ui(ui, |ui| {
            // Each top-level button is a plain egui Button (so the
            // open/hover state comes from the bar style above) with
            // menu-sized text; the popup rows are `row`s.
            macro_rules! top {
                ($label:expr, $body:expr) => {{
                    let (resp, inner) = egui::containers::menu::MenuButton::from_button(
                        egui::Button::new(egui::RichText::new($label).size(st.font)).corner_radius(4.0),
                    )
                    .ui(ui, $body);
                    app.menu_button_ids.push(resp.id);
                    (resp, inner)
                }};
            }

            top!(app.t("menu.file"), |ui: &mut Ui| {
                let (k, w) = ("file", 300.0);
                let clicks = menu_clicks_allowed(ui);
                // Prune once when the menu opens, not every frame.
                if !clicks {
                    app.prune_recent_files();
                }
                if clicks && row(ui, &st, k, w, Row::new(&app.t("file.new")).shortcut(sc(app, "new_document"))).clicked()
                {
                    ui.close();
                    app.new_document();
                } else if !clicks {
                    let _ = row(ui, &st, k, w, Row::new(&app.t("file.new")).shortcut(sc(app, "new_document")));
                }
                if clicks
                    && row(ui, &st, k, w, Row::new(&app.t("file.new_window")).shortcut(sc(app, "new_window"))).clicked()
                {
                    ui.close();
                    app.window_requests.push(crate::app::WindowRequest::NewWindow);
                } else if !clicks {
                    let _ = row(ui, &st, k, w, Row::new(&app.t("file.new_window")).shortcut(sc(app, "new_window")));
                }
                sep(ui, &st, k, w);
                if clicks && row(ui, &st, k, w, Row::new(&app.t("file.open")).shortcut(sc(app, "open_file"))).clicked()
                {
                    ui.close();
                    app.open_with_dialog();
                } else if !clicks {
                    let _ = row(ui, &st, k, w, Row::new(&app.t("file.open")).shortcut(sc(app, "open_file")));
                }
                if clicks && row(ui, &st, k, w, Row::new(&app.t("file.open_folder"))).clicked() {
                    ui.close();
                    app.open_folder_dialog();
                } else if !clicks {
                    let _ = row(ui, &st, k, w, Row::new(&app.t("file.open_folder")));
                }
                sep(ui, &st, k, w);
                if clicks
                    && row(ui, &st, k, w, Row::new(&app.t("file.quick_open")).shortcut(sc(app, "quick_open"))).clicked()
                {
                    ui.close();
                    app.qo_open();
                } else if !clicks {
                    let _ = row(
                        ui,
                        &st,
                        k,
                        w,
                        Row::new(&app.t("file.quick_open")).shortcut(sc(app, "quick_open")),
                    );
                }
                let recent = app.config.recent_files.clone();
                submenu(ui, &st, k, w, &app.t("file.recent"), |ui| {
                    let (k, w) = ("file-recent", 240.0);
                    if recent.is_empty() {
                        row(ui, &st, k, w, Row::new(&app.t("file.recent_none")).enabled(false));
                    }
                    for path in &recent {
                        let label = std::path::Path::new(path)
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| path.clone());
                        if clicks && row(ui, &st, k, w, Row::new(&label)).on_hover_text(path).clicked() {
                            ui.close();
                            app.load_file(std::path::PathBuf::from(path));
                        } else if !clicks {
                            let _ = row(ui, &st, k, w, Row::new(&label)).on_hover_text(path);
                        }
                    }
                    if !recent.is_empty() {
                        sep(ui, &st, k, w);
                        if clicks && row(ui, &st, k, w, Row::new(&app.t("file.recent_clear"))).clicked() {
                            ui.close();
                            app.clear_recent_files();
                        } else if !clicks {
                            let _ = row(ui, &st, k, w, Row::new(&app.t("file.recent_clear")));
                        }
                    }
                });
                if clicks
                    && row(
                        ui,
                        &st,
                        k,
                        w,
                        Row::new(&app.t("file.reopen_closed"))
                            .shortcut(sc(app, "reopen_closed"))
                            .enabled(!app.closed_files.is_empty()),
                    )
                    .clicked()
                {
                    ui.close();
                    app.reopen_closed_file();
                } else if !clicks {
                    let _ = row(
                        ui,
                        &st,
                        k,
                        w,
                        Row::new(&app.t("file.reopen_closed"))
                            .shortcut(sc(app, "reopen_closed"))
                            .enabled(!app.closed_files.is_empty()),
                    );
                }
                sep(ui, &st, k, w);
                if clicks && row(ui, &st, k, w, Row::new(&app.t("file.save")).shortcut(sc(app, "save"))).clicked() {
                    ui.close();
                    app.save();
                } else if !clicks {
                    let _ = row(ui, &st, k, w, Row::new(&app.t("file.save")).shortcut(sc(app, "save")));
                }
                if clicks
                    && row(ui, &st, k, w, Row::new(&app.t("file.save_as")).shortcut(sc(app, "save_as"))).clicked()
                {
                    ui.close();
                    app.save_as();
                } else if !clicks {
                    let _ = row(ui, &st, k, w, Row::new(&app.t("file.save_as")).shortcut(sc(app, "save_as")));
                }
                sep(ui, &st, k, w);
                if clicks && row(ui, &st, k, w, Row::new(&app.t("file.print"))).clicked() {
                    ui.close();
                    app.do_print();
                } else if !clicks {
                    let _ = row(ui, &st, k, w, Row::new(&app.t("file.print")));
                }
                if clicks && row(ui, &st, k, w, Row::new(&app.t("file.export_html"))).clicked() {
                    ui.close();
                    app.do_export_html();
                } else if !clicks {
                    let _ = row(ui, &st, k, w, Row::new(&app.t("file.export_html")));
                }
                if clicks && row(ui, &st, k, w, Row::new(&app.t("file.export_html_plain"))).clicked() {
                    ui.close();
                    app.do_export_html_plain();
                } else if !clicks {
                    let _ = row(ui, &st, k, w, Row::new(&app.t("file.export_html_plain")));
                }
                if clicks && row(ui, &st, k, w, Row::new(&app.t("file.export_pdf"))).clicked() {
                    ui.close();
                    app.do_export_pdf();
                } else if !clicks {
                    let _ = row(ui, &st, k, w, Row::new(&app.t("file.export_pdf")));
                }
                if clicks && row(ui, &st, k, w, Row::new(&app.t("file.export_png"))).clicked() {
                    ui.close();
                    app.do_export_png();
                } else if !clicks {
                    let _ = row(ui, &st, k, w, Row::new(&app.t("file.export_png")));
                }
                if clicks
                    && row(
                        ui,
                        &st,
                        k,
                        w,
                        Row::new(&app.t("file.export_previous")).enabled(app.config.last_export_kind.is_some()),
                    )
                    .clicked()
                {
                    ui.close();
                    app.do_export_previous();
                } else if !clicks {
                    let _ = row(
                        ui,
                        &st,
                        k,
                        w,
                        Row::new(&app.t("file.export_previous")).enabled(app.config.last_export_kind.is_some()),
                    );
                }
                submenu(ui, &st, k, w, &app.t("file.export_pandoc"), |ui| {
                    for (label, writer, ext) in crate::pandoc::EXPORT_FORMATS {
                        if clicks && row(ui, &st, "file-export-pandoc", 220.0, Row::new(label)).clicked() {
                            ui.close();
                            app.do_export_pandoc(writer, ext);
                        } else if !clicks {
                            let _ = row(ui, &st, "file-export-pandoc", 220.0, Row::new(label));
                        }
                    }
                });
                submenu(ui, &st, k, w, &app.t("file.import_pandoc"), |ui| {
                    for (label, exts, _reader) in crate::pandoc::IMPORT_FORMATS {
                        if clicks && row(ui, &st, "file-import-pandoc", 220.0, Row::new(label)).clicked() {
                            ui.close();
                            app.do_import_pandoc(exts);
                        } else if !clicks {
                            let _ = row(ui, &st, "file-import-pandoc", 220.0, Row::new(label));
                        }
                    }
                });
                sep(ui, &st, k, w);
                if clicks
                    && row(ui, &st, k, w, Row::new(&app.t("file.settings")).shortcut(sc(app, "settings"))).clicked()
                {
                    ui.close();
                    app.settings_open = true;
                } else if !clicks {
                    let _ = row(ui, &st, k, w, Row::new(&app.t("file.settings")).shortcut(sc(app, "settings")));
                }
                sep(ui, &st, k, w);
                if clicks
                    && row(ui, &st, k, w, Row::new(&app.t("file.close")).shortcut(sc(app, "close_document"))).clicked()
                {
                    ui.close();
                    app.close_document();
                } else if !clicks {
                    let _ = row(
                        ui,
                        &st,
                        k,
                        w,
                        Row::new(&app.t("file.close")).shortcut(sc(app, "close_document")),
                    );
                }
            });

            top!(app.t("menu.edit"), |ui: &mut Ui| {
                let (k, w) = ("edit", 300.0);
                if row(
                    ui,
                    &st,
                    k,
                    w,
                    Row::new(&app.t("edit.undo")).shortcut(sc(app, "undo")).enabled(!app.undo_stack.is_empty()),
                )
                .clicked()
                {
                    app.undo();
                    ui.close();
                }
                // Redo answers to both Ctrl+Shift+Z and Ctrl+Y; say so.
                let redo_sc = match (sc(app, "redo"), sc(app, "redo_alt")) {
                    (Some(a), Some(b)) => Some(format!("{a} / {b}")),
                    (a, _) => a,
                };
                if row(
                    ui,
                    &st,
                    k,
                    w,
                    Row::new(&app.t("edit.redo")).shortcut(redo_sc).enabled(!app.redo_stack.is_empty()),
                )
                .clicked()
                {
                    app.redo();
                    ui.close();
                }
                sep(ui, &st, k, w);
                // Cut / Copy / Paste act on the last-edited surface
                // (source editor, editing block, or the Preview
                // document), so they are enabled in every view mode.
                if row(ui, &st, k, w, Row::new(&app.t("edit.cut")).shortcut(sc(app, "cut"))).clicked() {
                    app.edit_cut();
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("edit.copy")).shortcut(sc(app, "copy"))).clicked() {
                    app.edit_copy();
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("edit.paste")).shortcut(sc(app, "paste"))).clicked() {
                    app.edit_paste();
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("edit.copy_html")).shortcut(sc(app, "copy_html"))).clicked() {
                    app.copy_html();
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("edit.copy_markdown")).shortcut(sc(app, "copy_markdown"))).clicked() {
                    app.copy_markdown();
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("edit.find")).shortcut(sc(app, "find"))).clicked() {
                    app.search.open = true;
                    app.search.show_replace = false;
                    app.search_focus_requested = true;
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("edit.replace")).shortcut(sc(app, "replace"))).clicked() {
                    app.search.open = true;
                    app.search.show_replace = true;
                    app.search_focus_requested = true;
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("view.file_search")).shortcut(sc(app, "file_search"))).clicked() {
                    app.sidebar_open = true;
                    app.sidebar_tab = crate::app::SidebarTab::Search;
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("edit.select_all")).shortcut(sc(app, "select_all"))).clicked() {
                    app.edit_select_all();
                    ui.close();
                }
            });

            top!(app.t("menu.paragraph"), |ui: &mut Ui| { paragraph_items(app, ui, &st); });

            top!(app.t("menu.format"), |ui: &mut Ui| { format_items(app, ui, &st); });

            top!(app.t("menu.view"), |ui: &mut Ui| {
                let (k, w) = ("view", 310.0);
                if row(
                    ui,
                    &st,
                    k,
                    w,
                    Row::new(&app.t("view.sidebar")).shortcut(sc(app, "toggle_sidebar")).checked(app.sidebar_open),
                )
                .clicked()
                {
                    app.sidebar_open = !app.sidebar_open;
                    ui.close();
                }
                // Typora View order: Outline / Articles / File Tree.
                if row(ui, &st, k, w, Row::new(&app.t("sidebar.outline")).shortcut(sc(app, "panel_outline"))).clicked() {
                    app.show_sidebar_panel(crate::app::SidebarTab::Outline);
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("sidebar.articles")).shortcut(sc(app, "panel_articles"))).clicked() {
                    app.show_sidebar_panel(crate::app::SidebarTab::Files);
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("sidebar.file_tree")).shortcut(sc(app, "panel_files"))).clicked() {
                    app.show_sidebar_panel(crate::app::SidebarTab::Files);
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("sidebar.search")).shortcut(sc(app, "panel_search"))).clicked() {
                    app.show_sidebar_panel(crate::app::SidebarTab::Search);
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("view.preview")).checked(app.view == ViewMode::Preview)).clicked() {
                    app.set_view(ViewMode::Preview);
                    ui.close();
                }
                if row(
                    ui,
                    &st,
                    k,
                    w,
                    Row::new(&app.t("view.source"))
                        .shortcut(sc(app, "toggle_source_mode"))
                        .checked(app.view == ViewMode::Source),
                )
                .clicked()
                {
                    app.set_view(ViewMode::Source);
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("view.split")).checked(app.view == ViewMode::Split)).clicked() {
                    app.set_view(ViewMode::Split);
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(
                    ui,
                    &st,
                    k,
                    w,
                    Row::new(&app.t("view.actual_size"))
                        .shortcut(sc(app, "zoom_reset"))
                        .checked((app.zoom - 1.0).abs() < 0.001),
                )
                .clicked()
                {
                    app.set_zoom(1.0);
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("view.zoom_in")).shortcut(sc(app, "zoom_in"))).clicked() {
                    app.set_zoom(app.zoom + 0.1);
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("view.zoom_out")).shortcut(sc(app, "zoom_out"))).clicked() {
                    app.set_zoom(app.zoom - 0.1);
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(
                    ui,
                    &st,
                    k,
                    w,
                    Row::new(&app.t("view.code_line_numbers")).checked(app.config.code_line_numbers),
                )
                .clicked()
                {
                    app.config.code_line_numbers = !app.config.code_line_numbers;
                    app.persist_config();
                    ui.close();
                }
                if row(
                    ui,
                    &st,
                    k,
                    w,
                    Row::new(&app.t("view.floating_toolbar")).checked(app.config.floating_toolbar),
                )
                .clicked()
                {
                    app.config.floating_toolbar = !app.config.floating_toolbar;
                    let ctx = ui.ctx().clone();
                    app.apply_config_live(&ctx);
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(
                    ui,
                    &st,
                    k,
                    w,
                    Row::new(&app.t("view.focus_mode")).shortcut(sc(app, "focus_mode")).checked(app.focus_mode),
                )
                .clicked()
                {
                    app.toggle_focus_mode();
                    ui.close();
                }
                if row(
                    ui,
                    &st,
                    k,
                    w,
                    Row::new(&app.t("view.typewriter_mode"))
                        .shortcut(sc(app, "typewriter_mode"))
                        .checked(app.typewriter_mode),
                )
                .clicked()
                {
                    app.toggle_typewriter_mode();
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("view.quick_open")).shortcut(sc(app, "quick_open"))).clicked() {
                    app.qo_open();
                    ui.close();
                }
            });

            top!(app.t("menu.themes"), |ui: &mut Ui| {
                for name in crate::user_themes::all_theme_names() {
                    if row(ui, &st, "themes", 200.0, Row::new(&name).checked(app.theme_name == name)).clicked() {
                        app.set_theme(&name, ctx);
                        ui.close();
                    }
                }
            });

            top!(app.t("menu.help"), |ui: &mut Ui| {
                let (k, w) = ("help", 260.0);
                if row(ui, &st, k, w, Row::new(&app.t("help.about"))).clicked() {
                    app.about_open = true;
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("help.check_updates"))).clicked() {
                    ctx.open_url(egui::OpenUrl::new_tab(
                        "https://github.com/xiaoyangtx996/OpenMD/releases",
                    ));
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("help.md_reference"))).clicked() {
                    app.md_reference_open = true;
                    ui.close();
                }
            });
        });
    // Keyboard-open request that arrived while the bar was
    // auto-hidden (no button ids recorded yet).
    if let Some(idx) = app.menu_pending_open.take() {
        if app.menu_button_ids.get(idx).is_some() {
            open_top_menu(app, ctx, idx);
            ctx.data_mut(|d| d.insert_temp(Id::new("openmd-menu-focus-first"), true));
            ctx.request_repaint();
        }
    }
}

/// Shared by the menu bar and the right-click submenu (v19).
pub(crate) fn paragraph_items(app: &mut OpenMdApp, ui: &mut Ui, st: &MenuStyle) {
    let (k, w) = ("paragraph", 280.0);
    for (level, cmd) in [
        (1u8, "heading_1"),
        (2, "heading_2"),
        (3, "heading_3"),
        (4, "heading_4"),
        (5, "heading_5"),
        (6, "heading_6"),
    ] {
        let label = app.tf("para.heading", &[&level.to_string()]);
        if row(ui, &st, k, w, Row::new(&label).shortcut(sc(app, cmd))).clicked() {
            app.set_heading(level);
            ui.close();
        }
}
if row(ui, &st, k, w, Row::new(&app.t("para.paragraph")).shortcut(sc(app, "paragraph"))).clicked() {
    app.set_heading(0);
    ui.close();
}
sep(ui, &st, k, w);
if row(ui, &st, k, w, Row::new(&app.t("para.table")).shortcut(sc(app, "insert_table"))).clicked() {
    app.insert_table_snippet();
    ui.close();
}
if row(ui, &st, k, w, Row::new(&app.t("para.code_block")).shortcut(sc(app, "insert_code_block"))).clicked() {
    app.insert_codeblock_snippet();
    ui.close();
}
if row(ui, &st, k, w, Row::new(&app.t("para.quote")).shortcut(sc(app, "quote_block"))).clicked() {
    app.quote_current_block();
    ui.close();
}
if row(ui, &st, k, w, Row::new(&app.t("para.math_block")).shortcut(sc(app, "insert_math_block"))).clicked() {
    app.insert_mathblock_snippet();
    ui.close();
}
sep(ui, &st, k, w);
if row(ui, &st, k, w, Row::new(&app.t("para.ordered_list")).shortcut(sc(app, "ordered_list"))).clicked() {
    app.toggle_list(true);
    ui.close();
}
if row(ui, &st, k, w, Row::new(&app.t("para.unordered_list")).shortcut(sc(app, "unordered_list"))).clicked() {
    app.toggle_list(false);
    ui.close();
}
if row(ui, &st, k, w, Row::new(&app.t("para.task_list"))).clicked() {
    app.insert_task_list();
    ui.close();
}
sep(ui, &st, k, w);
if row(ui, &st, k, w, Row::new(&app.t("para.toc"))).clicked() {
    app.insert_toc();
    ui.close();
}
if row(ui, &st, k, w, Row::new(&app.t("para.yaml_front_matter"))).clicked() {
    app.insert_yaml_front_matter();
    ui.close();
}
if row(ui, &st, k, w, Row::new(&app.t("para.horizontal_rule"))).clicked() {
    app.insert_horizontal_rule();
    ui.close();
}
}

/// Shared by the menu bar and the right-click submenu (v19).
pub(crate) fn format_items(app: &mut OpenMdApp, ui: &mut Ui, st: &MenuStyle) {
    let (k, w) = ("format", 300.0);
    // Typora's Format order: Strong / Emphasis /
    // Underline / Code, then Strike, then link & image.
    if row(ui, &st, k, w, Row::new(&app.t("fmt.bold")).shortcut(sc(app, "bold"))).clicked() {
        app.apply_format(FormatKind::Bold);
        ui.close();
}
if row(ui, &st, k, w, Row::new(&app.t("fmt.italic")).shortcut(sc(app, "italic"))).clicked() {
    app.apply_format(FormatKind::Italic);
    ui.close();
}
if row(ui, &st, k, w, Row::new(&app.t("fmt.underline")).shortcut(sc(app, "underline"))).clicked() {
    app.apply_format(FormatKind::Underline);
    ui.close();
}
if row(ui, &st, k, w, Row::new(&app.t("fmt.inline_code")).shortcut(sc(app, "inline_code"))).clicked() {
    app.apply_format(FormatKind::Code);
    ui.close();
}
sep(ui, &st, k, w);
if row(ui, &st, k, w, Row::new(&app.t("fmt.strikethrough")).shortcut(sc(app, "strikethrough"))).clicked() {
    app.apply_format(FormatKind::Strikethrough);
    ui.close();
}
// Extension formats: usable only while their switch
// is on (Settings → Markdown), greyed out otherwise
// so the menu still shows they exist.
if row(
    ui,
    &st,
    k,
    w,
    Row::new(&app.t("fmt.highlight")).enabled(app.ext.highlight),
)
.clicked()
{
    app.apply_format(FormatKind::Highlight);
    ui.close();
}
if row(
    ui,
    &st,
    k,
    w,
    Row::new(&app.t("fmt.superscript")).enabled(app.ext.superscript),
)
.clicked()
{
    app.apply_format(FormatKind::Superscript);
    ui.close();
}
if row(
    ui,
    &st,
    k,
    w,
    Row::new(&app.t("fmt.subscript")).enabled(app.ext.subscript),
)
.clicked()
{
    app.apply_format(FormatKind::Subscript);
    ui.close();
}
sep(ui, &st, k, w);
if row(ui, &st, k, w, Row::new(&app.t("fmt.link")).shortcut(sc(app, "insert_link"))).clicked() {
    app.apply_format(FormatKind::Link);
    ui.close();
}
if row(ui, &st, k, w, Row::new(&app.t("fmt.image")).shortcut(sc(app, "insert_image"))).clicked() {
    app.insert_image_dialog();
    ui.close();
}
if row(ui, &st, k, w, Row::new(&app.t("fmt.image_url"))).clicked() {
    app.insert_clipboard_image_url();
    ui.close();
}
if row(ui, &st, k, w, Row::new(&app.t("fmt.upload_all_images"))).clicked() {
    app.upload_all_local_images();
    ui.close();
}
sep(ui, &st, k, w);
if row(ui, &st, k, w, Row::new(&app.t("fmt.clear_format")).shortcut(sc(app, "clear_format"))).clicked() {
    app.clear_format();
    ui.close();
}
}

/// Right-click Insert submenu (v19): block insertions, acting
/// after the right-clicked/focused block.
pub(crate) fn insert_items(app: &mut OpenMdApp, ui: &mut Ui, st: &MenuStyle) {
    let (k, w) = ("insert", 280.0);
    if row(ui, &st, k, w, Row::new(&app.t("para.table")).shortcut(sc(app, "insert_table"))).clicked() {
        app.insert_table_snippet();
        ui.close();
    }
    if row(ui, &st, k, w, Row::new(&app.t("para.code_block")).shortcut(sc(app, "insert_code_block"))).clicked() {
        app.insert_codeblock_snippet();
        ui.close();
    }
    if row(ui, &st, k, w, Row::new(&app.t("para.math_block")).shortcut(sc(app, "insert_math_block"))).clicked() {
        app.insert_mathblock_snippet();
        ui.close();
    }
    if row(ui, &st, k, w, Row::new(&app.t("fmt.image")).shortcut(sc(app, "insert_image"))).clicked() {
        app.insert_image_dialog();
        ui.close();
    }
    sep(ui, &st, k, w);
    if row(ui, &st, k, w, Row::new(&app.t("para.task_list"))).clicked() {
        app.insert_task_list();
        ui.close();
    }
    if row(ui, &st, k, w, Row::new(&app.t("para.toc"))).clicked() {
        app.insert_toc();
        ui.close();
    }
    if row(ui, &st, k, w, Row::new(&app.t("para.horizontal_rule"))).clicked() {
        app.insert_horizontal_rule();
        ui.close();
    }
    if row(ui, &st, k, w, Row::new(&app.t("para.yaml_front_matter"))).clicked() {
        app.insert_yaml_front_matter();
        ui.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// v19-c: custom-painted menu rows must expose an accesskit
    /// label/role (and checked state), or a screen reader sees
    /// unnamed unknowns for every menu item.
    #[test]
    fn menu_rows_expose_accesskit_labels() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let st = MenuStyle {
            text: Color32::BLACK,
            muted: Color32::GRAY,
            accent: Color32::BLUE,
            border: Color32::GRAY,
            panel_alt: Color32::LIGHT_GRAY,
            bg: Color32::WHITE,
            font: 13.0,
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let out = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                row(ui, &st, "t", 200.0, Row::new("Save").shortcut(Some("Ctrl+S".into())));
                row(ui, &st, "t", 200.0, Row::new("Word Wrap").checked(true));
                row(ui, &st, "t", 200.0, Row::new("Quit").enabled(false));
            });
        });
        let update = out
            .platform_output
            .accesskit_update
            .expect("accesskit tree");
        let labels: Vec<(String, egui::accesskit::Role)> = update
            .nodes
            .iter()
            .filter_map(|(_, n)| n.label().map(|l| (l.to_string(), n.role())))
            .collect();
        assert!(
            labels.iter().any(|(l, r)| l == "Save (Ctrl+S)" && *r == egui::accesskit::Role::Button),
            "labels: {labels:?}"
        );
        assert!(
            labels.iter().any(|(l, _)| l == "Word Wrap"),
            "labels: {labels:?}"
        );
        assert!(
            labels.iter().any(|(l, _)| l == "Quit"),
            "labels: {labels:?}"
        );
        // The checked row reports toggled state.
        let wrap = update
            .nodes
            .iter()
            .map(|(_, n)| n)
            .find(|n| n.label() == Some("Word Wrap"))
            .expect("wrap node");
        assert_eq!(wrap.toggled(), Some(egui::accesskit::Toggled::True));
    }
}
