//! Menu bar: File / Edit / Paragraph / Format / View / Themes / Help.
//!
//! Visual model follows Typora's menus, measured by running the
//! reference copy side by side (1400x900, github theme): a 28px menu
//! bar, 32px menu rows at 14px text, labels 22px from the popup edge
//! (49px in menus that contain checkable items, where a check-mark
//! gutter is reserved), shortcuts right-aligned 22px from the edge
//! in muted grey, a full-bleed accent fill with white text on hover,
//! 17px hairline separator bands, a small chevron for submenus, and
//! greyed-out disabled items. Typora's own context menu is a smaller
//! custom popup (28px rows, 13px text, pale-grey hover); [`ctx_style`]
//! mirrors that. egui's stock `ui.button("Label\tCtrl+S")` gives none
//! of that, so menu rows are drawn by [`row`] here.
//!
//! All labels go through the i18n table (`app.t(...)`), so switching
//! the language in Settings re-labels the menus immediately. Shortcut
//! labels show the *effective* binding from `conf.user.json` (via
//! `app.bindings`), so a remapped shortcut shows its new key.

use crate::app::{FormatKind, OpenMdApp, ViewMode};
use crate::keybindings::format_shortcut;
use egui::containers::menu::MenuConfig;
use egui::{Align2, Color32, Context, FontFamily, FontId, Id, Pos2, Response, Sense, Stroke, Ui};

const SHORTCUT_GAP: f32 = 8.0; // min space between label and shortcut

#[derive(Clone, Copy)]
pub(crate) struct MenuStyle {
    text: Color32,
    muted: Color32,
    disabled: Color32,
    hover_fill: Color32,
    hover_text: Color32,
    sep: Color32,
    border: Color32,
    panel_alt: Color32,
    bg: Color32,
    font: f32,
    row_h: f32,
    label_pad: f32,
    right_pad: f32,
    /// Context-menu flavour (smaller rows, pale hover).
    ctx: bool,
    /// Content-adaptive width (R5 D-27 third-level submenus:
    /// Typora sizes them to their longest label — zoom 88px,
    /// convert 143px, insert-rule 191px — not the constant
    /// top-level width).
    adaptive: bool,
}

/// Top-level menu style. On light themes the colours are the ones
/// measured from Typora's (native) menus — near-black text, grey
/// shortcuts, blue hover fill — rather than the document theme's
/// accent, because Typora's menus do not follow the document theme.
/// Dark themes keep their tokens so menus stay dark with the app.
pub(crate) fn style_of(app: &OpenMdApp) -> MenuStyle {
    let t = &app.theme;
    if t.dark {
        MenuStyle {
            text: t.text,
            muted: t.muted,
            disabled: t.muted.gamma_multiply(0.65),
            hover_fill: t.accent,
            hover_text: on_accent(t.accent),
            sep: crate::theme::blend(t.bg, t.text, 0.14),
            border: t.border,
            panel_alt: t.panel_alt,
            bg: t.bg,
            font: 14.0,
            row_h: 32.0,
            label_pad: 21.0,
            right_pad: 24.0,
            ctx: false,
            adaptive: false,
        }
    } else {
        MenuStyle {
            text: Color32::from_rgb(0x2e, 0x34, 0x36),
            muted: Color32::from_rgb(0x8a, 0x8f, 0x91),
            disabled: Color32::from_rgb(0xa6, 0xa6, 0xa6),
            hover_fill: Color32::from_rgb(0x35, 0x84, 0xe4),
            hover_text: Color32::WHITE,
            sep: Color32::from_rgb(0xe6, 0xe6, 0xe6),
            border: Color32::from_rgb(0xdc, 0xdc, 0xdc),
            panel_alt: t.panel_alt,
            bg: t.bg,
            font: 14.0,
            row_h: 32.0,
            label_pad: 21.0,
            right_pad: 24.0,
            ctx: false,
            adaptive: false,
        }
    }
}

/// Context-menu style: Typora's right-click popup is a custom
/// 13px/28px-row menu with a pale grey hover, unlike the native
/// top-level menus.
pub(crate) fn ctx_style(app: &OpenMdApp) -> MenuStyle {
    let mut st = style_of(app);
    st.font = 13.0;
    st.row_h = 28.0;
    st.label_pad = 20.0;
    st.right_pad = 16.0;
    st.ctx = true;
    if app.theme.dark {
        st.hover_fill = crate::theme::blend(st.panel_alt, app.theme.accent, 0.30);
        st.hover_text = st.text;
    } else {
        st.hover_fill = Color32::from_rgb(0xf0, 0xf0, 0xf0);
        st.hover_text = st.text;
        st.sep = Color32::from_rgb(0xeb, 0xeb, 0xeb);
    }
    st
}

impl MenuStyle {
    /// Menus containing checkable items reserve a check-mark gutter:
    /// labels start at 49px and the check sits at ~22px, as measured
    /// in Typora's Paragraph/Format/View/Themes menus. File/Edit/Help
    /// have no checkable items and labels start at 22px.
    fn with_gutter(mut self) -> Self {
        self.label_pad = 49.0;
        // Typora shortcut right pad ~16px in gutter menus;
        // 24 truncated 显示／隐藏侧边栏 (D-28).
        self.right_pad = 16.0;
        self
    }

    /// Content-adaptive variant for third-level submenus
    /// (R5 D-27), with the label/right pads measured there:
    /// no check gutter on zoom/convert (labels 21-22px from
    /// the edge), gutter kept on the checked insert-rule.
    fn adaptive(mut self, label_pad: f32, right_pad: f32) -> Self {
        self.label_pad = label_pad;
        self.right_pad = right_pad;
        self.adaptive = true;
        self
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
    app.bindings.get(command).map(|b| {
        let label = format_shortcut(b);
        // Typora localizes key names in Chinese menus.
        if matches!(app.lang, crate::i18n::Lang::ZhCn | crate::i18n::Lang::ZhTw) {
            label
                .replace("Comma", "逗号")
                .replace("Up Arrow", "向上箭头")
                .replace("Down Arrow", "向下箭头")
                .replace("Left Arrow", "向左箭头")
                .replace("Right Arrow", "向右箭头")
                .replace("Tab", "Tab 键")
        } else {
            label
        }
    })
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
    pub(crate) fn checked(mut self, checked: bool) -> Self {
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
/// Typora's top-level (and submenu) popup width: constant
/// 267px for every menu, whatever the longest label is
/// (measured r2: File/Edit/Paragraph/Format/View/Themes/Help
/// all 267). Over-long labels ellipsise in `row`.
pub(crate) const MENU_W: f32 = 267.0;

/// Paragraph menu width (R5 D-26): Typora's panel measures
/// 285px (x115-400) against OpenMD's 266px at MENU_W; the
/// row width is panel+1, as with MENU_W (267 -> 266 panel).
pub(crate) const PARAGRAPH_MENU_W: f32 = MENU_W + 19.0;

/// Context-menu width (R5 D-38): Typora's panel measures
/// 225px (x300-525); the old 256 row width gave a 258px
/// panel (+33 overshoot), so the row width is 225-2.
pub(crate) const CTX_MENU_W: f32 = 223.0;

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

// ---------------------------------------------------------------------------
// Submenu hover intent + menu keyboard navigation (F-40).
//
// egui's stock SubMenu closed both levels when the pointer
// moved from Format > Image into the third-level Zoom
// popup: the percentages were unreachable by pointer, and
// Down/Right keyboard navigation produced no highlight.
// Submenus are therefore driven explicitly here with
// hover intent (R6 F-40): while the pointer travels inside
// the safe triangle from its last position on the submenu
// row to the popup's near corners, moving towards the
// popup, the submenu stays open and a sibling submenu it
// crosses does not open yet — however slow the diagonal.
// The intent deadline renews only while the pointer keeps
// moving towards the popup inside the triangle, so
// settling on a sibling row (or leaving the triangle)
// switches/closes after a short dwell delay instead. Rows
// register themselves each frame so Down/Up/Home/End can
// move the focus (highlight) within one menu level, Right
// opens a submenu and focuses its first row, Left closes
// it and refocuses the parent row, Enter/Space activates.
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MenuRowReg {
    id: Id,
    parent: Id,
    ancestors: Vec<Id>,
    enabled: bool,
    /// Row opens a submenu: Right belongs to it, not to
    /// top-level menu switching (R6 F-40 keyboard).
    submenu: bool,
    rect: egui::Rect,
    frame: u64,
}

#[derive(Clone)]
struct SubmenuPopupReg {
    owner: Id,
    ancestors: Vec<Id>,
    rect: egui::Rect,
    frame: u64,
}

fn menu_rows_id() -> Id {
    Id::new("openmd-menu-rows")
}

fn submenu_popups_id() -> Id {
    Id::new("openmd-submenu-popups")
}

fn submenu_ancestors(ctx: &Context) -> Vec<Id> {
    ctx.data(|d| {
        d.get_temp::<Vec<Id>>(Id::new("openmd-submenu-ancestors"))
            .unwrap_or_default()
    })
}

fn set_submenu_ancestors(ctx: &Context, ancestors: Vec<Id>) {
    ctx.data_mut(|d| d.insert_temp(Id::new("openmd-submenu-ancestors"), ancestors));
}

/// Dwell delay before a hovered sibling takes over from
/// the open submenu (R6 F-40): long enough to cross a
/// sibling row diagonally, short enough that settling on
/// the sibling still feels like a hover switch.
const SUBMENU_INTENT_DELAY: f64 = 0.45;

/// Cap on mid-diagonal stillness inside the safe
/// triangle that still renews the intent deadline
/// (R7 F-40). Parking on a crossed sibling longer than
/// this is a deliberate hover switch.
const SUBMENU_INTENT_PAUSE_CAP: f64 = 1.2;

/// Safe triangle for hover intent: apex is the pointer's
/// last position on the submenu row, base is the popup's
/// near (left) edge — submenus here always open to the
/// right. Pointer inside it is plausibly travelling to the
/// popup, even while crossing sibling rows below/above.
fn in_safe_triangle(apex: Pos2, popup: egui::Rect, pos: Pos2) -> bool {
    // Only the span between apex and the popup edge counts;
    // inside the popup itself is handled separately, and
    // left of the apex the pointer is heading back.
    if pos.x < apex.x || pos.x > popup.left() {
        return false;
    }
    // A few px of slack on the base corners, as in the
    // classic menu-aim formulation.
    let top = Pos2::new(popup.left(), popup.top() - 4.0);
    let bottom = Pos2::new(popup.left(), popup.bottom() + 4.0);
    let sign = |a: Pos2, b: Pos2, c: Pos2| {
        (a.x - c.x) * (b.y - c.y) - (b.x - c.x) * (a.y - c.y)
    };
    let d1 = sign(pos, apex, top);
    let d2 = sign(pos, top, bottom);
    let d3 = sign(pos, bottom, apex);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

/// Hover intent published by the currently open submenu of
/// one parent menu, so a sibling row crossed diagonally
/// delays opening until the intent deadline passes (the
/// pointer settled on it) instead of taking over at once
/// and stranding the click on its own items (R6 F-40:
/// slow diagonal to Zoom > 50% executed Convert > HTML).
#[derive(Clone, Copy)]
struct SubmenuIntent {
    owner: Id,
    apex: Pos2,
    popup: egui::Rect,
    deadline: f64,
}

impl SubmenuIntent {
    fn blocks(&self, other: Id, pos: Option<Pos2>, now: f64) -> bool {
        self.owner != other
            && now < self.deadline
            && pos.is_some_and(|pos| in_safe_triangle(self.apex, self.popup, pos))
    }
}

/// Pure open/close decision for one submenu (F-40), split
/// out so the pointer-travel cases are unit-testable.
#[allow(clippy::too_many_arguments)]
fn submenu_decision(
    open: bool,
    in_row: bool,
    in_popup_or_descendant: bool,
    intent_active: bool,
    focused_inside: bool,
    in_parent_menu: bool,
    sibling_took_over: bool,
    grace_active: bool,
    close_requested: bool,
) -> bool {
    if close_requested {
        return false;
    }
    if in_row {
        return true;
    }
    if !open {
        return false;
    }
    // Diagonal travel inside the safe triangle wins over
    // everything else: the sibling it crosses is gated by
    // the published intent and must not close this popup.
    if intent_active {
        return true;
    }
    // A sibling submenu taking over closes this one even
    // when keyboard focus is inside it (R6 review): focus
    // entered Zoom by keyboard, then the pointer hovered
    // Convert — both popups stayed up, overlapping. The
    // caller clears the stranded keyboard focus.
    if sibling_took_over {
        return false;
    }
    if in_popup_or_descendant || focused_inside {
        return true;
    }
    // Pointer settled on another entry of the parent menu:
    // close, unless the intent deadline has not passed yet
    // (it only just left this submenu / stopped moving).
    if in_parent_menu && !grace_active {
        return false;
    }
    // Pointer outside the parent menu entirely (overshoot
    // past the popup included): the menu stays up until a
    // click / Esc, as in Typora.
    true
}

/// Does this Left/Right key belong to submenu navigation
/// rather than top-level menu switching? Right on a
/// focused submenu row expands it; Left with focus inside
/// a submenu returns to the parent row. Without this the
/// top-level switch in `handle_shortcuts` — which runs
/// before the menu bar draws — stole Right from the
/// not-yet-open Image row and switched Format -> View,
/// dropping the highlight (R6 F-40 keyboard).
pub(crate) fn menu_arrow_belongs_to_submenu(ctx: &Context, right: bool) -> bool {
    let Some(focused) = ctx.memory(|m| m.focused()) else {
        return false;
    };
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
        .unwrap_or_default()
        .iter()
        .any(|reg| {
            reg.id == focused
                && reg.frame + 1 >= frame
                && if right { reg.submenu } else { !reg.ancestors.is_empty() }
        })
}

fn consume_key(ctx: &Context, key: egui::Key) {
    ctx.input_mut(|i| {
        i.events.retain(|e| {
            !matches!(e, egui::Event::Key { key: k, pressed: true, .. } if *k == key)
        })
    });
}

/// Down/Up with a menu open but no row focused yet (mouse
/// opened it): focus the first/last enabled row of the
/// deepest open menu level so the highlight appears (F-40).
fn menu_keyboard_fallback(ctx: &Context) {
    let down = ctx.input(|i| i.key_pressed(egui::Key::ArrowDown));
    let up = ctx.input(|i| i.key_pressed(egui::Key::ArrowUp));
    if !down && !up {
        return;
    }
    if !egui::Popup::is_any_open(ctx) {
        return;
    }
    let frame = ctx.cumulative_frame_nr();
    let all_rows: Vec<MenuRowReg> = ctx
        .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.frame + 1 >= frame && r.enabled)
        .collect();
    let latest = all_rows.iter().map(|r| r.frame).max();
    let rows: Vec<MenuRowReg> = all_rows
        .into_iter()
        .filter(|r| Some(r.frame) == latest)
        .collect();
    if rows.is_empty() {
        return;
    }
    let focused = ctx.memory(|m| m.focused());
    if focused.is_some_and(|f| rows.iter().any(|r| r.id == f)) {
        return; // row() itself handles navigation from here
    }
    let deepest = rows.iter().map(|r| r.ancestors.len()).max().unwrap_or(0);
    let level: Vec<&MenuRowReg> = rows
        .iter()
        .filter(|r| r.ancestors.len() == deepest)
        .collect();
    // Only the deepest level's own parent group.
    let parent = level.first().map(|r| r.parent);
    let group: Vec<&&MenuRowReg> = level.iter().filter(|r| Some(r.parent) == parent).collect();
    let target = if down { group.first() } else { group.last() };
    if let Some(target) = target {
        ctx.memory_mut(|m| m.request_focus(target.id));
        consume_key(ctx, if down { egui::Key::ArrowDown } else { egui::Key::ArrowUp });
        ctx.request_repaint();
    }
}

/// Release keyboard focus stranded on a menu row after its
/// menu closed (R6 review): Enter activating a row (or Esc
/// closing the popup) left focus on the vanished row, so
/// Preview's Enter/F2 entry — which skips while anything is
/// focused — and plain typing went nowhere. Called at the
/// top of shortcut handling, before any key is interpreted;
/// while a popup is still open the focus is live navigation
/// state and stays.
pub(crate) fn release_stale_menu_focus(ctx: &Context) {
    if egui::Popup::is_any_open(ctx) {
        return;
    }
    let Some(focused) = ctx.memory(|m| m.focused()) else {
        return;
    };
    let is_menu_row = ctx
        .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
        .unwrap_or_default()
        .iter()
        .any(|reg| reg.id == focused);
    if is_menu_row {
        ctx.memory_mut(|m| m.surrender_focus(focused));
    }
}

/// Draw one menu row; the caller acts on `response.clicked()`.
pub(crate) fn row(ui: &mut Ui, st: &MenuStyle, key: &str, min_w: f32, r: Row<'_>) -> Response {
    // Typora's menu labels end in three ASCII dots, not the
    // single ellipsis glyph the zh table carries (R5 D-27:
    // 插入本地图片... / 复制／粘贴为...). Normalise here so
    // every menu flavour matches without churning i18n.
    let label_dots: String;
    let r = if r.label.contains('…') {
        label_dots = r.label.replace('…', "...");
        Row { label: &label_dots, ..r }
    } else {
        r
    };
    let font = FontId::new(st.font, FontFamily::Proportional);
    // Typora shows shortcuts at the same size as labels, in grey.
    let sc_font = font.clone();
    let label_w = text_width(ui, r.label, font.clone());
    let right_w = match (&r.shortcut, r.submenu) {
        (Some(s), _) => SHORTCUT_GAP + text_width(ui, s, sc_font.clone()),
        (None, true) => 24.0,
        (None, false) => 0.0,
    };
    let needed = st.label_pad + label_w + right_w + st.right_pad;
    // Top-level menus and their submenus are a constant
    // 267px (Typora), the Paragraph menu 285px panel
    // (R5 D-26); the context-menu flavour and third-level
    // submenus size to content (R5 D-27). `min_w` is the
    // floor for the latter two, ignored for the former.
    let w = if st.ctx || st.adaptive {
        menu_width(ui, key, min_w, needed)
    } else if key == "paragraph" {
        PARAGRAPH_MENU_W
    } else {
        MENU_W
    };
    // Ellipsise a label that would run into the shortcut at
    // the constant width (long EN labels, recent-file paths:
    // paths keep head+tail so the file name stays visible).
    let max_label_w = (w - st.label_pad - right_w - st.right_pad).max(24.0);
    let label_owned: String;
    let label: &str = if label_w > max_label_w {
        // Ellipsise by measured width: a fixed px/char budget
        // over-truncated CJK labels (复制为 Markdown… / 应用内
        // 窗口切换… in R3, D-25/D-28) that actually fit.
        let ellipsis_w = text_width(ui, "...", font.clone());
        let mut s = String::new();
        let mut w_acc = 0.0;
        for ch in r.label.chars() {
            let cw = text_width(ui, &ch.to_string(), font.clone());
            if w_acc + cw + ellipsis_w > max_label_w {
                break;
            }
            s.push(ch);
            w_acc += cw;
        }
        s.push_str("...");
        label_owned = s;
        &label_owned
    } else {
        r.label
    };
    let sense = if r.enabled { Sense::click() } else { Sense::hover() };
    let (rect, mut resp) = ui.allocate_exact_size(egui::vec2(w, st.row_h), sense);
    // Register for keyboard navigation (F-40): parent menu
    // id + ancestor submenu rows identify this menu level.
    {
        let frame = ui.ctx().cumulative_frame_nr();
        let ancestors = submenu_ancestors(ui.ctx());
        let parent = ui.id();
        ui.ctx().data_mut(|d| {
            let rows = d
                .get_temp_mut_or_insert_with(menu_rows_id(), Vec::<MenuRowReg>::new);
            rows.retain(|reg| reg.frame + 1 >= frame && reg.id != resp.id);
            rows.push(MenuRowReg {
                id: resp.id,
                parent,
                ancestors,
                enabled: r.enabled,
                submenu: r.submenu,
                rect,
                frame,
            });
        });
    }
    // Menu rows capture arrows/Tab themselves (below and
    // in `submenu`): without the focus lock, egui's
    // spatial focus navigation also moves focus at end of
    // frame — Left from Zoom > 25% landed on the Image
    // row instead of Zoom, and Down could skip rows
    // (R6 F-40 keyboard).
    if r.enabled {
        ui.ctx().memory_mut(|m| {
            m.set_focus_lock_filter(
                resp.id,
                egui::EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: false,
                },
            )
        });
    }
    // Keyboard: Enter/Space activates the focused row;
    // Down/Up/Home/End move within this menu level; Left
    // closes the containing submenu (F-40). Right is
    // handled by `submenu` for submenu rows.
    if r.enabled && resp.has_focus() {
        let ctx = ui.ctx().clone();
        let (enter, space, down, up, home, end, left) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Space),
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::Home),
                i.key_pressed(egui::Key::End),
                i.key_pressed(egui::Key::ArrowLeft),
            )
        });
        if enter || space {
            resp.flags
                .insert(egui::response::Flags::FAKE_PRIMARY_CLICKED);
            // Activation closes the menu: do not leave focus
            // on this row once it vanishes (R6 review;
            // `release_stale_menu_focus` covers Esc /
            // click-away closes). Submenu rows keep focus —
            // `submenu` reads it to focus the first child.
            if !r.submenu {
                resp.surrender_focus();
            }
            consume_key(&ctx, if enter { egui::Key::Enter } else { egui::Key::Space });
        } else if down || up || home || end {
            let frame = ctx.cumulative_frame_nr();
            let parent = ui.id();
            let rows: Vec<MenuRowReg> = ctx
                .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                .unwrap_or_default();
            // This level's rows, merging this frame's
            // registrations so far with last frame's for
            // rows not redrawn yet. Reading only last
            // frame's rows lost the focused row itself —
            // its current registration replaces the old
            // one before this handler runs — so Down/Up
            // silently did nothing and egui's spatial
            // focus navigation was doing the work (and
            // overshooting on Left/Right, R6 F-40).
            let mut level: Vec<MenuRowReg> = Vec::new();
            for reg in rows.iter().filter(|reg| {
                reg.parent == parent && reg.enabled && reg.frame + 1 >= frame
            }) {
                match level.iter_mut().find(|r| r.id == reg.id) {
                    Some(existing) if reg.frame >= existing.frame => {
                        *existing = reg.clone();
                    }
                    Some(_) => {}
                    None => level.push(reg.clone()),
                }
            }
            level.sort_by(|a, b| {
                a.rect
                    .top()
                    .partial_cmp(&b.rect.top())
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| {
                        a.rect
                            .left()
                            .partial_cmp(&b.rect.left())
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
            });
            if let Some(pos) = level.iter().position(|reg| reg.id == resp.id) {
                let n = level.len();
                let target = if down {
                    level[(pos + 1) % n].id
                } else if up {
                    level[(pos + n - 1) % n].id
                } else if home {
                    level[0].id
                } else {
                    level[n - 1].id
                };
                ctx.memory_mut(|m| m.request_focus(target));
                ctx.request_repaint();
            }
            consume_key(
                &ctx,
                if down {
                    egui::Key::ArrowDown
                } else if up {
                    egui::Key::ArrowUp
                } else if home {
                    egui::Key::Home
                } else {
                    egui::Key::End
                },
            );
        } else if left {
            let ancestors = submenu_ancestors(&ctx);
            if let Some(owner) = ancestors.last() {
                ctx.data_mut(|d| {
                    d.insert_temp(Id::new("openmd-submenu-close-request"), *owner)
                });
                ctx.memory_mut(|m| m.request_focus(*owner));
                consume_key(&ctx, egui::Key::ArrowLeft);
                ctx.request_repaint();
            }
        }
    }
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
    // Submenu opened from the keyboard (Right/Enter):
    // focus its first enabled child row. Targeted by the
    // submenu row id — a plain bool was consumed by the
    // next row drawn in the parent menu (popup content
    // draws after it), leaving focus on the parent row
    // and relying on egui spatial navigation to rescue
    // it (R6 F-40 keyboard).
    if r.enabled {
        let frame = ui.ctx().cumulative_frame_nr();
        let target = ui.data(|d| {
            d.get_temp::<(Id, u64)>(Id::new("openmd-submenu-focus-first-child"))
        });
        if let Some((owner, set_frame)) = target {
            if frame.saturating_sub(set_frame) > 2 {
                ui.data_mut(|d| {
                    d.remove::<(Id, u64)>(Id::new("openmd-submenu-focus-first-child"))
                });
            } else if submenu_ancestors(ui.ctx()).last() == Some(&owner) {
                ui.data_mut(|d| {
                    d.remove::<(Id, u64)>(Id::new("openmd-submenu-focus-first-child"))
                });
                resp.request_focus();
                ui.ctx().request_repaint();
            }
        }
    }
    // NOTE: do not call `widget_info` here. On Windows, AccessKit/UIA
    // updates for every hovered custom menu row (File has ~20) can
    // deadlock the UI thread — the window becomes "未响应" after
    // hovering a few items. Screen-reader labels can return once
    // that stack is proven safe again.

    // A submenu parent stays highlighted while the pointer is inside
    // the submenu (recorded last frame by `submenu`).
    let open_id = resp.id.with("submenu-open");
    let submenu_open = ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    let highlighted = r.enabled && (resp.hovered() || resp.has_focus() || submenu_open);

    let painter = ui.painter();
    let (fg, sc_fg) = if highlighted {
        // Full-bleed square fill, edge to edge, as in Typora.
        painter.rect_filled(rect, 0.0, st.hover_fill);
        (st.hover_text, st.hover_text.gamma_multiply(0.88))
    } else if r.enabled {
        (st.text, st.muted)
    } else {
        (st.disabled, st.disabled)
    };

    if r.checked == Some(true) {
        // Check mark drawn as two strokes (font glyphs for ✓ vary
        // across the bundled/CJK fonts). It sits in the gutter,
        // ~22px from the popup edge, ~12px wide.
        let x = rect.left() + if st.ctx { 6.0 } else { 22.0 };
        let c = Pos2::new(x + 6.0, rect.center().y);
        let stroke = Stroke::new(1.6_f32, fg);
        painter.line_segment([c + egui::vec2(-6.0, 0.5), c + egui::vec2(-2.0, 4.0)], stroke);
        painter.line_segment([c + egui::vec2(-2.0, 4.0), c + egui::vec2(6.0, -4.5)], stroke);
    }
    painter.text(
        Pos2::new(rect.left() + st.label_pad, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        font,
        fg,
    );
    if let Some(s) = &r.shortcut {
        painter.text(
            Pos2::new(rect.right() - st.right_pad, rect.center().y),
            Align2::RIGHT_CENTER,
            s,
            sc_font,
            sc_fg,
        );
    } else if r.submenu {
        let c = Pos2::new(rect.right() - st.right_pad - 3.0, rect.center().y);
        let stroke = Stroke::new(1.5_f32, if highlighted { fg } else { sc_fg });
        painter.line_segment([c + egui::vec2(-2.5, -5.0), c + egui::vec2(2.5, 0.0)], stroke);
        painter.line_segment([c + egui::vec2(2.5, 0.0), c + egui::vec2(-2.5, 5.0)], stroke);
    }
    resp
}

/// Hairline group separator. Typora's top-level menus use a 17px
/// band with a full-width #e6e6e6 line; the context menu's band is
/// tighter (9px) with a paler line.
pub(crate) fn sep(ui: &mut Ui, st: &MenuStyle, key: &str, min_w: f32) {
    let w = if st.ctx || st.adaptive {
        menu_width(ui, key, min_w, 0.0)
    } else if key == "paragraph" {
        PARAGRAPH_MENU_W
    } else {
        MENU_W
    };
    let h = if st.ctx { 9.0 } else { 17.0 };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), Sense::hover());
    ui.painter().line_segment(
        [
            Pos2::new(rect.left(), rect.center().y),
            Pos2::new(rect.right(), rect.center().y),
        ],
        Stroke::new(1.0_f32, st.sep),
    );
}

/// A submenu row. Like Typora, it expands on hover into a
/// side popup — except on Windows, where egui's nested
/// hover popup freezes the UI while the pointer moves
/// through File (hangs on the item just above the first
/// submenu), so Windows keeps the click-to-expand inline
/// variant below. Non-Windows uses the explicit
/// hover-intent logic above (F-40): descendant popup rects
/// keep every ancestor level open, so third-level menus
/// (Format > Image > Zoom) are pointer-reachable.
pub(crate) fn submenu<R>(
    ui: &mut Ui,
    st: &MenuStyle,
    key: &str,
    min_w: f32,
    label: &str,
    content: impl FnOnce(&mut Ui) -> R,
) {
    submenu_enabled(ui, st, key, min_w, label, true, content)
}

/// Submenu row that can grey out as a whole (R6 D-27:
/// Zoom / Convert with no image selected): disabled rows
/// neither expand on hover nor take keyboard focus, as in
/// Typora.
pub(crate) fn submenu_enabled<R>(
    ui: &mut Ui,
    st: &MenuStyle,
    key: &str,
    min_w: f32,
    label: &str,
    enabled: bool,
    content: impl FnOnce(&mut Ui) -> R,
) {
    let mut r = Row::new(label).enabled(enabled);
    r.submenu = true;
    let resp = row(ui, st, key, min_w, r);
    #[cfg(not(target_os = "windows"))]
    {
        let ctx = ui.ctx().clone();
        let frame = ctx.cumulative_frame_nr();
        let parent_id = ui.id();
        let ancestors = submenu_ancestors(&ctx);
        let state_id = resp.id.with("submenu-state");
        // (frame, open, intent deadline, popup rect, popup
        // height, safe-triangle apex, previous pointer pos,
        // intent pause start)
        let (
            prev_frame,
            mut open,
            mut deadline,
            mut popup_rect,
            stored_h,
            mut apex,
            prev_pointer,
            mut pause_start,
        ) = ctx
            .data(|d| {
                d.get_temp::<(
                    u64,
                    bool,
                    f64,
                    Option<egui::Rect>,
                    f32,
                    Option<Pos2>,
                    Option<Pos2>,
                    f64,
                )>(state_id)
            })
            .unwrap_or((0, false, 0.0, None, 0.0, None, None, 0.0));
        if frame.saturating_sub(prev_frame) > 1 {
            // Parent menu was closed: forget open state.
            open = false;
            popup_rect = None;
            apex = None;
            deadline = 0.0;
            pause_start = 0.0;
        }
        if !enabled {
            open = false;
        }
        let pointer = ctx.pointer_hover_pos();
        let in_row = enabled && pointer.is_some_and(|pos| resp.rect.contains(pos));
        let in_popup = pointer
            .zip(popup_rect)
            .is_some_and(|(pos, rect)| rect.contains(pos));
        let in_descendant = pointer.is_some_and(|pos| {
            ctx.data(|d| d.get_temp::<Vec<SubmenuPopupReg>>(submenu_popups_id()))
                .unwrap_or_default()
                .iter()
                .any(|reg| {
                    reg.frame + 1 >= frame
                        && reg.ancestors.contains(&resp.id)
                        && reg.rect.contains(pos)
                })
        });
        let now = ctx.input(|i| i.time);
        if in_row {
            // Apex tracks the pointer on the row, so the
            // triangle starts where it actually leaves.
            apex = pointer;
            deadline = now + SUBMENU_INTENT_DELAY;
            pause_start = 0.0;
        } else if in_popup || in_descendant {
            deadline = now + SUBMENU_INTENT_DELAY;
            pause_start = 0.0;
        }
        // Hover intent: inside the safe triangle and still
        // moving towards the popup renews the deadline, so
        // an arbitrarily slow diagonal keeps this submenu
        // (and keeps crossed siblings gated). Pausing
        // inside the triangle also renews, capped at
        // SUBMENU_INTENT_PAUSE_CAP of stillness (R7 F-40:
        // a 0.3-0.9s mid-diagonal pause let the crossed
        // sibling take over); parking longer than the cap,
        // or leaving the triangle, lets the deadline run
        // out and the sibling switch happens.
        let in_triangle = match (apex, popup_rect, pointer) {
            (Some(apex), Some(rect), Some(pos)) => {
                in_safe_triangle(apex, rect, pos)
            }
            _ => false,
        };
        let moving_towards = match (pointer, prev_pointer, popup_rect) {
            (Some(pos), Some(prev), Some(rect)) => {
                pos.x > prev.x + 0.1 && pos.x < rect.left()
            }
            _ => false,
        };
        if open && in_triangle && moving_towards {
            deadline = now + SUBMENU_INTENT_DELAY;
            pause_start = 0.0;
        } else if open && in_triangle && !in_row && !in_popup {
            if pause_start == 0.0 {
                pause_start = now;
            }
            if now - pause_start < SUBMENU_INTENT_PAUSE_CAP {
                deadline = deadline.max(
                    (now + SUBMENU_INTENT_DELAY)
                        .min(pause_start + SUBMENU_INTENT_PAUSE_CAP + SUBMENU_INTENT_DELAY),
                );
            }
        }
        let mut intent_active =
            open && in_triangle && now < deadline && !in_row && !in_popup;
        if intent_active {
            ctx.request_repaint();
        }
        let focused = ctx.memory(|m| m.focused());
        let focused_inside = resp.has_focus()
            || focused.is_some_and(|f| {
                ctx.data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                    .unwrap_or_default()
                    .iter()
                    .any(|reg| reg.id == f && reg.ancestors.contains(&resp.id))
            });
        let close_requested = ctx
            .data(|d| d.get_temp::<Id>(Id::new("openmd-submenu-close-request")))
            .is_some_and(|id| id == resp.id);
        if close_requested {
            ctx.data_mut(|d| {
                d.remove::<Id>(Id::new("openmd-submenu-close-request"))
            });
        }
        let owner_id = Id::new(("openmd-submenu-owner", parent_id));
        let sibling_took_over = ctx
            .data(|d| d.get_temp::<(Id, u64)>(owner_id))
            .is_some_and(|(owner, owner_frame)| {
                owner != resp.id && frame.saturating_sub(owner_frame) <= 1
            });
        // Parent menu bounds from last frame's registered
        // rows of this level. `ui.clip_rect()` is the whole
        // window for a popup, which made overshooting past
        // the popup count as "settled in the parent menu"
        // and collapsed both levels (R6 F-40 t3/t5).
        let in_parent_menu = pointer.is_some_and(|pos| {
            ctx.data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                .unwrap_or_default()
                .iter()
                .filter(|reg| reg.parent == parent_id && reg.frame + 1 >= frame)
                .fold(None::<egui::Rect>, |acc, reg| {
                    Some(acc.map_or(reg.rect, |r| r.union(reg.rect)))
                })
                .is_some_and(|rect| rect.contains(pos))
        });
        // A click on a sibling row is a deliberate switch,
        // not diagonal travel: end the intent at once so
        // the clicked sibling opens and this popup closes
        // instead of overlapping until the deadline.
        if intent_active
            && in_parent_menu
            && !in_descendant
            && ctx.input(|i| i.pointer.primary_clicked())
        {
            intent_active = false;
            deadline = 0.0;
        }
        let grace_active = now < deadline;
        // Publish / clear this level's hover intent so a
        // crossed sibling delays opening (see
        // `SubmenuIntent`); wake at the deadline so the
        // dwell switch happens even with a still pointer.
        let intent_id = Id::new(("openmd-submenu-intent", parent_id));
        // Publish also while the pointer is still on this
        // row (R7 F-40): on the shared row boundary the
        // pointer is inside both this row and the sibling
        // below it, and with no intent published the
        // sibling opened too — both popups stayed up
        // overlapping and the click landed on the
        // sibling's items. The apex is the pointer itself
        // here, so the triangle covers the diagonal the
        // pointer is about to take; settling on the
        // sibling outside the triangle is not blocked.
        if intent_active || (open && in_row && popup_rect.is_some()) {
            if let (Some(apex), Some(popup)) = (apex, popup_rect) {
                ctx.data_mut(|d| {
                    d.insert_temp(
                        intent_id,
                        SubmenuIntent { owner: resp.id, apex, popup, deadline },
                    )
                });
            }
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(
                (deadline - now).max(0.0),
            ));
        } else if ctx
            .data(|d| d.get_temp::<SubmenuIntent>(intent_id))
            .is_some_and(|intent| intent.owner == resp.id)
        {
            ctx.data_mut(|d| d.remove::<SubmenuIntent>(intent_id));
        }
        // Sibling gate: hovering this row while another
        // submenu's intent covers the pointer does not open
        // yet — a click or Right/Enter still opens at once.
        // An already-open sibling is blocked too (R7 F-40):
        // it may have opened on the shared row boundary or
        // during the approach glide before the intent
        // existed, and then never closed — both popups
        // overlapped and the diagonal click executed the
        // sibling's item. Blocked + pointer not in its own
        // popup/descendant forces it closed below; when
        // the intent deadline passes (pointer parked) the
        // hover switch proceeds as before.
        let blocked_by_sibling = ctx
            .data(|d| d.get_temp::<SubmenuIntent>(intent_id))
            .is_some_and(|intent| intent.blocks(resp.id, pointer, now));
        let gated_by_sibling = in_row && blocked_by_sibling;
        if gated_by_sibling {
            if let Some(intent) =
                ctx.data(|d| d.get_temp::<SubmenuIntent>(intent_id))
            {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(
                    (intent.deadline - now).max(0.0),
                ));
            }
        }
        if grace_active && open && in_parent_menu && !in_row {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(
                (deadline - now).max(0.0),
            ));
        }
        // Keyboard: Right (or Enter/Space via the fake
        // click) on the focused row opens and focuses the
        // first child row.
        let right_pressed = enabled
            && resp.has_focus()
            && ctx.input(|i| i.key_pressed(egui::Key::ArrowRight));
        if right_pressed {
            consume_key(&ctx, egui::Key::ArrowRight);
        }
        let was_open = open;
        open = enabled
            && submenu_decision(
                open || resp.clicked() || right_pressed,
                (in_row && !gated_by_sibling) || resp.clicked() || right_pressed,
                in_popup || in_descendant,
                intent_active,
                focused_inside,
                in_parent_menu,
                sibling_took_over,
                grace_active,
                close_requested,
            );
        if blocked_by_sibling
            && !in_popup
            && !in_descendant
            && !resp.clicked()
            && !right_pressed
            && !focused_inside
        {
            open = false;
        }
        if was_open && !open && sibling_took_over && focused_inside {
            // Pointer hovered a sibling submenu row and this
            // keyboard-opened popup closed for it: clear the
            // focus stranded inside the vanished popup, or
            // typing / Preview Enter stay trapped (R6).
            if let Some(f) = focused {
                ctx.memory_mut(|m| m.surrender_focus(f));
            }
        }
        let focus_first_child =
            open && (right_pressed || (resp.clicked() && resp.has_focus()));
        if focus_first_child {
            ctx.data_mut(|d| {
                d.insert_temp(
                    Id::new("openmd-submenu-focus-first-child"),
                    (resp.id, frame),
                )
            });
            ctx.request_repaint();
        }
        let mut height = stored_h;
        if open {
            ctx.data_mut(|d| d.insert_temp(owner_id, (resp.id, frame)));
            // Align the popup top with the parent row,
            // bottom-clamped to the window (Typora, D-27):
            // tall submenus (Format > Image) sit with their
            // bottom at the window bottom instead of hanging
            // from the menu bar.
            let screen = ctx.screen_rect();
            let y = if stored_h > 0.0 {
                (resp.rect.top() - 2.0).min(screen.bottom() - stored_h - 2.0)
            } else {
                resp.rect.top() - 2.0
            }
            .max(screen.top() + 2.0);
            let pos = Pos2::new(resp.rect.right() + 1.0, y);
            let cfg = popup_config(*st);
            let mut child_ancestors = ancestors.clone();
            child_ancestors.push(resp.id);
            let inner = egui::Popup::from_response(&resp)
                .id(resp.id.with("submenu"))
                .open(true)
                .at_position(pos)
                .layout(egui::Layout::top_down_justified(egui::Align::Min))
                .close_behavior(egui::PopupCloseBehavior::IgnoreClicks)
                .frame(egui::Frame::menu(ui.style()))
                .style(cfg.style.clone())
                .info(
                    egui::UiStackInfo::new(egui::UiKind::Menu).with_tag_value(
                        egui::containers::menu::MenuConfig::MENU_CONFIG_TAG,
                        cfg,
                    ),
                )
                .show(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    set_submenu_ancestors(ui.ctx(), child_ancestors);
                    let out = content(ui);
                    set_submenu_ancestors(ui.ctx(), ancestors.clone());
                    out
                });
            if let Some(inner) = inner {
                height = inner.response.rect.height();
                popup_rect = Some(inner.response.rect);
                let rect = inner.response.rect;
                ctx.data_mut(|d| {
                    let regs = d.get_temp_mut_or_insert_with(
                        submenu_popups_id(),
                        Vec::<SubmenuPopupReg>::new,
                    );
                    regs.retain(|reg| reg.frame + 1 >= frame && reg.owner != resp.id);
                    regs.push(SubmenuPopupReg {
                        owner: resp.id,
                        ancestors: ancestors.clone(),
                        rect,
                        frame,
                    });
                    d.insert_temp(Id::new("openmd-submenu-open-frame"), frame);
                });
                if inner.response.should_close() {
                    // An item was chosen (or Esc): close this
                    // level and propagate to the parent menu.
                    open = false;
                    ui.close();
                }
            }
        }
        ctx.data_mut(|d| {
            d.insert_temp(
                state_id,
                (frame, open, deadline, popup_rect, height, apex, pointer, pause_start),
            );
            d.insert_temp(
                resp.id.with("submenu-open"),
                open || in_row,
            );
        });
    }
    #[cfg(target_os = "windows")]
    {
    let open_id = resp.id.with("openmd-submenu-click");
    let mut open = enabled && ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    if resp.clicked() {
        open = !open;
        if open && resp.has_focus() {
            let frame = ui.ctx().cumulative_frame_nr();
            ui.ctx().data_mut(|d| {
                d.insert_temp(
                    Id::new("openmd-submenu-focus-first-child"),
                    (resp.id, frame),
                )
            });
        }
    }
    // Right arrow opens like Enter (F-40 keyboard parity).
    if enabled
        && resp.has_focus()
        && ui.ctx().input(|i| i.key_pressed(egui::Key::ArrowRight))
    {
        open = true;
        consume_key(ui.ctx(), egui::Key::ArrowRight);
        let frame = ui.ctx().cumulative_frame_nr();
        ui.ctx().data_mut(|d| {
            d.insert_temp(
                Id::new("openmd-submenu-focus-first-child"),
                (resp.id, frame),
            )
        });
    }
    // Left arrow in a child row requests close (row()).
    let close_requested = ui
        .ctx()
        .data(|d| d.get_temp::<Id>(Id::new("openmd-submenu-close-request")))
        .is_some_and(|id| id == resp.id);
    if close_requested {
        open = false;
        ui.ctx().data_mut(|d| {
            d.remove::<Id>(Id::new("openmd-submenu-close-request"))
        });
    }
    // Closing the parent File menu resets via frame gap: if this
    // row is not drawn for a frame, forget open state next time.
    let frame = ui.ctx().cumulative_frame_nr();
    let prev = ui
        .data(|d| d.get_temp::<u64>(open_id.with("frame")))
        .unwrap_or(0);
    if frame.saturating_sub(prev) > 1 {
        open = false;
    }
    ui.data_mut(|d| {
        d.insert_temp(open_id, open);
        d.insert_temp(open_id.with("frame"), frame);
        d.insert_temp(resp.id.with("submenu-open"), open || resp.hovered());
    });
    if open {
        // Frame number before data_mut: see the non-Windows path
        // (Context call inside data_mut deadlocks, F-30).
        let frame = ui.ctx().cumulative_frame_nr();
        ui.data_mut(|d| {
            d.insert_temp(Id::new("openmd-submenu-open-frame"), frame)
        });
        // Keep content in the same menu popup — no nested Win32
        // layer — indented so the hierarchy reads at a glance.
        let ancestors = submenu_ancestors(ui.ctx());
        let mut child_ancestors = ancestors.clone();
        child_ancestors.push(resp.id);
        let _ = ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            ui.add_space(18.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                set_submenu_ancestors(ui.ctx(), child_ancestors);
                let out = content(ui);
                set_submenu_ancestors(ui.ctx(), ancestors);
                out
            })
        });
    }
    }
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
        // Rows run edge to edge (full-bleed hover); only a 2px
        // breathing strip above the first / below the last row.
        style.spacing.menu_margin = egui::Margin {
            left: 0,
            right: 0,
            top: 2,
            bottom: 2,
        };
        style.visuals.menu_corner_radius = egui::CornerRadius::ZERO;
        style.visuals.window_fill = st.bg;
        // Typora's menus are square with no border (r2).
        style.visuals.window_stroke = Stroke::NONE;
        style.visuals.popup_shadow = egui::Shadow {
            offset: [0, 4],
            blur: 14,
            spread: 0,
            color: Color32::from_black_alpha(44),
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
    // Context menus are plain egui popups, not MenuConfig popups, so
    // their frame comes from the global style. Pin it to the same
    // metrics (edge-to-edge rows, 6px radius, soft shadow) here,
    // before the central panel draws any context menu this frame.
    ctx.style_mut(|style| {
        style.spacing.menu_margin = egui::Margin {
            left: 0,
            right: 0,
            top: 2,
            bottom: 2,
        };
        style.visuals.menu_corner_radius = egui::CornerRadius::same(6);
        style.visuals.popup_shadow = egui::Shadow {
            offset: [0, 4],
            blur: 14,
            spread: 0,
            color: Color32::from_black_alpha(44),
        };
    });
    app.menu_button_ids.clear();
    if let Some((path, _url)) = app.image_delete_confirm.clone() {
        let mut done: Option<bool> = None;
        egui::Window::new(app.t("dlg.delete_title"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(app.tf("dlg.delete_body", &[&path.display().to_string()]));
                ui.horizontal(|ui| {
                    if ui.button(app.t("dlg.delete_btn")).clicked() {
                        done = Some(true);
                    }
                    if ui.button(app.t("dlg.cancel")).clicked() {
                        done = Some(false);
                    }
                });
            });
        if done.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            done = Some(false);
        }
        if let Some(ok) = done {
            app.image_delete_file_confirm(ok);
        }
    }
    // Top-level button under the pointer this frame, for the
    // hover-switch below (egui's MenuButton only toggles on
    // click; Typora switches menus on hover once one is open).
    let mut hovered_top: Option<usize> = None;
    // Typora's bar: 28px tall, items padded 7px with no gap, square
    // grey (#d7d7d6 on light themes) fill for the open/hovered item.
    let bar_hover = if app.theme.dark {
        crate::theme::blend(st.panel_alt, st.text, 0.16)
    } else {
        Color32::from_rgb(0xd7, 0xd7, 0xd6)
    };
    egui::MenuBar::new()
        .config(popup_config(st))
        .style(move |style: &mut egui::Style| {
            // Label pitch 39px (D-12): button width quantises
            // to 38 at this padding, plus 1px item spacing.
            style.spacing.button_padding = egui::vec2(6.0, 4.0);
            style.spacing.item_spacing.x = 1.0;
            style.spacing.interact_size.y = 29.0;
            let v = &mut style.visuals.widgets;
            v.inactive.weak_bg_fill = Color32::TRANSPARENT;
            v.inactive.bg_stroke = Stroke::NONE;
            v.inactive.fg_stroke.color = st.text;
            v.hovered.weak_bg_fill = bar_hover;
            v.hovered.bg_stroke = Stroke::NONE;
            v.hovered.fg_stroke.color = st.text;
            v.open.weak_bg_fill = bar_hover;
            v.open.bg_stroke = Stroke::NONE;
            v.open.fg_stroke.color = st.text;
            v.active.weak_bg_fill = bar_hover;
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
                        egui::Button::new(egui::RichText::new($label).size(13.0)).corner_radius(0.0),
                    )
                    .ui(ui, $body);
                    if resp.hovered() {
                        hovered_top = Some(app.menu_button_ids.len());
                    }
                    app.menu_button_ids.push(resp.id);
                    (resp, inner)
                }};
            }

            top!(app.t("menu.file"), |ui: &mut Ui| {
                let (k, w) = ("file", 282.0);
                let clicks = menu_clicks_allowed(ui);
                // Prune once when the menu opens, not every frame.
                if !clicks {
                    app.prune_recent_files();
                }
                if row(ui, &st, k, w, Row::new(&app.t("file.new")).shortcut(sc(app, "new_document"))).clicked() && clicks {
                    ui.close();
                    app.new_document();
                }
                if row(ui, &st, k, w, Row::new(&app.t("file.new_window")).shortcut(sc(app, "new_window"))).clicked() && clicks {
                    ui.close();
                    app.window_requests.push(crate::app::WindowRequest::NewWindow);
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("file.open")).shortcut(sc(app, "open_file"))).clicked() && clicks {
                    ui.close();
                    app.open_with_dialog();
                }
                if row(ui, &st, k, w, Row::new(&app.t("file.open_folder"))).clicked() && clicks {
                    ui.close();
                    app.open_folder_dialog();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("file.quick_open")).shortcut(sc(app, "quick_open"))).clicked() && clicks {
                    ui.close();
                    app.qo_open();
                }
                let recent = app.config.recent_files.clone();
                submenu(ui, &st, k, w, &app.t("file.recent"), |ui| {
                    let (k, w) = ("file-recent", 300.0);
                    if row(ui, &st, k, w, Row::new(&app.t("file.reopen_closed")).shortcut(sc(app, "reopen_closed")).enabled(!app.closed_files.is_empty())).clicked() && clicks {
                        ui.close();
                        app.reopen_closed_file();
                    }
                    sep(ui, &st, k, w);
                    if recent.is_empty() {
                        row(ui, &st, k, w, Row::new(&app.t("file.recent_none")).enabled(false));
                    }
                    for path in &recent {
                        // Typora lists full paths in Open Recent.
                        if row(ui, &st, k, w, Row::new(path)).clicked() && clicks {
                            ui.close();
                            app.load_file(std::path::PathBuf::from(path));
                        }
                    }
                    if !recent.is_empty() {
                        sep(ui, &st, k, w);
                        if row(ui, &st, k, w, Row::new(&app.t("file.recent_clear"))).clicked() && clicks {
                            ui.close();
                            app.clear_recent_files();
                        }
                    }
                });
                submenu(ui, &st, k, w, &app.t("file.reopen_encoding"), |ui| {
                    let (k, w) = ("file-encoding", 240.0);
                    for enc in [
                        crate::util::DocEncoding::Utf8 { bom: false },
                        crate::util::DocEncoding::Utf8 { bom: true },
                        crate::util::DocEncoding::Gbk,
                        crate::util::DocEncoding::Utf16Le,
                        crate::util::DocEncoding::Utf16Be,
                        crate::util::DocEncoding::Utf32Le,
                        crate::util::DocEncoding::Utf32Be,
                    ] {
                        if row(ui, &st, k, w, Row::new(enc.label())).clicked() && clicks {
                            ui.close();
                            app.reopen_with_encoding(enc);
                        }
                    }
                });
                                if row(ui, &st, k, w, Row::new(&app.t("file.reload_disk")).enabled(app.path.is_some())).clicked() && clicks {
                    ui.close();
                    app.reload_from_disk();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("file.save")).shortcut(sc(app, "save"))).clicked() && clicks {
                    ui.close();
                    app.save();
                }
                if row(ui, &st, k, w, Row::new(&app.t("file.save_as")).shortcut(sc(app, "save_as"))).clicked() && clicks {
                    ui.close();
                    app.save_as();
                }
                if row(ui, &st, k, w, Row::new(&app.t("file.move_to")).enabled(app.path.is_some())).clicked() && clicks {
                    ui.close();
                    app.move_to();
                }
                if row(ui, &st, k, w, Row::new(&app.t("file.save_all"))).clicked() && clicks {
                    ui.close();
                    app.save_all();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("file.open_location")).enabled(app.path.is_some())).clicked() && clicks {
                    ui.close();
                    if let Some(dir) = app.path.as_ref().and_then(|p| p.parent()) {
                        ctx.open_url(egui::OpenUrl::new_tab(format!("file://{}", dir.display())));
                    }
                }
                if row(ui, &st, k, w, Row::new(&app.t("file.reveal_sidebar"))).clicked() && clicks {
                    ui.close();
                    if let Some(dir) = app.doc_dir() {
                        app.load_folder(dir);
                    }
                    app.show_sidebar_panel(crate::app::SidebarTab::Files);
                }
                if row(ui, &st, k, w, Row::new(&app.t("file.delete")).enabled(app.path.is_some())).clicked() && clicks {
                    ui.close();
                    app.delete_target = app.path.clone();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("file.import"))).clicked() && clicks {
                    ui.close();
                    app.do_import_pandoc(&[
                        "docx", "tex", "ltx", "latex", "rst", "rest", "org", "wiki",
                        "dokuwiki", "textile", "opml", "epub",
                    ]);
                }
                submenu(ui, &st, k, w, &app.t("file.export"), |ui| {
                    let (k, w) = ("file-export", 340.0);
                    if row(ui, &st, k, w, Row::new("PDF")).clicked() && clicks {
                        ui.close();
                        app.do_export_pdf();
                    }
                    if row(ui, &st, k, w, Row::new("HTML")).clicked() && clicks {
                        ui.close();
                        app.do_export_html();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("file.export_html_plain"))).clicked() && clicks {
                        ui.close();
                        app.do_export_html_plain();
                    }
                    if row(ui, &st, k, w, Row::new("Image")).clicked() && clicks {
                        ui.close();
                        app.do_export_png();
                    }
                    sep(ui, &st, k, w);
                    for (label, writer, ext) in crate::pandoc::EXPORT_FORMATS {
                        if row(ui, &st, k, w, Row::new(label)).clicked() && clicks {
                            ui.close();
                            app.do_export_pandoc(writer, ext);
                        }
                    }
                    // Custom export profiles (Settings → Export +).
                    for profile in app.config.export_profiles.clone() {
                        if row(ui, &st, k, w, Row::new(&profile.label)).clicked() && clicks {
                            ui.close();
                            app.export_custom_profile(&profile.id);
                        }
                    }
                    sep(ui, &st, k, w);
                    let has_prev = app.config.last_export_kind.is_some();
                    if row(ui, &st, k, w, Row::new(&app.t("file.export_previous")).shortcut(sc(app, "export_previous")).enabled(has_prev)).clicked() && clicks {
                        ui.close();
                        app.do_export_previous();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("file.export_overwrite_previous")).enabled(has_prev)).clicked() && clicks {
                        ui.close();
                        app.do_export_previous();
                    }
                    sep(ui, &st, k, w);
                    if row(ui, &st, k, w, Row::new(&app.t("file.export_setting"))).clicked() && clicks {
                        ui.close();
                        app.open_settings(Some(crate::app::SettingsTab::Export));
                    }
                });
                if row(ui, &st, k, w, Row::new(&app.t("file.print")).shortcut(sc(app, "print"))).clicked() && clicks {
                    ui.close();
                    app.do_print();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("file.settings")).shortcut(sc(app, "settings"))).clicked() && clicks {
                    ui.close();
                    app.open_settings(None);
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("file.close")).shortcut(sc(app, "close_document"))).clicked() && clicks {
                    ui.close();
                    app.close_document();
                }
            });

            top!(app.t("menu.edit"), |ui: &mut Ui| {
                let (k, w) = ("edit", 345.0);
                if row(ui, &st, k, w, Row::new(&app.t("edit.undo")).shortcut(sc(app, "undo")).enabled(!app.undo_stack.is_empty())).clicked() {
                    app.undo();
                    ui.close();
                }
                // Typora labels Redo with Ctrl+Y only.
                if row(ui, &st, k, w, Row::new(&app.t("edit.redo")).shortcut(sc(app, "redo_alt")).enabled(!app.redo_stack.is_empty())).clicked() {
                    app.redo();
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("edit.cut")).shortcut(sc(app, "cut"))).clicked() {
                    app.edit_cut();
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("edit.copy")).shortcut(sc(app, "copy"))).clicked() {
                    app.edit_copy();
                    ui.close();
                }
                // Typora enables this only with an image selected.
                if row(ui, &st, k, w, Row::new(&app.t("edit.copy_image_content")).enabled(app.current_image().is_some())).clicked() {
                    app.image_copy_pixels();
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("edit.paste")).shortcut(sc(app, "paste"))).clicked() {
                    let ctx = ui.ctx().clone();
                    app.edit_paste_smart(&ctx);
                    ui.close();
                }
                sep(ui, &st, k, w);
                let has_sel = app.has_selection();
                if row(ui, &st, k, w, Row::new(&app.t("edit.copy_plain")).enabled(has_sel)).clicked() {
                    app.copy_plain_text();
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("edit.copy_markdown")).shortcut(sc(app, "copy_markdown")).enabled(has_sel)).clicked() {
                    app.copy_markdown();
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("edit.copy_html")).enabled(has_sel)).clicked() {
                    app.copy_html();
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("edit.copy_no_theme")).enabled(has_sel)).clicked() {
                    if let Some((html, plain)) = app.selection_rich() {
                        app.copy_rich_to_clipboard(&html, &plain);
                    } else {
                        app.copy_html();
                    }
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("edit.paste_plain")).shortcut(sc(app, "paste_plain"))).clicked() {
                    app.edit_paste_plain();
                    ui.close();
                }
                sep(ui, &st, k, w);
                submenu(ui, &st, k, w, &app.t("edit.selection"), |ui| {
                    let (k, w) = ("edit-selection", 240.0);
                    if row(ui, &st, k, w, Row::new(&app.t("edit.select_all")).shortcut(sc(app, "select_all"))).clicked() {
                        app.edit_select_all();
                        ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.select_line")).shortcut(sc(app, "select_line"))).clicked() {
                        app.select_line_or_word(false);
                        ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.select_word")).shortcut(sc(app, "select_word"))).clicked() {
                        app.select_line_or_word(true);
                        ui.close();
                    }
                });
                if row(ui, &st, k, w, Row::new(&app.t("edit.move_row_up")).shortcut(sc(app, "move_row_up"))).clicked() {
                    app.move_current_block(-1);
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("edit.move_row_down")).shortcut(sc(app, "move_row_down"))).clicked() {
                    app.move_current_block(1);
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("edit.delete"))).clicked() {
                    app.delete_current_block();
                    ui.close();
                }
                submenu(ui, &st, k, w, &app.t("edit.delete_range"), |ui| {
                    let (k, w) = ("edit-del-range", 260.0);
                    if row(ui, &st, k, w, Row::new(&app.t("edit.delete_word"))).clicked() {
                        app.delete_word_at_cursor(); ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.delete_to_line_start"))).clicked() {
                        app.delete_to_line_boundary(true); ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.delete_to_line_end"))).clicked() {
                        app.delete_to_line_boundary(false); ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.delete_line"))).clicked() {
                        app.delete_current_line(); ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.delete_paragraph"))).clicked() {
                        app.delete_current_paragraph(); ui.close();
                    }
                });
                sep(ui, &st, k, w);
                submenu(ui, &st, k, w, &app.t("edit.math_tools"), |ui| {
                    let (k, w) = ("edit-math", 260.0);
                    if row(ui, &st, k, w, Row::new(&app.t("edit.math_inline"))).clicked() {
                        app.math_insert_inline(); ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.math_block"))).clicked() {
                        app.insert_mathblock_snippet(); ui.close();
                    }
                    sep(ui, &st, k, w);
                    if row(ui, &st, k, w, Row::new(&app.t("edit.math_number_equations"))).clicked() {
                        app.math_number_equations(false); ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.math_renumber"))).clicked() {
                        app.math_number_equations(true); ui.close();
                    }
                });
                sep(ui, &st, k, w);
                submenu(ui, &st, k, w, &app.t("edit.smart_punct_menu"), |ui| {
                    let (k, w) = ("edit-smart", 300.0);
                    let st = st.with_gutter();
                    if row(ui, &st, k, w, Row::new(&app.t("edit.smart_quotes")).checked(app.config.smart_quotes)).clicked() {
                        app.config.smart_quotes = !app.config.smart_quotes;
                        if app.config.smart_quotes { app.config.smart_punctuation = true; }
                        app.persist_config(); ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.smart_dashes")).checked(app.config.smart_dashes)).clicked() {
                        app.config.smart_dashes = !app.config.smart_dashes;
                        if app.config.smart_dashes { app.config.smart_punctuation = true; }
                        app.persist_config(); ui.close();
                    }
                    sep(ui, &st, k, w);
                    if row(ui, &st, k, w, Row::new(&app.t("edit.convert_punct"))).clicked() {
                        app.convert_smart_punctuation(); ui.close();
                    }
                });
                submenu(ui, &st, k, w, &app.t("edit.line_ending_menu"), |ui| {
                    let (k, w) = ("edit-eol", 280.0);
                    let st = st.with_gutter();
                    let crlf = app.text.contains("\r\n");
                    if row(ui, &st, k, w, Row::new(&app.t("edit.line_ending_lf")).checked(!crlf)).clicked() {
                        app.set_line_endings(false); ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.line_ending_crlf")).checked(crlf)).clicked() {
                        app.set_line_endings(true); ui.close();
                    }
                });
                submenu(ui, &st, k, w, &app.t("edit.spaces_menu"), |ui| {
                    let (k, w) = ("edit-spaces", 320.0);
                    if row(ui, &st, k, w, Row::new(&app.t("edit.trim_trailing"))).clicked() {
                        app.spaces_trim_trailing(); ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.collapse_blank"))).clicked() {
                        app.spaces_collapse_blank(); ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.tabs_to_spaces"))).clicked() {
                        app.spaces_tabs_to_spaces(); ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.spaces_to_tabs"))).clicked() {
                        app.spaces_to_tabs(); ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.hard_breaks"))).clicked() {
                        app.spaces_hard_breaks(); ui.close();
                    }
                });
                if row(ui, &st, k, w, Row::new(&app.t("edit.spell_check"))).clicked() {
                    app.open_settings(Some(crate::app::SettingsTab::Editor));
                    ui.close();
                }
                sep(ui, &st, k, w);
                submenu(ui, &st, k, w, &app.t("edit.find_replace"), |ui| {
                    let (k, w) = ("edit-find", 280.0);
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
                        app.show_sidebar_panel(crate::app::SidebarTab::Search);
                        ui.close();
                    }
                });
            });

            top!(app.t("menu.paragraph"), |ui: &mut Ui| {
                paragraph_items(app, ui, &st.with_gutter(), true);
            });

            top!(app.t("menu.format"), |ui: &mut Ui| {
                format_items(app, ui, &st.with_gutter());
            });

            top!(app.t("menu.view"), |ui: &mut Ui| {
                let st = st.with_gutter();
                let (k, w) = ("view", 399.0);
                if row(ui, &st, k, w, Row::new(&app.t("view.sidebar")).shortcut(sc(app, "toggle_sidebar"))).clicked() {
                    app.sidebar_open = !app.sidebar_open;
                    ui.close();
                }
                // Typora View order: Outline / Articles / File Tree.
                if row(ui, &st, k, w, Row::new(&app.t("sidebar.outline")).shortcut(sc(app, "panel_outline"))).clicked() {
                    app.show_sidebar_panel(crate::app::SidebarTab::Outline);
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("sidebar.articles")).shortcut(sc(app, "panel_articles"))).clicked() {
                    app.show_files_mode(crate::sidebar::FilesMode::Articles);
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("sidebar.file_tree")).shortcut(sc(app, "panel_files"))).clicked() {
                    app.show_files_mode(crate::sidebar::FilesMode::Tree);
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("sidebar.search")).shortcut(sc(app, "panel_search"))).clicked() {
                    app.show_sidebar_panel(crate::app::SidebarTab::Search);
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("view.source")).shortcut(sc(app, "toggle_source_mode")).checked(app.view == ViewMode::Source)).clicked() {
                    app.set_view(if app.view == ViewMode::Source { ViewMode::Preview } else { ViewMode::Source });
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("view.read_only")).checked(app.read_only)).clicked() {
                    app.toggle_read_only();
                    ui.close();
                }
                // OpenMD-only view modes Typora does not have; kept
                // here so they stay reachable from the menu bar.
                if row(ui, &st, k, w, Row::new(&app.t("view.preview")).checked(app.view == ViewMode::Preview)).clicked() {
                    app.set_view(ViewMode::Preview);
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("view.split")).checked(app.view == ViewMode::Split)).clicked() {
                    app.set_view(ViewMode::Split);
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("view.focus_mode")).shortcut(sc(app, "focus_mode")).checked(app.focus_mode)).clicked() {
                    app.toggle_focus_mode();
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("view.typewriter_mode")).shortcut(sc(app, "typewriter_mode")).checked(app.typewriter_mode)).clicked() {
                    app.toggle_typewriter_mode();
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("view.status_bar")).checked(app.config.show_status_bar)).clicked() {
                    app.config.show_status_bar = !app.config.show_status_bar;
                    if !app.config.show_status_bar {
                        // The word-count popover anchors to the
                        // status bar; hiding the bar closes it.
                        app.word_count_open = false;
                    }
                    app.persist_config();
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("view.toolbar")).checked(app.config.floating_toolbar)).clicked() {
                    app.config.floating_toolbar = !app.config.floating_toolbar;
                    let ctx = ui.ctx().clone();
                    app.apply_config_live(&ctx);
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("view.word_count")).checked(app.word_count_open)).clicked() {
                    app.toggle_word_count();
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("view.fullscreen")).shortcut(sc(app, "toggle_fullscreen")).checked(app.fullscreen)).clicked() {
                    app.fullscreen = !app.fullscreen;
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("view.always_on_top")).checked(app.config.always_on_top)).clicked() {
                    app.config.always_on_top = !app.config.always_on_top;
                    let level = if app.config.always_on_top {
                        egui::WindowLevel::AlwaysOnTop
                    } else {
                        egui::WindowLevel::Normal
                    };
                    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
                    app.persist_config();
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("view.actual_size")).shortcut(sc(app, "zoom_reset")).checked((app.zoom - 1.0).abs() < 0.001)).clicked() {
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
                if row(ui, &st, k, w, Row::new(&app.t("view.switch_docs")).shortcut(sc(app, "next_window"))).clicked() {
                    app.window_requests.push(crate::app::WindowRequest::FocusNext);
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("view.dev_tools")).shortcut(Some("Shift+F12".to_string())).checked(app.dev_tools_open)).clicked() {
                    app.dev_tools_open = !app.dev_tools_open;
                    ui.close();
                }
            });

            top!(app.t("menu.themes"), |ui: &mut Ui| {
                let st = st.with_gutter();
                for name in crate::user_themes::all_theme_names() {
                    if row(ui, &st, "themes", 170.0, Row::new(&name).checked(app.theme_name == name)).clicked() {
                        app.set_theme(&name, ctx);
                        ui.close();
                    }
                }
            });

            top!(app.t("menu.help"), |ui: &mut Ui| {
                let (k, w) = ("help", 340.0);
                if row(ui, &st, k, w, Row::new(&app.t("help.whats_new"))).clicked() {
                    ctx.open_url(egui::OpenUrl::new_tab(
                        "https://github.com/xiaoyangtx996/OpenMD/releases",
                    ));
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("help.quick_start"))).clicked() {
                    app.md_reference_open = true;
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("help.md_reference"))).clicked() {
                    app.md_reference_open = true;
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("help.install_pandoc"))).clicked() {
                    app.open_settings(Some(crate::app::SettingsTab::Export));
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("help.custom_themes"))).clicked() {
                    app.open_settings(Some(crate::app::SettingsTab::Appearance));
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("help.use_images"))).clicked() {
                    app.open_settings(Some(crate::app::SettingsTab::Image));
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("help.data_recovery"))).clicked() {
                    app.open_settings(Some(crate::app::SettingsTab::File));
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("help.more_topics"))).clicked() {
                    ctx.open_url(egui::OpenUrl::new_tab(
                        "https://github.com/xiaoyangtx996/OpenMD#readme",
                    ));
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("help.credits"))).clicked() {
                    app.about_open = true;
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("help.change_log"))).clicked() {
                    ctx.open_url(egui::OpenUrl::new_tab(
                        "https://github.com/xiaoyangtx996/OpenMD/releases",
                    ));
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("help.privacy"))).clicked() {
                    app.about_open = true;
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("help.website"))).clicked() {
                    ctx.open_url(egui::OpenUrl::new_tab(
                        "https://github.com/xiaoyangtx996/OpenMD",
                    ));
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("help.feedback"))).clicked() {
                    ctx.open_url(egui::OpenUrl::new_tab(
                        "https://github.com/xiaoyangtx996/OpenMD/issues",
                    ));
                    ui.close();
                }
                sep(ui, &st, k, w);
                if row(ui, &st, k, w, Row::new(&app.t("help.license"))).clicked() {
                    app.open_settings(Some(crate::app::SettingsTab::General));
                    ui.close();
                }
                if row(ui, &st, k, w, Row::new(&app.t("help.about"))).clicked() {
                    app.about_open = true;
                    ui.close();
                }
            });
        });
    // Hover-switch (D-31): with a top-level menu open, moving the
    // pointer onto another menu label opens that menu instead
    // (Typora). egui's MenuButton has no such behaviour, so the
    // claimed "hover switching" never actually happened.
    if let Some(idx) = hovered_top {
        let open_idx = app
            .menu_button_ids
            .iter()
            .position(|id| egui::Popup::is_id_open(ctx, id.with("popup")));
        if open_idx.is_some() && open_idx != Some(idx) {
            open_top_menu(app, ctx, idx);
        }
    }
    // Keyboard-open request that arrived while the bar was
    // auto-hidden (no button ids recorded yet).
    if let Some(idx) = app.menu_pending_open.take() {
        if app.menu_button_ids.get(idx).is_some() {
            open_top_menu(app, ctx, idx);
            ctx.data_mut(|d| d.insert_temp(Id::new("openmd-menu-focus-first"), true));
            ctx.request_repaint();
        }
    }
    menu_keyboard_fallback(ctx);
}

/// Heading level of the editing/focused block, for the check mark
/// Typora shows next to the current paragraph type (0 = paragraph).
fn current_heading_level(app: &OpenMdApp) -> Option<u8> {
    let idx = app.active_block()?;
    match app.parsed.blocks.get(idx)?.kind {
        openmd_markdown::BlockKind::Heading(level) => Some(level),
        openmd_markdown::BlockKind::Paragraph => Some(0),
        // Typora checks both 段落 and 引用 inside a quote (D-26).
        openmd_markdown::BlockKind::BlockQuote
        | openmd_markdown::BlockKind::Callout { .. } => Some(0),
        _ => None,
    }
}

/// Paragraph menu. `full` is the menu-bar version; the context
/// menu's Paragraph submenu is headings only, as in Typora.
pub(crate) fn paragraph_items(app: &mut OpenMdApp, ui: &mut Ui, st: &MenuStyle, full: bool) {
    let (k, w) = if st.ctx { ("ctx-paragraph", CTX_MENU_W) } else { ("paragraph", 323.0) };
    let current = current_heading_level(app);
    for (level, cmd) in [
        (1u8, "heading_1"),
        (2, "heading_2"),
        (3, "heading_3"),
        (4, "heading_4"),
        (5, "heading_5"),
        (6, "heading_6"),
    ] {
        let label = if matches!(app.lang, crate::i18n::Lang::ZhCn | crate::i18n::Lang::ZhTw) {
            let numeral = ["一", "二", "三", "四", "五", "六"][(level - 1) as usize];
            format!("{numeral}级标题")
        } else {
            app.tf("para.heading", &[&level.to_string()])
        };
        if row(ui, st, k, w, Row::new(&label).shortcut(sc(app, cmd)).checked(current == Some(level))).clicked() {
            app.set_heading(level);
            ui.close();
        }
    }
    sep(ui, st, k, w);
    if row(ui, st, k, w, Row::new(&app.t("para.paragraph")).shortcut(sc(app, "paragraph")).checked(current == Some(0))).clicked() {
        app.set_heading(0);
        ui.close();
    }
    if !full {
        return;
    }
    sep(ui, st, k, w);
    if row(ui, st, k, w, Row::new(&app.t("para.increase_heading")).shortcut(sc(app, "heading_promote"))).clicked() {
        app.adjust_heading(1);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.decrease_heading")).shortcut(sc(app, "heading_demote"))).clicked() {
        app.adjust_heading(-1);
        ui.close();
    }
    sep(ui, st, k, w);
    submenu(ui, st, k, w, &app.t("para.table"), |ui| {
        table_items(app, ui, st);
    });
    let active_kind = app.active_block().and_then(|i| app.parsed.blocks.get(i)).map(|b| &b.kind);
    let in_math = matches!(active_kind, Some(openmd_markdown::BlockKind::Math { .. }));
    let in_code = matches!(active_kind, Some(openmd_markdown::BlockKind::CodeBlock { .. } | openmd_markdown::BlockKind::Diagram { .. }));
    if row(ui, st, k, w, Row::new(&app.t("para.math_block")).shortcut(sc(app, "insert_math_block")).checked(in_math)).clicked() {
        app.insert_mathblock_snippet();
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.code_block")).shortcut(sc(app, "insert_code_block")).checked(in_code)).clicked() {
        app.insert_codeblock_snippet();
        ui.close();
    }
    submenu(ui, st, k, w, &app.t("para.code_tools"), |ui| {
        let (k, w) = ("para-code-tools", 280.0);
        submenu(ui, st, k, w, &app.t("para.code_language"), |ui| {
            let (k, w) = ("para-code-lang", 220.0);
            for lang in ["", "rust", "python", "javascript", "typescript", "bash", "json", "markdown", "html", "css", "c", "cpp", "java", "go", "sql", "yaml", "toml"] {
                let label = if lang.is_empty() { "(none)" } else { lang };
                if row(ui, st, k, w, Row::new(label)).clicked() {
                    app.code_set_language(lang);
                    ui.close();
                }
            }
        });
        if row(ui, st, k, w, Row::new(&app.t("para.code_line_numbers")).checked(app.config.code_line_numbers)).clicked() {
            app.config.code_line_numbers = !app.config.code_line_numbers;
            app.persist_config();
            ui.close();
        }
        if row(ui, st, k, w, Row::new(&app.t("para.code_wrap")).checked(app.config.code_wrap)).clicked() {
            app.config.code_wrap = !app.config.code_wrap;
            app.persist_config();
            ui.close();
        }
        if row(ui, st, k, w, Row::new(&app.t("para.code_copy"))).clicked() {
            app.code_copy_block();
            ui.close();
        }
    });
    submenu(ui, st, k, w, &app.t("para.callout"), |ui| {
        let (k, w) = ("para-callout", 220.0);
        for kind in ["NOTE", "TIP", "IMPORTANT", "WARNING", "CAUTION"] {
            if row(ui, st, k, w, Row::new(kind)).clicked() {
                app.insert_callout(kind);
                ui.close();
            }
        }
    });
    sep(ui, st, k, w);
    let in_quote = app.active_block().and_then(|i| app.parsed.blocks.get(i))
        .is_some_and(|b| matches!(b.kind, openmd_markdown::BlockKind::BlockQuote));
    if row(ui, st, k, w, Row::new(&app.t("para.quote")).shortcut(sc(app, "quote_block")).checked(in_quote)).clicked() {
        app.quote_current_block();
        ui.close();
    }
    sep(ui, st, k, w);
    let (in_ordered, in_unordered, in_task) = match app.active_block().and_then(|i| app.parsed.blocks.get(i)) {
        Some(b) => match &b.kind {
            openmd_markdown::BlockKind::List { ordered, .. } => {
                let task = b.items.iter().any(|it| it.checked.is_some());
                (*ordered && !task, !*ordered && !task, task)
            }
            _ => (false, false, false),
        },
        None => (false, false, false),
    };
    if row(ui, st, k, w, Row::new(&app.t("para.ordered_list")).shortcut(sc(app, "ordered_list")).checked(in_ordered)).clicked() {
        app.toggle_list(true);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.unordered_list")).shortcut(sc(app, "unordered_list")).checked(in_unordered)).clicked() {
        app.toggle_list(false);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.task_list")).shortcut(sc(app, "task_list")).checked(in_task)).clicked() {
        app.insert_task_list();
        ui.close();
    }
    {
        let label = app.t("para.task_status");
        if app.cursor_on_task() {
            submenu(ui, st, k, w, &label, |ui| {
                let (k, w) = ("para-task-status", 240.0);
                if row(ui, st, k, w, Row::new(&app.t("para.task_done"))).clicked() {
                    app.set_task_status(Some(true));
                    ui.close();
                }
                if row(ui, st, k, w, Row::new(&app.t("para.task_todo"))).clicked() {
                    app.set_task_status(Some(false));
                    ui.close();
                }
                if row(ui, st, k, w, Row::new(&app.t("para.task_toggle"))).clicked() {
                    app.set_task_status(None);
                    ui.close();
                }
            });
        } else {
            let mut r = Row::new(&label).enabled(false);
            r.submenu = true;
            row(ui, st, k, w, r);
        }
    }
    submenu(ui, st, k, w, &app.t("para.list_indentation"), |ui| {
        let (k, w) = ("para-indent", 240.0);
        if row(ui, st, k, w, Row::new(&app.t("para.indent")).shortcut(sc(app, "list_indent"))).clicked() {
            app.indent_list(false);
            ui.close();
        }
        if row(ui, st, k, w, Row::new(&app.t("para.outdent")).shortcut(sc(app, "list_outdent"))).clicked() {
            app.indent_list(true);
            ui.close();
        }
    });
    sep(ui, st, k, w);
    if row(ui, st, k, w, Row::new(&app.t("para.insert_before"))).clicked() {
        app.insert_paragraph_around(true);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.insert_after"))).clicked() {
        app.insert_paragraph_around(false);
        ui.close();
    }
    sep(ui, st, k, w);
    if row(ui, st, k, w, Row::new(&app.t("para.link_reference"))).clicked() {
        app.insert_block_after_current("[label]: https://", 1, true);
        ui.close();
    }
}

/// Table submenu (Paragraph → Table and the table context menu's
/// Table submenu share Typora's item list). Row/column actions act
/// on the table being edited and grey out otherwise.
pub(crate) fn table_items(app: &mut OpenMdApp, ui: &mut Ui, st: &MenuStyle) {
    let (k, w) = if st.ctx { ("ctx-table", CTX_MENU_W) } else { ("para-table", 320.0) };
    if row(ui, st, k, w, Row::new(&app.t("para.insert_table")).shortcut(sc(app, "insert_table"))).clicked() {
        app.insert_table_snippet();
        ui.close();
    }
    sep(ui, st, k, w);
    let in_table = app
        .active_block()
        .and_then(|i| app.parsed.blocks.get(i))
        .is_some_and(|b| matches!(b.kind, openmd_markdown::BlockKind::Table));
    if row(ui, st, k, w, Row::new(&app.t("table.menu_insert_row_above")).enabled(in_table)).clicked() {
        app.table_insert_row_editing_dir(true);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("table.menu_insert_row_below")).shortcut(sc(app, "table_insert_row")).enabled(in_table)).clicked() {
        app.table_insert_row_editing();
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("table.menu_insert_col_left")).enabled(in_table)).clicked() {
        app.table_insert_col_editing_dir(true);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("table.menu_insert_col_right")).enabled(in_table)).clicked() {
        app.table_insert_col_editing();
        ui.close();
    }
    sep(ui, st, k, w);
    if row(ui, st, k, w, Row::new(&app.t("table.menu_delete_row")).shortcut(sc(app, "table_delete_row")).enabled(in_table)).clicked() {
        app.table_delete_row_editing();
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("table.menu_delete_col")).enabled(in_table)).clicked() {
        app.table_delete_col_editing();
        ui.close();
    }
}

/// Format menu, in Typora's order (R6 D-117): Strong /
/// Emphasis / Underline / Code, then Inline Math / Strike /
/// Highlight / Superscript / Subscript / Comment, then
/// Hyperlink / Link Actions / Image, then Clear Style.
pub(crate) fn format_items(app: &mut OpenMdApp, ui: &mut Ui, st: &MenuStyle) {
    let (k, w) = ("format", 268.0);
    if row(ui, st, k, w, Row::new(&app.t("fmt.bold")).shortcut(sc(app, "bold"))).clicked() {
        app.apply_format(FormatKind::Bold);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("fmt.italic")).shortcut(sc(app, "italic"))).clicked() {
        app.apply_format(FormatKind::Italic);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("fmt.underline")).shortcut(sc(app, "underline"))).clicked() {
        app.apply_format(FormatKind::Underline);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("fmt.inline_code")).shortcut(sc(app, "inline_code"))).clicked() {
        app.apply_format(FormatKind::Code);
        ui.close();
    }
    sep(ui, st, k, w);
    // Typora's extension group (R6 D-117, six extensions
    // on): Inline Math / Strike / Highlight / Superscript
    // / Subscript / Comment, then Hyperlink. With an
    // extension off Typora hides its item and the menu
    // shrinks (R7 D-117: Clear Style y380 vs our greyed
    // y508) — it does not grey it out.
    if app.ext.inline_math
        && row(ui, st, k, w, Row::new(&app.t("fmt.inline_math"))).clicked()
    {
        app.apply_format(FormatKind::InlineMath);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("fmt.strikethrough")).shortcut(sc(app, "strikethrough"))).clicked() {
        app.apply_format(FormatKind::Strikethrough);
        ui.close();
    }
    if app.ext.highlight
        && row(ui, st, k, w, Row::new(&app.t("fmt.highlight"))).clicked()
    {
        app.apply_format(FormatKind::Highlight);
        ui.close();
    }
    if app.ext.superscript
        && row(ui, st, k, w, Row::new(&app.t("fmt.superscript"))).clicked()
    {
        app.apply_format(FormatKind::Superscript);
        ui.close();
    }
    if app.ext.subscript
        && row(ui, st, k, w, Row::new(&app.t("fmt.subscript"))).clicked()
    {
        app.apply_format(FormatKind::Subscript);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("fmt.comment"))).clicked() {
        app.apply_format(FormatKind::Comment);
        ui.close();
    }
    sep(ui, st, k, w);
    if row(ui, st, k, w, Row::new(&app.t("fmt.link")).shortcut(sc(app, "insert_link"))).clicked() {
        app.apply_format(FormatKind::Link);
        ui.close();
    }
    // Typora greys Hyperlink Actions out unless the cursor is on a
    // link; OpenMD does not track that, so it stays greyed.
    let actions_label = app.t("fmt.hyperlink_actions");
    let mut actions = Row::new(&actions_label).enabled(false);
    actions.submenu = true;
    row(ui, st, k, w, actions);
    submenu(ui, st, k, w, &app.t("fmt.image"), |ui| {
        // Typora's 17 items, in order, with its separator
        // groups. Single-image items grey out with no image
        // selected/current (R6 D-27; insert and all-images
        // items stay black, as in Typora's unselected menu).
        let has_image = app.current_image().is_some();
        let (k, w) = ("format-image", 320.0);
        if row(ui, st, k, w, Row::new(&app.t("fmt.insert_image")).shortcut(sc(app, "insert_image"))).clicked() {
            app.insert_image_dialog();
            ui.close();
        }
        if row(ui, st, k, w, Row::new(&app.t("fmt.insert_local_images"))).clicked() {
            app.insert_image_dialog();
            ui.close();
        }
        sep(ui, st, k, w);
        if row(ui, st, k, w, Row::new(&app.t("fmt.image_open_location")).enabled(has_image)).clicked() {
            let ctx = ui.ctx().clone();
            app.image_open_location(&ctx);
            ui.close();
        }
        if row(ui, st, k, w, Row::new(&app.t("fmt.image_copy")).enabled(has_image)).clicked() {
            app.image_copy_pixels();
            ui.close();
        }
        // Third-level submenus size to content (R5 D-27):
        // Typora panels measure zoom 88px, convert 143px.
        // Zoom's floor is 89 (panel+1, as MENU_W); convert
        // lands there from label+22/22 pads alone.
        let st3 = st.adaptive(22.0, 22.0);
        submenu_enabled(ui, st, k, w, &app.t("fmt.image_zoom"), has_image, |ui| {
            let (k, w) = ("format-image-zoom", 89.0);
            // Typora's eight steps, no reset item (D-27).
            for pct in [25u32, 33, 50, 67, 80, 100, 150, 200] {
                if row(ui, &st3, k, w, Row::new(&format!("{pct}%"))).clicked() {
                    app.image_zoom(Some(pct));
                    ui.close();
                }
            }
        });
        submenu_enabled(ui, st, k, w, &app.t("fmt.image_convert"), has_image, |ui| {
            let (k, w) = ("format-image-convert", 0.0);
            if row(ui, &st3, k, w, Row::new(&app.t("fmt.image_convert_md"))).clicked() {
                app.image_convert_syntax(false);
                ui.close();
            }
            if row(ui, &st3, k, w, Row::new(&app.t("fmt.image_convert_html"))).clicked() {
                app.image_convert_syntax(true);
                ui.close();
            }
        });
        sep(ui, st, k, w);
        if row(ui, st, k, w, Row::new(&app.t("fmt.image_delete_file")).enabled(has_image)).clicked() {
            app.image_delete_file_ask();
            ui.close();
        }
        sep(ui, st, k, w);
        if row(ui, st, k, w, Row::new(&app.t("fmt.image_copy_to")).enabled(has_image)).clicked() {
            app.image_transfer_dialog(true, false);
            ui.close();
        }
        if row(ui, st, k, w, Row::new(&app.t("fmt.image_move_to")).enabled(has_image)).clicked() {
            app.image_move_dialog();
            ui.close();
        }
        if row(ui, st, k, w, Row::new(&app.t("fmt.image_upload")).enabled(has_image)).clicked() {
            app.image_upload_current();
            ui.close();
        }
        sep(ui, st, k, w);
        if row(ui, st, k, w, Row::new(&app.t("fmt.image_copy_all_to"))).clicked() {
            app.image_transfer_dialog(false, false);
            ui.close();
        }
        if row(ui, st, k, w, Row::new(&app.t("fmt.image_move_all_to"))).clicked() {
            app.image_transfer_dialog(false, true);
            ui.close();
        }
        if row(ui, st, k, w, Row::new(&app.t("fmt.upload_all_images"))).clicked() {
            app.upload_all_local_images();
            ui.close();
        }
        sep(ui, st, k, w);
        if row(ui, st, k, w, Row::new(&app.t("fmt.image_reload_all"))).clicked() {
            app.image_reload_all();
            ui.close();
        }
        sep(ui, st, k, w);
        submenu(ui, st, k, w, &app.t("fmt.image_insert_rule"), |ui| {
            // Checked items keep the gutter; content width
            // lands on Typora's 191px panel (R5 D-27).
            let st3 = st.adaptive(49.0, 18.0);
            let (k, w) = ("format-image-rule", 0.0);
            // Typora lists only copy-to-folder / upload here
            // (no "no special action" item, D-27); the none
            // state remains selectable in Settings.
            for (value, key) in [
                ("copy_folder", "settings.img_rule_copy"),
                ("upload", "settings.img_rule_upload"),
            ] {
                let checked = app.config.image_insert_rule == value;
                let label = if value == "copy_folder" {
                    format!("{}...", app.t(key))
                } else {
                    app.t(key)
                };
                if row(ui, &st3, k, w, Row::new(&label).checked(checked)).clicked() {
                    app.config.image_insert_rule = value.to_string();
                    app.config.image_upload_on_insert = value == "upload";
                    app.persist_config();
                    ui.close();
                }
            }
        });
        if row(ui, st, k, w, Row::new(&app.t("fmt.image_root_dir"))).clicked() {
            app.image_root_dialog();
            ui.close();
        }
        sep(ui, st, k, w);
        if row(ui, st, k, w, Row::new(&app.t("fmt.image_global_settings"))).clicked() {
            app.open_settings(Some(crate::app::SettingsTab::Image));
            ui.close();
        }
    });
    sep(ui, st, k, w);
    if row(ui, st, k, w, Row::new(&app.t("fmt.clear_format")).shortcut(sc(app, "clear_format"))).clicked() {
        app.clear_format();
        ui.close();
    }
}

/// Right-click Insert submenu, in Typora's order.
pub(crate) fn insert_items(app: &mut OpenMdApp, ui: &mut Ui, st: &MenuStyle) {
    let (k, w) = ("ctx-insert", CTX_MENU_W);
    if row(ui, st, k, w, Row::new(&app.t("fmt.image")).shortcut(sc(app, "insert_image"))).clicked() {
        app.insert_image_dialog();
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.footnotes"))).clicked() {
        app.insert_block_after_current("[^1]: ", 6, true);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.link_reference"))).clicked() {
        app.insert_block_after_current("[label]: https://", 1, true);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.horizontal_rule"))).clicked() {
        app.insert_horizontal_rule();
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.table")).shortcut(sc(app, "insert_table"))).clicked() {
        app.insert_table_snippet();
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.code_block")).shortcut(sc(app, "insert_code_block"))).clicked() {
        app.insert_codeblock_snippet();
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.math_block")).shortcut(sc(app, "insert_math_block"))).clicked() {
        app.insert_mathblock_snippet();
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.toc"))).clicked() {
        app.insert_toc();
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.yaml_front_matter"))).clicked() {
        app.insert_yaml_front_matter();
        ui.close();
    }
    sep(ui, st, k, w);
    if row(ui, st, k, w, Row::new(&app.t("para.paragraph_before"))).clicked() {
        app.insert_paragraph_around(true);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("para.paragraph_after"))).clicked() {
        app.insert_paragraph_around(false);
        ui.close();
    }
}

/// Copy / Paste As submenu of the context menu, in Typora's order.
pub(crate) fn copy_paste_items(app: &mut OpenMdApp, ui: &mut Ui, st: &MenuStyle) {
    let (k, w) = ("ctx-copy-paste", CTX_MENU_W);
    let has_sel = app.doc_sel_range().is_some() || app.edit_copy_text().is_some();
    if row(ui, st, k, w, Row::new(&app.t("edit.copy_markdown")).shortcut(sc(app, "copy_markdown")).enabled(has_sel)).clicked() {
        app.copy_markdown();
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("edit.copy_html")).enabled(has_sel)).clicked() {
        app.copy_html();
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("edit.copy_no_theme")).enabled(has_sel)).clicked() {
        if let Some((html, plain)) = app.selection_rich() {
            app.copy_rich_to_clipboard(&html, &plain);
        } else {
            app.copy_html();
        }
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("edit.copy_plain")).enabled(has_sel)).clicked() {
        app.copy_plain_text();
        ui.close();
    }
    sep(ui, st, k, w);
    if row(ui, st, k, w, Row::new(&app.t("edit.paste_plain")).shortcut(sc(app, "paste_plain"))).clicked() {
        app.edit_paste_plain();
        ui.close();
    }
}

/// One small bordered icon button in the context menu's button
/// rows (Typora: 4 across, 43x24 at 47px pitch, hairline
/// border, 4px radius; R5 D-38 panel 225px).
/// `draw` paints the glyph centred in the button rect.
fn ctx_icon_button(
    ui: &mut Ui,
    st: &MenuStyle,
    enabled: bool,
    tip: &str,
    draw: impl FnOnce(&egui::Painter, egui::Rect, Color32),
) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(43.0, 24.0), sense);
    let painter = ui.painter();
    let fill = if enabled && resp.hovered() {
        st.hover_fill
    } else {
        st.bg
    };
    painter.rect(
        rect,
        4.0,
        fill,
        Stroke::new(1.0_f32, st.sep),
        egui::StrokeKind::Inside,
    );
    let fg = if enabled { st.text } else { st.disabled };
    draw(painter, rect, fg);
    if enabled {
        resp.on_hover_text(tip).clicked()
    } else {
        false
    }
}

fn ctx_button_row(
    ui: &mut Ui,
    _st: &MenuStyle,
    buttons: &mut dyn FnMut(&mut Ui) -> (),
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.add_space(21.0);
        buttons(ui);
    });
    ui.add_space(4.0);
}

/// Current-block type name for the context menu's paragraph
/// submenu (Typora: 四级标题 / 段落 / 引用 / …).
fn block_type_label(app: &OpenMdApp, block: Option<&openmd_markdown::Block>) -> String {
    use openmd_markdown::BlockKind::*;
    match block.map(|b| &b.kind) {
        Some(Heading(n)) => {
            // zh uses 一级标题…六级标题; other languages keep
            // the numbered form.
            let zh = ["一级标题", "二级标题", "三级标题", "四级标题", "五级标题", "六级标题"];
            let probe = app.t("menu.paragraph");
            if probe.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
                && (1..=6).contains(n)
            {
                // 繁體 differs only in 级/級.
                let s = zh[(*n - 1) as usize];
                if app.t("para.paragraph").contains('內') {
                    s.replace('级', "級")
                } else {
                    s.to_string()
                }
            } else {
                app.tf("para.heading", &[&n.to_string()])
            }
        }
        Some(BlockQuote) => app.t("para.quote"),
        Some(List { ordered: true, .. }) => app.t("para.ordered_list"),
        Some(List { .. }) => app.t("para.unordered_list"),
        Some(CodeBlock { .. }) => app.t("para.code_block"),
        Some(Table) => app.t("para.table"),
        Some(Math { .. }) => app.t("para.math_block"),
        Some(Hr) => app.t("para.horizontal_rule"),
        Some(Yaml) => app.t("para.yaml_front_matter"),
        Some(Toc) => app.t("para.toc"),
        _ => app.t("menu.paragraph"),
    }
}

/// Display name of the configured search service (D-86).
fn search_service_name(service: &str) -> &'static str {
    match service {
        "bing" => "Bing",
        "duckduckgo" => "DuckDuckGo",
        "baidu" => "Baidu",
        _ => "Google",
    }
}

/// Search URL for `query` on the configured service, with the
/// query percent-encoded (UTF-8 bytes, unreserved kept).
fn search_url(service: &str, query: &str) -> String {
    let mut q = String::new();
    for b in query.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                q.push(b as char)
            }
            _ => q.push_str(&format!("%{b:02X}")),
        }
    }
    match service {
        "bing" => format!("https://www.bing.com/search?q={q}"),
        "duckduckgo" => format!("https://duckduckgo.com/?q={q}"),
        "baidu" => format!("https://www.baidu.com/s?wd={q}"),
        _ => format!("https://www.google.com/search?q={q}"),
    }
}

/// The right-click menu, following Typora's custom popup: an icon
/// row (cut/copy/paste/delete), Copy / Paste As, a format button
/// grid, then Paragraph/Table + Insert submenus. Code blocks and
/// images get their Typora variants. `idx` is the right-clicked
/// block (already retargeted by the caller).
pub(crate) fn context_menu(app: &mut OpenMdApp, ui: &mut Ui, idx: usize) {
    menu_keyboard_fallback(ui.ctx());
    let st = ctx_style(app);
    let (k, w) = ("ctx-menu", CTX_MENU_W);
    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
    ui.set_min_width(w);
    ui.set_max_width(w);
    let block = app.parsed.blocks.get(idx).cloned();
    let is_table = block
        .as_ref()
        .is_some_and(|b| matches!(b.kind, openmd_markdown::BlockKind::Table));
    let is_code = block.as_ref().is_some_and(|b| {
        matches!(
            b.kind,
            openmd_markdown::BlockKind::CodeBlock { .. }
                | openmd_markdown::BlockKind::Diagram { .. }
        )
    });
    let is_image = block
        .as_ref()
        .is_some_and(|b| b.source.trim_start().starts_with("!["));
    ui.add_space(4.0);
    if let Some(selected) = app.selection_plain_text() {
        let service = crate::menu_ops::search_service_name(&app.config.search_service);
        let label = app.tf("ctx.search_web", &[&service]);
        if row(ui, &st, k, w, Row::new(&label)).clicked() {
            let url = crate::menu_ops::search_url(&app.config.search_service, &selected);
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            ui.close();
            return;
        }
        sep(ui, &st, k, w);
    }
    if is_image {
        if row(ui, &st, k, w, Row::new(&app.t("file.open_location"))).clicked() {
            ui.close();
            if let Some(dir) = app.doc_dir() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(format!(
                    "file://{}",
                    dir.display()
                )));
            }
        }
        if row(ui, &st, k, w, Row::new(&app.t("fmt.upload_all_images"))).clicked() {
            app.upload_all_local_images();
            ui.close();
        }
        sep(ui, &st, k, w);
    }
    // Icon row: cut / copy / paste / delete.
    let can_cut = app.context_can_cut();
    let mut act = "";
    ctx_button_row(ui, &st, &mut |ui| {
        if ctx_icon_button(ui, &st, can_cut, &app.t("edit.cut"), |p, r, fg| {
            // Scissors: two blades + two finger rings.
            let c = r.center();
            let s = Stroke::new(1.3_f32, fg);
            p.line_segment([c + egui::vec2(-5.0, -6.0), c + egui::vec2(4.0, 3.0)], s);
            p.line_segment([c + egui::vec2(5.0, -6.0), c + egui::vec2(-4.0, 3.0)], s);
            p.circle_stroke(c + egui::vec2(-4.5, 5.5), 2.4, s);
            p.circle_stroke(c + egui::vec2(4.5, 5.5), 2.4, s);
        }) {
            act = "cut";
        }
        if ctx_icon_button(ui, &st, true, &app.t("edit.copy"), |p, r, fg| {
            // Two overlapping sheets.
            let c = r.center();
            let s = Stroke::new(1.3_f32, fg);
            p.rect_stroke(
                egui::Rect::from_min_size(c + egui::vec2(-6.0, -4.0), egui::vec2(9.0, 11.0)),
                1.5,
                s,
                egui::StrokeKind::Inside,
            );
            p.rect_stroke(
                egui::Rect::from_min_size(c + egui::vec2(-3.0, -7.0), egui::vec2(9.0, 11.0)),
                1.5,
                s,
                egui::StrokeKind::Inside,
            );
        }) {
            act = "copy";
        }
        if ctx_icon_button(ui, &st, true, &app.t("edit.paste"), |p, r, fg| {
            // Clipboard with clip.
            let c = r.center();
            let s = Stroke::new(1.3_f32, fg);
            p.rect_stroke(
                egui::Rect::from_min_size(c + egui::vec2(-5.0, -6.0), egui::vec2(10.0, 13.0)),
                1.5,
                s,
                egui::StrokeKind::Inside,
            );
            p.rect_stroke(
                egui::Rect::from_min_size(c + egui::vec2(-2.5, -8.0), egui::vec2(5.0, 3.5)),
                1.0,
                s,
                egui::StrokeKind::Inside,
            );
        }) {
            act = "paste";
        }
        if ctx_icon_button(ui, &st, true, &app.t("edit.delete"), |p, r, fg| {
            // Trash can.
            let c = r.center();
            let s = Stroke::new(1.3_f32, fg);
            p.line_segment([c + egui::vec2(-6.0, -5.0), c + egui::vec2(6.0, -5.0)], s);
            p.line_segment([c + egui::vec2(-2.0, -7.5), c + egui::vec2(2.0, -7.5)], s);
            p.line_segment([c + egui::vec2(-4.5, -5.0), c + egui::vec2(-3.5, 7.0)], s);
            p.line_segment([c + egui::vec2(4.5, -5.0), c + egui::vec2(3.5, 7.0)], s);
            p.line_segment([c + egui::vec2(-3.5, 7.0), c + egui::vec2(3.5, 7.0)], s);
        }) {
            act = "delete";
        }
    });
    match act {
        "cut" => {
            app.edit_cut();
            ui.close();
            return;
        }
        "copy" => {
            app.context_copy_block(idx);
            ui.close();
            return;
        }
        "paste" => {
            let ctx = ui.ctx().clone();
            if app.doc_sel_range().is_some() {
                app.context_paste_selection(&ctx);
            } else {
                app.context_paste_block(&ctx, idx);
            }
            ui.close();
            return;
        }
        "delete" => {
            app.delete_current_block();
            ui.close();
            return;
        }
        _ => {}
    }
    submenu(ui, &st, k, w, &app.t("ctx.copy_paste_as"), |ui| {
        copy_paste_items(app, ui, &st);
    });
    if is_code {
        if row(ui, &st, k, w, Row::new(&app.t("ctx.copy_code"))).clicked() {
            app.context_copy_block(idx);
            ui.close();
        }
    }
    sep(ui, &st, k, w);
    // Format button grid.
    if !is_code {
        let mut fmt = "";
        ctx_button_row(ui, &st, &mut |ui| {
            if ctx_icon_button(ui, &st, true, &app.t("fmt.bold"), |p, r, fg| {
                p.text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    "B",
                    FontId::new(13.0, crate::cjk_fonts::bold_family_of(&app.body_font_family())),
                    fg,
                );
            }) {
                fmt = "bold";
            }
            if ctx_icon_button(ui, &st, true, &app.t("fmt.italic"), |p, r, fg| {
                p.text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    "I",
                    FontId::new(13.0, FontFamily::Proportional),
                    fg,
                );
            }) {
                fmt = "italic";
            }
            if ctx_icon_button(ui, &st, true, &app.t("fmt.inline_code"), |p, r, fg| {
                p.text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    "</>",
                    FontId::new(11.0, FontFamily::Monospace),
                    fg,
                );
            }) {
                fmt = "code";
            }
            if ctx_icon_button(ui, &st, true, &app.t("fmt.link"), |p, r, fg| {
                // Chain link: two rounded hooks.
                let c = r.center();
                let s = Stroke::new(1.4_f32, fg);
                p.line_segment([c + egui::vec2(-2.0, 2.0), c + egui::vec2(2.0, -2.0)], s);
                p.circle_stroke(c + egui::vec2(-3.5, 3.5), 3.2, s);
                p.circle_stroke(c + egui::vec2(3.5, -3.5), 3.2, s);
            }) {
                fmt = "link";
            }
        });
        match fmt {
            "bold" => {
                app.apply_format(FormatKind::Bold);
                ui.close();
                return;
            }
            "italic" => {
                app.apply_format(FormatKind::Italic);
                ui.close();
                return;
            }
            "code" => {
                app.apply_format(FormatKind::Code);
                ui.close();
                return;
            }
            "link" => {
                app.apply_format(FormatKind::Link);
                ui.close();
                return;
            }
            _ => {}
        }
    }
    let mut blk = "";
    ctx_button_row(ui, &st, &mut |ui| {
        if ctx_icon_button(ui, &st, true, &app.t("para.quote"), |p, r, fg| {
            p.text(
                r.center(),
                Align2::CENTER_CENTER,
                "\u{201d}",
                FontId::new(16.0, FontFamily::Proportional),
                fg,
            );
        }) {
            blk = "quote";
        }
        if ctx_icon_button(ui, &st, true, &app.t("para.ordered_list"), |p, r, fg| {
            let c = r.center();
            let s = Stroke::new(1.3_f32, fg);
            for (i, dy) in [-5.0, 0.0, 5.0].iter().enumerate() {
                p.text(
                    c + egui::vec2(-6.0, *dy),
                    Align2::CENTER_CENTER,
                    format!("{}", i + 1),
                    FontId::new(8.0, FontFamily::Proportional),
                    fg,
                );
                p.line_segment(
                    [c + egui::vec2(-2.0, *dy), c + egui::vec2(7.0, *dy)],
                    s,
                );
            }
        }) {
            blk = "ordered";
        }
        if ctx_icon_button(ui, &st, true, &app.t("para.unordered_list"), |p, r, fg| {
            let c = r.center();
            let s = Stroke::new(1.3_f32, fg);
            for dy in [-5.0, 0.0, 5.0] {
                p.circle_filled(c + egui::vec2(-6.0, dy), 1.4, fg);
                p.line_segment([c + egui::vec2(-2.0, dy), c + egui::vec2(7.0, dy)], s);
            }
        }) {
            blk = "unordered";
        }
        if ctx_icon_button(ui, &st, true, &app.t("para.task_list"), |p, r, fg| {
            let c = r.center();
            let s = Stroke::new(1.3_f32, fg);
            p.circle_stroke(c, 6.5, s);
            p.line_segment([c + egui::vec2(-3.5, 0.5), c + egui::vec2(-1.0, 3.5)], s);
            p.line_segment([c + egui::vec2(-1.0, 3.5), c + egui::vec2(4.0, -3.5)], s);
        }) {
            blk = "task";
        }
    });
    match blk {
        "quote" => {
            app.quote_current_block();
            ui.close();
            return;
        }
        "ordered" => {
            app.toggle_list(true);
            ui.close();
            return;
        }
        "unordered" => {
            app.toggle_list(false);
            ui.close();
            return;
        }
        "task" => {
            app.insert_task_list();
            ui.close();
            return;
        }
        _ => {}
    }
    sep(ui, &st, k, w);
    if is_table {
        submenu(ui, &st, k, w, &app.t("para.table"), |ui| {
            ctx_table_items(app, ui, &st, idx);
        });
    } else if is_code {
        submenu(ui, &st, k, w, &app.t("para.code_block"), |ui| {
            let (k, w) = ("ctx-code-lang", CTX_MENU_W);
            for lang in ["rust", "python", "javascript", "bash", "json", "markdown"] {
                if row(ui, &st, k, w, Row::new(lang)).clicked() {
                    if let Some(b) = app.parsed.blocks.get(idx) {
                        let (bs, be) = (b.source_start, b.source_end);
                        app.set_code_language_at(bs, be, lang);
                    }
                    ui.close();
                }
            }
        });
    } else {
        // Typora labels this submenu with the current block
        // type (四级标题 on an H4), not a generic "Paragraph".
        let label = block_type_label(app, block.as_ref());
        submenu(ui, &st, k, w, &label, |ui| {
            paragraph_items(app, ui, &st, false);
        });
    }
    submenu(ui, &st, k, w, &app.t("menu.insert"), |ui| {
        insert_items(app, ui, &st);
    });
    ui.add_space(4.0);
}

/// Table toolbar ⋮ menu (D-42): same item list as the table
/// context submenu, in context-menu style.
pub(crate) fn table_toolbar_menu(app: &mut OpenMdApp, ui: &mut Ui, idx: usize) {
    let st = ctx_style(app);
    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
    ui.set_min_width(CTX_MENU_W);
    ctx_table_items(app, ui, &st, idx);
}

/// Table context submenu: Typora's item list, acting on the
/// right-clicked cell recorded in `app.table_menu_target`.
pub(crate) fn ctx_table_items(app: &mut OpenMdApp, ui: &mut Ui, st: &MenuStyle, idx: usize) {
    let (k, w) = ("ctx-table", CTX_MENU_W);
    let target = app.table_menu_target.filter(|(b, _, _)| *b == idx);
    let (row_idx, col) = match target {
        Some((_, r, c)) => (r, c),
        None => (None, None),
    };
    let block = app.parsed.blocks.get(idx).cloned();
    let nbody = block.as_ref().map(|b| b.rows.len().saturating_sub(1)).unwrap_or(0);
    let ncols = block.as_ref().map(|b| {
        b.rows.iter().map(|r| r.len()).max().unwrap_or(0)
    }).unwrap_or(0);
    if let Some(r) = row_idx {
        if row(ui, st, k, w, Row::new(&app.t("table.menu_insert_row_above"))).clicked() {
            app.table_edit(idx, |src| crate::util::table_insert_row_at(src, r));
            app.table_menu_target = None;
            ui.close();
        }
        if row(ui, st, k, w, Row::new(&app.t("table.menu_insert_row_below")).shortcut(sc(app, "table_insert_row"))).clicked() {
            app.table_edit(idx, |src| crate::util::table_insert_row_at(src, r + 1));
            app.table_menu_target = None;
            ui.close();
        }
    }
    if let Some(c) = col {
        if row(ui, st, k, w, Row::new(&app.t("table.menu_insert_col_left"))).clicked() {
            app.table_edit(idx, |src| crate::util::table_insert_col_at(src, c));
            app.table_menu_target = None;
            ui.close();
        }
        if row(ui, st, k, w, Row::new(&app.t("table.menu_insert_col_right"))).clicked() {
            app.table_edit(idx, |src| crate::util::table_insert_col_at(src, c + 1));
            app.table_menu_target = None;
            ui.close();
        }
    }
    sep(ui, st, k, w);
    if let Some(r) = row_idx {
        if row(ui, st, k, w, Row::new(&app.t("table.menu_move_row_up")).enabled(r > 0)).clicked() {
            app.table_edit(idx, |src| crate::util::table_move_row(src, r, r - 1));
            app.table_menu_target = None;
            ui.close();
        }
        if row(ui, st, k, w, Row::new(&app.t("table.menu_move_row_down")).enabled(r + 1 < nbody)).clicked() {
            app.table_edit(idx, |src| crate::util::table_move_row(src, r, r + 1));
            app.table_menu_target = None;
            ui.close();
        }
    }
    if let Some(c) = col {
        if row(ui, st, k, w, Row::new(&app.t("table.menu_move_col_left")).enabled(c > 0)).clicked() {
            app.table_edit(idx, |src| crate::util::table_move_col(src, c, c - 1));
            app.table_menu_target = None;
            ui.close();
        }
        if row(ui, st, k, w, Row::new(&app.t("table.menu_move_col_right")).enabled(c + 1 < ncols)).clicked() {
            app.table_edit(idx, |src| crate::util::table_move_col(src, c, c + 1));
            app.table_menu_target = None;
            ui.close();
        }
    }
    sep(ui, st, k, w);
    if let Some(r) = row_idx {
        if row(ui, st, k, w, Row::new(&app.t("table.menu_delete_row")).shortcut(sc(app, "table_delete_row"))).clicked() {
            app.table_edit(idx, |src| crate::util::table_delete_row_at(src, r));
            app.table_menu_target = None;
            ui.close();
        }
    }
    if let Some(c) = col {
        if row(ui, st, k, w, Row::new(&app.t("table.menu_delete_col"))).clicked() {
            app.table_edit(idx, |src| crate::util::table_delete_col_at(src, c));
            app.table_menu_target = None;
            ui.close();
        }
        sep(ui, st, k, w);
        for (label_key, token) in [
            ("table.menu_align_left", ":---"),
            ("table.menu_align_center", ":---:"),
            ("table.menu_align_right", "---:"),
        ] {
            if row(ui, st, k, w, Row::new(&app.t(label_key))).clicked() {
                app.table_edit(idx, |src| crate::util::table_set_col_align(src, c, token));
                app.table_menu_target = None;
                ui.close();
            }
        }
    }
    sep(ui, st, k, w);
    if row(ui, st, k, w, Row::new(&app.t("table.copy_table"))).clicked() {
        app.context_copy_markdown_block(idx);
        ui.close();
    }
    if row(ui, st, k, w, Row::new(&app.t("table.delete_table"))).clicked() {
        app.delete_current_block();
        ui.close();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn submenu_decision_pointer_travel() {
        // F-40: Format > Image > Zoom. Pointer inside the
        // third-level popup is "in descendant" for Image and
        // "in popup" for Zoom: both levels stay open.
        let d = |open, row, popup, towards, focus, parent, sibling, grace, close| {
            super::submenu_decision(
                open, row, popup, towards, focus, parent, sibling, grace, close,
            )
        };
        // Hovering the row opens a closed submenu.
        assert!(d(false, true, false, false, false, true, false, false, false));
        // Pointer in descendant popup keeps the ancestor open
        // even though it is outside the parent menu.
        assert!(d(true, false, true, false, false, false, false, false, false));
        // Diagonal travel: in parent menu over sibling rows,
        // inside the safe triangle (intent) / within the
        // dwell grace: stays.
        assert!(d(true, false, false, true, false, true, false, false, false));
        assert!(d(true, false, false, false, false, true, false, true, false));
        // Intent wins even if a sibling somehow opened:
        // the crossed sibling is gated, not a takeover.
        assert!(d(true, false, false, true, false, true, true, true, false));
        // Settled on another parent entry: closes.
        assert!(!d(true, false, false, false, false, true, false, false, false));
        // Sibling submenu took over (pointer hovered its
        // row): closes even with keyboard focus inside —
        // both popups up overlapped (R6 review); the caller
        // clears the stranded focus.
        assert!(!d(true, false, false, false, false, true, true, true, false));
        assert!(!d(true, false, false, false, true, true, true, false, false));
        // Pointer outside the menu entirely: stays up.
        assert!(d(true, false, false, false, false, false, false, false, false));
        // Left-arrow close request wins over everything.
        assert!(!d(true, true, true, false, true, true, false, true, true));
        // Closed stays closed without row hover.
        assert!(!d(false, false, true, false, false, false, false, false, false));
    }

    #[test]
    fn safe_triangle_and_intent_gate() {
        // R6 F-40 geometry: Zoom row centre ~(500,395),
        // Zoom popup x653-741, y393-651; diagonal to 50%
        // crosses the Convert row (y~427) around x600.
        let apex = egui::pos2(500.0, 395.0);
        let popup = egui::Rect::from_min_max(
            egui::pos2(653.0, 393.0),
            egui::pos2(741.0, 651.0),
        );
        assert!(super::in_safe_triangle(apex, popup, egui::pos2(600.0, 427.0)));
        assert!(super::in_safe_triangle(apex, popup, egui::pos2(560.0, 410.0)));
        // Settling on the sibling row centre is outside the
        // triangle (same x as the apex, below it).
        assert!(!super::in_safe_triangle(apex, popup, egui::pos2(500.0, 427.0)));
        // Heading back left, or already past the popup edge.
        assert!(!super::in_safe_triangle(apex, popup, egui::pos2(450.0, 395.0)));
        assert!(!super::in_safe_triangle(apex, popup, egui::pos2(700.0, 458.0)));
        // Steep drop below the triangle's lower edge.
        assert!(!super::in_safe_triangle(apex, popup, egui::pos2(560.0, 600.0)));
        // Intent gate: blocks the crossed sibling only
        // while the deadline is in the future and the
        // pointer is inside the triangle.
        let intent = super::SubmenuIntent {
            owner: egui::Id::new("zoom"),
            apex,
            popup,
            deadline: 10.0,
        };
        let convert = egui::Id::new("convert");
        assert!(intent.blocks(convert, Some(egui::pos2(600.0, 427.0)), 9.0));
        assert!(!intent.blocks(convert, Some(egui::pos2(600.0, 427.0)), 10.5));
        assert!(!intent.blocks(convert, Some(egui::pos2(500.0, 427.0)), 9.0));
        assert!(!intent.blocks(intent.owner, Some(egui::pos2(600.0, 427.0)), 9.0));
    }

    use super::*;

    /// Custom menu rows still allocate and paint without panicking
    /// (accesskit labels were dropped — see `row`).
    #[test]
    fn nested_submenu_pointer_reachable_and_clickable() {
        // F-40 frame simulation: Format > Image > Zoom.
        // Hover the Image row, then the Zoom row, then move
        // into the third-level popup and click 50% — both
        // levels must stay open and the click must land.
        use std::cell::Cell;
        use std::rc::Rc;
        let ctx = egui::Context::default();
        let st = MenuStyle {
            text: Color32::BLACK,
            muted: Color32::GRAY,
            disabled: Color32::GRAY,
            hover_fill: Color32::BLUE,
            hover_text: Color32::WHITE,
            sep: Color32::LIGHT_GRAY,
            border: Color32::GRAY,
            panel_alt: Color32::LIGHT_GRAY,
            bg: Color32::WHITE,
            font: 14.0,
            row_h: 32.0,
            label_pad: 21.0,
            right_pad: 24.0,
            ctx: false,
            adaptive: false,
        };
        let clicked = Rc::new(Cell::new(false));
        let run_frame = |time: f64, events: Vec<egui::Event>| {
            let clicked = clicked.clone();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    submenu(ui, &st, "fmt", 267.0, "Image", |ui| {
                        row(ui, &st, "img", 267.0, Row::new("Insert"));
                        submenu(ui, &st, "img", 267.0, "Zoom", |ui| {
                            if row(ui, &st, "zoom", 267.0, Row::new("25%")).clicked() {
                                clicked.set(true);
                            }
                            if row(ui, &st, "zoom", 267.0, Row::new("50%")).clicked() {
                                clicked.set(true);
                            }
                        });
                        row(ui, &st, "img", 267.0, Row::new("Convert"));
                    });
                });
            });
        };
        let hover = |x: f32, y: f32| {
            vec![egui::Event::PointerMoved(egui::pos2(x, y))]
        };
        // Image row: panel margin 8 + 267x32 row.
        run_frame(0.0, hover(100.0, 24.0));
        run_frame(0.1, hover(100.0, 24.0));
        // Image popup at x=276: Insert row, then Zoom row.
        run_frame(0.2, hover(400.0, 56.0));
        run_frame(0.3, hover(400.0, 56.0));
        // Zoom popup at x=544: 25% row, then 50% row. Moving
        // into it closed both levels before F-40.
        run_frame(0.4, hover(600.0, 88.0));
        run_frame(0.5, hover(600.0, 88.0));
        let frame = ctx.cumulative_frame_nr();
        let rows: Vec<MenuRowReg> = ctx
            .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
            .unwrap_or_default();
        assert!(
            rows.iter().any(|r| r.frame + 1 >= frame && r.ancestors.len() == 2),
            "third-level rows still rendered (both submenus open): {} rows",
            rows.len()
        );
        // Click 50%.
        let pos = egui::pos2(600.0, 88.0);
        run_frame(
            0.6,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(clicked.get(), "50% row click landed");
    }

    #[test]
    fn submenu_slow_diagonal_crossing_sibling_and_dwell_switch() {
        // R6 F-40 frame simulation: Image > Zoom with a
        // Convert sibling below it. A slow diagonal from
        // the Zoom row to Zoom > 50% crosses the Convert
        // row over >1s (far beyond the dwell delay): the
        // safe triangle must keep Zoom open and Convert
        // gated the whole way, so the click lands on 50%,
        // not Convert > HTML. Stopping inside the triangle
        // on the Convert row then lets the deadline expire
        // and Convert takes over.
        use std::cell::Cell;
        use std::rc::Rc;
        let ctx = egui::Context::default();
        let st = MenuStyle {
            text: Color32::BLACK,
            muted: Color32::GRAY,
            disabled: Color32::GRAY,
            hover_fill: Color32::BLUE,
            hover_text: Color32::WHITE,
            sep: Color32::LIGHT_GRAY,
            border: Color32::GRAY,
            panel_alt: Color32::LIGHT_GRAY,
            bg: Color32::WHITE,
            font: 14.0,
            row_h: 32.0,
            label_pad: 21.0,
            right_pad: 24.0,
            ctx: false,
            adaptive: false,
        };
        let clicked = Rc::new(Cell::new(""));
        let run_frame = |time: f64, events: Vec<egui::Event>| {
            let clicked = clicked.clone();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    submenu(ui, &st, "fmt", 267.0, "Image", |ui| {
                        row(ui, &st, "img", 267.0, Row::new("Insert"));
                        submenu(ui, &st, "img", 267.0, "Zoom", |ui| {
                            if row(ui, &st, "zoom", 267.0, Row::new("25%")).clicked() {
                                clicked.set("25");
                            }
                            if row(ui, &st, "zoom", 267.0, Row::new("50%")).clicked() {
                                clicked.set("50");
                            }
                        });
                        submenu(ui, &st, "img", 267.0, "Convert", |ui| {
                            if row(ui, &st, "conv", 267.0, Row::new("Markdown")).clicked() {
                                clicked.set("md");
                            }
                            if row(ui, &st, "conv", 267.0, Row::new("HTML")).clicked() {
                                clicked.set("html");
                            }
                        });
                    });
                });
            });
        };
        let hover = |x: f32, y: f32| vec![egui::Event::PointerMoved(egui::pos2(x, y))];
        let third_level_rows = |ctx: &egui::Context| {
            let frame = ctx.cumulative_frame_nr();
            ctx.data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                .unwrap_or_default()
                .iter()
                .filter(|r| r.frame + 1 >= frame && r.ancestors.len() == 2)
                .count()
        };
        // Open Image, then Zoom (rows: Image centre y24,
        // Insert y26, Zoom y58, Convert y90; Zoom popup
        // x544+, 50% centre ~(620,90)).
        run_frame(0.0, hover(100.0, 24.0));
        run_frame(0.1, hover(400.0, 58.0));
        run_frame(0.2, hover(400.0, 58.0));
        assert_eq!(third_level_rows(&ctx), 2, "Zoom popup open");
        // Slow diagonal across the Convert row: 0.25s per
        // step, 1.25s total, well past the 0.45s delay.
        let mut t = 0.2;
        for (x, y) in [
            (430.0, 64.0),
            (460.0, 70.0),
            (490.0, 76.0),
            (515.0, 82.0),
            (540.0, 87.0),
            (580.0, 90.0),
        ] {
            t += 0.25;
            run_frame(t, hover(x, y));
            assert_eq!(
                third_level_rows(&ctx),
                2,
                "only Zoom's items rendered mid-diagonal at ({x},{y}) t={t}"
            );
        }
        // Click 50%: must not execute Convert > HTML.
        let pos = egui::pos2(620.0, 90.0);
        run_frame(
            t + 0.1,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(clicked.get(), "50", "diagonal click lands on 50%");
        // Dwell: move back onto the Convert row inside the
        // triangle and stop; Convert stays gated through
        // the pause cap (R7 F-40: a mid-diagonal pause
        // renews intent, capped), then takes over and
        // Zoom closes.
        let t = t + 0.2;
        run_frame(t, hover(515.0, 82.0));
        run_frame(t + 0.9, hover(515.0, 82.0));
        assert_eq!(third_level_rows(&ctx), 2, "still gated during capped pause");
        run_frame(t + 2.0, hover(515.0, 82.0));
        run_frame(t + 2.1, hover(515.0, 82.0));
        assert_eq!(
            third_level_rows(&ctx),
            2,
            "Convert items replace Zoom's after the dwell deadline"
        );
        // The two third-level rows are now Convert's:
        // clicking HTML (Convert popup, second row)
        // proves the switch really happened.
        let pos = egui::pos2(620.0, 122.0);
        run_frame(
            t + 2.2,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(clicked.get(), "html", "dwell switch opened Convert");
    }

    #[test]
    fn submenu_boundary_pointer_does_not_open_both_siblings() {
        // R7 F-40: pointer exactly on the shared Zoom /
        // Convert row boundary is inside both rows. The
        // sibling used to open too (no intent published
        // while the pointer was still on the Zoom row),
        // both popups overlapped, and the diagonal click
        // executed Convert > HTML. Only Zoom's items may
        // render, and the click must land on 50%.
        use std::cell::Cell;
        use std::rc::Rc;
        let ctx = egui::Context::default();
        let st = MenuStyle {
            text: Color32::BLACK,
            muted: Color32::GRAY,
            disabled: Color32::GRAY,
            hover_fill: Color32::BLUE,
            hover_text: Color32::WHITE,
            sep: Color32::LIGHT_GRAY,
            border: Color32::GRAY,
            panel_alt: Color32::LIGHT_GRAY,
            bg: Color32::WHITE,
            font: 14.0,
            row_h: 32.0,
            label_pad: 21.0,
            right_pad: 24.0,
            ctx: false,
            adaptive: false,
        };
        let clicked = Rc::new(Cell::new(""));
        let run_frame = |time: f64, events: Vec<egui::Event>| {
            let clicked = clicked.clone();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    submenu(ui, &st, "fmt", 267.0, "Image", |ui| {
                        row(ui, &st, "img", 267.0, Row::new("Insert"));
                        submenu(ui, &st, "img", 267.0, "Zoom", |ui| {
                            if row(ui, &st, "zoom", 267.0, Row::new("25%")).clicked() {
                                clicked.set("25");
                            }
                            if row(ui, &st, "zoom", 267.0, Row::new("50%")).clicked() {
                                clicked.set("50");
                            }
                        });
                        submenu(ui, &st, "img", 267.0, "Convert", |ui| {
                            if row(ui, &st, "conv", 267.0, Row::new("Markdown")).clicked() {
                                clicked.set("md");
                            }
                            if row(ui, &st, "conv", 267.0, Row::new("HTML")).clicked() {
                                clicked.set("html");
                            }
                        });
                    });
                });
            });
        };
        let hover = |x: f32, y: f32| vec![egui::Event::PointerMoved(egui::pos2(x, y))];
        let third_level_rows = |ctx: &egui::Context| {
            let frame = ctx.cumulative_frame_nr();
            ctx.data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                .unwrap_or_default()
                .iter()
                .filter(|r| r.frame + 1 >= frame && r.ancestors.len() == 2)
                .count()
        };
        // Open Image, then Zoom (Zoom row y42-74, Convert
        // y74-106 in this layout).
        run_frame(0.0, hover(100.0, 24.0));
        run_frame(0.1, hover(400.0, 58.0));
        run_frame(0.2, hover(400.0, 58.0));
        assert_eq!(third_level_rows(&ctx), 2, "Zoom popup open");
        // Sit on the shared boundary, then diagonal slowly
        // across Convert to 50% (620,90).
        let mut t = 0.2;
        for (x, y) in [(460.0, 74.0), (490.0, 78.0), (515.0, 82.0), (540.0, 87.0)] {
            t += 0.3;
            run_frame(t, hover(x, y));
            assert_eq!(
                third_level_rows(&ctx),
                2,
                "only one sibling popup at ({x},{y})"
            );
        }
        let pos = egui::pos2(620.0, 90.0);
        run_frame(
            t + 0.1,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(clicked.get(), "50", "boundary diagonal lands on 50%");
    }

    #[test]
    fn disabled_submenu_does_not_expand() {
        // R6 D-27: Zoom/Convert greyed with no image
        // selected must not fly out on hover.
        let ctx = egui::Context::default();
        let st = MenuStyle {
            text: Color32::BLACK,
            muted: Color32::GRAY,
            disabled: Color32::GRAY,
            hover_fill: Color32::BLUE,
            hover_text: Color32::WHITE,
            sep: Color32::LIGHT_GRAY,
            border: Color32::GRAY,
            panel_alt: Color32::LIGHT_GRAY,
            bg: Color32::WHITE,
            font: 14.0,
            row_h: 32.0,
            label_pad: 21.0,
            right_pad: 24.0,
            ctx: false,
            adaptive: false,
        };
        for time in [0.0, 0.5, 1.0] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                time: Some(time),
                events: vec![egui::Event::PointerMoved(egui::pos2(100.0, 24.0))],
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    submenu_enabled(ui, &st, "img", 267.0, "Zoom", false, |ui| {
                        row(ui, &st, "zoom", 267.0, Row::new("50%"));
                    });
                });
            });
        }
        let frame = ctx.cumulative_frame_nr();
        let rows: Vec<MenuRowReg> = ctx
            .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
            .unwrap_or_default();
        assert!(
            rows.iter().all(|r| r.frame + 1 < frame || r.ancestors.is_empty()),
            "disabled submenu rendered no child rows"
        );
        assert!(
            rows.iter().any(|r| !r.enabled && r.submenu),
            "row registered disabled for keyboard skipping"
        );
    }

    #[test]
    fn nested_submenu_keyboard_navigation() {
        // F-40: Down/Right produced no highlight. Focus the
        // Image row, Right opens + focuses first child, Down
        // moves to Zoom, Right opens it, Down to 50%, Enter
        // activates; Left closes back to the parent row.
        use std::cell::Cell;
        use std::rc::Rc;
        let ctx = egui::Context::default();
        let st = MenuStyle {
            text: Color32::BLACK,
            muted: Color32::GRAY,
            disabled: Color32::GRAY,
            hover_fill: Color32::BLUE,
            hover_text: Color32::WHITE,
            sep: Color32::LIGHT_GRAY,
            border: Color32::GRAY,
            panel_alt: Color32::LIGHT_GRAY,
            bg: Color32::WHITE,
            font: 14.0,
            row_h: 32.0,
            label_pad: 21.0,
            right_pad: 24.0,
            ctx: false,
            adaptive: false,
        };
        let clicked = Rc::new(Cell::new(0u32));
        let run_frame = |time: f64, events: Vec<egui::Event>| {
            let clicked = clicked.clone();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    row(ui, &st, "fmt", 267.0, Row::new("Bold"));
                    submenu(ui, &st, "fmt", 267.0, "Image", |ui| {
                        row(ui, &st, "img", 267.0, Row::new("Insert"));
                        submenu(ui, &st, "img", 267.0, "Zoom", |ui| {
                            if row(ui, &st, "zoom", 267.0, Row::new("25%")).clicked() {
                                clicked.set(25);
                            }
                            if row(ui, &st, "zoom", 267.0, Row::new("50%")).clicked() {
                                clicked.set(50);
                            }
                        });
                    });
                });
            });
        };
        let key = |k: egui::Key| {
            vec![egui::Event::Key {
                key: k,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        let focused_row = |ctx: &egui::Context| -> Option<(usize, Id)> {
            let focused = ctx.memory(|m| m.focused())?;
            let rows: Vec<MenuRowReg> = ctx
                .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                .unwrap_or_default();
            rows.iter()
                .find(|r| r.id == focused)
                .map(|r| (r.ancestors.len(), r.id))
        };
        run_frame(0.0, vec![]);
        // Focus the Image row (second top-level row).
        let rows: Vec<MenuRowReg> = ctx
            .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
            .unwrap_or_default();
        let image_id = rows[1].id;
        ctx.memory_mut(|m| m.request_focus(image_id));
        run_frame(0.1, key(egui::Key::ArrowRight));
        run_frame(0.2, vec![]);
        assert_eq!(
            focused_row(&ctx).map(|(depth, _)| depth),
            Some(1),
            "Right focuses first child of Image submenu"
        );
        run_frame(0.3, key(egui::Key::ArrowDown));
        run_frame(0.4, vec![]);
        let zoom_id = focused_row(&ctx).map(|(_, id)| id).expect("zoom focused");
        assert_ne!(zoom_id, image_id);
        run_frame(0.5, key(egui::Key::ArrowRight));
        run_frame(0.6, vec![]);
        assert_eq!(
            focused_row(&ctx).map(|(depth, _)| depth),
            Some(2),
            "Right focuses first Zoom row"
        );
        // Left returns to the Zoom row, highlight kept
        // (R6 F-40); Right expands again.
        run_frame(0.65, key(egui::Key::ArrowLeft));
        run_frame(0.68, vec![]);
        assert_eq!(
            focused_row(&ctx),
            Some((1, zoom_id)),
            "Left refocuses the parent submenu row"
        );
        run_frame(0.69, key(egui::Key::ArrowRight));
        run_frame(0.695, vec![]);
        assert_eq!(
            focused_row(&ctx).map(|(depth, _)| depth),
            Some(2),
            "Right re-expands after Left"
        );
        run_frame(0.7, key(egui::Key::ArrowDown));
        run_frame(0.8, vec![]);
        run_frame(0.9, key(egui::Key::Enter));
        assert_eq!(clicked.get(), 50, "Enter activates focused 50% row");
    }

    #[test]
    fn menu_focus_released_on_activate_and_close() {
        // R6 review: Enter activating a row / Esc closing
        // the menu left focus on the vanished row, trapping
        // Preview Enter/F2 and typing.
        use std::cell::Cell;
        use std::rc::Rc;
        let ctx = egui::Context::default();
        let st = MenuStyle {
            text: Color32::BLACK,
            muted: Color32::GRAY,
            disabled: Color32::GRAY,
            hover_fill: Color32::BLUE,
            hover_text: Color32::WHITE,
            sep: Color32::LIGHT_GRAY,
            border: Color32::GRAY,
            panel_alt: Color32::LIGHT_GRAY,
            bg: Color32::WHITE,
            font: 14.0,
            row_h: 32.0,
            label_pad: 21.0,
            right_pad: 24.0,
            ctx: false,
            adaptive: false,
        };
        let clicked = Rc::new(Cell::new(false));
        let run_frame = |events: Vec<egui::Event>| {
            let clicked = clicked.clone();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    if row(ui, &st, "t", 200.0, Row::new("Save")).clicked() {
                        clicked.set(true);
                    }
                });
            });
        };
        let key = |k: egui::Key| {
            vec![egui::Event::Key {
                key: k,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        run_frame(vec![]);
        let rows: Vec<MenuRowReg> = ctx
            .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
            .unwrap_or_default();
        let row_id = rows[0].id;
        // Enter activation surrenders focus immediately.
        ctx.memory_mut(|m| m.request_focus(row_id));
        run_frame(key(egui::Key::Enter));
        assert!(clicked.get(), "Enter activates the row");
        assert_eq!(ctx.memory(|m| m.focused()), None, "no stranded focus");
        // Esc/close path: focus on a registered row with no
        // popup open is released; with a popup open it is
        // live navigation state and stays.
        ctx.memory_mut(|m| m.request_focus(row_id));
        let popup_id = egui::Id::new("test-menu-popup");
        egui::Popup::open_id(&ctx, popup_id);
        release_stale_menu_focus(&ctx);
        assert_eq!(ctx.memory(|m| m.focused()), Some(row_id));
        egui::Popup::close_id(&ctx, popup_id);
        release_stale_menu_focus(&ctx);
        assert_eq!(ctx.memory(|m| m.focused()), None);
    }

    #[test]
    fn menu_rows_paint_without_panic() {
        let ctx = egui::Context::default();
        let st = MenuStyle {
            text: Color32::BLACK,
            muted: Color32::GRAY,
            disabled: Color32::GRAY,
            hover_fill: Color32::BLUE,
            hover_text: Color32::WHITE,
            sep: Color32::LIGHT_GRAY,
            border: Color32::GRAY,
            panel_alt: Color32::LIGHT_GRAY,
            bg: Color32::WHITE,
            font: 14.0,
            row_h: 32.0,
            label_pad: 21.0,
            right_pad: 24.0,
            ctx: false,
            adaptive: false,
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let a = row(ui, &st, "t", 200.0, Row::new("Save").shortcut(Some("Ctrl+S".into())));
                let b = row(ui, &st, "t", 200.0, Row::new("Word Wrap").checked(true));
                let c = row(ui, &st, "t", 200.0, Row::new("Quit").enabled(false));
                assert_eq!(a.rect.height(), 32.0);
                assert!(b.rect.height() > 0.0);
                assert!(c.rect.height() > 0.0);
            });
        });
    }

    /// Merge regression guard (ui-a structure + ui-b semantics):
    /// View → Articles / File Tree must keep calling
    /// `show_files_mode` with the matching mode, and Paste as
    /// Plain Text must call the true plain-paste path. A merge
    /// that drops either side fails here instead of silently
    /// shipping a dead menu item.
    /// R5 geometry constants: Paragraph panel 285 (D-26),
    /// context panel 225 (D-38), zoom third-level floor 89
    /// for an 88px panel (D-27). Row width is panel+1 for
    /// top menus, panel-2 for the context menu (measured).
    #[test]
    fn r5_menu_geometry_constants() {
        assert_eq!(PARAGRAPH_MENU_W - 1.0, 285.0);
        assert_eq!(CTX_MENU_W + 2.0, 225.0);
        assert_eq!(MENU_W - 1.0, 266.0);
        let src = include_str!("menus.rs");
        assert!(src.contains(&format!("(\"format-image-zoom\", {}.0)", 89)));
        // R6: the two D-38 stragglers (ctx-paragraph row
        // width 225 = panel ~227, ctx-code-lang 200) use
        // the same CTX_MENU_W口径 as every other ctx menu.
        assert!(src.contains(&format!("(\"ctx-paragraph\", {})", "CTX_MENU_W")));
        assert!(src.contains(&format!("(\"ctx-code-lang\", {})", "CTX_MENU_W")));
        // Greyed single-image items (R6 D-27): the image
        // submenu gates its single-image rows and the
        // Zoom/Convert submenus on a current image.
        assert!(src.contains(&format!("enabled(has_{})", "image")));
        assert!(src.contains("submenu_enabled(ui, st, k, w, &app.t(\"fmt.image_zoom\"), has_image"));
        assert!(src.contains("submenu_enabled(ui, st, k, w, &app.t(\"fmt.image_convert\"), has_image"));
    }

    #[test]
    fn search_url_encodes_query_per_service() {
        assert_eq!(
            search_url("google", "a b&c"),
            "https://www.google.com/search?q=a%20b%26c"
        );
        assert_eq!(
            search_url("bing", "x"),
            "https://www.bing.com/search?q=x"
        );
        assert!(search_url("baidu", "中文").contains("%E4%B8%AD"));
        assert_eq!(search_service_name("unknown"), "Google");
    }

    #[test]
    fn view_menu_keeps_articles_file_tree_semantics() {
        let src = include_str!("menus.rs");
        assert!(src.contains("show_files_mode(crate::sidebar::FilesMode::Articles)"));
        assert!(src.contains("show_files_mode(crate::sidebar::FilesMode::Tree)"));
        // (Needles built by concat so this test's own source
        // does not count itself.)
        assert_eq!(src.matches(&format!("app.edit_paste{}();", "_plain")).count(), 2);
        assert!(!src.contains(&format!("app.edit_paste{}();", "")));
    }
}
