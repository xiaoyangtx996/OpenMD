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
    /// Dark document theme: menus keep a subtle shadow +
    /// border for layer separation (R13 D-156); light menus
    /// are flat like Typora's native menus.
    dark: bool,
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
            dark: true,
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
            dark: false,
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

/// Run `f` with egui's animation time zeroed (R12 D-137).
/// Menu popups are egui `Area`s, and `Area` fades in over
/// `style.animation_time` (0.15s here) — that fade is the
/// whole "scale + fade" menu opening the tester measured
/// (first frame ~11% opacity, apparent bbox inset ~30px);
/// Typora's menus appear at final size, fully opaque, on
/// the first frame. `Popup` exposes no `fade_in` switch,
/// and the fade reads the *context* style, so menu
/// rendering (bar, popups, submenus, context menus) runs
/// inside this scope and the rest of the UI keeps its
/// hover transitions.
pub(crate) fn with_instant_menus<R>(ctx: &Context, f: impl FnOnce() -> R) -> R {
    let prev = ctx.style().animation_time;
    if prev != 0.0 {
        ctx.style_mut(|s| s.animation_time = 0.0);
    }
    let out = f();
    if prev != 0.0 {
        ctx.style_mut(|s| s.animation_time = prev);
    }
    out
}

/// Default menu row width for menus/submenus Typora was
/// not measured narrower/wider for (R12 D-138). Over-long
/// labels ellipsise in `row`.
pub(crate) const MENU_W: f32 = 267.0;

/// Per-menu row width = Typora's measured panel width
/// (R13 D-138/D-156: light menus are shadowless, so the
/// panel itself is the diff bbox — File 267, Edit 256,
/// Paragraph 284, Format 207, View 267, Themes 138, Help
/// 272 at zh 1400x900; the R12 widths were bbox-8 to leave
/// room for our shadow, which made every panel 4-8px
/// narrower than Typora's and Help 8px wider; R14
/// re-measured Paragraph at 284 with the sidebar closed
/// (the R13 323 was sidebar pollution of the diff box)
/// and its panel sits one label pitch right of the
/// Paragraph label, right edge 400). Submenu
/// panels were already panel-sized (File > Export 302,
/// Format > Image 281). Fixed per menu — not measured from
/// the rows at draw time — so the first frame is already
/// the final size (D-137); labels that do not fit
/// ellipsise.
fn menu_row_width(key: &str) -> f32 {
    match key {
        "file" => 267.0,
        "edit" => 256.0,
        "paragraph" => 284.0,
        "format" => 207.0,
        "view" => 267.0,
        "themes" => 138.0,
        "help" => 272.0,
        "file-export" => 302.0,
        "format-image" => 281.0,
        _ => MENU_W,
    }
}

/// Context-menu row width (R13 D-141): Typora's panel
/// measures 226px including its 1px border, so rows are
/// 224 (frame stroke adds the other 2).
pub(crate) const CTX_MENU_W: f32 = 224.0;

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
    /// Clip the row was drawn under (the Paragraph
    /// ScrollArea viewport; the screen elsewhere). A
    /// folded row's rect extends past the panel, but
    /// only the part inside the clip is on screen —
    /// hit tests must intersect the two or the pointer
    /// below/above the panel still counts as on a row
    /// (dyn13 review P2 A1).
    clip: egui::Rect,
    /// This row's rect last frame, when it was drawn
    /// then too. Rows of a level not yet redrawn this
    /// frame still carry last frame's rects; after a
    /// wheel / edge scroll those are stale by the
    /// scroll step, and the shift a redrawn row
    /// reports here is what brings them current.
    prev_rect: Option<egui::Rect>,
    frame: u64,
    /// Panel breathing strips (menu_margin top/bottom) of
    /// the menu this row belongs to: top-level 4/2,
    /// submenu 2/2, document context 4/4, sidebar 2/2.
    margin_top: f32,
    margin_bottom: f32,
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
const SUBMENU_INTENT_DELAY: f64 = 0.40;

/// Hover delay before a closed submenu flies out (R12
/// D-140): Typora waits ~407-417ms end-to-end after the
/// row highlights, then the submenu appears instantly at
/// final size. Click and keyboard (Right/Enter) still
/// open at once. This composes with the F-40 safe
/// triangle: a sibling crossed diagonally starts its
/// dwell while gated, so settling on it switches when
/// the intent deadline passes, not a full dwell after
/// that (the gate, not this delay, holds it closed).
///
/// The delay itself is 0.36, mirroring the close side
/// below (0.35 for a ~411ms Typora total): the hover
/// frame's highlight paint plus the flyout frame's
/// paint on software GL add ~40-50ms of overhead the
/// wall-clock dwell does not account for. At 0.40 the
/// R20 flyout read r50 512-516 (single long wake, see
/// below); with periodic wakes + featherless dwell
/// frames it still read median 452 (423-522, load ~2.5)
/// against Typora's 407-409, so the remaining overhead
/// comes out of the delay, as on the close side.
const SUBMENU_OPEN_DELAY: f64 = 0.36;

/// Wake interval while a flyout dwell is pending (R20:
/// the single long `request_repaint_after(remaining)`
/// wake landed ~100 ms past the deadline in 4 of 6
/// samples — flyout r50 512-516 vs Typora 407-409, the
/// third rep 416 — while the sibling-close side, whose
/// grace wake is re-requested from the pointer-motion
/// frames, stayed aligned at 395-425). Short periodic
/// wakes keep the deadline frame warm and re-requested
/// from a recent frame, so the flyout paints on the
/// first frame at/after the deadline instead of
/// whenever a lone long timer is serviced; diagonal
/// crossing (F-40, gated by the intent deadline) and
/// the close delay are unaffected.
const SUBMENU_DWELL_WAKE_INTERVAL: f64 = 0.025;

/// Delay to request for the next dwell wake: the
/// remaining dwell, capped at the wake interval.
fn submenu_dwell_wake(remaining: f64) -> f64 {
    remaining.clamp(0.0, SUBMENU_DWELL_WAKE_INTERVAL)
}

/// Delay before an open submenu closes when the pointer
/// settles on a sibling row (R13 D-140/D-175): Typora
/// waits ~411-420ms measured end-to-end. At 0.40 the
/// R18 close read 465 (single-wake overhead, since
/// removed on the flyout side); at 0.35 the R21 close
/// read r50 377 vs Typora 420 (~43ms fast), so the delay
/// is 0.38 — frame/sample overhead makes up the rest,
/// the mirror of the flyout delay. The
/// clock starts when the pointer *leaves* the row/popup,
/// not at the last frame inside it — with reactive
/// repainting that frame can be seconds old, which made
/// the close effectively instant (117ms measured).
const SUBMENU_CLOSE_DELAY: f64 = 0.38;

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
    if in_popup_or_descendant {
        return true;
    }
    // Pointer settled on another entry of the parent menu:
    // close, unless the intent deadline has not passed yet
    // (it only just left this submenu / stopped moving).
    // This wins over keyboard focus inside the submenu:
    // focus used to keep it open indefinitely while the
    // pointer parked on a plain sibling row, past the
    // 400ms close delay Typora applies. Active keyboard
    // navigation renews the deadline in the caller, so
    // navigating itself is not cut short; only a pointer
    // settled on a sibling with no recent keys closes it.
    if in_parent_menu && !grace_active {
        return false;
    }
    if focused_inside {
        return true;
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

/// Apply a fallback refocus due this frame (see
/// `menu_keyboard_fallback`): exactly `set_frame + 1`,
/// stale entries dropped. Called before the menu rows
/// draw (`show_menu_bar` head, and the fallback itself
/// for context menus, which draw after it).
fn apply_menu_refocus(ctx: &Context) {
    let frame = ctx.cumulative_frame_nr();
    let id = Id::new("openmd-menu-refocus");
    if let Some((target, set_frame)) =
        ctx.data(|d| d.get_temp::<(Id, u64)>(id))
    {
        if frame == set_frame + 1 {
            ctx.memory_mut(|m| m.request_focus(target));
            ctx.data_mut(|d| d.remove::<(Id, u64)>(id));
        } else if frame > set_frame + 1 {
            ctx.data_mut(|d| d.remove::<(Id, u64)>(id));
        }
    }
}

/// Down/Up with a menu open but no row focused yet (mouse
/// opened it): focus the first/last enabled row of the
/// deepest open menu level so the highlight appears (F-40).
fn menu_keyboard_fallback(ctx: &Context) {
    apply_menu_refocus(ctx);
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
        // Egui's spatial focus navigation, queued at
        // frame start from the menu-bar button, still
        // applies at frame end and lands one row past
        // the target (File Down1 highlighted the
        // second row); re-focus next frame, before
        // the rows draw, as the Paragraph intercept
        // does (R24 candidates A/B, generic level).
        ctx.data_mut(|d| {
            d.insert_temp(
                Id::new("openmd-menu-refocus"),
                (target.id, frame),
            )
        });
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

/// Menu-bar ground colour: dark themes keep the panel tone
/// (D-60), light themes the measured warm grey. Single
/// source for the bar panel fill (`app.rs`) and the open
/// item's highlight fade base below — the fade used to
/// hard-code the light colour separately, so the two could
/// drift and the first fade frame flashed the wrong tone.
pub(crate) fn menu_bar_fill(theme: &crate::theme::ThemeTokens) -> Color32 {
    if theme.dark {
        theme.panel
    } else {
        Color32::from_rgb(0xf6, 0xf5, 0xf4)
    }
}

/// A press that dismissed an open menu (press-to-close,
/// D-179) belongs to the menu alone: Typora closes the
/// menu on mouse-down and the same press does nothing
/// else — it must not arm a drag selection, clear the
/// selection, move the caret, or activate whatever sits
/// under it (status bar, floating toolbar, settings
/// combo, Quick Open, link notice, …). egui computes its
/// interaction snapshot at frame start, before the menu
/// bar runs, so removing the press event cannot retract
/// it; instead the dismissal is recorded here and every
/// downstream pointer route consults
/// [`menu_press_swallowed`] until the button is released.
/// Editors additionally go non-interactive on the
/// press/release edge frames (`menu_press_edge`) so
/// their `TextEdit` never moves the caret for it.
#[derive(Clone)]
pub(crate) struct MenuPressSwallow {
    started: u64,
    released: Option<u64>,
    focus: Option<Id>,
}

fn menu_press_swallow_id() -> Id {
    Id::new("openmd-menu-press-swallow")
}

/// The live dismissal record, if the current press is
/// still the one that closed the menu. Self-expiring:
/// with an auto-hidden menu bar `show_menu_bar` may not
/// run again before the release, so expiry is derived
/// from the frame counter and pointer state, not from a
/// maintenance pass alone.
pub(crate) fn menu_press_swallow(ctx: &Context) -> Option<MenuPressSwallow> {
    let state = ctx.data(|d| d.get_temp::<MenuPressSwallow>(menu_press_swallow_id()))?;
    let frame = ctx.cumulative_frame_nr();
    let live = match state.released {
        Some(released) => frame <= released,
        None => {
            frame == state.started
                || ctx.input(|i| i.pointer.primary_down() || i.pointer.primary_released())
        }
    };
    live.then_some(state)
}

pub(crate) fn menu_press_swallowed(ctx: &Context) -> bool {
    menu_press_swallow(ctx).is_some()
}

/// Press or release frame of the swallowed dismissal:
/// the frames where a `TextEdit` would move its caret
/// (press) or select a word/line (double/triple click on
/// release). Editors go non-interactive for exactly
/// these frames — selection paint is unaffected, and
/// typing during the hold between them still lands.
pub(crate) fn menu_press_edge(ctx: &Context) -> bool {
    let Some(state) = menu_press_swallow(ctx) else {
        return false;
    };
    let frame = ctx.cumulative_frame_nr();
    frame == state.started
        || state.released == Some(frame)
        || ctx.input(|i| i.pointer.primary_released())
}

/// Inert-but-undimmed downstream panel for the swallowed
/// press: disabling the `Ui` stops egui widget clicks,
/// hovers and drags (the interaction snapshot is already
/// fixed, but `clicked`/`hovered`/`dragged` all require
/// an enabled widget), and `disabled_alpha = 1` keeps the
/// paint identical while the button is held.
pub(crate) fn disable_for_menu_press(ui: &mut Ui) {
    if menu_press_swallowed(ui.ctx()) {
        ui.style_mut().visuals.disabled_alpha = 1.0;
        ui.disable();
    }
}

/// Record a menu dismissal by press. Also stops any drag
/// the press armed in egui's snapshot (scrollbar, text
/// drag-select): `potential_drag_id` is only set on the
/// press frame, so clearing it now keeps the whole hold
/// drag-free.
fn begin_menu_press_swallow(ctx: &Context) {
    let frame = ctx.cumulative_frame_nr();
    let released = ctx
        .input(|i| i.pointer.primary_released())
        .then_some(frame);
    // Read focus before `data_mut`: taking the memory
    // lock inside the data closure deadlocks (F-30).
    let focus = ctx.memory(|m| m.focused());
    ctx.data_mut(|d| {
        d.insert_temp(
            menu_press_swallow_id(),
            MenuPressSwallow {
                started: frame,
                released,
                focus,
            },
        )
    });
    ctx.stop_dragging();
    ctx.request_repaint();
}

/// Per-frame upkeep, called from `update` whether or not
/// the menu bar is visible: stamp the release frame (the
/// release click is swallowed too) and hand keyboard
/// focus back to whatever held it before the dismissal —
/// the press-elsewhere surrender in egui's widget
/// creation, plus the inert panels above, would otherwise
/// strand it. Focus that was on a menu row/button is not
/// restored; `release_stale_menu_focus` owns that.
pub(crate) fn maintain_menu_press_swallow(ctx: &Context) {
    let Some(mut state) = ctx.data(|d| d.get_temp::<MenuPressSwallow>(menu_press_swallow_id()))
    else {
        return;
    };
    let frame = ctx.cumulative_frame_nr();
    if state.released.is_none() && frame > state.started {
        if ctx.input(|i| i.pointer.primary_released()) {
            state.released = Some(frame);
            ctx.data_mut(|d| d.insert_temp(menu_press_swallow_id(), state.clone()));
        } else if !ctx.input(|i| i.pointer.primary_down()) {
            // Release never seen (focus lost mid-hold):
            // the record is dead; drop it.
            ctx.data_mut(|d| d.remove::<MenuPressSwallow>(menu_press_swallow_id()));
            return;
        }
    }
    if frame > state.started && menu_press_swallow(ctx).is_some() {
        if let Some(focus) = state.focus {
            let is_menu_row = ctx
                .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                .unwrap_or_default()
                .iter()
                .any(|reg| reg.id == focus);
            if !is_menu_row && ctx.memory(|m| m.focused()) != Some(focus) {
                ctx.memory_mut(|m| m.request_focus(focus));
            }
        }
    }
}

/// Context-menu popup ids seen last frame, so
/// press-to-close can `close_id` exactly the top-level
/// menus plus the known context popups instead of
/// `close_all`, which also killed unrelated egui popups.
/// Registered from inside the popup content, where
/// `ui.layer_id().id` is the popup id.
fn ctx_popup_ids_id() -> Id {
    Id::new("openmd-ctx-popup-ids")
}

pub(crate) fn register_ctx_popup(ui: &Ui) {
    let frame = ui.ctx().cumulative_frame_nr();
    let id = ui.layer_id().id;
    ui.ctx().data_mut(|d| {
        let ids = d.get_temp_mut_or_insert_with(ctx_popup_ids_id(), Vec::<(Id, u64)>::new);
        ids.retain(|(seen, f)| *seen != id && frame.saturating_sub(*f) <= 1);
        ids.push((id, frame));
    });
    ui.ctx().data_mut(|d| {
        d.insert_temp(Id::new("openmd-ctx-menu-open-frame"), frame)
    });
}

fn known_ctx_popup_ids(ctx: &Context) -> Vec<Id> {
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<Vec<(Id, u64)>>(ctx_popup_ids_id()))
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, f)| frame.saturating_sub(*f) <= 1)
        .map(|(id, _)| id)
        .collect()
}

/// Is `pos` inside an open menu panel? Rows/separators/
/// icon buttons register their rects and their panel's
/// `menu_margin` breathing strips; a press there is on
/// the menu, not a dismissal. Grouped by parent level so
/// the union never spans the gap between two panels.
fn press_inside_menu(ctx: &Context, pos: Pos2) -> bool {
    let frame = ctx.cumulative_frame_nr();
    let rows = ctx
        .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
        .unwrap_or_default();
    // Group by ancestor chain (= one panel): the context
    // menu's icon row registers under a child Ui, so
    // grouping by immediate parent would leave the panel
    // background beside it looking like outside.
    // Expand each panel by its own menu_margin: document
    // context panels have a 4px bottom strip (not the
    // top-level menus' 2px), so a press in the bottom
    // 2-4px of a context panel is on the menu.
    let mut panels: Vec<(Vec<Id>, egui::Rect, f32, f32)> = Vec::new();
    for reg in rows.iter().filter(|reg| reg.frame + 1 >= frame) {
        match panels
            .iter_mut()
            .find(|(ancestors, _, _, _)| *ancestors == reg.ancestors)
        {
            Some((_, rect, top, bottom)) => {
                *rect = rect.union(reg.rect);
                *top = top.max(reg.margin_top);
                *bottom = bottom.max(reg.margin_bottom);
            }
            None => panels.push((
                reg.ancestors.clone(),
                reg.rect,
                reg.margin_top,
                reg.margin_bottom,
            )),
        }
    }
    if panels.iter().any(|(_, rect, top, bottom)| {
        egui::Rect::from_min_max(
            rect.min - egui::vec2(0.0, *top),
            rect.max + egui::vec2(0.0, *bottom),
        )
        .contains(pos)
    }) {
        return true;
    }
    ctx.data(|d| d.get_temp::<Vec<SubmenuPopupReg>>(submenu_popups_id()))
        .unwrap_or_default()
        .iter()
        .any(|reg| reg.frame + 1 >= frame && reg.rect.contains(pos))
}

/// Whether the pointer moved since last frame, tracked
/// across the rows drawn each frame (R23 D-222):
/// keyboard selection and mouse hover are one selection
/// state in Typora, so a pointer *move* onto a row takes
/// the selection over, but a stationary pointer does not
/// fight keyboard navigation — after Down from the
/// hovered row the highlight advances and stays advanced
/// while the pointer rests on the row it left. A frame
/// gap (no menu drawn) resets the baseline, so a menu
/// opening under a stationary pointer does not steal
/// the selection either.
fn menu_pointer_moved(ctx: &Context) -> bool {
    let frame = ctx.cumulative_frame_nr();
    let pos = ctx.input(|i| i.pointer.hover_pos());
    let id = Id::new("openmd-menu-pointer-track");
    let (prev, cur) = match ctx.data(|d| d.get_temp::<(u64, Option<Pos2>, Option<Pos2>)>(id)) {
        Some((set_frame, prev, cur)) if set_frame == frame => (prev, cur),
        Some((set_frame, _, cur)) if frame == set_frame + 1 => (cur, pos),
        _ => (None, pos),
    };
    ctx.data_mut(|d| d.insert_temp(id, (frame, prev, cur)));
    prev.is_some() && cur.is_some() && prev != cur
}

/// Hover takeover decision (R23 D-222): a pointer move
/// onto an enabled, unsuppressed row moves the single
/// menu selection (keyboard focus) onto it, so Down
/// advances from the hovered row and Enter activates
/// it. Stationary hover, disabled rows, and rows under
/// a scroll-arrow strip / edge suppression never take
/// the selection.
fn menu_hover_takeover(
    pointer_moved: bool,
    hovered: bool,
    enabled: bool,
    under_scroll_arrow: bool,
    highlight_suppressed: bool,
) -> bool {
    pointer_moved && hovered && enabled && !under_scroll_arrow && !highlight_suppressed
}

/// Whether the pointer left the window since last
/// frame, from the same track `menu_pointer_moved`
/// maintains (call that first in the frame). Leaving
/// is a move onto no row at all (R24 candidate A).
fn menu_pointer_left(ctx: &Context) -> bool {
    let frame = ctx.cumulative_frame_nr();
    matches!(
        ctx.data(|d| {
            d.get_temp::<(u64, Option<Pos2>, Option<Pos2>)>(
                Id::new("openmd-menu-pointer-track"),
            )
        }),
        Some((set_frame, Some(_), None)) if set_frame == frame
    )
}

/// Selection-clear decision (R24 candidates A/B): a
/// pointer move onto no enabled row of this menu
/// level — outside the panel, onto a separator or a
/// disabled row, or out of the window — clears the
/// single selection, keyboard-made or hover-made
/// alike, so Enter is a no-op and the next Down
/// starts again from the first row, as in Typora.
/// Moving into an open submenu popup keeps it: the
/// selection lives on the parent row or inside the
/// popup while the pointer travels there. A
/// stationary pointer never clears, so keyboard
/// navigation under a resting pointer is untouched.
fn menu_selection_clear(
    pointer_moved_or_left: bool,
    over_enabled_row: bool,
    over_submenu_popup: bool,
) -> bool {
    pointer_moved_or_left && !over_enabled_row && !over_submenu_popup
}

/// Wheel-then-away band retention decision (dyn14-b,
/// R25 A sweep): a wheel step that slid the selected
/// row out from under the resting pointer arms
/// retention; the pointer then leaving the panel
/// viewport directly (no intervening move onto a row
/// or separator inside the panel) retains the blue
/// band visually, as Typora does. Moving inside the
/// panel first is the ordinary hover path and clears
/// (R25 A/B), so it never activates retention.
fn menu_wheel_retain_highlight(
    armed: bool,
    pointer_inside_viewport: bool,
) -> bool {
    armed && !pointer_inside_viewport
}

/// Register one row / separator rect for this frame,
/// remembering the clip it was drawn under and where
/// it sat last frame (see `MenuRowReg::clip` /
/// `prev_rect`).
fn register_menu_row(
    ui: &Ui,
    resp: &Response,
    rect: egui::Rect,
    enabled: bool,
    submenu: bool,
) {
    let frame = ui.ctx().cumulative_frame_nr();
    let ancestors = submenu_ancestors(ui.ctx());
    let parent = ui.id();
    let clip = ui.clip_rect();
    let margin_top = ui.style().spacing.menu_margin.top as f32;
    let margin_bottom = ui.style().spacing.menu_margin.bottom as f32;
    ui.ctx().data_mut(|d| {
        let rows =
            d.get_temp_mut_or_insert_with(menu_rows_id(), Vec::<MenuRowReg>::new);
        let prev_rect = rows
            .iter()
            .find(|reg| reg.id == resp.id && reg.frame + 1 >= frame)
            .map(|reg| reg.rect);
        rows.retain(|reg| reg.frame + 1 >= frame && reg.id != resp.id);
        rows.push(MenuRowReg {
            id: resp.id,
            parent,
            ancestors,
            enabled,
            submenu,
            rect,
            clip,
            prev_rect,
            frame,
            margin_top,
            margin_bottom,
        });
    });
}

/// Is the pointer over an enabled row of this menu
/// level, as the rows stand *this* frame? The
/// registry mixes this frame's rows (drawn so far)
/// with last frame's (not yet redrawn), and two
/// corrections keep that mix honest (dyn13 review
/// P2 A1):
///
/// - Clip: a folded Paragraph row's rect extends past
///   the panel below (or above, scrolled up), so a
///   pointer that moved out of the panel in the menu
///   column still landed inside a clipped row's rect
///   and the selection — blue band and live Enter —
///   survived outside the panel. Only the part of a
///   row inside its clip is on screen.
/// - Stale rects: a wheel / edge scroll in the same
///   frame as the pointer move leaves the not-yet-
///   redrawn rows a scroll step (32px) from where
///   they now stand, so a pointer that landed on a
///   separator band still matched the row that used
///   to cover it, and a stationary pointer never
///   re-ran the clear. Those rects are shifted by
///   the movement a redrawn row of the level reports
///   (`prev_rect` → `rect`); the anchor row — the
///   focused row asking — is redrawn already, so its
///   own shift and clip are this frame's. The clip
///   itself is not shifted: the viewport stays put
///   while the content scrolls under it, and the
///   anchor's clip is the level's current one either
///   way.
fn menu_over_enabled_row(
    rows: &[MenuRowReg],
    parent: Id,
    frame: u64,
    pos: Pos2,
    anchor: Id,
    exclude: Option<Id>,
) -> bool {
    let anchor_reg = rows
        .iter()
        .find(|reg| reg.id == anchor && reg.frame == frame);
    let shift = anchor_reg
        .and_then(|reg| reg.prev_rect.map(|prev| reg.rect.min - prev.min))
        .or_else(|| {
            rows.iter()
                .filter(|reg| reg.parent == parent && reg.frame == frame)
                .find_map(|reg| {
                    reg.prev_rect.map(|prev| reg.rect.min - prev.min)
                })
        })
        .unwrap_or(egui::Vec2::ZERO);
    rows.iter().any(|reg| {
        if reg.parent != parent
            || !reg.enabled
            || reg.frame + 1 < frame
            || Some(reg.id) == exclude
        {
            return false;
        }
        let rect = if reg.frame < frame {
            reg.rect.translate(shift)
        } else {
            reg.rect
        };
        let clip = anchor_reg.map_or(reg.clip, |anchor| anchor.clip);
        rect.intersect(clip).contains(pos)
    })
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
    // Top-level menus and their submenus take the fixed
    // per-menu content width (R12 D-138, `menu_row_width`);
    // the context-menu flavour and third-level submenus
    // size to content (R5 D-27), with `min_w` as floor.
    let w = if st.ctx || st.adaptive {
        menu_width(ui, key, min_w, needed)
    } else {
        menu_row_width(key)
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
    // R19 D-215: a scroll-arrow strip overlaid on the
    // Paragraph panel (published last frame by
    // `paragraph_menu_body`) owns the pointer there —
    // the row peeking out under it must not highlight or
    // take the click meant for the arrow. Keyboard
    // activation (FAKE_PRIMARY_CLICKED, added below) is
    // unaffected.
    let (under_scroll_arrow, under_highlight_suppress, pointer_in_arrow_zone) = {
        let frame = ui.ctx().cumulative_frame_nr();
        let arrows = ui.ctx().data(|d| {
            d.get_temp::<(
                Vec<egui::Rect>,
                u64,
                Vec<egui::Rect>,
                Vec<egui::Rect>,
            )>(Id::new("openmd-menu-scroll-arrows"))
        });
        match arrows {
            Some((rects, set_frame, swallow, highlight_only))
                if frame.saturating_sub(set_frame) <= 1 =>
            {
                let pos = ui.ctx().input(|i| i.pointer.hover_pos());
                let under = pos.is_some_and(|pos| {
                    rect.contains(pos)
                        && (rects.iter().any(|r| r.contains(pos))
                            // A click that scrolled the arrow
                            // away swallows further clicks at
                            // the same spot until the pointer
                            // leaves the strip (dyn8 review
                            // P2-3), so a repeat click cannot
                            // land on the row the scroll just
                            // revealed (YAML); deliberately
                            // re-aiming at the row re-arms it.
                            || swallow.iter().any(|r| r.contains(pos)))
                });
                // R21 D-215: after an edge hover-scroll
                // the row that slid under the resting
                // pointer shows no highlight in Typora
                // until the pointer moves; the click
                // still belongs to the row.
                let suppress = pos.is_some_and(|pos| {
                    rect.contains(pos)
                        && highlight_only.iter().any(|r| r.contains(pos))
                });
                // Pointer anywhere in an arrow /
                // suppression zone: hover there takes
                // no selection (R23 D-222), so the
                // keyboard highlight must not blink
                // off for the move frame either.
                let in_zone = pos.is_some_and(|pos| {
                    rects.iter().any(|r| r.contains(pos))
                        || swallow.iter().any(|r| r.contains(pos))
                        || highlight_only.iter().any(|r| r.contains(pos))
                });
                (under, suppress, in_zone)
            }
            _ => (false, false, false),
        }
    };
    // R21 D-215: keyboard focus on a row tucked
    // under the bottom arrow strip (脚注) shows no
    // blue fill in Typora, though hover does and
    // Enter still activates. `paragraph_menu_body`
    // publishes where that strip starts. The first
    // row is NOT suppressed: with the panel clamped
    // to the window top, Down1 highlights 一级标题
    // at 4-35 in Typora (R22 D-220; the R21-era
    // suppression left the selection invisible).
    let focus_highlight_suppressed = {
        let frame = ui.ctx().cumulative_frame_nr();
        let published = ui.ctx().data(|d| {
            d.get_temp::<(Option<f32>, u64)>(
                Id::new("openmd-paragraph-focus-suppress"),
            )
        });
        match published {
            Some((bottom_top, set_frame))
                if frame.saturating_sub(set_frame) <= 1 =>
            {
                bottom_top.is_some_and(|top| rect.top() >= top)
            }
            _ => false,
        }
    };
    if under_scroll_arrow {
        if resp.clicked() {
            // The click belongs to the arrow strip (or
            // its swallow rect), not the row: egui's
            // CloseOnClick would still close the menu,
            // so ask for the same next-frame reopen the
            // arrow click itself requests.
            let frame = ui.ctx().cumulative_frame_nr();
            ui.ctx().data_mut(|d| {
                d.insert_temp(Id::new("openmd-paragraph-menu-reopen"), frame)
            });
            ui.ctx().request_repaint();
        }
        resp.flags.remove(egui::response::Flags::CLICKED);
    }
    // Register for keyboard navigation (F-40): parent menu
    // id + ancestor submenu rows identify this menu level.
    register_menu_row(ui, &resp, rect, r.enabled, r.submenu);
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
    // Single selection state (R23 D-222): a pointer
    // move onto this row takes the keyboard selection
    // over — Down then advances from the hovered row
    // and Enter activates it, as in Typora. Before
    // this, Down1 + hover 三级标题 painted two blue
    // rows and Down+Enter landed on 二级标题 where
    // Typora lands on 四级标题.
    let pointer_moved = menu_pointer_moved(ui.ctx());
    if menu_hover_takeover(
        pointer_moved,
        resp.hovered(),
        r.enabled,
        under_scroll_arrow,
        under_highlight_suppress,
    ) && !resp.has_focus()
    {
        resp.request_focus();
        ui.ctx().request_repaint();
    }
    // Selection clear (R24 candidates A/B): the
    // focused row surrenders the selection when the
    // pointer moves off every enabled row of this
    // level — out of the panel or onto a separator —
    // instead of keeping the blue band (and a live
    // Enter) wherever the pointer went, as Typora
    // clears it. The row registry (this frame's rows
    // so far plus last frame's, clip- and
    // scroll-corrected in `menu_over_enabled_row`)
    // says where the enabled rows are; an open
    // submenu popup is exempt so travelling into it
    // keeps the parent selection. Runs before the
    // keyboard handler and the paint below, so the
    // band is gone the same frame and a same-frame
    // Enter cannot fire.
    if resp.has_focus() && (pointer_moved || menu_pointer_left(ui.ctx())) {
        let frame = ui.ctx().cumulative_frame_nr();
        let parent = ui.id();
        let pos = ui.ctx().input(|i| i.pointer.hover_pos());
        let over_enabled_row = pos.is_some_and(|pos| {
            let rows = ui
                .ctx()
                .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                .unwrap_or_default();
            menu_over_enabled_row(&rows, parent, frame, pos, resp.id, None)
        });
        // Only this row's own submenu popup (or a
        // descendant's) is exempt: a separator inside
        // the popup this row itself lives in is a
        // non-row area like any other (candidate B
        // one level down).
        let over_submenu_popup = pos.is_some_and(|pos| {
            ui.ctx()
                .data(|d| {
                    d.get_temp::<Vec<SubmenuPopupReg>>(submenu_popups_id())
                })
                .unwrap_or_default()
                .iter()
                .any(|reg| {
                    reg.frame + 1 >= frame
                        && reg.rect.contains(pos)
                        && (reg.owner == resp.id
                            || reg.ancestors.contains(&resp.id))
                })
        });
        if menu_selection_clear(true, over_enabled_row, over_submenu_popup) {
            resp.surrender_focus();
            ui.ctx().request_repaint();
        }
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
    // Menu opened from the keyboard (Alt+mnemonic /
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
    // Single selection paint (R23 D-222): hover paints
    // only while no menu row holds the keyboard
    // selection elsewhere — after Down advances past
    // the row the stationary pointer rests on, that
    // row must not stay blue beside the keyboard row.
    // Symmetrically, on the frame the pointer moves
    // onto a sibling row, the previously focused row
    // (drawn before the sibling takes the selection
    // over) does not paint, so no frame shows two
    // blue rows. The submenu parent's open highlight
    // is separate, as in Typora.
    let (menu_focus_elsewhere, pointer_over_sibling) = {
        let frame = ui.ctx().cumulative_frame_nr();
        let focused = ui.ctx().memory(|m| m.focused());
        let pos = ui.ctx().input(|i| i.pointer.hover_pos());
        let parent = ui.id();
        let rows = ui
            .ctx()
            .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
            .unwrap_or_default();
        let focus_elsewhere = focused.is_some_and(|f| {
            f != resp.id
                && rows.iter().any(|reg| {
                    reg.id == f && reg.enabled && reg.frame + 1 >= frame
                })
        });
        // Same clip/scroll-corrected hit test as the
        // selection clear above, so the band never
        // blinks off for a clipped or stale sibling
        // rect while the selection itself stays.
        let over_sibling = resp.has_focus()
            && pointer_moved
            && !pointer_in_arrow_zone
            && pos.is_some_and(|pos| {
                !rect.contains(pos)
                    && menu_over_enabled_row(
                        &rows,
                        parent,
                        frame,
                        pos,
                        resp.id,
                        Some(resp.id),
                    )
            });
        (focus_elsewhere, over_sibling)
    };
    // dyn14-b: wheel-then-away retained band (visual
    // only; focus already surrendered). A live focus
    // elsewhere owns the single band, so retention
    // never paints a second blue row.
    let wheel_retained = {
        let frame = ui.ctx().cumulative_frame_nr();
        matches!(
            ui.ctx().data(|d| {
                d.get_temp::<(Option<Id>, u64)>(
                    Id::new("openmd-paragraph-wheel-retained"),
                )
            }),
            Some((Some(id), set_frame))
                if id == resp.id
                    && frame.saturating_sub(set_frame) <= 1
        )
    };
    let highlighted = r.enabled
        && ((resp.hovered()
            && !under_scroll_arrow
            && !under_highlight_suppress
            && !menu_focus_elsewhere)
            || (resp.has_focus()
                && !focus_highlight_suppressed
                && !pointer_over_sibling)
            || (wheel_retained
                && !menu_focus_elsewhere
                && !focus_highlight_suppressed)
            || submenu_open);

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
        // ~22px from the popup edge in gutter menus (label pad
        // 49), ~6px in no-gutter menus (context, third-level),
        // ~12px wide.
        let x = rect.left() + (st.label_pad - 27.0).max(6.0);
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

/// Register a non-row menu rect (separator, context icon
/// button) in the row registry so press-to-close
/// (D-179) treats presses on it as inside the menu.
/// `enabled: false` keeps keyboard navigation off it.
fn register_menu_rect(ui: &Ui, resp: &Response, rect: egui::Rect) {
    register_menu_row(ui, resp, rect, false, false);
}

/// Hairline group separator. Typora's top-level menus use a 17px
/// band with a full-width #e6e6e6 line; the context menu's band is
/// tighter (9px) with a paler line.
pub(crate) fn sep(ui: &mut Ui, st: &MenuStyle, key: &str, min_w: f32) {
    sep_h(ui, st, key, min_w, if st.ctx { 9.0 } else { 17.0 })
}

/// [`sep`] with an explicit band height (the selection
/// menu's search-row separator band is 15px, R18
/// D-141/D-189).
pub(crate) fn sep_h(ui: &mut Ui, st: &MenuStyle, key: &str, min_w: f32, h: f32) {
    let w = if st.ctx || st.adaptive {
        menu_width(ui, key, min_w, 0.0)
    } else {
        menu_row_width(key)
    };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), Sense::hover());
    register_menu_rect(ui, &resp, rect);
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
        // intent pause start, hover-since for the flyout
        // delay)
        let (
            prev_frame,
            mut open,
            mut deadline,
            mut popup_rect,
            stored_h,
            mut apex,
            prev_pointer,
            mut pause_start,
            mut hover_since,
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
                    f64,
                )>(state_id)
            })
            .unwrap_or((0, false, 0.0, None, 0.0, None, None, 0.0, -1.0));
        if frame.saturating_sub(prev_frame) > 1 {
            // Parent menu was closed: forget open state.
            open = false;
            popup_rect = None;
            apex = None;
            deadline = 0.0;
            pause_start = 0.0;
            hover_since = -1.0;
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
        // Leaving the row/popup/descendant for a sibling
        // starts the close clock now (D-175, above). The
        // safe-triangle pause logic below may still extend
        // the deadline for diagonal travel (F-40).
        let prev_inside = prev_pointer.is_some_and(|pos| {
            resp.rect.contains(pos)
                || popup_rect.is_some_and(|rect| rect.contains(pos))
                || ctx
                    .data(|d| d.get_temp::<Vec<SubmenuPopupReg>>(submenu_popups_id()))
                    .unwrap_or_default()
                    .iter()
                    .any(|reg| {
                        reg.frame + 1 >= frame
                            && reg.ancestors.contains(&resp.id)
                            && reg.rect.contains(pos)
                    })
        });
        if open && prev_inside && !in_row && !in_popup && !in_descendant {
            deadline = now + SUBMENU_CLOSE_DELAY;
            pause_start = 0.0;
        }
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
        // Active keyboard navigation inside the submenu
        // renews the close deadline, so a pointer parked
        // on a plain sibling row cannot cut it short; once
        // the keys stop, the settled pointer closes the
        // submenu after the usual delay instead of focus
        // holding it open indefinitely.
        if open
            && focused_inside
            && ctx.input(|i| {
                [
                    egui::Key::ArrowDown,
                    egui::Key::ArrowUp,
                    egui::Key::ArrowLeft,
                    egui::Key::ArrowRight,
                    egui::Key::Home,
                    egui::Key::End,
                ]
                .iter()
                .any(|k| i.key_pressed(*k))
            })
        {
            deadline = deadline.max(now + SUBMENU_CLOSE_DELAY);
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
        // Flyout delay (R12 D-140): a closed submenu opens
        // only after the pointer has dwelt on its row for
        // SUBMENU_OPEN_DELAY; click / Right open at once.
        // Moving within the row does not restart the dwell.
        let instant_open = resp.clicked() || right_pressed;
        // Context panel opened under a stationary pointer
        // (clamped image menu, D-210): no dwell until the
        // pointer actually moves, like Typora.
        let dwell_suppressed = st.ctx && ctx_hover_suppressed(&ctx, pointer);
        // The dwell starts on a pointer *move* onto the
        // row (R24 candidate D): content sliding under
        // a stationary pointer — a wheel step bringing
        // the next submenu row under it — is no
        // mouseover in Typora, so no flyout (and no
        // second blue row) until the pointer moves.
        // Moving within the row does not restart it.
        if in_row && !open && !instant_open && !dwell_suppressed {
            if hover_since < 0.0 && menu_pointer_moved(&ctx) {
                hover_since = now;
            }
        } else if !in_row || dwell_suppressed {
            hover_since = -1.0;
        }
        let dwell_ready = hover_since >= 0.0 && now - hover_since >= SUBMENU_OPEN_DELAY;
        // Wake at the dwell deadline — but not while the
        // dwell is suppressed: hover_since is the -1
        // sentinel then, and the deadline arithmetic
        // collapsed to request_repaint_after(0) every
        // frame, a busy loop for as long as the clamped
        // panel sat under the stationary pointer.
        if in_row
            && !open
            && !instant_open
            && !dwell_suppressed
            && hover_since >= 0.0
            && !gated_by_sibling
        {
            // Periodic short wakes, not one long timer
            // (see SUBMENU_DWELL_WAKE_INTERVAL). Marking
            // the dwell as animating also drops
            // tessellation feathering for the dwell and
            // flyout frames, so the frame that first
            // paints the popup is not the most expensive
            // one on software GL; the settle frame after
            // it restores AA.
            crate::app::mark_animating(&ctx);
            if !dwell_ready {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(
                    submenu_dwell_wake(SUBMENU_OPEN_DELAY - (now - hover_since)),
                ));
            }
        }
        let was_open = open;
        open = enabled
            && submenu_decision(
                open || instant_open,
                (in_row && !gated_by_sibling && (open || dwell_ready)) || instant_open,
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
        if was_open && !open && focused_inside && (sibling_took_over || in_parent_menu) {
            // Pointer settled on a sibling row (submenu or
            // plain) and this keyboard-opened popup closed
            // for it: clear the focus stranded inside the
            // vanished popup, or typing / Preview Enter
            // stay trapped (R6).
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
            let cfg = submenu_popup_config(*st);
            let mut child_ancestors = ancestors.clone();
            child_ancestors.push(resp.id);
            // Instant appearance (R12 D-140): no Area fade,
            // even when the parent menu is not the menu bar.
            let inner = with_instant_menus(&ctx, || {
                egui::Popup::from_response(&resp)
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
                })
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
                (
                    frame,
                    open,
                    deadline,
                    popup_rect,
                    height,
                    apex,
                    pointer,
                    pause_start,
                    hover_since,
                ),
            );
            // Only a truly open popup paints the parent
            // row (R24 candidate D): `open || in_row`
            // painted a submenu row the wheel had slid
            // under the stationary pointer beside the
            // keyboard-selected row — a double-height
            // blue band where Typora keeps one row.
            // Hover/focus paint covers the row itself.
            d.insert_temp(resp.id.with("submenu-open"), open);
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
        // See the non-Windows path: only a truly open
        // popup paints the parent (R24 candidate D).
        d.insert_temp(resp.id.with("submenu-open"), open);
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

/// Style applied inside top-level menu popups.
fn popup_config(st: MenuStyle) -> MenuConfig {
    // Rows run edge to edge (full-bleed hover); a 4px
    // breathing strip above the first row (R14 D-191:
    // Typora's first-row highlight sits at y32-63 under
    // the 28px bar, ours was y30-61, and File/Edit/Help
    // panels measured 2px short) and 2px below the last.
    popup_config_margins(st, 4, 2)
}

/// Submenu popups sit with their top 2px above the parent
/// row; a 2px top margin aligns the first child row with
/// the parent row (the top-level 4px margin pushed it
/// 2px low and made every submenu 2px taller).
fn submenu_popup_config(st: MenuStyle) -> MenuConfig {
    popup_config_margins(st, 2, 2)
}

fn popup_config_margins(st: MenuStyle, top: i8, bottom: i8) -> MenuConfig {
    MenuConfig::new().style(move |style: &mut egui::Style| {
        // No hover/opacity transitions inside menus (R12
        // D-137); the Area fade itself is handled by
        // `with_instant_menus` at the popup call sites.
        style.animation_time = 0.0;
        style.spacing.item_spacing = egui::vec2(0.0, 0.0);
        style.spacing.menu_margin = egui::Margin {
            left: 0,
            right: 0,
            top,
            bottom,
        };
        style.visuals.menu_corner_radius = egui::CornerRadius::ZERO;
        style.visuals.window_fill = st.bg;
        if st.dark {
            // Dark menus sit on a same-coloured document:
            // keep a border + soft shadow so the panel edge
            // stays readable (R13 D-156).
            style.visuals.window_stroke = Stroke::new(1.0_f32, st.border);
            style.visuals.popup_shadow = egui::Shadow {
                offset: [0, 4],
                blur: 14,
                spread: 0,
                color: Color32::from_black_alpha(90),
            };
        } else {
            // Typora's light menus are square, borderless
            // and shadowless — the left edge over a white
            // document measures a flat 255, where our old
            // shadow band graded down to 235 (R13 D-156).
            style.visuals.window_stroke = Stroke::NONE;
            style.visuals.popup_shadow = egui::Shadow::NONE;
        }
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

/// Paragraph panel x-offset from its label. The 39px
/// shift is the zh label pitch (39px-wide buttons, panel
/// at x117, R14 D-138/D-188); a wider label (English
/// "Paragraph") aligns the panel with the label like
/// every other menu, and a narrow window clamps the
/// shift so the 284px panel stays on screen.
fn paragraph_menu_dx(button: egui::Rect, screen: egui::Rect) -> f32 {
    if button.width() > 40.0 {
        return 0.0;
    }
    let panel_w = menu_row_width("paragraph");
    39.0_f32.min((screen.right() - panel_w - button.left()).max(0.0))
}

pub fn show_menu_bar(app: &mut OpenMdApp, ctx: &Context, ui: &mut Ui) {
    // Fallback refocus before any menu row draws, so
    // the spatial-navigation override never paints
    // (see `menu_keyboard_fallback`).
    apply_menu_refocus(ctx);
    // R19 D-215: keep the caret snapshot fresh while no
    // top-level menu is open (opening one commits the
    // editor and clears the live caret; Footnote insert
    // reads the snapshot).
    if !app
        .menu_button_ids
        .iter()
        .any(|id| egui::Popup::is_id_open(ctx, id.with("popup")))
    {
        app.snapshot_menu_caret();
    }
    let st = style_of(app);
    // Context menus are plain egui popups, not MenuConfig popups, so
    // their frame comes from the global style. Pin it to the same
    // metrics (edge-to-edge rows, 6px radius, soft shadow) here,
    // before the central panel draws any context menu this frame.
    ctx.style_mut(|style| {
        // Context panels: 4px above/below the rows (R14
        // D-141/D-189: blank panel 226x190, selection panel
        // 226x233 with the search row; 2px margins left
        // both ~4px short). Top-level menus override this
        // in `popup_config` (4 top / 2 bottom).
        style.spacing.menu_margin = egui::Margin {
            left: 0,
            right: 0,
            top: 4,
            bottom: 4,
        };
        style.visuals.menu_corner_radius = egui::CornerRadius::same(6);
        // Context menus / tooltips / popovers keep only
        // Typora's faint HTML shadow (R13 D-141/D-156/
        // D-187): its context panel edge grades 248 at the
        // border and ~233 under the bottom edge, where the
        // old alpha-44 shadow graded to 235 at the side and
        // 222 below, inflating every diff bbox by ~8px and
        // pressing a visible band over the status bar under
        // tooltips. Dark themes keep the stronger shadow
        // for layer separation.
        style.visuals.popup_shadow = if app.theme.dark {
            egui::Shadow {
                offset: [0, 4],
                blur: 14,
                spread: 0,
                color: Color32::from_black_alpha(90),
            }
        } else {
            // R15 D-141: the blank panel itself matches
            // Typora (190px) but the shadow tail inflated
            // the diff bbox to 193 vs 190 — tighten it.
            egui::Shadow {
                offset: [0, 2],
                blur: 8,
                spread: 0,
                color: Color32::from_black_alpha(18),
            }
        };
    });
    // Press-to-open + hover-switch, decided before the bar
    // draws so the popup appears in the same frame (R12
    // D-139/D-153): Typora expands on mouse-down (holding
    // the button keeps the menu up) and switches instantly
    // on hover; egui's MenuButton only toggles on release,
    // so a 600ms hold used to open nothing. Last frame's
    // button rects/ids locate the press. The release that
    // follows would toggle the popup back inside
    // MenuButton, so on release over the same button we
    // pre-flip the state and let that toggle restore the
    // press-chosen state; the macro below re-enforces it
    // if no click registered (dragged off and back, or
    // press+release in one frame).
    let bar_rects_id = Id::new("openmd-menu-bar-rects");
    let press_id = Id::new("openmd-menu-press");
    if !app.confirm_modal_open() && app.pending_load.is_none() {
        let rects: Vec<egui::Rect> = ctx
            .data(|d| d.get_temp::<Vec<egui::Rect>>(bar_rects_id))
            .unwrap_or_default();
        let (pressed, released, pos) = ctx.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_released(),
                i.pointer.interact_pos(),
            )
        });
        // R21 D-215: the Paragraph panel, clamped to
        // the window top when it overflows, covers the
        // Format/View/Themes/Help titles; a press or
        // hover there belongs to the panel's first
        // row (一级标题), not to the title under it.
        let para_panel_covers = app
            .menu_button_ids
            .get(2)
            .is_some_and(|id| egui::Popup::is_id_open(ctx, id.with("popup")))
            && pos.is_some_and(|p| {
                paragraph_panel_rect(ctx).is_some_and(|r| r.contains(p))
            });
        let over = if para_panel_covers {
            None
        } else {
            pos.and_then(|p| rects.iter().position(|r| r.contains(p)))
        };
        if pressed {
            if let Some(idx) = over {
                if app.menu_button_ids.get(idx).is_some() {
                    let was_open = egui::Popup::is_id_open(
                        ctx,
                        app.menu_button_ids[idx].with("popup"),
                    );
                    if was_open {
                        egui::Popup::close_id(
                            ctx,
                            app.menu_button_ids[idx].with("popup"),
                        );
                    } else {
                        open_top_menu(app, ctx, idx);
                    }
                    ctx.data_mut(|d| {
                        d.insert_temp(press_id, (idx, !was_open));
                    });
                    ctx.request_repaint();
                }
            } else if let Some(pos) = pos {
                // A press outside the titles supersedes any
                // recorded title press, so its release cannot
                // enforce a stale desired state (R21).
                ctx.data_mut(|d| d.remove::<(usize, bool)>(press_id));
                // Press-to-close (R13 D-153/D-179): Typora
                // dismisses an open menu on mouse-down
                // outside it (31-61ms); egui's popup close
                // waits for the release click, which under
                // load measured 224-291ms. Close on the
                // press frame instead, unless the press
                // lands inside a menu row / submenu popup
                // (registered last frame; separators and
                // context icon buttons register too, so
                // pressing them does not dismiss first).
                // Only top-level and context menus take this
                // path — other popups (settings combos)
                // keep egui's release semantics.
                let frame = ctx.cumulative_frame_nr();
                let top_open = app.menu_button_ids.iter().any(|id| {
                    egui::Popup::is_id_open(ctx, id.with("popup"))
                });
                let ctx_open = ctx
                    .data(|d| {
                        d.get_temp::<u64>(Id::new("openmd-ctx-menu-open-frame"))
                    })
                    .is_some_and(|f| frame.saturating_sub(f) <= 1);
                if (top_open || ctx_open) && !press_inside_menu(ctx, pos) {
                    // Close exactly the top-level menus and
                    // the known context popups: `close_all`
                    // also killed unrelated egui popups.
                    // The press is recorded as swallowed so
                    // it cannot fall through to the document
                    // or the chrome under it (see
                    // `MenuPressSwallow`).
                    for id in &app.menu_button_ids {
                        egui::Popup::close_id(ctx, id.with("popup"));
                    }
                    for id in known_ctx_popup_ids(ctx) {
                        egui::Popup::close_id(ctx, id);
                    }
                    begin_menu_press_swallow(ctx);
                }
            }
        } else if released {
            let press = ctx.data(|d| d.get_temp::<(usize, bool)>(press_id));
            if let (Some((idx, _desired)), Some(over_idx)) = (press, over) {
                if idx == over_idx {
                    if let Some(id) = app.menu_button_ids.get(idx) {
                        let popup = id.with("popup");
                        if egui::Popup::is_id_open(ctx, popup) {
                            egui::Popup::close_id(ctx, popup);
                        } else {
                            egui::Popup::open_id(ctx, popup);
                        }
                    }
                }
            }
        } else if let Some(idx) = over {
            // Hover-switch before drawing: same-frame switch
            // instead of one frame of the old menu.
            let open_idx = app
                .menu_button_ids
                .iter()
                .position(|id| egui::Popup::is_id_open(ctx, id.with("popup")));
            if open_idx.is_some() && open_idx != Some(idx) {
                open_top_menu(app, ctx, idx);
            }
        }
    }
    // R19 D-215: an arrow-strip click in the Paragraph
    // menu pages its scroll area, but egui's CloseOnClick
    // menu behaviour closes the popup on that click;
    // reopen it this frame (the close landed after last
    // frame's paint, so no flicker).
    {
        let frame = ctx.cumulative_frame_nr();
        let reopen = ctx.data(|d| {
            d.get_temp::<u64>(Id::new("openmd-paragraph-menu-reopen"))
        });
        if reopen.is_some_and(|set_frame| frame == set_frame + 1) {
            ctx.data_mut(|d| {
                d.remove::<u64>(Id::new("openmd-paragraph-menu-reopen"))
            });
            if app.menu_button_ids.len() > 2 {
                open_top_menu(app, ctx, 2);
            }
        }
    }
    // Open index before the ids are rebuilt below (the
    // highlight fade further down needs it).
    let bar_open_idx = app
        .menu_button_ids
        .iter()
        .position(|id| egui::Popup::is_id_open(ctx, id.with("popup")));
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
    // Typora's bar: 28px tall, items padded 7px with no gap,
    // square grey (#d7d7d6 on light themes) fill only for
    // the open item — hovering a closed menu changes
    // nothing (R12 D-152).
    let bar_open_full = if app.theme.dark {
        crate::theme::blend(st.panel_alt, st.text, 0.16)
    } else {
        Color32::from_rgb(0xd7, 0xd7, 0xd6)
    };
    // The open item's highlight fades in over ~150ms in
    // Typora (R13 D-137 residual: r98-first 140-160ms);
    // the popup itself is instant. Track when the open
    // index last changed and blend the bar fill towards
    // the open fill. Switching menus restarts the fade on
    // the new item.
    let bar_open = {
        let open_idx = bar_open_idx;
        let now = ctx.input(|i| i.time);
        let fade_id = Id::new("openmd-menu-bar-highlight-fade");
        let (prev_idx, since) = ctx
            .data(|d| d.get_temp::<(Option<usize>, f64)>(fade_id))
            .unwrap_or((None, now));
        let since = if prev_idx != open_idx { now } else { since };
        ctx.data_mut(|d| d.insert_temp(fade_id, (open_idx, since)));
        let t = ((now - since) / 0.15).clamp(0.0, 1.0) as f32;
        if open_idx.is_some() && t < 1.0 {
            ctx.request_repaint();
        }
        let base = menu_bar_fill(&app.theme);
        // Smoothstep, like a CSS ease transition.
        crate::theme::blend(base, bar_open_full, t * t * (3.0 - 2.0 * t))
    };
    let mut bar_rects: Vec<egui::Rect> = Vec::new();
    // Paint the open item's highlight behind the buttons
    // (egui's `widgets.open` visuals are never selected by
    // `Widgets::style`, so the style-only fill never
    // showed — Typora fills the whole button #d7d7d6).
    // Last frame's button rects are exact; the colour is
    // the animated fade computed above.
    if let Some(idx) = bar_open_idx {
        let rects: Vec<egui::Rect> = ctx
            .data(|d| d.get_temp::<Vec<egui::Rect>>(bar_rects_id))
            .unwrap_or_default();
        if let Some(rect) = rects.get(idx) {
            ui.painter().rect_filled(*rect, 0.0, bar_open);
        }
    }
    // Instant menus (R12 D-137): no Area fade for the
    // popups/submenus drawn inside the bar.
    with_instant_menus(ctx, || {
    egui::MenuBar::new()
        .config(popup_config(st))
        .style(move |style: &mut egui::Style| {
            // Label pitch 39px (D-12/R13 D-138): each
            // button is at least 39px wide (see the macro)
            // with no gap, so menu panels land on Typora's
            // x = 0/39/78/117/156/195/234. The old
            // text+12px widths with 1px spacing drifted +1
            // by the Format button (39px wide) and stayed
            // +1 through Help.
            style.spacing.button_padding = egui::vec2(6.0, 4.0);
            style.spacing.item_spacing.x = 0.0;
            // 28px bar (R12 D-138): the popup top then sits
            // flush under the bar at y=28, as in Typora,
            // instead of 6px below it.
            style.spacing.interact_size.y = 28.0;
            let v = &mut style.visuals.widgets;
            v.inactive.weak_bg_fill = Color32::TRANSPARENT;
            v.inactive.bg_stroke = Stroke::NONE;
            v.inactive.fg_stroke.color = st.text;
            v.hovered.weak_bg_fill = Color32::TRANSPARENT;
            v.hovered.bg_stroke = Stroke::NONE;
            v.hovered.fg_stroke.color = st.text;
            v.open.weak_bg_fill = bar_open;
            v.open.bg_stroke = Stroke::NONE;
            v.open.fg_stroke.color = st.text;
            v.active.weak_bg_fill = bar_open;
            v.active.bg_stroke = Stroke::NONE;
            v.active.fg_stroke.color = st.text;
        })
        .ui(ui, |ui| {
            // Each top-level button is a plain egui Button (so the
            // open/hover state comes from the bar style above) with
            // menu-sized text; the popup rows are `row`s.
            // `$dx` shifts the popup right of its label
            // (a fn of button rect + screen, evaluated after
            // layout): Typora's Paragraph panel sits one
            // zh label pitch (39px) right of the
            // Paragraph label, width 284 (R14 D-138/D-188);
            // every other panel aligns with its label.
            // MenuButton cannot offset its popup, so the
            // button + `Popup::menu` pair it wraps is spelled
            // out here with the anchor translated by `$dx`.
            // `$dy` / `$bottom`: per-menu panel geometry
            // residuals (R15 D-138/D-188/D-191) — Typora's
            // Paragraph panel sits 4px lower than the other
            // six when it fits below the bar (first-row
            // highlight y36-67 vs y32-63) and clamps to
            // the window top when it overflows (R21
            // D-215, `paragraph_menu_dy`), and
            // the File/Help/Themes panels end 2px lower than
            // the shared 4/2 margins put them (dyn5 D-191:
            // Themes panel measured over a solid-colour
            // document is 168px, bottom y195, like File/Help's
            // 4px bottom margin; the old 6px margin made it
            // 170px, and the R16 diff-bbox bottom of 191 was
            // the last row's ink over a white document, not
            // the panel edge).
            // `$force_below`: Paragraph only (R19 D-215) —
            // its panel now reaches the window bottom, and
            // egui's fit check intermittently flipped it
            // to the anchor's right side instead of
            // cropping below the bar like Typora.
            macro_rules! top {
                ($label:expr, $dx:expr, $dy:expr, $bottom:expr, $force_below:expr, $body:expr) => {{
                    let idx = app.menu_button_ids.len();
                    let resp = egui::Widget::ui(
                        egui::Button::new(egui::RichText::new($label).size(13.0))
                            .corner_radius(0.0)
                            .min_size(egui::vec2(39.0, 28.0)),
                        ui,
                    );
                    let dx = ($dx)(resp.rect, ui.ctx().screen_rect());
                    let dy = ($dy)(resp.rect, ui.ctx());
                    let cfg = popup_config_margins(st, 4, $bottom);
                    let popup = egui::Popup::menu(&resp)
                        .anchor(resp.rect.translate(egui::vec2(dx, dy)));
                    let popup = if $force_below {
                        popup.align_alternatives(&[])
                    } else {
                        popup
                    };
                    let inner = popup
                        .close_behavior(cfg.close_behavior)
                        .style(cfg.style.clone())
                        .info(
                            egui::UiStackInfo::new(egui::UiKind::Menu).with_tag_value(
                                MenuConfig::MENU_CONFIG_TAG,
                                cfg,
                            ),
                        )
                        .show($body);
                    if resp.hovered() {
                        hovered_top = Some(idx);
                    }
                    // Press-to-open enforcement (R12 D-139):
                    // if the press chose this menu's state, the
                    // press state wins over MenuButton's
                    // release toggle — also when the pointer
                    // teleports away in the same frame as the
                    // click (R21: click + 0ms move closed the
                    // menu, Typora keeps it open; egui's
                    // close-on-click-outside saw the release
                    // outside). A release inside the panel
                    // (row click) or on the menu-bar strip
                    // (hover-switch to a sibling title) is not
                    // enforced, so those keep their meaning.
                    let (released, release_pos) = ui.ctx().input(|i| {
                        (i.pointer.primary_released(), i.pointer.interact_pos())
                    });
                    let in_panel = release_pos.is_some_and(|p| {
                        inner
                            .as_ref()
                            .is_some_and(|inner| inner.response.rect.contains(p))
                    });
                    let on_bar = release_pos
                        .is_some_and(|p| p.y < resp.rect.bottom() && !resp.rect.contains(p));
                    if released {
                        let press = ui
                            .ctx()
                            .data(|d| d.get_temp::<(usize, bool)>(press_id));
                        if let Some((press_idx, desired)) = press {
                            if press_idx == idx {
                                // This release completes the
                                // recorded press; consume it so a
                                // later outside click that closes
                                // the menu is not undone (R21).
                                ui.ctx().data_mut(|d| {
                                    d.remove::<(usize, bool)>(press_id)
                                });
                                if !in_panel && !on_bar {
                                    let popup = resp.id.with("popup");
                                    let is_open =
                                        egui::Popup::is_id_open(ui.ctx(), popup);
                                    if desired && !is_open {
                                        egui::Popup::open_id(ui.ctx(), popup);
                                    } else if !desired && is_open {
                                        egui::Popup::close_id(ui.ctx(), popup);
                                    }
                                }
                            }
                        }
                    }
                    bar_rects.push(resp.rect);
                    app.menu_button_ids.push(resp.id);
                    (resp, inner)
                }};
            }

            top!(app.t("menu.file"), |_, _| 0.0, |_, _| 0.0, 4, false, |ui: &mut Ui| {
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

            // Bottom margins land the panel bottom on
            // Typora's (R18: edit 875 = 28+4+22*32+8*17+3,
            // paragraph 899 = 32+4+23*32+7*17+8, themes
            // 195 = 28+4+5*32+3; hover last-row blue bars
            // 840-871 / 859-890 / 160-191 verified). The
            // R18 diff-bbox bottoms (862/881/191) are the
            // last row's ink over a white panel, not the
            // panel edge — do not pad them out.
            top!(app.t("menu.edit"), |_, _| 0.0, |_, _| 0.0, 3, false, |ui: &mut Ui| {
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

            top!(
                app.t("menu.paragraph"),
                paragraph_menu_dx,
                paragraph_menu_dy,
                4,
                true,
                |ui: &mut Ui| {
                    paragraph_menu_body(app, ui, &st.with_gutter());
                }
            );

            top!(app.t("menu.format"), |_, _| 0.0, |_, _| 0.0, 2, false, |ui: &mut Ui| {
                format_items(app, ui, &st.with_gutter());
            });

            top!(app.t("menu.view"), |_, _| 0.0, |_, _| 0.0, 2, false, |ui: &mut Ui| {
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
                        app.close_word_count_panel();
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

            top!(app.t("menu.themes"), |_, _| 0.0, |_, _| 0.0, 3, false, |ui: &mut Ui| {
                let st = st.with_gutter();
                for name in crate::user_themes::all_theme_names() {
                    if row(ui, &st, "themes", 170.0, Row::new(&name).checked(app.theme_name == name)).clicked() {
                        app.set_theme(&name, ctx);
                        ui.close();
                    }
                }
            });

            top!(app.t("menu.help"), |_, _| 0.0, |_, _| 0.0, 4, false, |ui: &mut Ui| {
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
    });
    ctx.data_mut(|d| d.insert_temp(bar_rects_id, bar_rects));
    if ctx.input(|i| i.pointer.primary_released()) {
        ctx.data_mut(|d| d.remove::<(usize, bool)>(press_id));
    }
    // Hover-switch fallback (D-31): the pre-draw switch
    // above handles the steady state; this covers the
    // first frame after a keyboard open, when the pointer
    // already rests on another label.
    if let Some(idx) = hovered_top {
        let open_idx = app
            .menu_button_ids
            .iter()
            .position(|id| egui::Popup::is_id_open(ctx, id.with("popup")));
        // R21 D-215: a title under the clamped
        // Paragraph panel is not hovered, whatever
        // egui reports for the covered button.
        let covered = open_idx == Some(2)
            && ctx
                .input(|i| i.pointer.hover_pos())
                .is_some_and(|p| {
                    paragraph_panel_rect(ctx)
                        .is_some_and(|r| r.contains(p))
                });
        if !covered && open_idx.is_some() && open_idx != Some(idx) {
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
    // R14 D-188: with a document selection up, the active
    // block can be gone (the selection, not a block editor,
    // owns the caret) and no row was checked, where Typora
    // still checks 段落. Fall back to the block holding the
    // selection start, then to Paragraph — Typora always
    // checks exactly one of the heading/paragraph rows.
    let idx = app.active_block().or_else(|| {
        let start = app.doc_sel_range()?.start;
        app.parsed
            .blocks
            .iter()
            .position(|b| start >= b.source_start && start <= b.source_end)
    });
    let Some(idx) = idx else {
        return Some(0);
    };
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
    let (k, w) = if st.ctx { ("ctx-paragraph", CTX_MENU_W) } else { ("paragraph", 284.0) };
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
    // R19 D-215: Typora's Paragraph menu continues past
    // Link Reference with Footnotes / Horizontal Line /
    // Table of Contents / YAML Front Matter; the panel
    // then overflows a 900px window and scrolls (see
    // `paragraph_menu_body`).
    if row(ui, st, k, w, Row::new(&app.t("para.footnotes"))).clicked() {
        app.insert_footnote();
        ui.close();
    }
    // R20 D-215: Typora separates Footnotes from the
    // Horizontal Line / TOC / YAML group (separator at
    // y791 in the scrolled-to-bottom panel).
    sep(ui, st, k, w);
    if row(ui, st, k, w, Row::new(&app.t("para.horizontal_rule"))).clicked() {
        app.insert_horizontal_rule();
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
}

/// Height of the top scroll-arrow strip overlaid on
/// the Paragraph panel when it overflows the window
/// (R19 D-215: Typora's panel is cropped by the
/// window bottom and scrolls when the pointer rests
/// at its edge; the arrow strip is that affordance).
/// Scrolled to the end at 1400x900, resting at y=32
/// scrolls back to the opening offset with no row
/// highlight in Typora, while y=40/55 only partially
/// rolls back (R22 D-221; the old 18px strip stopped
/// at y=22 and y=32 did nothing). The full/partial
/// boundary is y35/y36 (R23 D-221): egui's
/// `Rect::contains` includes the bottom edge, so a
/// 32px strip at 4..36 swallowed y=36 into the full
/// rollback; 31px (4..35) puts the boundary where
/// Typora's is, while the partial rollback still
/// aligns the hovered row's top to y=36
/// (`MENU_SCROLL_TOP_ALIGN_H`).
const MENU_SCROLL_ARROW_H: f32 = 31.0;
/// Row-top alignment edge for the partial top-edge
/// rollback: the hovered row ends at 36-67 at
/// 1400x900 (R22/R23 D-221), one row slot below
/// the viewport top, regardless of the trigger
/// strip's 31px height above.
const MENU_SCROLL_TOP_ALIGN_H: f32 = 32.0;
/// Height of the bottom strip. Typora's is taller
/// than the top one: at 1400x900 its panel shows
/// Link Reference complete (827-858) and a blank
/// white zone below it (859-899, footnote row hidden
/// behind it) — a 32px strip over the 4..896
/// viewport (864-896, exactly the last row slot)
/// hides the footnote text while leaving a
/// keyboard-focused 水平分割线 at 832-863 fully
/// highlighted, as Typora shows it (R20/R21 D-215).
const MENU_SCROLL_BOTTOM_STRIP_H: f32 = 32.0;
/// Hover-scroll speed over an arrow strip / edge
/// zone, px/s. The scrollable travel at 1400x900 is
/// 108px, so the tail rows are reached in about a
/// quarter second of resting hover.
const MENU_SCROLL_ARROW_SPEED: f32 = 400.0;
/// Pad above the first row when the panel overflows
/// and is clamped to the window top, and the offset
/// it opens at (R21 D-215): Typora's panel top sits
/// at the window top with 一级标题 at 4-35 (in the
/// menu-bar band, hoverable and clickable) and
/// 二级标题 at 36-67. Hovering the bottom strip's
/// upper sliver (y860-862) shifts the whole content
/// down 5px (separators 204→209, no highlight),
/// i.e. the offset rests 5px into a padded content
/// and that hover lets it back to 0. Content is
/// 1000px of items + 5px pad in an 892px viewport:
/// offset range 5..113, 108px of travel, matching
/// Typora's measured scroll total.
const MENU_SCROLL_TOP_PAD: f32 = 5.0;
/// Bottom edge zone that hover-scrolls down: the
/// last 32px of the viewport (the bottom strip
/// itself). Typora at y862 does not scroll (only
/// the +5 shift above) and at y868 scrolls to the
/// end within 0.5s (R21 D-215); the old 40px zone
/// started at y856 and scrolled at y862.
const MENU_SCROLL_BOTTOM_ZONE_H: f32 = 32.0;
/// Wheel travel per Line event over the panel (R21
/// D-215): Typora steps one 32px row per notch —
/// separators 204→172→140→108, then overshoot to
/// 76 (offset 133, past the 113 end) and clamp back
/// to 96 on the next notch; up from the end steps
/// 113→101→69→37→5. The first notch after the
/// pointer warps into the panel is swallowed
/// (204 stays), so 3 notches move 64px and 6 reach
/// the clamped end; the swallow is unconditional
/// per open, however long the pointer dwelled
/// inside first (R22 D-215). X11 delivers two Line events
/// per notch in this environment (core + XI2; the
/// document wheel's `line_scroll_speed` calibration
/// absorbs the same doubling), so one event is
/// half a notch: 16px, accumulated into 32px grid
/// steps (see `menu_wheel_step_down`).
const MENU_SCROLL_WHEEL_PER_LINE: f32 = 16.0;
/// One wheel notch's grid step: exactly one row.
const MENU_SCROLL_WHEEL_STEP: f32 = 32.0;

#[derive(Clone, Default)]
struct ParagraphMenuScroll {
    offset: f32,
    /// Offset the rows were drawn with last frame (the
    /// registry rects correspond to it, not to a wheel
    /// delta applied after they were drawn).
    drawn_offset: f32,
    last_frame: u64,
    viewport: Option<egui::Rect>,
    content_h: f32,
    /// This menu's row rects as drawn last frame, for
    /// keyboard-focus reveal.
    rows: Vec<(Id, egui::Rect)>,
    last_focused: Option<Id>,
    /// Arrow strips clicked and not yet left by the
    /// pointer. While live, rows under the rect
    /// swallow clicks (see `row`), covering the
    /// scroll reaching the end and the arrow
    /// vanishing from under the pointer. Cleared when
    /// the pointer leaves the strip, so deliberately
    /// re-aiming at the revealed row works.
    swallow: Vec<egui::Rect>,
    /// Edge zone whose hover scroll is held after a
    /// strip click (dyn8 review P2-3): without the
    /// hold, resting on the strip after the click
    /// hover-scrolled the remaining overflow in
    /// ~0.15 s, undoing the half-overflow click page
    /// and vanishing the arrow under the pointer
    /// anyway. Cleared when the pointer leaves it.
    hover_hold: Option<egui::Rect>,
    /// Last frame hover/wheel scroll was applied: the
    /// popup body can run more than one pass per frame,
    /// and the same wheel events / dt must not be
    /// applied twice (3 notches slammed to the end
    /// instead of moving 64px).
    last_scroll_frame: u64,
    /// Row to re-focus next frame after the first
    /// Down/Up intercept: egui's spatial focus
    /// navigation, queued at frame start from the
    /// menu-bar button, still applies at frame end
    /// and moves focus one row past the intercept's
    /// target; re-focusing next frame (before the
    /// rows draw) wins it back. Valid for that one
    /// frame only (dyn9 review P2-3).
    keyboard_refocus: Option<(Id, u64)>,
    /// Keyboard focus has been inside this menu (its
    /// own rows or a submenu's) since it opened. The
    /// first-Down/Up intercept exists only for the
    /// not-yet-navigated mouse-opened state; after a
    /// submenu Left-return the focus is back on a
    /// parent row and Down must advance from there,
    /// not jump to the first row (dyn9 review P2-4).
    /// `last_focused` alone cannot tell the two apart:
    /// on the return frame it still names the submenu
    /// row, which is not in `rows` either.
    keyboard_navigated: bool,
    /// Accumulated Line-wheel delta not yet worth a
    /// 32px grid step (two 16px events per notch).
    wheel_acc: f32,
    /// The first wheel notch of this open has been
    /// swallowed. Typora swallows it unconditionally
    /// — dwelling inside the panel for 0-1000ms
    /// before the first notch makes no difference
    /// (R22 D-215; the old 0.3s entry window let a
    /// dwell of 400ms+ through). Once per open:
    /// leaving and re-entering does not re-arm it,
    /// reopening the menu does.
    wheel_swallow_used: bool,
    /// Edge zone + pointer spot whose hover scroll
    /// slid a row under the resting pointer: that
    /// row stays unhighlighted until the pointer
    /// moves, as in Typora (R21 D-215).
    edge_suppress: Option<(egui::Rect, Pos2)>,
    /// Latched partial top-edge rollback: pointer
    /// spot + target offset (R23 D-221). Re-deriving
    /// the hovered row every frame broke at the
    /// y=36 boundary: once the row top aligned to
    /// the pointer, fractional overshoot put the
    /// pointer in the row above and the rollback
    /// chased it to the opening offset. The latch
    /// holds the first target while the pointer
    /// rests; moving the pointer re-derives it.
    partial_rollback: Option<(Pos2, f32)>,
    /// Pointer spot where a keyboard-focus reveal
    /// scroll left the pointer (R24 candidate C):
    /// Up wrapping from 一级标题 to YAML scrolls the
    /// panel to the end under the pointer resting on
    /// the first row, which then sits in the top
    /// arrow strip — edge hover scroll must not roll
    /// the panel back and hide the selection again.
    /// Typora keeps the wrapped-to row visible until
    /// the pointer actually moves; moving it (even
    /// inside the strip) re-arms hover scroll.
    keyboard_scroll_hold: Option<Pos2>,
    /// Row whose blue band Typora retains when the
    /// pointer leaves the panel straight after a wheel
    /// scroll slid it out from under the pointer
    /// (dyn14-b, R25 A sweep): wheel x2 at (180,450)
    /// moves the selected row 439-470 -> 407-438, then
    /// moving to (1000,600) keeps Typora's band while
    /// OpenMD cleared it. Visual only: keyboard focus
    /// still surrenders on the move out (Enter is a
    /// no-op on the submenu parent and the next Down
    /// lands on the same 407-438 row in both), so this
    /// paints the band without keeping the selection
    /// live. Armed by the wheel step that changed the
    /// offset; activated by the pointer leaving the
    /// viewport without first moving onto another row
    /// (that hover path, and the separator path, clear
    /// as R25 A/B verified); cleared on re-entering the
    /// viewport, on a new keyboard focus, and on fresh
    /// open.
    wheel_retain_armed: Option<Id>,
    wheel_retained_highlight: Option<Id>,
}

impl ParagraphMenuScroll {
    /// Fresh open: drop every trace of the previous
    /// open (dyn9 review P2-3). Keeping the old
    /// refocus / viewport / rows / drawn offset let a
    /// reopened menu ghost-focus a stale row and
    /// scroll itself to the bottom revealing it.
    /// `content_h` stays: it only sizes the viewport
    /// estimate, and the measured value replaces it
    /// after the first frame.
    fn reset_fresh_open(&mut self, min_offset: f32) {
        self.offset = min_offset;
        self.drawn_offset = min_offset;
        self.viewport = None;
        self.rows.clear();
        self.last_focused = None;
        self.swallow.clear();
        self.hover_hold = None;
        self.keyboard_refocus = None;
        self.keyboard_navigated = false;
        self.wheel_acc = 0.0;
        self.wheel_swallow_used = false;
        self.edge_suppress = None;
        self.partial_rollback = None;
        self.keyboard_scroll_hold = None;
        self.wheel_retain_armed = None;
        self.wheel_retained_highlight = None;
    }

    /// The pending refocus row, if it is due this
    /// frame: exactly `set_frame + 1`. Same-frame
    /// second passes keep waiting; anything later is
    /// stale and dropped, never applied (dyn9 review
    /// P2-3).
    fn take_due_refocus(&mut self, frame: u64) -> Option<Id> {
        let (id, set_frame) = self.keyboard_refocus?;
        if frame == set_frame + 1 {
            self.keyboard_refocus = None;
            Some(id)
        } else {
            if frame > set_frame + 1 {
                self.keyboard_refocus = None;
            }
            None
        }
    }
}

/// Whether the first Down/Up after opening is
/// intercepted to land on the first/last row: only
/// when the user has not keyboard-navigated this menu
/// yet (dyn9 review P2-4 — a submenu Left-return has
/// navigated, even though `last_focused` then names
/// the submenu row and `prev_in_rows` is false), the
/// previous focus was not one of this menu's rows,
/// the current focus is not inside a submenu, and
/// rows are known.
fn menu_first_arrow_intercept(
    arrow: bool,
    prev_in_rows: bool,
    now_elsewhere: bool,
    keyboard_navigated: bool,
    has_rows: bool,
) -> bool {
    arrow && !prev_in_rows && !now_elsewhere && !keyboard_navigated && has_rows
}

fn paragraph_scroll_id() -> Id {
    Id::new("openmd-paragraph-menu-scroll")
}

/// Paragraph panel geometry for a window/content
/// pair (R21 D-215). When the panel fits below the
/// menu bar it sits at the usual top (32, first row
/// 36) with no pad and no scroll. When it would
/// overflow the window bottom, Typora clamps the
/// panel top up to the window top instead of
/// cropping the first row: at 1400x900 the panel
/// top is 0, 一级标题 shows at 4-35 inside the
/// menu-bar band, the viewport is 4..896, and the
/// content carries the 5px top pad the bottom
/// strip's upper sliver reveals. `content_h` is
/// the items' height alone (27 rows + 8 separator
/// bands = 1000 with all extensions on).
#[derive(Clone, Copy, Debug, PartialEq)]
struct ParagraphLayout {
    panel_top: f32,
    top_pad: f32,
    viewport_h: f32,
    min_offset: f32,
    max_offset: f32,
    /// Furthest a wheel step may overshoot past
    /// `max_offset` (the next 32px grid point);
    /// the following notch clamps back to the end.
    wheel_max: f32,
    /// Blank content appended below the items so
    /// the ScrollArea can physically reach
    /// `wheel_max`.
    bottom_pad: f32,
}

fn paragraph_layout(screen: egui::Rect, content_h: f32) -> ParagraphLayout {
    // Panel = 4px top margin + content + 4px bottom
    // margin; below-bar top is screen top + 32
    // (28px bar + the Paragraph panel's extra 4).
    let below_bar_top = screen.top() + 32.0;
    let (panel_top, top_pad) =
        if below_bar_top + content_h + 8.0 <= screen.bottom() {
            (below_bar_top, 0.0)
        } else {
            let panel_h = content_h + MENU_SCROLL_TOP_PAD + 8.0;
            (
                (screen.bottom() - panel_h)
                    .clamp(screen.top(), below_bar_top),
                MENU_SCROLL_TOP_PAD,
            )
        };
    let content_top = panel_top + 4.0;
    let avail_h = (screen.bottom() - 1.0 - content_top - 3.0).max(96.0);
    let total_h = content_h + top_pad;
    let viewport_h = avail_h.min(total_h);
    let max_offset = (total_h - viewport_h).max(0.0);
    let min_offset = if max_offset <= 0.5 {
        0.0
    } else {
        top_pad.min(max_offset)
    };
    let wheel_max = if max_offset > min_offset {
        min_offset
            + ((max_offset - min_offset) / MENU_SCROLL_WHEEL_STEP).ceil()
                * MENU_SCROLL_WHEEL_STEP
    } else {
        max_offset
    };
    ParagraphLayout {
        panel_top,
        top_pad,
        viewport_h,
        min_offset,
        max_offset,
        wheel_max,
        bottom_pad: (wheel_max - max_offset).max(0.0),
    }
}

/// Items height estimate before the first measured
/// frame: 27 rows + 8 separator bands.
fn paragraph_content_estimate(ctx: &Context) -> f32 {
    let measured = ctx
        .data(|d| {
            d.get_temp::<ParagraphMenuScroll>(paragraph_scroll_id())
        })
        .map(|s| s.content_h)
        .unwrap_or(0.0);
    if measured > 0.0 {
        measured
    } else {
        27.0 * 32.0 + 8.0 * 17.0
    }
}

/// Anchor dy for the Paragraph popup: the panel top
/// from `paragraph_layout` relative to the button's
/// bottom edge (-28 at 1400x900, +4 when it fits).
fn paragraph_menu_dy(button: egui::Rect, ctx: &Context) -> f32 {
    let layout =
        paragraph_layout(ctx.screen_rect(), paragraph_content_estimate(ctx));
    layout.panel_top - button.bottom()
}

/// The Paragraph panel rect published by
/// `paragraph_menu_body` (last frame or this one),
/// for menu-bar press/hover gating.
fn paragraph_panel_rect(ctx: &Context) -> Option<egui::Rect> {
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|d| {
        d.get_temp::<(egui::Rect, u64)>(Id::new("openmd-paragraph-panel-rect"))
    })
    .filter(|(_, set_frame)| frame.saturating_sub(*set_frame) <= 1)
    .map(|(rect, _)| rect)
}

/// Arrow-strip rects (top, bottom) for a viewport,
/// each present only when scrolling that way is
/// possible (the top strip only once scrolled past
/// the opening offset).
fn menu_scroll_arrows(
    viewport: egui::Rect,
    offset: f32,
    min_offset: f32,
    max_offset: f32,
) -> (Option<egui::Rect>, Option<egui::Rect>) {
    if max_offset <= 0.5 {
        return (None, None);
    }
    let top = (offset > min_offset + 0.5).then(|| {
        egui::Rect::from_min_size(
            viewport.min,
            egui::vec2(viewport.width(), MENU_SCROLL_ARROW_H),
        )
    });
    let bottom = (offset < max_offset - 0.5).then(|| {
        egui::Rect::from_min_size(
            Pos2::new(
                viewport.left(),
                viewport.bottom() - MENU_SCROLL_BOTTOM_STRIP_H,
            ),
            egui::vec2(viewport.width(), MENU_SCROLL_BOTTOM_STRIP_H),
        )
    });
    (top, bottom)
}

/// Offset that reveals a keyboard-focused row
/// (content-space top/height, top pad included),
/// moving as little as possible. Typora keeps the
/// focused row out of the last row slot: Down onto
/// 水平分割线 scrolls it to 832-863 (one slot above
/// the bottom) and Down onto 内容目录 reaches the
/// end (R20/R21 D-215). 脚注 is the exception
/// (R23 D-223): its bottom lands exactly on the
/// viewport's bottom edge less the 5px top pad, and
/// Typora shifts the content down the pad instead —
/// separators +5, offset 5→0, the same state the
/// bottom strip's upper sliver reveals — before
/// Down24 jumps to offset 81. Up mirrors it back
/// to the opening offset, where 一级标题 sits
/// at 4-35.
fn menu_scroll_reveal(
    offset: f32,
    viewport_h: f32,
    row_top: f32,
    row_h: f32,
    min_offset: f32,
    max_offset: f32,
) -> f32 {
    if row_top < offset {
        row_top.max(min_offset)
    } else if row_top >= offset + viewport_h - row_h {
        (row_top + row_h - (viewport_h - row_h)).clamp(min_offset, max_offset)
    } else if row_top >= offset + viewport_h - row_h - MENU_SCROLL_TOP_PAD {
        // Bottom edge within the top pad of the
        // viewport bottom (脚注 at 1400x900): align
        // the row bottom with the viewport bottom,
        // shifting up by at most the pad (R23 D-223).
        (row_top + row_h - viewport_h).max(0.0)
    } else {
        offset
    }
}

/// Offset after an arrow-strip click (dyn8 review
/// P2-3). Hover is Typora's scroll control; the click
/// is only a nudge, so it pages by at most half the
/// remaining travel (and at most a viewport): paging
/// a full viewport over a ~108px travel slammed
/// straight to the end, the bottom arrow vanished,
/// and a second click at the same spot activated the
/// YAML row the scroll had just revealed. Half the
/// travel keeps the arrow present for the second
/// click; the swallow rect covers reaching the end
/// from a hover-scrolled position.
fn menu_scroll_click_offset(
    offset: f32,
    viewport_h: f32,
    min_offset: f32,
    max_offset: f32,
    row_h: f32,
    down: bool,
) -> f32 {
    let travel = max_offset - min_offset;
    let page = (viewport_h - row_h)
        .max(row_h)
        .min(travel / 2.0)
        .max(0.0);
    if down {
        (offset + page).min(max_offset)
    } else {
        (offset - page).max(min_offset)
    }
}

/// One wheel event's offset delta: line notches move
/// `MENU_SCROLL_WHEEL_PER_LINE` each, point
/// (trackpad) deltas apply 1:1, pages by a viewport.
/// Ctrl/Cmd/Shift-modified wheel is not menu scroll
/// (dyn9 review P3: Ctrl+wheel is zoom, Shift+wheel
/// horizontal — neither may scroll the panel), the
/// same guard the document wheel applies.
fn menu_wheel_event_delta(
    unit: egui::MouseWheelUnit,
    delta_y: f32,
    modifiers: egui::Modifiers,
    viewport_h: f32,
) -> f32 {
    if modifiers.ctrl || modifiers.command || modifiers.shift {
        return 0.0;
    }
    let per = match unit {
        egui::MouseWheelUnit::Line => MENU_SCROLL_WHEEL_PER_LINE,
        egui::MouseWheelUnit::Point => 1.0,
        egui::MouseWheelUnit::Page => viewport_h,
    };
    -delta_y * per
}

/// Wheel deltas over the panel this frame, split
/// into Line-notch delta (accumulated into grid
/// steps) and point/page delta (applied directly),
/// in offset px, positive scrolling down.
fn menu_wheel_deltas(ctx: &Context, viewport_h: f32) -> (f32, f32) {
    ctx.input(|i| {
        let mut line = 0.0;
        let mut other = 0.0;
        for e in &i.events {
            if let egui::Event::MouseWheel {
                unit,
                delta,
                modifiers,
            } = e
            {
                let d =
                    menu_wheel_event_delta(*unit, delta.y, *modifiers, viewport_h);
                if *unit == egui::MouseWheelUnit::Line {
                    line += d;
                } else {
                    other += d;
                }
            }
        }
        (line, other)
    })
}

/// One wheel notch down from `offset` (R21 D-215):
/// steps to the next 32px grid point above the
/// opening offset, overshooting the end by up to a
/// row (101→133 at 1400x900); a notch from the
/// overshoot, or from the clamped end itself,
/// lands on the end (133→113, 113→113).
fn menu_wheel_step_down(
    offset: f32,
    min_offset: f32,
    max_offset: f32,
    wheel_max: f32,
) -> f32 {
    if offset >= max_offset - 0.5 {
        max_offset
    } else {
        let steps = ((offset - min_offset) / MENU_SCROLL_WHEEL_STEP)
            .floor()
            + 1.0;
        (min_offset + steps * MENU_SCROLL_WHEEL_STEP).min(wheel_max)
    }
}

/// One wheel notch up: the previous grid point
/// (113→101→69→37→5 at 1400x900), never above
/// the opening offset.
fn menu_wheel_step_up(offset: f32, min_offset: f32) -> f32 {
    if offset <= min_offset + 0.5 {
        min_offset
    } else {
        let steps = ((offset - min_offset) / MENU_SCROLL_WHEEL_STEP)
            .ceil()
            - 1.0;
        (min_offset + steps * MENU_SCROLL_WHEEL_STEP).max(min_offset)
    }
}

/// Whether this frame's wheel delta eats the
/// first-notch swallow: the first notch of the
/// open, however long the pointer dwelled inside
/// first (R22 D-215).
fn menu_wheel_first_swallow(swallow_used: bool, has_delta: bool) -> bool {
    has_delta && !swallow_used
}

/// Partial top-edge rollback target (R22 D-221):
/// resting below the top strip on a row whose top
/// is still tucked under the strip (scrolled to
/// the end at 1400x900: pointer y=40/55 on the
/// 24-55 row) scrolls up only until that row's
/// top aligns with the strip's bottom edge (row
/// 36-67, offset 113→101), then stops — it does
/// not continue to the opening offset the way
/// resting inside the strip itself does. `None`
/// when the hovered row already clears the strip.
fn menu_top_partial_rollback(
    offset: f32,
    row_top: f32,
    strip_bottom: f32,
    min_offset: f32,
) -> Option<f32> {
    if row_top < strip_bottom - 0.5 && offset > min_offset + 0.5 {
        Some((offset - (strip_bottom - row_top)).max(min_offset))
    } else {
        None
    }
}

/// Whether edge hover scroll is held because a
/// keyboard reveal scroll left the pointer resting
/// at `hold` (R24 candidate C): still held while
/// the pointer stays within a pixel of that spot,
/// released by any real move (or leaving), which
/// re-arms the strips exactly as a fresh entry
/// would.
fn menu_keyboard_scroll_held(hold: Option<Pos2>, pos: Pos2) -> bool {
    hold.is_some_and(|at| (pos - at).length() <= 1.0)
}

/// Paragraph menu body (menu-bar flavour): the full item
/// list in a height-capped scroll area (R19 D-215). With
/// the four tail items the panel is ~1008px tall, so at
/// 1400x900 Typora clamps its top to the window top
/// (一级标题 at 4-35 in the menu-bar band, panel bottom
/// 899, Link Reference complete at 827-858) and scrolls
/// on bottom-edge hover / wheel; `paragraph_layout`
/// carries that geometry. In a taller window the area
/// shrinks to the content and no arrows show. Other
/// menus are untouched.
fn paragraph_menu_body(app: &mut OpenMdApp, ui: &mut Ui, st: &MenuStyle) {
    let ctx = ui.ctx().clone();
    let frame = ctx.cumulative_frame_nr();
    let mut s = ctx
        .data(|d| d.get_temp::<ParagraphMenuScroll>(paragraph_scroll_id()))
        .unwrap_or_default();
    let screen = ctx.screen_rect();
    // The popup Ui's available height is only the
    // previous frame's panel size, and ScrollArea caps
    // itself to it instead of growing the panel like
    // plain rows do — so pin the viewport height from
    // the layout explicitly (the measured content
    // height replaces the estimate after the first
    // frame).
    let content_est = if s.content_h > 0.0 {
        s.content_h
    } else {
        27.0 * st.row_h + 8.0 * 17.0
    };
    let layout = paragraph_layout(screen, content_est);
    let content_top = layout.panel_top + 4.0;
    let viewport_h = layout.viewport_h;
    let (min_offset, max_offset) = (layout.min_offset, layout.max_offset);
    if frame.saturating_sub(s.last_frame) > 1 {
        // Fresh open (not a same-menu redraw): Typora
        // opens at the opening offset (一级标题 4-35,
        // 二级标题 36-67 at 1400x900), with no state
        // carried over from the last open.
        s.reset_fresh_open(min_offset);
    }
    // The offset may sit below `min_offset` (bottom
    // strip upper-sliver hover, +5 shift) or past
    // `max_offset` (wheel overshoot); both are real
    // Typora states, so clamp only to the physical
    // range here.
    s.offset = s.offset.clamp(0.0, layout.wheel_max);
    let pointer = ctx.input(|i| i.pointer.hover_pos());
    // Leaving a clicked strip re-arms hover scroll and
    // the revealed row (see `swallow`/`hover_hold`).
    if let Some(hold) = s.hover_hold {
        if !pointer.is_some_and(|pos| hold.contains(pos)) {
            s.hover_hold = None;
        }
    }
    s.swallow
        .retain(|r| pointer.is_some_and(|pos| r.contains(pos)));
    // The edge-hover highlight suppression ends when
    // the pointer moves or leaves the zone (R21
    // D-215: a deliberate move onto the revealed row
    // highlights it, as Typora's bottom band scan
    // shows).
    if let Some((zone, at)) = s.edge_suppress {
        if !pointer.is_some_and(|pos| {
            zone.contains(pos) && (pos - at).length() <= 1.0
        }) {
            // dyn14-b: leaving the viewport straight from
            // the wheel spot activates the retained band;
            // moving inside the panel first is the hover
            // path and disarms it (see the field docs).
            let inside = pointer.is_some_and(|pos| {
                s.viewport.is_some_and(|v| v.contains(pos))
            });
            if menu_wheel_retain_highlight(
                s.wheel_retain_armed.is_some(),
                inside,
            ) {
                s.wheel_retained_highlight = s.wheel_retain_armed;
            }
            s.wheel_retain_armed = None;
            s.edge_suppress = None;
        }
    }
    // Re-entering the panel ends the retained band:
    // hover takeover / separator clear own the
    // selection from there (R25 A/B).
    if s.wheel_retained_highlight.is_some()
        && pointer.is_some_and(|pos| {
            s.viewport.is_some_and(|v| v.contains(pos))
        })
    {
        s.wheel_retained_highlight = None;
    }
    // A keyboard reveal hold (candidate C) ends the
    // same way: the pointer moving off the spot the
    // reveal scroll left it at re-arms edge hover
    // scroll.
    if s.keyboard_scroll_hold.is_some()
        && !pointer.is_some_and(|pos| {
            menu_keyboard_scroll_held(s.keyboard_scroll_hold, pos)
        })
    {
        s.keyboard_scroll_hold = None;
    }
    // Edge hover scroll, from last frame's viewport:
    // resting in the bottom zone (last 32px, the
    // bottom strip) scrolls down, resting on the
    // strip's upper sliver (the 5px above it) lets
    // the content shift down 5px, and resting on the
    // top strip scrolls back to the opening offset
    // (R21 D-215).
    let scroll_frame_fresh = s.last_scroll_frame != frame;
    if scroll_frame_fresh {
        s.last_scroll_frame = frame;
        if let (Some(viewport), Some(pos)) = (s.viewport, pointer) {
            let (top_arrow, _) = menu_scroll_arrows(
                viewport,
                s.offset,
                min_offset,
                max_offset,
            );
            let bottom_zone = (s.offset < max_offset - 0.5).then(|| {
                egui::Rect::from_min_size(
                    Pos2::new(
                        viewport.left(),
                        viewport.bottom() - MENU_SCROLL_BOTTOM_ZONE_H,
                    ),
                    egui::vec2(viewport.width(), MENU_SCROLL_BOTTOM_ZONE_H),
                )
            });
            // The strip's upper sliver: pointer there
            // (y859-863 at 1400x900) neither highlights
            // nor scrolls down; the content shifts
            // down 5px instead (separators +5).
            let bottom_sliver = egui::Rect::from_min_size(
                Pos2::new(
                    viewport.left(),
                    viewport.bottom()
                        - MENU_SCROLL_BOTTOM_ZONE_H
                        - MENU_SCROLL_TOP_PAD,
                ),
                egui::vec2(viewport.width(), MENU_SCROLL_TOP_PAD),
            );
            let dt = ctx.input(|i| i.stable_dt).min(0.1);
            // `held` also covers the keyboard reveal
            // hold (candidate C): the strips the
            // reveal scroll slid under the resting
            // pointer must not scroll the selection
            // back out of sight.
            let held = s.hover_hold.is_some_and(|r| r.contains(pos))
                || menu_keyboard_scroll_held(s.keyboard_scroll_hold, pos);
            if !held && bottom_zone.is_some_and(|r| r.contains(pos)) {
                let before = s.offset;
                s.offset =
                    (s.offset + MENU_SCROLL_ARROW_SPEED * dt).min(max_offset);
                if s.offset > before {
                    s.edge_suppress =
                        Some((bottom_zone.expect("checked"), pos));
                }
                ctx.request_repaint();
            } else if !held
                && max_offset > 0.5
                && s.offset <= min_offset + 0.5
                && bottom_sliver.contains(pos)
            {
                s.offset =
                    (s.offset - MENU_SCROLL_ARROW_SPEED * dt).max(0.0);
                ctx.request_repaint();
            } else if !held
                && s.offset < min_offset
                && viewport.contains(pos)
                && !bottom_sliver.contains(pos)
            {
                // Leaving the sliver restores the
                // opening offset.
                s.offset =
                    (s.offset + MENU_SCROLL_ARROW_SPEED * dt).min(min_offset);
                ctx.request_repaint();
            } else if !held && top_arrow.is_some_and(|r| r.contains(pos)) {
                let before = s.offset;
                s.offset =
                    (s.offset - MENU_SCROLL_ARROW_SPEED * dt).max(min_offset);
                if s.offset < before {
                    s.edge_suppress =
                        Some((top_arrow.expect("checked"), pos));
                }
                ctx.request_repaint();
            } else if !held && top_arrow.is_some() {
                // Partial rollback (R22 D-221): below
                // the strip, resting on a row still
                // tucked under it rolls back only
                // until that row clears the strip.
                // The hovered row keeps its highlight
                // throughout (Typora ends on the blue
                // 36-67 row), so no edge suppression.
                // The trigger boundary is the strip's
                // bottom (y35/y36, R23 D-221); the
                // alignment edge stays a full row
                // slot down (y=36).
                let strip_bottom = viewport.top() + MENU_SCROLL_TOP_ALIGN_H;
                if pos.y > viewport.top() + MENU_SCROLL_ARROW_H {
                    // Latch the first target while the
                    // pointer rests (see
                    // `partial_rollback`): at y=36 the
                    // aligned row top meets the pointer
                    // and per-frame re-derivation chased
                    // the row above to a full rollback.
                    let latched = s
                        .partial_rollback
                        .filter(|(at, _)| (*at - pos).length() <= 1.0)
                        .map(|(_, target)| target);
                    let target = latched.or_else(|| {
                        let target = s
                            .rows
                            .iter()
                            .find(|(_, r)| r.contains(pos))
                            .and_then(|(_, rect)| {
                                menu_top_partial_rollback(
                                    s.offset,
                                    rect.top(),
                                    strip_bottom,
                                    min_offset,
                                )
                            });
                        s.partial_rollback = target.map(|t| (pos, t));
                        target
                    });
                    if let Some(target) = target {
                        if s.offset > target + 0.01 {
                            s.offset = (s.offset
                                - MENU_SCROLL_ARROW_SPEED * dt)
                                .max(target);
                            ctx.request_repaint();
                        }
                    }
                } else {
                    s.partial_rollback = None;
                }
            }
            // Wheel over the panel steps one row per
            // notch on the 32px grid (see
            // `menu_wheel_step_down`); ScrollArea's own
            // wheel handling is disabled below. The
            // pointer test uses last frame's viewport,
            // like the hover scroll. The first notch
            // of the open is swallowed unconditionally
            // (Typora: dwell 0-1000ms inside first,
            // the first notch still does not move; a
            // burst of 3 still steps twice, so only
            // the first notch's worth is eaten, R22
            // D-215).
            if viewport.contains(pos) {
                let (line, other) =
                    menu_wheel_deltas(&ctx, viewport.height());
                let swallow = menu_wheel_first_swallow(
                    s.wheel_swallow_used,
                    line != 0.0 || other != 0.0,
                );
                if swallow {
                    s.wheel_swallow_used = true;
                }
                let line = if swallow && line != 0.0 {
                    line - line.signum()
                        * line.abs().min(MENU_SCROLL_WHEEL_STEP)
                } else {
                    line
                };
                let other = if swallow && other != 0.0 {
                    other - other.signum()
                        * other.abs().min(MENU_SCROLL_WHEEL_STEP)
                } else {
                    other
                };
                let offset_before_wheel = s.offset;
                if line != 0.0 {
                    s.wheel_acc += line;
                    while s.wheel_acc >= MENU_SCROLL_WHEEL_STEP {
                        s.offset = menu_wheel_step_down(
                            s.offset,
                            min_offset,
                            max_offset,
                            layout.wheel_max,
                        );
                        s.wheel_acc -= MENU_SCROLL_WHEEL_STEP;
                    }
                    while s.wheel_acc <= -MENU_SCROLL_WHEEL_STEP {
                        s.offset =
                            menu_wheel_step_up(s.offset, min_offset);
                        s.wheel_acc += MENU_SCROLL_WHEEL_STEP;
                    }
                    ctx.request_repaint();
                }
                if other != 0.0 {
                    s.offset =
                        (s.offset + other).clamp(min_offset, max_offset);
                    ctx.request_repaint();
                }
                if s.offset != offset_before_wheel {
                    // The wheel slid a new row under the
                    // stationary pointer (R24 candidate
                    // D): no mouseover fires in Typora,
                    // so that row stays unhighlighted
                    // until the pointer moves — the same
                    // suppression edge hover scroll
                    // applies. The selected row keeps
                    // the single blue band.
                    s.edge_suppress = Some((viewport, pos));
                    // dyn14-b: arm band retention for the
                    // selected row of this menu (a submenu
                    // child's selection is not this
                    // panel's band to retain).
                    let focused = ctx.memory(|m| m.focused());
                    s.wheel_retain_armed = focused.filter(|f| {
                        s.rows.iter().any(|(id, _)| id == f)
                    });
                    s.wheel_retained_highlight = None;
                }
            }
        }
    }
    if let Some(id) = s.take_due_refocus(frame) {
        ctx.memory_mut(|m| m.request_focus(id));
    }
    // Keyboard: no row is selected when the menu opens
    // (R20 D-215). The first Down must land on the
    // first row — egui's spatial focus navigation
    // moves focus from the menu-bar button onto that
    // row at frame start, and the row's own Down
    // handler then advanced to the second row, so
    // Down1 highlighted 二级标题 where Typora
    // highlights the (clipped) 一级标题. Intercept
    // that first Down/Up here, before the rows draw:
    // focus the first/last row and consume the key.
    // A focus inside a submenu is left alone.
    {
        let down = ctx.input(|i| i.key_pressed(egui::Key::ArrowDown));
        let up = ctx.input(|i| i.key_pressed(egui::Key::ArrowUp));
        let focused_now = ctx.memory(|m| m.focused());
        // Selection cleared by the pointer moving off
        // the rows (R24 candidates A/B): the next
        // Down/Up is a first arrow again — Typora
        // lands on the first/last row. Without this
        // the generic fallback focused the first row
        // but egui's spatial navigation from the
        // menu-bar button overrode it to the second
        // at frame end; the intercept's refocus is
        // what wins that back. A submenu still open
        // keeps the fallback's deepest-level target.
        if focused_now.is_none()
            && s.last_focused
                .is_some_and(|f| s.rows.iter().any(|(id, _)| *id == f))
            && !ctx
                .data(|d| {
                    d.get_temp::<Vec<SubmenuPopupReg>>(submenu_popups_id())
                })
                .unwrap_or_default()
                .iter()
                .any(|reg| reg.frame + 1 >= frame)
        {
            s.keyboard_navigated = false;
            s.last_focused = None;
        }
        let prev_in_rows = s
            .last_focused
            .is_some_and(|f| s.rows.iter().any(|(id, _)| *id == f));
        // Focus on another menu level's row (a submenu)
        // is left alone; focus on the menu-bar button,
        // the document, or nothing is the mouse-opened
        // state this intercept exists for.
        let now_elsewhere = focused_now.is_some_and(|f| {
            !s.rows.iter().any(|(id, _)| *id == f)
                && ctx
                    .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                    .unwrap_or_default()
                    .iter()
                    .any(|reg| reg.id == f && reg.frame + 1 >= frame)
        });
        if menu_first_arrow_intercept(
            down || up,
            prev_in_rows,
            now_elsewhere,
            s.keyboard_navigated,
            !s.rows.is_empty(),
        ) {
            let target = if down { s.rows.first() } else { s.rows.last() };
            if let Some((id, _)) = target {
                ctx.memory_mut(|m| m.request_focus(*id));
                s.keyboard_refocus = Some((*id, frame));
                s.keyboard_navigated = true;
                consume_key(
                    &ctx,
                    if down {
                        egui::Key::ArrowDown
                    } else {
                        egui::Key::ArrowUp
                    },
                );
                ctx.request_repaint();
            }
        }
    }
    // Keyboard focus reveal: Down/End onto a row below
    // the fold scrolls it into view (only on focus
    // change, so wheel/hover scrolling away from the
    // focused row is not fought).
    let focused = ctx.memory(|m| m.focused());
    if focused != s.last_focused {
        // dyn14-b: a new keyboard/hover focus owns the
        // band; the wheel-retained paint ends. Focus
        // surrendering to `None` on the move out is the
        // retention case itself, so it does not clear.
        if focused.is_some() {
            s.wheel_retain_armed = None;
            s.wheel_retained_highlight = None;
        }
        // Focus landing on one of this menu's rows or
        // a submenu row means keyboard navigation has
        // begun (dyn9 review P2-4): the first-arrow
        // intercept must not fire again this open, in
        // particular not on the Down right after a
        // submenu Left-return.
        if let Some(focused) = focused {
            // A submenu row of this menu carries one of
            // this menu's rows in its ancestors; a stale
            // focus on another menu's row does not count.
            let in_menu = s.rows.iter().any(|(id, _)| *id == focused)
                || ctx
                    .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                    .unwrap_or_default()
                    .iter()
                    .any(|reg| {
                        reg.id == focused
                            && reg.frame + 1 >= frame
                            && reg.ancestors.iter().any(|a| {
                                s.rows.iter().any(|(id, _)| id == a)
                            })
                    });
            if in_menu {
                s.keyboard_navigated = true;
            }
        }
        if let (Some(focused), Some(viewport)) = (focused, s.viewport) {
            if let Some((_, rect)) = s.rows.iter().find(|(id, _)| *id == focused) {
                let row_top = rect.top() - viewport.top() + s.drawn_offset;
                // Keyboard navigation leaves the edge
                // states (bottom-sliver +5 shift, wheel
                // overshoot) behind.
                let offset_before = s.offset;
                s.offset = s.offset.clamp(min_offset, max_offset);
                s.offset = menu_scroll_reveal(
                    s.offset,
                    viewport.height(),
                    row_top,
                    rect.height(),
                    min_offset,
                    max_offset,
                );
                if s.offset != offset_before {
                    // The reveal scroll moved the panel
                    // under the resting pointer (R24
                    // candidate C: Up wrapping to YAML
                    // leaves it in the top strip). Hold
                    // edge hover scroll until the
                    // pointer moves, or the strip rolls
                    // the panel back and the wrapped-to
                    // selection is invisible again.
                    s.keyboard_scroll_hold = pointer;
                }
            }
        }
        s.last_focused = focused;
    }
    // No clip margin: rows must crop exactly at the
    // viewport edge, not paint 8px past it over the
    // document (egui's ScrollArea default).
    ui.style_mut().visuals.clip_rect_margin = 0.0;
    // Publish the arrow strips BEFORE the rows draw
    // (dyn8 review P3-5): publishing only after the
    // ScrollArea left the first frame's rows unaware
    // of the strip over them, so a click landing in
    // that frame both scrolled and activated the row
    // peeking out underneath. The viewport geometry
    // is known here (content top / pinned height /
    // fixed 284px row width), and the post-draw publish
    // below replaces it with the measured rects.
    // Suppression rect for the bottom strip: the
    // painted strip (864-896) plus its upper sliver
    // (859-863), where Typora shows no row highlight
    // either. The painted/interact rect stays 32px
    // so a keyboard-focused 水平分割线 at 832-863
    // keeps its full blue fill.
    let bottom_suppress = |viewport: egui::Rect| {
        egui::Rect::from_min_size(
            Pos2::new(
                viewport.left(),
                viewport.bottom()
                    - MENU_SCROLL_BOTTOM_STRIP_H
                    - MENU_SCROLL_TOP_PAD,
            ),
            egui::vec2(
                viewport.width(),
                MENU_SCROLL_BOTTOM_STRIP_H + MENU_SCROLL_TOP_PAD,
            ),
        )
    };
    let publish = |ctx: &Context,
                   s: &ParagraphMenuScroll,
                   viewport: egui::Rect,
                   top: Option<egui::Rect>,
                   bottom: Option<egui::Rect>| {
        let mut rects: Vec<egui::Rect> = Vec::new();
        if let Some(top) = top {
            rects.push(top);
        }
        if bottom.is_some() {
            rects.push(bottom_suppress(viewport));
        }
        let highlight_only: Vec<egui::Rect> =
            s.edge_suppress.map(|(zone, _)| zone).into_iter().collect();
        // Keyboard-focus highlight suppression (see
        // `row`): rows tucked under the bottom strip
        // only — the first row highlights on Down1
        // even clamped into the menu-bar band (R22
        // D-220).
        let bottom_top =
            bottom.map(|_| bottom_suppress(viewport).top());
        ctx.data_mut(|d| {
            d.insert_temp(
                Id::new("openmd-menu-scroll-arrows"),
                (rects, frame, s.swallow.clone(), highlight_only),
            );
            d.insert_temp(
                Id::new("openmd-paragraph-focus-suppress"),
                (bottom_top, frame),
            );
            // dyn14-b: the wheel-retained band row (see
            // `ParagraphMenuScroll::wheel_retained_highlight`).
            d.insert_temp(
                Id::new("openmd-paragraph-wheel-retained"),
                (s.wheel_retained_highlight, frame),
            );
            d.insert_temp(
                Id::new("openmd-paragraph-panel-rect"),
                (
                    egui::Rect::from_min_max(
                        Pos2::new(viewport.left(), layout.panel_top),
                        Pos2::new(
                            viewport.right(),
                            (layout.panel_top + 4.0 + viewport_h + 4.0)
                                .min(screen.bottom()),
                        ),
                    ),
                    frame,
                ),
            );
        });
    };
    {
        // Always this frame's geometry, never last
        // open's viewport: the window may have moved
        // or resized since, and a stale rect would
        // suppress the wrong rows for one frame.
        let predicted = egui::Rect::from_min_size(
            Pos2::new(ui.available_rect_before_wrap().left(), content_top),
            egui::vec2(menu_row_width("paragraph"), viewport_h),
        );
        let (top, bottom) =
            menu_scroll_arrows(predicted, s.offset, min_offset, max_offset);
        publish(&ctx, &s, predicted, top, bottom);
    }
    let passed_offset = s.offset;
    let top_pad = layout.top_pad;
    let bottom_pad = layout.bottom_pad;
    let out = egui::ScrollArea::vertical()
        .id_salt("paragraph-menu-scroll")
        .max_height(viewport_h)
        .min_scrolled_height(viewport_h)
        .scroll_bar_visibility(
            egui::containers::scroll_area::ScrollBarVisibility::AlwaysHidden,
        )
        .scroll_source(egui::containers::scroll_area::ScrollSource {
            scroll_bar: false,
            drag: false,
            // Wheel is driven manually above at
            // Typora's notch size.
            mouse_wheel: false,
        })
        .vertical_scroll_offset(s.offset)
        .show(ui, |ui| {
            // The 5px top pad the bottom sliver
            // reveals, and the blank tail that lets a
            // wheel step overshoot the end by a row
            // (both zero when the panel fits).
            if top_pad > 0.0 {
                ui.allocate_exact_size(
                    egui::vec2(menu_row_width("paragraph"), top_pad),
                    Sense::hover(),
                );
            }
            paragraph_items(app, ui, st, true);
            if bottom_pad > 0.0 {
                ui.allocate_exact_size(
                    egui::vec2(menu_row_width("paragraph"), bottom_pad),
                    Sense::hover(),
                );
            }
        });
    s.offset = out.state.offset.y.clamp(0.0, layout.wheel_max);
    s.drawn_offset = passed_offset;
    s.viewport = Some(out.inner_rect);
    // Items height alone: strip both pads back out
    // of the measured content.
    s.content_h = (out.content_size.y - top_pad - bottom_pad).max(0.0);
    s.last_frame = frame;
    // Capture this menu's rows for focus reveal (the
    // panel's left edge and 4/4 margins identify them;
    // submenu rows carry 2/2).
    let rows: Vec<(Id, egui::Rect)> = ctx
        .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
        .unwrap_or_default()
        .into_iter()
        .filter(|reg| {
            reg.frame == frame
                && reg.margin_top == 4.0
                && reg.margin_bottom == 4.0
                && (reg.rect.left() - out.inner_rect.left()).abs() < 1.0
        })
        .map(|reg| (reg.id, reg.rect))
        .collect();
    if !rows.is_empty() {
        s.rows = rows;
    }
    // Wheel over the panel belongs to the menu even at
    // the scroll limits; do not leak it to the document.
    if pointer.is_some_and(|pos| out.inner_rect.contains(pos)) {
        ctx.input_mut(|i| {
            i.smooth_scroll_delta.y = 0.0;
            i.events
                .retain(|e| !matches!(e, egui::Event::MouseWheel { .. }));
        });
    }
    // Arrow strips overlaid on the viewport edges.
    let (top_arrow, bottom_arrow) = menu_scroll_arrows(
        out.inner_rect,
        s.offset,
        min_offset,
        max_offset,
    );
    for (rect, down) in [(top_arrow, false), (bottom_arrow, true)] {
        let Some(rect) = rect else { continue };
        let resp = ui.interact(
            rect,
            Id::new(if down {
                "openmd-paragraph-scroll-down"
            } else {
                "openmd-paragraph-scroll-up"
            }),
            Sense::click(),
        );
        register_menu_rect(ui, &resp, rect);
        if resp.clicked() {
            // Click nudges by at most half the travel
            // (see `menu_scroll_click_offset`); hover
            // (above) is the fine control, as in Typora.
            // egui menus close on any click
            // (CloseOnClick), so ask `show_menu_bar` to
            // reopen this menu next frame — the close
            // only takes effect then, so there is no
            // flicker and the scroll offset carries
            // over. Record a swallow rect at the strip
            // and hold hover scroll in the edge zone:
            // if this click reached the end and the
            // arrow vanishes, further clicks at the
            // same spot are swallowed instead of
            // activating the revealed row, until the
            // pointer leaves and re-aims (dyn8 review
            // P2-3).
            s.offset = menu_scroll_click_offset(
                s.offset,
                out.inner_rect.height(),
                min_offset,
                max_offset,
                st.row_h,
                down,
            );
            if !s.swallow.contains(&rect) {
                s.swallow.push(rect);
            }
            s.hover_hold = Some(if down {
                egui::Rect::from_min_size(
                    Pos2::new(
                        out.inner_rect.left(),
                        out.inner_rect.bottom() - MENU_SCROLL_BOTTOM_ZONE_H,
                    ),
                    egui::vec2(out.inner_rect.width(), MENU_SCROLL_BOTTOM_ZONE_H),
                )
            } else {
                rect
            });
            ctx.data_mut(|d| {
                d.insert_temp(Id::new("openmd-paragraph-menu-reopen"), frame)
            });
            ctx.request_repaint();
        }
        let painter = ui.painter();
        painter.rect_filled(
            rect,
            0.0,
            Color32::from_rgba_unmultiplied(st.bg.r(), st.bg.g(), st.bg.b(), 242),
        );
        let c = rect.center();
        let (tip, base) = if down { (3.0, -3.0) } else { (-3.0, 3.0) };
        painter.add(egui::Shape::convex_polygon(
            vec![
                Pos2::new(c.x - 5.0, c.y + base),
                Pos2::new(c.x + 5.0, c.y + base),
                Pos2::new(c.x, c.y + tip),
            ],
            st.muted,
            Stroke::NONE,
        ));
    }
    // Rows under an arrow strip must not take the
    // pointer (see `row`): publish the strips for the
    // next frame's row pass, with the measured
    // viewport replacing the predicted one.
    publish(&ctx, &s, out.inner_rect, top_arrow, bottom_arrow);
    ctx.data_mut(|d| {
        d.insert_temp(paragraph_scroll_id(), s);
    });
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
            // No check gutter here: Typora's labels sit
            // ~23px from the edge and the panel measures
            // ~152px in zh (R12 D-138), not the gutter
            // width R5 inferred.
            let st3 = st.adaptive(22.0, 18.0);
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
        app.insert_footnote();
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
    register_menu_rect(ui, &resp, rect);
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
    // 1px under each icon row (was 2): with the bottom
    // pixel below, the blank panel lands on Typora's
    // 190px instead of 194 (R18 D-141).
    ui.add_space(1.0);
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

/// The right-click menu, following Typora's custom popup: an icon
/// row (cut/copy/paste/delete), Copy / Paste As, a format button
/// grid, then Paragraph/Table + Insert submenus. Code blocks and
/// images get their Typora variants. `idx` is the right-clicked
/// block (already retargeted by the caller).
pub(crate) fn context_menu(app: &mut OpenMdApp, ui: &mut Ui, idx: usize) {
    menu_keyboard_fallback(ui.ctx());
    // Mark a context menu as open this frame so
    // press-to-close (D-179) applies to it, and register
    // its popup id for the targeted close.
    register_ctx_popup(ui);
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
    // Image menu only for the image actually right-clicked
    // (R4-03): the render/blank routes sync the target (and
    // the selection) at click time, covering inline, quote,
    // list and table images the old `source.starts_with("![")`
    // test missed. Without a recorded decision for this
    // block (blank-area menu on the last block), a
    // sole-image block still counts — and syncs, so its
    // items cannot act on a previously selected image.
    let is_image = if app.ctx_image_decision_block == Some(idx) {
        app.ctx_image_target
            .as_ref()
            .is_some_and(|(bidx, _, _)| *bidx == idx)
    } else {
        app.sync_ctx_image_target(idx, None)
    };
    // "Search with Google" row (R14 D-141/D-189): Typora's
    // selection menu is 226x233 — this row plus a separator
    // band over the blank-area menu's 226x190 — where the
    // R12 reading (selection menu = blank menu) had removed
    // it. Only with a real selection (D-100), using the
    // configured search service.
    // Cheap has-selection check per frame; rendering the
    // selection's plain text (full document for select-all)
    // every frame the menu is open was the expensive part.
    // The query is computed and truncated only on click.
    if app.has_selection() {
        let service = crate::menu_ops::search_service_name(&app.config.search_service);
        let label = app.tf("ctx.search_web", &[&service]);
        if row(ui, &st, k, w, Row::new(&label)).clicked() {
            if let Some(query) = app.selection_plain_text() {
                let query = crate::menu_ops::truncate_search_query(&query);
                if !query.is_empty() {
                    let url =
                        crate::menu_ops::search_url(&app.config.search_service, &query);
                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                }
            }
            ui.close();
            return;
        }
        // Typora's search row + separator band adds 43px
        // over the blank menu (233 vs 190, R18); the 28px
        // row takes a 15px band.
        sep_h(ui, &st, k, w, 15.0);
    }
    if is_image {
        // Typora's image context menu (R15 D-202): a
        // seven-item image group above the icon row, then
        // Copy Image / Copy-Paste As / Save Image As below
        // it — ours had only two items (~255px vs ~440px).
        // Same actions as Format > Image.
        if row(ui, &st, k, w, Row::new(&app.t("fmt.image_open_location"))).clicked() {
            let ctx = ui.ctx().clone();
            app.image_open_location(&ctx);
            ui.close();
        }
        if row(ui, &st, k, w, Row::new(&app.t("fmt.image_copy_to"))).clicked() {
            app.image_transfer_dialog(true, false);
            ui.close();
        }
        if row(ui, &st, k, w, Row::new(&app.t("fmt.image_move_to"))).clicked() {
            app.image_move_dialog();
            ui.close();
        }
        if row(ui, &st, k, w, Row::new(&app.t("fmt.image_upload"))).clicked() {
            app.image_upload_current();
            ui.close();
        }
        submenu(ui, &st, k, w, &app.t("fmt.image_zoom"), |ui| {
            let (k, w) = ("ctx-image-zoom", CTX_MENU_W);
            for pct in [25u32, 33, 50, 67, 80, 100, 150, 200] {
                if row(ui, &st, k, w, Row::new(&format!("{pct}%"))).clicked() {
                    app.image_zoom(Some(pct));
                    ui.close();
                }
            }
        });
        submenu(ui, &st, k, w, &app.t("fmt.image_convert"), |ui| {
            let (k, w) = ("ctx-image-convert", CTX_MENU_W);
            if row(ui, &st, k, w, Row::new(&app.t("fmt.image_convert_md"))).clicked() {
                app.image_convert_syntax(false);
                ui.close();
            }
            if row(ui, &st, k, w, Row::new(&app.t("fmt.image_convert_html"))).clicked() {
                app.image_convert_syntax(true);
                ui.close();
            }
        });
        if row(ui, &st, k, w, Row::new(&app.t("fmt.image_delete_file"))).clicked() {
            app.image_delete_file_ask();
            ui.close();
        }
        // Separator band under the image group (R18
        // D-210: Typora's image panel is 455px, top 407 /
        // bottom 861 at a y600 click; ours ran ~12px
        // short and off the window bottom).
        sep(ui, &st, k, w);
    }
    if !app.has_selection() && !is_image {
        // Blank menu: Typora's icon buttons sit 7px below
        // the panel top (599 under the 592 top), ours 5px
        // (4px margin + 1px frame); the selection menu's
        // search row sits 4-5px below its top, so only the
        // blank variant gets the extra 2px (dyn5 D-141).
        ui.add_space(2.0);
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
    if is_image
        && row(ui, &st, k, w, Row::new(&app.t("fmt.image_copy"))).clicked()
    {
        app.image_copy_pixels();
        ui.close();
    }
    submenu(ui, &st, k, w, &app.t("ctx.copy_paste_as"), |ui| {
        copy_paste_items(app, ui, &st);
    });
    if is_image
        && row(ui, &st, k, w, Row::new(&app.t("fmt.image_save_as"))).clicked()
    {
        app.image_save_as_dialog();
        ui.close();
    }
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
    // No extra pixel below the last row: R18 measures
    // Typora's blank panel at 190px (ours was 194 with
    // this and the icon-row spacing above).
}

/// The painted document-scrollbar strips (12 px) for
/// this frame, recorded before the document renders:
/// the overlay bar at the window's right edge by
/// `show_central`, plus the egui-painted source bars
/// (Split source column, virtualized Source/Split)
/// appended by the source editor where their geometry
/// is known (dyn16 review P2-5: those bars recorded
/// nothing, so a bare-track press there fell through
/// to the editor routes). Empty when no handle is
/// painted (content fits), so the edge stays document
/// territory then. A secondary press on a strip is
/// the scrollbar's, not the editor's: Typora shows no
/// context menu (and no floating toolbar) for a
/// bare-track or handle right-click (R27 A: OpenMD
/// popped the editor menu + floating bar, Typora diff
/// was cursor blink only), and the press must not
/// retarget a block or clear the selection either.
/// Both context-menu routes consult this: block rows
/// via `secondary_pressed_on`, blank space via
/// `blank_context_menu`; the editors consult
/// `sbar_strip_pressed` to keep their session.
/// Dismissal of an already-open menu by a press on a
/// strip still works — that path keys on
/// any-press-outside, not on this gate.
fn sbar_strip_id() -> Id {
    Id::new("openmd-sbar-strip")
}

pub(crate) fn note_sbar_strip(ctx: &Context, strip: Option<egui::Rect>) {
    note_sbar_strips(ctx, strip.into_iter().collect());
}

fn sbar_strip_press_id() -> Id {
    Id::new("openmd-sbar-strip-press")
}

/// Remember a press that landed on a strip (and forget
/// it on a press elsewhere): the editor's focus
/// surrender does not always report on the press frame
/// — a fast click can surface `lost_focus` on the
/// release frame, after the press event has left the
/// input queue, where the dyn16 B press-frame check
/// would miss it and commit the session (dyn17 C).
/// `sbar_strip_pressed` therefore also honours a strip
/// press from the last 0.6 s when no fresh press
/// supersedes it.
fn note_sbar_strip_press(ctx: &Context, strips: &[egui::Rect], clear_off_strip: bool) {
    let press = ctx.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::PointerButton {
                pos,
                pressed: true,
                ..
            } => Some((*pos, i.time)),
            _ => None,
        })
    });
    if let Some((pos, time)) = press {
        ctx.data_mut(|d| {
            if strips.iter().any(|strip| strip.contains(pos)) {
                d.insert_temp(sbar_strip_press_id(), time);
            } else if clear_off_strip {
                d.remove::<f64>(sbar_strip_press_id());
            }
        });
    }
}

pub(crate) fn note_sbar_strips(ctx: &Context, strips: Vec<egui::Rect>) {
    // The full strip set for the frame's overlay bar;
    // a press off it supersedes any remembered strip
    // press (an appended source-column strip may still
    // claim the press afterwards, hence no clear there).
    note_sbar_strip_press(ctx, &strips, true);
    ctx.data_mut(|d| d.insert_temp(sbar_strip_id(), strips));
}

/// Append one more painted strip for this frame (the
/// source editor's bar, recorded after `show_central`
/// noted the overlay strip).
pub(crate) fn add_sbar_strip(ctx: &Context, strip: egui::Rect) {
    note_sbar_strip_press(ctx, &[strip], false);
    ctx.data_mut(|d| {
        let mut strips = d
            .get_temp::<Vec<egui::Rect>>(sbar_strip_id())
            .unwrap_or_default();
        strips.push(strip);
        d.insert_temp(sbar_strip_id(), strips);
    });
}

pub(crate) fn pointer_on_sbar_strip(ctx: &Context, pos: Pos2) -> bool {
    ctx.data(|d| d.get_temp::<Vec<egui::Rect>>(sbar_strip_id()))
        .is_some_and(|strips| strips.iter().any(|strip| strip.contains(pos)))
}

/// Did any pointer button press land on the scrollbar
/// strip this frame? Such a press surrenders the block
/// editor's focus in egui (press-elsewhere), and the
/// lost-focus commit then exits the editing session —
/// marker glyphs vanish and the text reflows (dyn16 B
/// probe: 18k diff px). Typora's track/handle press,
/// either button, leaves the session and caret exactly
/// as they were (diff 0), so the editors treat it like
/// the status-cluster press: keep the session, take
/// focus back.
pub(crate) fn sbar_strip_pressed(ctx: &Context) -> bool {
    let (pressed_pos, now, escape) = ctx.input(|i| {
        (
            i.events.iter().find_map(|e| match e {
                egui::Event::PointerButton {
                    pos,
                    pressed: true,
                    ..
                } => Some(*pos),
                _ => None,
            }),
            i.time,
            i.key_pressed(egui::Key::Escape),
        )
    });
    if let Some(pos) = pressed_pos {
        return pointer_on_sbar_strip(ctx, pos);
    }
    // No fresh press: honour a strip press from the
    // last 0.6 s (the release-frame focus surrender,
    // see `note_sbar_strip_press`), consumed once so a
    // later unrelated focus loss is not masked. Escape
    // is the user's own dismissal, never the strip's.
    if escape {
        return false;
    }
    let recent = ctx
        .data(|d| d.get_temp::<f64>(sbar_strip_press_id()))
        .is_some_and(|time| now - time <= 0.6);
    if recent {
        ctx.data_mut(|d| d.remove::<f64>(sbar_strip_press_id()));
    }
    recent
}

/// Did a secondary press land on `resp` this frame?
/// Typora opens its context menu on mouse-down (R17
/// D-141/D-189/D-206: first change 32-39 ms with a
/// 30 ms hold, where egui's `secondary_clicked` waits
/// for the release and read 57-139 ms), so both the
/// popup and the caller's retargeting run on the press.
/// A press on the scrollbar strip never counts (R27).
pub(crate) fn secondary_pressed_on(resp: &Response) -> bool {
    if !resp.contains_pointer() {
        return false;
    }
    let (pressed, pos) = resp.ctx.input(|i| {
        (
            i.pointer.button_pressed(egui::PointerButton::Secondary),
            i.pointer.interact_pos(),
        )
    });
    pressed && !pos.is_some_and(|p| pointer_on_sbar_strip(&resp.ctx, p))
}

/// Panel position for a document context menu (D-210,
/// R18): 1px left of the click and `dy` above it (blank
/// -8, selection -12, block/image -15, measured R18),
/// clamped so the whole panel stays visible: Typora's
/// image menu clicked at y600 sits at top 407 / bottom
/// 861 (last pixel row) in a 900px window, i.e. the
/// panel's bottom edge clamps to 38px above the window
/// bottom instead of running off it (ours ran past 900
/// and was clipped, R18 D-210). Returns the position
/// and whether clamping moved it.
pub(crate) fn ctx_panel_pos(
    click: Pos2,
    dy: f32,
    size: egui::Vec2,
    screen: egui::Rect,
) -> (Pos2, bool) {
    let desired = click + egui::vec2(-1.0, dy);
    let x = desired
        .x
        .min(screen.right() - size.x)
        .max(screen.left());
    let max_bottom = screen.bottom() - 38.0;
    let (y, clamped) = if desired.y + size.y > max_bottom {
        ((max_bottom - size.y).max(screen.top()), true)
    } else {
        (desired.y.max(screen.top()), false)
    };
    (Pos2::new(x, y), clamped)
}

/// Anchor offset / expected height for the context-menu
/// variant about to open on block `idx`, mirroring what
/// `context_menu` (or the spell menu) will actually
/// paint so the first frame already clamps correctly
/// near the bottom edge (dyn7 review P2: the old
/// selection/image/plain split under-estimated every
/// combined variant, so the panel overflowed on frame
/// one and jumped up on frame two). R18 measurements:
/// plain panel 190px, selection search band +43
/// (233px), image group +265 (455px) — the two stack
/// (selection over a sole-image block is ~498px, the
/// image decision falling back to the sole image just
/// as `context_menu` does). Code/diagram swaps the
/// format icon row for a Copy Code row (+3); table
/// swaps the paragraph submenu for the table submenu
/// at the same height. The spell menu replaces the
/// context menu entirely: suggestion rows (or one
/// disabled no-suggestions row) + separator + two
/// rows at 28px, plus frame overhead. `plain_dy` is
/// the route's no-selection anchor (block -15, blank
/// area -8); selection anchors at -12, image/spell
/// at -15.
pub(crate) fn ctx_variant(app: &OpenMdApp, idx: usize, plain_dy: f32) -> (f32, f32) {
    use openmd_markdown::BlockKind;
    let block = app.parsed.blocks.get(idx);
    let is_table = block.is_some_and(|b| matches!(b.kind, BlockKind::Table));
    // Spell menu wins over the context menu whenever
    // there is no document selection (render route);
    // table blocks never show it.
    if !is_table
        && app.doc_sel_range().is_none()
        && app
            .spell_menu_target
            .as_ref()
            .is_some_and(|(bidx, _, _, _)| *bidx == idx)
    {
        let rows = app.spell_menu_suggestions.max(1) as f32;
        return (-15.0, 78.0 + 28.0 * rows);
    }
    let is_code = block.is_some_and(|b| {
        matches!(
            b.kind,
            BlockKind::CodeBlock { .. } | BlockKind::Diagram { .. }
        )
    });
    let is_image = if app.ctx_image_decision_block == Some(idx) {
        app.ctx_image_target
            .as_ref()
            .is_some_and(|(bidx, _, _)| *bidx == idx)
    } else {
        block.is_some_and(|b| crate::menu_ops::sole_block_image(b).is_some())
    };
    // `has_selection` is the search-row gate in
    // `context_menu` (document / editor / source /
    // select-all), not just the document selection.
    let selection = app.has_selection();
    let mut height = 190.0;
    if is_image {
        height += 265.0;
    }
    if is_code {
        height += 3.0;
    }
    if selection {
        height += 43.0;
    }
    let dy = if selection {
        -12.0
    } else if is_image {
        -15.0
    } else {
        plain_dy
    };
    (dy, height)
}

/// Pointer position where the current context menu was
/// opened by secondary press. A clamped panel can put a
/// submenu row under the stationary click point (R18
/// D-210: the click sat on 缩放图片 and its submenu
/// auto-expanded after the hover delay; Typora's panel
/// at the same anchor does not expand until the pointer
/// moves). Submenu dwell in context menus is suppressed
/// while the pointer stays at the opening point; the
/// first real move clears the suppression for good.
fn ctx_open_pos_id() -> Id {
    Id::new("openmd-ctx-open-pos")
}

pub(crate) fn note_ctx_open(ctx: &Context, pos: Pos2) {
    ctx.data_mut(|d| d.insert_temp(ctx_open_pos_id(), pos));
}

fn ctx_hover_suppressed(ctx: &Context, pointer: Option<Pos2>) -> bool {
    let Some(open_pos) = ctx.data(|d| d.get_temp::<Pos2>(ctx_open_pos_id())) else {
        return false;
    };
    match pointer {
        Some(pos) if pos.distance(open_pos) > 3.0 => {
            ctx.data_mut(|d| d.remove::<Pos2>(ctx_open_pos_id()));
            false
        }
        _ => true,
    }
}

/// Document context-menu popup anchored like Typora's
/// (see `ctx_panel_pos`). egui's
/// `Response::context_menu` anchors the panel at the
/// click point itself and opens on release; this opens
/// on the secondary press (see `secondary_pressed_on`)
/// with the click remembered from that press. `est_h`
/// is the expected panel height for the variant (see
/// `ctx_variant`) so the first frame already clamps
/// correctly; the measured height replaces it from
/// the second frame on.
///
/// Close behaviour must be `IgnoreClicks`: egui's
/// default `CloseOnClick` closes the popup on *any*
/// click completing after the opening frame — including
/// the secondary release that completes the very
/// right-click that opened it on press (dyn6). A short
/// hold (30ms + frame load) therefore opened the menu
/// on the press frame and closed it again on the
/// release frame, 9/9 in R18, while a long hold checked
/// mid-hold looked fine and the blank-area menu (custom
/// Area, press-to-close only) was immune. Dismissal is
/// owned by press-to-close (D-179), row activation
/// (`ui.close()`) and Escape, as in Typora.
pub(crate) fn context_popup(
    resp: &Response,
    dy: f32,
    est_h: f32,
    content: impl FnOnce(&mut Ui),
) {
    // (click, measured panel rect)
    type CtxState = (Pos2, egui::Rect);
    let anchor_id = resp.id.with("popup").with("ctx-anchor");
    let pressed = secondary_pressed_on(resp);
    if pressed {
        if let Some(pos) = resp.ctx.input(|i| i.pointer.interact_pos()) {
            let size = resp
                .ctx
                .data(|d| d.get_temp::<CtxState>(anchor_id))
                .map(|(_, rect)| rect.size())
                .filter(|size| (size.y - est_h).abs() < 20.0)
                .unwrap_or(egui::vec2(226.0, est_h));
            let rect = egui::Rect::from_min_size(pos, size);
            resp.ctx.data_mut(|d| {
                d.insert_temp(anchor_id, (pos, rect));
            });
            note_ctx_open(&resp.ctx, pos);
        }
    }
    let (click, prev_rect) = resp
        .ctx
        .data(|d| d.get_temp::<CtxState>(anchor_id))
        .unwrap_or((
            resp.rect.min,
            egui::Rect::from_min_size(resp.rect.min, egui::vec2(226.0, est_h)),
        ));
    let size = prev_rect.size();
    // Dismissal fallback for IgnoreClicks: a press
    // (either button) outside the panel and its
    // submenus closes it — press-to-close in the menu
    // bar covers the primary case when the bar is
    // visible, but not secondary presses on another
    // block or an auto-hidden bar. The opening
    // secondary press itself is exempt.
    if !pressed
        && egui::Popup::is_id_open(&resp.ctx, resp.id.with("popup"))
        && resp.ctx.input(|i| i.pointer.any_pressed())
        && resp
            .ctx
            .input(|i| i.pointer.interact_pos())
            .is_some_and(|pos| {
                !prev_rect.contains(pos) && !press_inside_menu(&resp.ctx, pos)
            })
    {
        egui::Popup::close_id(&resp.ctx, resp.id.with("popup"));
    }
    let screen = resp.ctx.screen_rect();
    let (anchor, _clamped) = ctx_panel_pos(click, dy, size, screen);
    let inner = egui::Popup::menu(resp)
        .open_memory(if pressed {
            Some(egui::SetOpenCommand::Bool(true))
        } else if resp.clicked() {
            Some(egui::SetOpenCommand::Bool(false))
        } else {
            None
        })
        .close_behavior(egui::PopupCloseBehavior::IgnoreClicks)
        .anchor(anchor)
        .align_alternatives(&[])
        .show(content);
    if let Some(inner) = inner {
        let measured = inner.response.rect.size();
        if inner.response.rect != prev_rect {
            resp.ctx.data_mut(|d| {
                d.insert_temp(anchor_id, (click, inner.response.rect));
            });
            if (measured.y - size.y).abs() > 0.5 {
                resp.ctx.request_repaint();
            }
        }
    }
}

/// Blank-area right-click menu (R12 D-141): Typora shows
/// the same rich 226x190 context menu on empty document
/// space (acting on the last block, caret at the document
/// end); OpenMD showed nothing because only block rows
/// owned a context menu. Called after the document
/// renders, with the central rect: a secondary click that
/// no block claimed (no popup opened this frame) opens
/// the menu here; a secondary click while a menu from a
/// previous frame is up reopens it at the new position.
/// State lives in egui temp data: (position, block idx,
/// opened frame, popup-was-open-last-frame).
pub(crate) fn blank_context_menu(app: &mut OpenMdApp, ui: &mut Ui, central: egui::Rect) {
    let ctx = ui.ctx().clone();
    let state_id = Id::new("openmd-blank-ctx");
    let frame = ctx.cumulative_frame_nr();
    let (mut state, was_open) = ctx
        .data(|d| {
            d.get_temp::<(Option<(Pos2, usize, u64, Option<egui::Rect>)>, bool)>(state_id)
        })
        .unwrap_or((None, false));
    let popup_open = egui::Popup::is_any_open(&ctx);
    let (secondary, pos) = ctx.input(|i| {
        (
            i.pointer.button_pressed(egui::PointerButton::Secondary),
            i.pointer.interact_pos(),
        )
    });
    // `inner_click` is set by the block rows when they
    // claim a secondary click (their own context menu);
    // only unclaimed clicks on blank space land here.
    let reopen = state.as_ref().is_some_and(|(_, _, _, rect)| {
        pos.is_some_and(|p| rect.is_some_and(|r| !r.contains(p)))
    });
    if secondary
        && pos.is_some_and(|p| {
            central.contains(p) && !pointer_on_sbar_strip(&ctx, p)
        })
        && !app.inner_click
        && (state.is_none() || reopen)
        && (!popup_open || was_open || reopen)
    {
        let pos = pos.unwrap();
        // Outside the selection this drops it, like a block
        // right-click; the menu then acts on the last block.
        let off = app.hit_test_offset(ui, pos);
        app.clear_doc_sel_for_context_menu(off);
        // An unclaimed click on a painted image (Split
        // preview, inline/quote/list image whose row did
        // not claim it) opens that image's menu bound to
        // it, not the last block's (R4-03).
        let image_hit = if app.doc_sel_range().is_none() {
            app.images.image_at_pos(pos)
        } else {
            None
        };
        let last = app.parsed.blocks.len().saturating_sub(1);
        let idx = if let Some((bidx, _, _)) = image_hit {
            if !app.parsed.blocks.is_empty() {
                app.retarget_block(bidx).unwrap_or(bidx)
            } else {
                bidx
            }
        } else if app.doc_sel_range().is_none() && !app.parsed.blocks.is_empty() {
            app.retarget_block(last).unwrap_or(last)
        } else {
            last
        };
        if app.doc_sel_range().is_none() {
            // Fresh decision for this click: a stale target
            // from an earlier right-click must not leak in.
            // A retarget commit may have shifted offsets, so
            // only trust the painted rect when the block
            // index survived it.
            let hit_pos = image_hit
                .as_ref()
                .filter(|(bidx, _, _)| *bidx == idx)
                .map(|_| pos);
            if image_hit.is_some() {
                app.sync_ctx_image_target(idx, hit_pos);
            } else {
                app.ctx_image_target = None;
                app.ctx_image_decision_block = None;
            }
        } else {
            // Selection menu: no stale image target.
            app.ctx_image_target = None;
            app.ctx_image_decision_block = None;
        }
        if popup_open {
            // Reopening the blank menu dismisses the menu
            // popups it replaces, not unrelated popups.
            for id in &app.menu_button_ids {
                egui::Popup::close_id(&ctx, id.with("popup"));
            }
            for id in known_ctx_popup_ids(&ctx) {
                egui::Popup::close_id(&ctx, id);
            }
        }
        note_ctx_open(&ctx, pos);
        state = Some((pos, idx, frame, None));
    }
    if let Some((click, idx, opened, prev_rect)) = state {
        // R18 anchors: blank panel top 8px above the
        // click (592 under a y600 click, 226x190),
        // selection 12px, image 15px clamped to a bottom
        // edge 38px above the window bottom (D-210; see
        // `ctx_panel_pos`). Variant heights (selection /
        // image / code / table stacks) come from
        // `ctx_variant`, shared with the block route.
        let (dy, est_h) = ctx_variant(app, idx, -8.0);
        let size = prev_rect
            .map(|r| r.size())
            .filter(|size| (size.y - est_h).abs() < 20.0)
            .unwrap_or(egui::vec2(226.0, est_h));
        let screen = ctx.screen_rect();
        let (pos, _clamped) = ctx_panel_pos(click, dy, size, screen);
        let area = with_instant_menus(&ctx, || {
            egui::Area::new(Id::new("openmd-blank-ctx-area"))
                .order(egui::Order::Foreground)
                .fixed_pos(pos)
                .fade_in(false)
                .show(&ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        context_menu(app, ui, idx);
                    });
                })
        });
        // Dismiss on mouse-down outside, like Typora
        // (D-179), not on release.
        let clicked_outside = frame > opened
            && ctx.input(|i| i.pointer.any_pressed())
            && ctx
                .input(|i| i.pointer.interact_pos())
                .is_some_and(|p| {
                !area.response.rect.contains(p) && !press_inside_menu(&ctx, p)
            });
        if area.response.should_close()
            || clicked_outside
            || ctx.input(|i| i.key_pressed(egui::Key::Escape))
        {
            state = None;
        } else if let Some((_, _, _, rect)) = &mut state {
            *rect = Some(area.response.rect);
        }
    }
    // Read before `data_mut`: `is_any_open` takes the same
    // data lock and deadlocks inside the closure (F-30).
    let popup_open_now = egui::Popup::is_any_open(&ctx);
    ctx.data_mut(|d| {
        d.insert_temp(state_id, (state, popup_open_now));
    });
}

/// Table toolbar ⋮ menu (D-42): same item list as the table
/// context submenu, in context-menu style.
pub(crate) fn table_toolbar_menu(app: &mut OpenMdApp, ui: &mut Ui, idx: usize) {
    // Press-to-close + press swallow apply here too: the
    // menu-bar stage records the dismissal, this panel
    // closes itself on the same press (render.rs).
    register_ctx_popup(ui);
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
    fn dyn16_review_sbar_strips_cover_source_bars() {
        // P2-5: Split has two painted bars (source
        // column + preview edge) and virtual Source
        // records its egui bar where the overlay strip
        // was `None`; every strip must gate the
        // context-menu routes and the editors'
        // session preservation, not just the first.
        let ctx = egui::Context::default();
        let preview_strip = egui::Rect::from_min_max(
            egui::pos2(1388.0, 28.0),
            egui::pos2(1400.0, 900.0),
        );
        let source_strip = egui::Rect::from_min_max(
            egui::pos2(688.0, 36.0),
            egui::pos2(700.0, 844.0),
        );
        let press = |x: f32, y: f32| {
            let pos = egui::pos2(x, y);
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Secondary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        let frame = |events: Vec<egui::Event>, record: bool| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1400.0, 900.0),
                )),
                events,
                ..Default::default()
            };
            let claimed = std::rc::Rc::new(std::cell::Cell::new(false));
            let claimed2 = claimed.clone();
            let strip_pressed = std::rc::Rc::new(std::cell::Cell::new(false));
            let strip_pressed2 = strip_pressed.clone();
            let _ = ctx.run(input, |ctx| {
                if record {
                    // show_central notes the overlay strip;
                    // the source editor appends its bar.
                    super::note_sbar_strip(ctx, Some(preview_strip));
                    super::add_sbar_strip(ctx, source_strip);
                }
                strip_pressed2.set(super::sbar_strip_pressed(ctx));
                egui::CentralPanel::default().show(ctx, |ui| {
                    let rect = ui.available_rect_before_wrap();
                    let resp = ui.interact(
                        rect,
                        egui::Id::new("dyn16-review-probe-block"),
                        egui::Sense::click(),
                    );
                    if super::secondary_pressed_on(&resp) {
                        claimed2.set(true);
                    }
                });
            });
            (claimed.get(), strip_pressed.get())
        };
        // Bare-track right-click on either bar: no menu
        // claim, and the press reads as a strip press
        // (editors keep their session).
        for (x, y) in [(1395.0, 500.0), (695.0, 500.0)] {
            let (claimed, strip_pressed) = frame(press(x, y), true);
            assert!(!claimed, "strip press at x{x} not claimed");
            assert!(strip_pressed, "strip press at x{x} preserves session");
        }
        // Document territory between the bars still
        // claims the press.
        let (claimed, strip_pressed) = frame(press(680.0, 500.0), true);
        assert!(claimed, "document press still claimed");
        assert!(!strip_pressed);
        // Virtual Source: overlay records `None`, the
        // editor appends its bar — covered the same.
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 900.0),
            )),
            events: press(1395.0, 500.0),
            ..Default::default()
        };
        let covered = std::rc::Rc::new(std::cell::Cell::new(false));
        let covered2 = covered.clone();
        let _ = ctx.run(input, |ctx| {
            super::note_sbar_strip(ctx, None);
            super::add_sbar_strip(ctx, preview_strip);
            covered2.set(super::sbar_strip_pressed(ctx));
        });
        assert!(covered.get(), "virtual source bar covered");
    }

    #[test]
    fn dyn17c_sbar_strip_press_remembered_for_release_frame() {
        // R28: a fast bare-track right-click reported
        // the editor's lost_focus on the release frame,
        // after the press event had left the queue; the
        // press-frame-only check missed it, the session
        // committed, and the selection highlight changed
        // colour (6182 px, Typora diff 0). The strip
        // press is remembered for 0.6 s, consumed once,
        // superseded by a document press, and never
        // masks Escape.
        let ctx = egui::Context::default();
        let strip = egui::Rect::from_min_max(
            egui::pos2(1388.0, 28.0),
            egui::pos2(1400.0, 900.0),
        );
        let press = |x: f32| {
            vec![egui::Event::PointerButton {
                pos: egui::pos2(x, 500.0),
                button: egui::PointerButton::Secondary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        let frame = |time: f64, events: Vec<egui::Event>, check: bool| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1400.0, 900.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let seen = std::rc::Rc::new(std::cell::Cell::new(false));
            let seen2 = seen.clone();
            let _ = ctx.run(input, |ctx| {
                super::note_sbar_strip(ctx, Some(strip));
                if check {
                    seen2.set(super::sbar_strip_pressed(ctx));
                }
            });
            seen.get()
        };
        // Press frame (editor still focused, no check),
        // then the release frame reports the surrender.
        frame(1.0, press(1395.0), false);
        assert!(frame(1.05, vec![], true), "release frame honours strip press");
        assert!(!frame(1.10, vec![], true), "remembered press consumed once");
        // Expired memory does not mask a later loss.
        frame(2.0, press(1395.0), false);
        assert!(!frame(2.8, vec![], true), "strip press memory expires");
        // A document press supersedes the memory.
        frame(3.0, press(1395.0), false);
        assert!(!frame(3.1, press(700.0), true), "document press supersedes");
        assert!(!frame(3.15, vec![], true), "memory cleared by document press");
        // Escape is never the strip's.
        frame(4.0, press(1395.0), false);
        let escape = vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }];
        assert!(!frame(4.1, escape, true), "Escape not masked");
    }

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
        // Keyboard focus inside + pointer settled on a
        // plain sibling row past the close delay: closes
        // (focus used to hold it open indefinitely).
        assert!(!d(true, false, false, false, true, true, false, false, false));
        // Same, but within the grace (recent keyboard
        // navigation renews it): stays.
        assert!(d(true, false, false, false, true, true, false, true, false));
        // Focus inside + pointer outside the parent menu:
        // keyboard navigation is undisturbed.
        assert!(d(true, false, false, false, true, false, false, false, false));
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

    #[test]
    fn press_inside_menu_covers_panel_padding() {
        // The breathing strip above (4px, R14 D-191) and
        // below (2px) the rows is panel, not a dismissal
        // press; beyond it, or beside the panel, is outside.
        let ctx = egui::Context::default();
        let frame = ctx.cumulative_frame_nr();
        let reg = |parent: &str, rect: egui::Rect| MenuRowReg {
            id: egui::Id::new(("row", parent, rect.top() as i32)),
            parent: egui::Id::new(parent),
            ancestors: if parent == "file" {
                Vec::new()
            } else if parent == "ctx" {
                vec![egui::Id::new("ctx-panel")]
            } else {
                vec![egui::Id::new("image-row")]
            },
            enabled: true,
            submenu: false,
            rect,
            clip: rect,
            prev_rect: None,
            frame,
            // Top-level 4/2, submenu 2/2, context 4/4.
            margin_top: if parent == "zoom" { 2.0 } else { 4.0 },
            margin_bottom: if parent == "ctx" { 4.0 } else { 2.0 },
        };
        ctx.data_mut(|d| {
            d.insert_temp(
                menu_rows_id(),
                vec![
                    reg("file", egui::Rect::from_min_max(egui::pos2(0.0, 32.0), egui::pos2(267.0, 64.0))),
                    reg("file", egui::Rect::from_min_max(egui::pos2(0.0, 64.0), egui::pos2(267.0, 96.0))),
                    // A second level far right: the union
                    // must not span the gap between panels.
                    reg("zoom", egui::Rect::from_min_max(egui::pos2(600.0, 32.0), egui::pos2(690.0, 64.0))),
                    // Document context panel: 4px bottom strip.
                    reg("ctx", egui::Rect::from_min_max(egui::pos2(800.0, 32.0), egui::pos2(1026.0, 64.0))),
                ],
            )
        });
        assert!(press_inside_menu(&ctx, egui::pos2(100.0, 29.0)), "top padding");
        assert!(press_inside_menu(&ctx, egui::pos2(100.0, 97.5)), "bottom padding");
        assert!(!press_inside_menu(&ctx, egui::pos2(100.0, 27.0)), "above panel");
        assert!(!press_inside_menu(&ctx, egui::pos2(100.0, 99.0)), "below panel");
        assert!(!press_inside_menu(&ctx, egui::pos2(400.0, 45.0)), "gap between panels");
        assert!(!press_inside_menu(&ctx, egui::pos2(640.0, 29.0)), "submenu top strip is 2px");
        assert!(press_inside_menu(&ctx, egui::pos2(640.0, 30.5)), "submenu padding");
        assert!(press_inside_menu(&ctx, egui::pos2(900.0, 67.5)), "context bottom strip is 4px");
        assert!(!press_inside_menu(&ctx, egui::pos2(900.0, 69.0)), "below context panel");
    }

    #[test]
    fn submenu_sibling_close_waits_350ms_from_leaving() {
        // R13 D-175 / R18: settling on a sibling row closes
        // the submenu ~350ms after the pointer leaves it
        // (411ms end-to-end in Typora), even
        // when the last frame inside was long ago (reactive
        // repainting made the old deadline stale, so the
        // close was effectively instant).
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
            dark: false,
            adaptive: false,
        };
        let run_frame = |time: f64, x: f32, y: f32| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                time: Some(time),
                events: vec![egui::Event::PointerMoved(egui::pos2(x, y))],
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    submenu(ui, &st, "fmt", 267.0, "Image", |ui| {
                        row(ui, &st, "img", 267.0, Row::new("Insert"));
                    });
                    row(ui, &st, "fmt", 267.0, Row::new("Print"));
                });
            });
        };
        let popup_open = |ctx: &egui::Context| {
            let frame = ctx.cumulative_frame_nr();
            ctx.data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                .unwrap_or_default()
                .iter()
                .any(|r| r.frame + 1 >= frame && r.ancestors.len() == 1)
        };
        // Hover the submenu row and dwell past the flyout
        // delay; then no frames for seconds (idle). The
        // dwell starts on the move onto the row (R24),
        // so the pointer starts elsewhere.
        run_frame(-0.1, 600.0, 500.0);
        run_frame(0.0, 100.0, 24.0);
        run_frame(0.45, 100.0, 24.0);
        assert!(popup_open(&ctx), "submenu flew out");
        // Warp to the sibling row at t=5: still open at
        // +200ms, closed by +500ms.
        run_frame(5.0, 100.0, 56.0);
        run_frame(5.2, 100.0, 56.0);
        assert!(popup_open(&ctx), "close delay not yet elapsed");
        run_frame(5.5, 100.0, 56.0);
        assert!(!popup_open(&ctx), "submenu closed after ~400ms");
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
            dark: false,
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
        // Image row: panel margin 8 + 267x32 row. Submenus
        // fly out after the 400ms hover delay (R12 D-140),
        // so each level dwells before the next hover. The
        // dwell starts on the move onto the row (R24).
        run_frame(-0.1, hover(600.0, 500.0));
        run_frame(0.0, hover(100.0, 24.0));
        run_frame(0.45, hover(100.0, 24.0));
        // Image popup at x=276: Insert row, then Zoom row.
        run_frame(0.55, hover(400.0, 56.0));
        run_frame(1.0, hover(400.0, 56.0));
        // Zoom popup at x=544: 25% row, then 50% row. Moving
        // into it closed both levels before F-40.
        run_frame(1.1, hover(600.0, 88.0));
        run_frame(1.2, hover(600.0, 88.0));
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
            1.3,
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
            dark: false,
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
        // 400ms flyout delay per level (R12 D-140); the
        // dwell starts on the move onto the row (R24).
        run_frame(-0.1, hover(600.0, 500.0));
        run_frame(0.0, hover(100.0, 24.0));
        run_frame(0.45, hover(100.0, 24.0));
        run_frame(0.55, hover(400.0, 58.0));
        run_frame(1.0, hover(400.0, 58.0));
        assert_eq!(third_level_rows(&ctx), 2, "Zoom popup open");
        // Slow diagonal across the Convert row: 0.25s per
        // step, 1.25s total, well past the 0.45s delay.
        let mut t = 1.0;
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
            dark: false,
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
        // 400ms flyout delay per level (R12 D-140); the
        // dwell starts on the move onto the row (R24).
        run_frame(-0.1, hover(600.0, 500.0));
        run_frame(0.0, hover(100.0, 24.0));
        run_frame(0.45, hover(100.0, 24.0));
        run_frame(0.55, hover(400.0, 58.0));
        run_frame(1.0, hover(400.0, 58.0));
        assert_eq!(third_level_rows(&ctx), 2, "Zoom popup open");
        // Sit on the shared boundary, then diagonal slowly
        // across Convert to 50% (620,90).
        let mut t = 1.0;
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
    fn submenu_flyout_waits_hover_delay() {
        // R12 D-140: row highlights at once, the submenu
        // itself appears only after the dwell
        // (SUBMENU_OPEN_DELAY, 0.36 since R20), then
        // instantly (no fade — `with_instant_menus`).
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
            dark: false,
            adaptive: false,
        };
        let child_rows = |ctx: &egui::Context| {
            let frame = ctx.cumulative_frame_nr();
            ctx.data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                .unwrap_or_default()
                .iter()
                .filter(|r| r.frame + 1 >= frame && r.ancestors.len() == 1)
                .count()
        };
        // The dwell starts on the move onto the row
        // (R24): t=-0.1 rests elsewhere, t=0 arrives.
        for (time, expect) in [(-0.1, 0), (0.0, 0), (0.2, 0), (0.35, 0), (0.37, 1)] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                time: Some(time),
                events: vec![egui::Event::PointerMoved(if time < 0.0 {
                    egui::pos2(600.0, 500.0)
                } else {
                    egui::pos2(100.0, 24.0)
                })],
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    submenu(ui, &st, "fmt", 267.0, "Image", |ui| {
                        row(ui, &st, "img", 267.0, Row::new("Insert"));
                    });
                });
            });
            assert_eq!(child_rows(&ctx), expect, "child rows at t={time}");
        }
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
            dark: false,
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
            dark: false,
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
            dark: false,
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
            dark: false,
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

    /// R13 geometry constants (D-138/D-141/D-156): light
    /// menus are shadowless, so per-menu row widths are
    /// Typora's measured panel widths themselves; context
    /// panel 226 incl. border, zoom third-level floor 89
    /// for an 88px panel (D-27).
    /// R18 regression: a short secondary hold must leave
    /// the context menu open. dyn6 opened on press but
    /// kept egui's default CloseOnClick, so the release
    /// completing the same right-click closed it again
    /// (9/9 fast right-clicks swallowed, selection menu
    /// never seen). Press frame, release 30ms later,
    /// idle frame: still open. Also D-210 clamp anchors.
    #[test]
    fn dyn7_context_popup_survives_short_secondary_hold() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 900.0));
        // Image menu at (700,600): Typora top 407, bottom
        // pixel 861; blank at (700,600): top 592, 190px;
        // selection at (300,93): top 81, 233px.
        assert_eq!(
            ctx_panel_pos(egui::pos2(700.0, 600.0), -15.0, egui::vec2(226.0, 455.0), screen),
            (egui::pos2(699.0, 407.0), true)
        );
        assert_eq!(
            ctx_panel_pos(egui::pos2(700.0, 600.0), -8.0, egui::vec2(226.0, 190.0), screen),
            (egui::pos2(699.0, 592.0), false)
        );
        assert_eq!(
            ctx_panel_pos(egui::pos2(300.0, 93.0), -12.0, egui::vec2(226.0, 233.0), screen),
            (egui::pos2(299.0, 81.0), false)
        );

        let ctx = egui::Context::default();
        let pos = egui::pos2(300.0, 93.0);
        let mut time = 0.0f64;
        let mut frame = |events: Vec<egui::Event>| {
            time += 0.03;
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let rect = egui::Rect::from_min_size(
                        egui::pos2(200.0, 60.0),
                        egui::vec2(600.0, 100.0),
                    );
                    let resp = ui.interact(
                        rect,
                        egui::Id::new("dyn7-probe-block"),
                        egui::Sense::click(),
                    );
                    context_popup(&resp, -12.0, 233.0, |ui| {
                        ui.label("ctx-probe-row");
                    });
                });
            });
            out.shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let button = |pressed: bool| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Secondary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        frame(vec![]);
        frame(button(true)); // press: opens
        frame(button(false)); // release 30ms later: must stay
        let texts = frame(vec![]);
        assert!(
            texts.iter().any(|t| t.contains("ctx-probe-row")),
            "short secondary hold keeps context menu open: {texts:?}"
        );
        assert!(egui::Popup::is_any_open(&ctx), "popup still open after release");
    }

    #[test]
    fn dyn7_ctx_dwell_suppression_does_not_busy_repaint() {
        // D-210 suppression resets hover_since to -1 while
        // the pointer sits at the opening point on a
        // submenu row; the flyout wake-up must not turn
        // that sentinel into request_repaint_after(0)
        // every frame (busy loop while the clamped menu
        // is open). The submenu also stays closed until
        // the pointer moves, then dwells open normally.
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
            font: 13.0,
            row_h: 28.0,
            label_pad: 20.0,
            right_pad: 16.0,
            ctx: true,
            dark: false,
            adaptive: false,
        };
        let pos = egui::pos2(100.0, 22.0);
        note_ctx_open(&ctx, pos);
        // `moved` gates the PointerMoved event: a
        // stationary pointer sends none, and egui itself
        // requests a repaint for the move event, which
        // would mask the busy-loop delay being measured.
        let run_frame = |time: f64, pos: egui::Pos2, moved: bool| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                time: Some(time),
                events: if moved {
                    vec![egui::Event::PointerMoved(pos)]
                } else {
                    Vec::new()
                },
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    submenu(ui, &st, "ctx-menu", CTX_MENU_W, "Zoom", |ui| {
                        row(ui, &st, "ctx-zoom", CTX_MENU_W, Row::new("50%"));
                    });
                });
            });
            out.viewport_output
                .get(&egui::ViewportId::ROOT)
                .expect("root viewport output")
                .repaint_delay
        };
        let popup_open = |ctx: &egui::Context| {
            let frame = ctx.cumulative_frame_nr();
            ctx.data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                .unwrap_or_default()
                .iter()
                .any(|r| r.frame + 1 >= frame && r.ancestors.len() == 1)
        };
        // Stationary at the opening point past the dwell
        // delay: no flyout, and no immediate repaint.
        // Several frames first so egui's own first-frame
        // repaint requests settle out of the measure.
        run_frame(1.0, pos, true);
        for i in 1..5 {
            run_frame(1.0 + i as f64 * 0.1, pos, false);
        }
        let delay = run_frame(1.6, pos, false);
        assert!(!popup_open(&ctx), "suppressed dwell does not fly out");
        assert!(
            delay > std::time::Duration::from_millis(10),
            "no busy repaint while suppressed: {delay:?}"
        );
        // First real move re-arms the dwell.
        run_frame(1.7, pos + egui::vec2(10.0, 0.0), true);
        run_frame(2.2, pos + egui::vec2(10.0, 0.0), false);
        assert!(popup_open(&ctx), "dwell opens after pointer moves");
    }

    #[test]
    fn paragraph_menu_scroll_arrows_and_reveal() {
        // 1400x900 (R21 D-215): the panel clamps to
        // the window top (一级标题 4-35 in the
        // menu-bar band, 二级标题 36-67), viewport
        // 4..896 (892 tall), items 1000 + 5px top
        // pad, offset range 5..113 (108px of travel,
        // as Typora), wheel overshoot to 133.
        let screen =
            egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(1400.0, 900.0));
        let layout = paragraph_layout(screen, 1000.0);
        assert_eq!(layout.panel_top, 0.0);
        assert_eq!(layout.top_pad, MENU_SCROLL_TOP_PAD);
        assert_eq!(layout.viewport_h, 892.0);
        assert_eq!((layout.min_offset, layout.max_offset), (5.0, 113.0));
        assert_eq!(layout.wheel_max, 133.0);
        assert_eq!(layout.bottom_pad, 20.0);
        // Tall window: panel below the bar as usual,
        // no pad, no scroll.
        let tall_screen =
            egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(1400.0, 1100.0));
        let tall_layout = paragraph_layout(tall_screen, 1000.0);
        assert_eq!(tall_layout.panel_top, 32.0);
        assert_eq!(tall_layout.top_pad, 0.0);
        assert_eq!(tall_layout.viewport_h, 1000.0);
        assert_eq!(
            (tall_layout.min_offset, tall_layout.max_offset),
            (0.0, 0.0)
        );
        let vp = egui::Rect::from_min_max(
            Pos2::new(117.0, 4.0),
            Pos2::new(401.0, 896.0),
        );
        // At the opening offset there is no up arrow
        // (一级标题 is fully visible); the bottom
        // strip is the last row slot (864-896),
        // hiding the footnote row behind the blank
        // zone Typora shows below Link Reference.
        let (top, bottom) = menu_scroll_arrows(vp, 5.0, 5.0, 113.0);
        assert!(top.is_none(), "no up arrow at the opening offset");
        let bottom = bottom.expect("down arrow while tail is hidden");
        assert_eq!(bottom.top(), 864.0);
        assert_eq!(bottom.bottom(), 896.0);
        assert_eq!(bottom.height(), MENU_SCROLL_BOTTOM_STRIP_H);
        let (top, bottom) = menu_scroll_arrows(vp, 113.0, 5.0, 113.0);
        assert!(top.is_some() && bottom.is_none(), "scrolled to the end");
        assert_eq!(top.expect("up arrow").top(), 4.0);
        let (top, bottom) = menu_scroll_arrows(vp, 59.0, 5.0, 113.0);
        assert!(top.is_some() && bottom.is_some(), "mid-scroll shows both");
        // No overflow: no arrows.
        assert_eq!(menu_scroll_arrows(vp, 0.0, 0.0, 0.0), (None, None));
        // Reveal (row content tops incl. the 5px pad:
        // 一级 5, 二级 37, 脚注 860, 水平分割线 909,
        // 内容目录 941, YAML 973): 脚注 shifts the
        // content down the 5px pad (offset 5→0,
        // separators +5, R23 D-223); 水平 scrolls to
        // offset 81 (row at 832-863, one slot above
        // the bottom); 内容目录 reaches the end;
        // wrap back to 一级 returns to the opening
        // offset.
        let reveal = |offset, row_top| {
            menu_scroll_reveal(offset, 892.0, row_top, 32.0, 5.0, 113.0)
        };
        assert_eq!(reveal(5.0, 860.0), 0.0);
        assert_eq!(
            reveal(5.0, 828.0),
            5.0,
            "链接引用 above the pad band does not shift"
        );
        assert_eq!(reveal(5.0, 909.0), 81.0);
        assert_eq!(reveal(81.0, 941.0), 113.0);
        assert_eq!(reveal(113.0, 973.0), 113.0);
        assert_eq!(reveal(113.0, 5.0), 5.0);
        assert_eq!(reveal(5.0, 5.0), 5.0);
        assert_eq!(reveal(5.0, 37.0), 5.0);
        // Dyn8 review P2-3: an arrow click pages by at
        // most half the 108px travel, so the bottom
        // arrow survives the first click (a full-viewport
        // page slammed to the end and the second click
        // at the same spot hit the YAML row). The second
        // click reaches the end; up-clicks mirror it and
        // stop at the opening offset. A large overflow
        // still pages by a viewport.
        let one = menu_scroll_click_offset(5.0, 892.0, 5.0, 113.0, 32.0, true);
        assert_eq!(one, 59.0);
        assert!(
            menu_scroll_arrows(vp, one, 5.0, 113.0).1.is_some(),
            "bottom arrow still present after one click"
        );
        assert_eq!(
            menu_scroll_click_offset(one, 892.0, 5.0, 113.0, 32.0, true),
            113.0
        );
        assert_eq!(
            menu_scroll_click_offset(113.0, 892.0, 5.0, 113.0, 32.0, false),
            59.0
        );
        assert_eq!(
            menu_scroll_click_offset(59.0, 892.0, 5.0, 113.0, 32.0, false),
            5.0
        );
        assert_eq!(
            menu_scroll_click_offset(5.0, 400.0, 5.0, 2005.0, 32.0, true),
            373.0,
            "viewport page when overflow is large"
        );
        assert_eq!(
            menu_scroll_click_offset(0.0, 892.0, 0.0, 0.0, 32.0, true),
            0.0,
            "no overflow, no move"
        );
        // Wheel (R21 D-215): one notch (two Line
        // events here) is one 32px row on the grid
        // from the opening offset, overshooting the
        // end once and clamping back on the next
        // notch; up steps mirror it (113→101→69→
        // 37→5). The entry-frame swallow of the
        // first notch is in the body, so 3 notches
        // from a warp-in move 64px and 6 reach the
        // clamped end, as Typora measured.
        assert_eq!(2.0 * MENU_SCROLL_WHEEL_PER_LINE, MENU_SCROLL_WHEEL_STEP);
        let down = |o| menu_wheel_step_down(o, 5.0, 113.0, 133.0);
        assert_eq!(down(5.0), 37.0);
        assert_eq!(down(37.0), 69.0);
        assert_eq!(down(69.0), 101.0);
        assert_eq!(down(101.0), 133.0, "overshoot past the end");
        assert_eq!(down(133.0), 113.0, "next notch clamps back");
        assert_eq!(down(113.0), 113.0, "end stays put");
        let up = |o| menu_wheel_step_up(o, 5.0);
        assert_eq!(up(113.0), 101.0);
        assert_eq!(up(101.0), 69.0);
        assert_eq!(up(69.0), 37.0);
        assert_eq!(up(37.0), 5.0);
        assert_eq!(up(5.0), 5.0);
        assert_eq!(up(133.0), 101.0);
        // First-notch swallow (R22 D-215): the first
        // notch of the open is eaten however long
        // the pointer dwelled inside; later notches
        // are not, and a delta-free frame does not
        // spend it.
        assert!(menu_wheel_first_swallow(false, true));
        assert!(!menu_wheel_first_swallow(true, true));
        assert!(!menu_wheel_first_swallow(false, false));
        // Top strip trigger (R22/R23 D-221): at the
        // end it spans 4..35, so y=35 rests inside it
        // and rolls back to the opening offset while
        // y=36 (egui contains includes the bottom
        // edge, hence 31px not 32) only partially
        // rolls back; y=40/55 on the 24-55 row roll
        // back to offset 101 (row 36-67, aligned to
        // the 32px edge) and stop there.
        let (top, _) = menu_scroll_arrows(vp, 113.0, 5.0, 113.0);
        let top = top.expect("up arrow at the end");
        assert_eq!((top.top(), top.bottom()), (4.0, 35.0));
        assert_eq!(top.height(), MENU_SCROLL_ARROW_H);
        assert!(top.contains(Pos2::new(180.0, 35.0)));
        assert!(!top.contains(Pos2::new(180.0, 36.0)));
        assert_eq!(vp.top() + MENU_SCROLL_TOP_ALIGN_H, 36.0);
        assert_eq!(
            menu_top_partial_rollback(113.0, 24.0, 36.0, 5.0),
            Some(101.0)
        );
        assert_eq!(
            menu_top_partial_rollback(101.0, 36.0, 36.0, 5.0),
            None,
            "aligned row stops the rollback"
        );
        assert_eq!(
            menu_top_partial_rollback(113.0, 56.0, 36.0, 5.0),
            None,
            "row below the strip does not roll back"
        );
        assert_eq!(
            menu_top_partial_rollback(5.0, 4.0, 36.0, 5.0),
            None,
            "opening offset never rolls back"
        );
        // Bottom hover trigger zone is the strip
        // itself (864-896): y862 must not scroll,
        // y868 must (R21 D-215).
        assert_eq!(MENU_SCROLL_BOTTOM_ZONE_H, MENU_SCROLL_BOTTOM_STRIP_H);
        assert_eq!(896.0 - MENU_SCROLL_BOTTOM_ZONE_H, 864.0);
    }

    #[test]
    fn r23_hover_takeover_single_selection() {
        // D-222: only a pointer move onto an enabled,
        // unsuppressed row takes the keyboard
        // selection over; stationary hover must not
        // fight Down navigation, and rows under a
        // scroll-arrow strip / edge suppression keep
        // the selection where it is.
        assert!(menu_hover_takeover(true, true, true, false, false));
        assert!(!menu_hover_takeover(false, true, true, false, false));
        assert!(!menu_hover_takeover(true, false, true, false, false));
        assert!(!menu_hover_takeover(true, true, false, false, false));
        assert!(!menu_hover_takeover(true, true, true, true, false));
        assert!(!menu_hover_takeover(true, true, true, false, true));
    }

    #[test]
    fn r24_selection_clear_and_keyboard_scroll_hold() {
        // Candidates A/B: a pointer move (or leaving
        // the window) onto no enabled row of the level
        // clears the selection; moving onto an enabled
        // row or into the row's own submenu popup
        // keeps it, and a stationary pointer never
        // clears keyboard navigation.
        assert!(menu_selection_clear(true, false, false));
        assert!(!menu_selection_clear(true, true, false));
        assert!(!menu_selection_clear(true, false, true));
        assert!(!menu_selection_clear(false, false, false));
        // Candidate C: the reveal hold lasts while the
        // pointer rests at the spot the keyboard
        // scroll left it, and any real move releases
        // it so the arrow strips work again.
        let at = Pos2::new(180.0, 20.0);
        assert!(menu_keyboard_scroll_held(Some(at), at));
        assert!(menu_keyboard_scroll_held(
            Some(at),
            at + egui::vec2(0.5, 0.5)
        ));
        assert!(!menu_keyboard_scroll_held(
            Some(at),
            at + egui::vec2(2.0, 0.0)
        ));
        assert!(!menu_keyboard_scroll_held(None, at));
        // dyn14-b (R25 A sweep): wheel-then-away
        // retains the band only when a wheel step
        // armed it and the pointer left the viewport
        // directly; moving inside the panel first is
        // the hover/separator clear path (A/B above),
        // and an unarmed move out clears as before.
        assert!(menu_wheel_retain_highlight(true, false));
        assert!(!menu_wheel_retain_highlight(true, true));
        assert!(!menu_wheel_retain_highlight(false, false));
        assert!(!menu_wheel_retain_highlight(false, true));
        // Fresh open drops any armed/retained band.
        let mut s = ParagraphMenuScroll::default();
        s.wheel_retain_armed = Some(Id::new("x"));
        s.wheel_retained_highlight = Some(Id::new("x"));
        s.reset_fresh_open(5.0);
        assert_eq!(s.wheel_retain_armed, None);
        assert_eq!(s.wheel_retained_highlight, None);
    }

    #[test]
    fn r24_pointer_move_off_rows_clears_selection() {
        // Candidates A/B at the row level: focus is
        // the selection; moving onto a separator or
        // out of the panel surrenders it (Enter then
        // activates nothing), moving onto a row takes
        // it over again, and a stationary pointer
        // leaves keyboard selection alone.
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
            dark: false,
            adaptive: false,
        };
        let clicked = Rc::new(Cell::new(false));
        let run_frame = |events: Vec<egui::Event>| {
            let clicked = clicked.clone();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    if row(ui, &st, "t", 200.0, Row::new("Alpha")).clicked() {
                        clicked.set(true);
                    }
                    sep(ui, &st, "t", 200.0);
                    if row(ui, &st, "t", 200.0, Row::new("Beta")).clicked() {
                        clicked.set(true);
                    }
                });
            });
        };
        let moved = |pos: Pos2| vec![egui::Event::PointerMoved(pos)];
        run_frame(moved(Pos2::new(600.0, 500.0)));
        let mut regs: Vec<MenuRowReg> = ctx
            .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
            .unwrap_or_default();
        regs.sort_by(|a, b| a.rect.top().total_cmp(&b.rect.top()));
        let (alpha, separator, beta) = (regs[0].clone(), regs[1].clone(), regs[2].clone());
        assert!(!separator.enabled, "middle registration is the separator");
        // Keyboard selection under a stationary pointer stays.
        ctx.memory_mut(|m| m.request_focus(alpha.id));
        run_frame(vec![]);
        assert_eq!(ctx.memory(|m| m.focused()), Some(alpha.id));
        // B: onto the separator clears it.
        run_frame(moved(separator.rect.center()));
        assert_eq!(ctx.memory(|m| m.focused()), None, "separator clears");
        // Onto a row takes the selection over again.
        run_frame(moved(beta.rect.center()));
        assert_eq!(ctx.memory(|m| m.focused()), Some(beta.id));
        // A: out of the panel clears it, Enter is a no-op.
        run_frame(moved(Pos2::new(600.0, 500.0)));
        assert_eq!(ctx.memory(|m| m.focused()), None, "leaving panel clears");
        run_frame(vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert!(!clicked.get(), "Enter with no selection activates nothing");
        // Leaving the window clears it too.
        run_frame(moved(alpha.rect.center()));
        assert_eq!(ctx.memory(|m| m.focused()), Some(alpha.id));
        run_frame(vec![egui::Event::PointerGone]);
        assert_eq!(ctx.memory(|m| m.focused()), None, "leaving window clears");
    }

    fn test_menu_style() -> MenuStyle {
        MenuStyle {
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
            dark: false,
            adaptive: false,
        }
    }

    #[test]
    fn dyn13a_over_enabled_row_clip_and_stale_shift() {
        // P2 A1: folded rows extend past the panel, so
        // the hit test intersects the clip; rows not
        // yet redrawn after a same-frame scroll are
        // shifted by the anchor's movement before
        // testing, so a separator band the stale rect
        // used to cover no longer counts as a row.
        let parent = Id::new("para");
        let clip = egui::Rect::from_min_max(
            Pos2::new(117.0, 4.0),
            Pos2::new(401.0, 896.0),
        );
        let reg = |name: &str,
                   top: f32,
                   frame: u64,
                   prev_top: Option<f32>,
                   enabled: bool| MenuRowReg {
            id: Id::new(name),
            parent,
            ancestors: Vec::new(),
            enabled,
            submenu: false,
            rect: egui::Rect::from_min_size(
                Pos2::new(117.0, top),
                egui::vec2(284.0, 32.0),
            ),
            clip,
            prev_rect: prev_top.map(|top| {
                egui::Rect::from_min_size(
                    Pos2::new(117.0, top),
                    egui::vec2(284.0, 32.0),
                )
            }),
            frame,
            margin_top: 4.0,
            margin_bottom: 4.0,
        };
        let over = |rows: &[MenuRowReg], y: f32| {
            menu_over_enabled_row(
                rows,
                parent,
                10,
                Pos2::new(180.0, y),
                Id::new("anchor"),
                None,
            )
        };
        // No scroll: anchor at 68-100, a row folded
        // below the panel (896-928), one folded above
        // it (-28-4), one peeking in at the bottom
        // edge (880-912).
        let rows = vec![
            reg("anchor", 68.0, 10, Some(68.0), true),
            reg("below", 896.0, 9, None, true),
            reg("above", -28.0, 9, None, true),
            reg("peeking", 880.0, 9, None, true),
        ];
        assert!(over(&rows, 83.0), "anchor row itself");
        assert!(!over(&rows, 910.0), "below the panel is no row");
        assert!(!over(&rows, 2.0), "above the panel is no row");
        assert!(over(&rows, 890.0), "visible part of a peeking row");
        assert!(!over(&rows, 900.0), "clipped part of a peeking row");
        // Wheel step in the move frame: the anchor
        // redraws 32px up (100→68); the rows below it
        // are still last frame's rects. The separator
        // band now at 164-181 was covered by the stale
        // 164-196 row; shifted, that row stands at
        // 132-164 and the band is clear.
        let rows = vec![
            reg("anchor", 68.0, 10, Some(100.0), true),
            reg("beta", 164.0, 9, None, true),
            reg("sep", 196.0, 9, None, false),
            reg("gamma", 213.0, 9, None, true),
            // Already redrawn this frame: not shifted.
            reg("fresh", 245.0, 10, Some(277.0), true),
        ];
        assert!(!over(&rows, 172.0), "separator band after the step");
        assert!(over(&rows, 150.0), "shifted row under the pointer");
        assert!(over(&rows, 197.0), "next shifted row");
        assert!(over(&rows, 260.0), "fresh row stands where drawn");
        // Excluding the anchor (the paint test) and
        // rows from another level / an old frame do
        // not count.
        assert!(!menu_over_enabled_row(
            &rows,
            parent,
            10,
            Pos2::new(180.0, 83.0),
            Id::new("anchor"),
            Some(Id::new("anchor")),
        ));
        let mut other = reg("other", 68.0, 10, None, true);
        other.parent = Id::new("file");
        assert!(!menu_over_enabled_row(
            &[rows[0].clone(), other],
            parent,
            10,
            Pos2::new(180.0, 83.0),
            Id::new("anchor"),
            Some(Id::new("anchor")),
        ));
        assert!(!menu_over_enabled_row(
            &[reg("anchor", 68.0, 10, Some(68.0), true), {
                let mut stale = reg("old", 164.0, 8, None, true);
                stale.frame = 8;
                stale
            }],
            parent,
            10,
            Pos2::new(180.0, 180.0),
            Id::new("anchor"),
            None,
        ));
    }

    #[test]
    fn dyn13a_move_out_of_clipped_panel_clears_selection() {
        // P2 A1 at the row level: rows folded under a
        // ScrollArea clip extend past the panel; moving
        // the pointer below (or above) the panel in the
        // menu column surrenders the selection and
        // Enter then activates nothing.
        use std::cell::Cell;
        use std::rc::Rc;
        let ctx = egui::Context::default();
        let st = test_menu_style();
        let clicked = Rc::new(Cell::new(false));
        let run_frame = |offset: f32, events: Vec<egui::Event>| {
            let clicked = clicked.clone();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    ui.style_mut().visuals.clip_rect_margin = 0.0;
                    egui::ScrollArea::vertical()
                        .max_height(64.0)
                        .min_scrolled_height(64.0)
                        .vertical_scroll_offset(offset)
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing =
                                egui::vec2(0.0, 0.0);
                            for label in ["Alpha", "Beta", "Gamma", "Delta"] {
                                if row(ui, &st, "t", 200.0, Row::new(label))
                                    .clicked()
                                {
                                    clicked.set(true);
                                }
                            }
                        });
                });
            });
        };
        let moved = |pos: Pos2| vec![egui::Event::PointerMoved(pos)];
        run_frame(0.0, moved(Pos2::new(600.0, 500.0)));
        let mut regs: Vec<MenuRowReg> = ctx
            .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
            .unwrap_or_default();
        regs.sort_by(|a, b| a.rect.top().total_cmp(&b.rect.top()));
        let (alpha, gamma) = (regs[0].clone(), regs[2].clone());
        let clip = alpha.clip;
        assert!(
            gamma.rect.top() >= clip.bottom() - 0.5,
            "Gamma is folded under the clip: {:?} vs {clip:?}",
            gamma.rect
        );
        // Below the panel, inside Gamma's folded rect.
        ctx.memory_mut(|m| m.request_focus(alpha.id));
        run_frame(0.0, vec![]);
        assert_eq!(ctx.memory(|m| m.focused()), Some(alpha.id));
        run_frame(
            0.0,
            moved(Pos2::new(alpha.rect.center().x, clip.bottom() + 20.0)),
        );
        assert_eq!(
            ctx.memory(|m| m.focused()),
            None,
            "below the panel clears"
        );
        run_frame(
            0.0,
            vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(!clicked.get(), "Enter with no selection is a no-op");
        // Above the panel after scrolling up: Beta is
        // folded over the clip top, Gamma selected.
        run_frame(0.0, moved(alpha.rect.center()));
        assert_eq!(ctx.memory(|m| m.focused()), Some(alpha.id));
        ctx.memory_mut(|m| m.request_focus(gamma.id));
        run_frame(64.0, vec![]);
        assert_eq!(ctx.memory(|m| m.focused()), Some(gamma.id));
        run_frame(
            64.0,
            moved(Pos2::new(alpha.rect.center().x, clip.top() - 20.0)),
        );
        assert_eq!(
            ctx.memory(|m| m.focused()),
            None,
            "above the panel clears"
        );
    }

    #[test]
    fn dyn13a_scroll_shift_onto_separator_clears_selection() {
        // P2 A1 stale rects: the content shifts up a
        // row in the same frame the pointer moves onto
        // the separator band; the not-yet-redrawn Beta
        // rect still covers that band, but shifted it
        // stands a row higher, so the selection clears
        // and stays cleared under the stationary
        // pointer.
        use std::cell::Cell;
        use std::rc::Rc;
        let ctx = egui::Context::default();
        let st = test_menu_style();
        let clicked = Rc::new(Cell::new(false));
        let run_frame = |top: f32, events: Vec<egui::Event>| {
            let clicked = clicked.clone();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    ui.add_space(top);
                    if row(ui, &st, "t", 200.0, Row::new("Alpha")).clicked() {
                        clicked.set(true);
                    }
                    if row(ui, &st, "t", 200.0, Row::new("Beta")).clicked() {
                        clicked.set(true);
                    }
                    sep(ui, &st, "t", 200.0);
                    if row(ui, &st, "t", 200.0, Row::new("Gamma")).clicked() {
                        clicked.set(true);
                    }
                });
            });
        };
        let moved = |pos: Pos2| vec![egui::Event::PointerMoved(pos)];
        run_frame(64.0, moved(Pos2::new(600.0, 500.0)));
        let mut regs: Vec<MenuRowReg> = ctx
            .data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
            .unwrap_or_default();
        regs.sort_by(|a, b| a.rect.top().total_cmp(&b.rect.top()));
        let (alpha, beta, separator) =
            (regs[0].clone(), regs[1].clone(), regs[2].clone());
        assert!(!separator.enabled, "third registration is the separator");
        ctx.memory_mut(|m| m.request_focus(alpha.id));
        run_frame(64.0, vec![]);
        assert_eq!(ctx.memory(|m| m.focused()), Some(alpha.id));
        // Shift up 32 and land on the separator's new
        // band, which Beta's stale rect covers.
        let sep_new = separator.rect.center() - egui::vec2(0.0, 32.0);
        assert!(beta.rect.contains(sep_new), "stale Beta covers the band");
        run_frame(32.0, moved(sep_new));
        assert_eq!(
            ctx.memory(|m| m.focused()),
            None,
            "separator after the shift clears"
        );
        run_frame(32.0, vec![]);
        assert_eq!(
            ctx.memory(|m| m.focused()),
            None,
            "stationary pointer does not resurrect it"
        );
        run_frame(
            32.0,
            vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(!clicked.get(), "Enter with no selection is a no-op");
        // Moving onto Beta's shifted row takes over.
        run_frame(32.0, moved(beta.rect.center() - egui::vec2(0.0, 32.0)));
        assert_eq!(ctx.memory(|m| m.focused()), Some(beta.id));
    }

    #[test]
    fn r24_submenu_row_slid_under_pointer_does_not_fly_out() {
        // Candidate D: a submenu row sliding under the
        // stationary pointer (wheel scroll) starts no
        // dwell and opens no flyout; a real pointer
        // move onto it arms the usual delay.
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
            dark: false,
            adaptive: false,
        };
        let child_rows = |ctx: &egui::Context| {
            let frame = ctx.cumulative_frame_nr();
            ctx.data(|d| d.get_temp::<Vec<MenuRowReg>>(menu_rows_id()))
                .unwrap_or_default()
                .iter()
                .filter(|r| r.frame + 1 >= frame && r.ancestors.len() == 1)
                .count()
        };
        // `top` shifts the row down under the resting
        // pointer at (100, 100), as a wheel step would
        // shift the panel content up past it.
        let run_frame = |time: f64, top: f32, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    ui.add_space(top);
                    ui.push_id("r24-sub", |ui| {
                        submenu(ui, &st, "fmt", 267.0, "Image", |ui| {
                            row(ui, &st, "img", 267.0, Row::new("Insert"));
                        });
                    });
                });
            });
        };
        let rest = Pos2::new(100.0, 100.0);
        // Pointer rests below the row, then the row
        // slides under it and stays there past the
        // dwell delay: no flyout.
        run_frame(0.0, 0.0, vec![egui::Event::PointerMoved(rest)]);
        run_frame(0.1, 76.0, vec![]);
        run_frame(0.8, 76.0, vec![]);
        assert_eq!(child_rows(&ctx), 0, "slid-under row does not fly out");
        // A real move within the row arms the dwell.
        run_frame(
            0.9,
            76.0,
            vec![egui::Event::PointerMoved(rest + egui::vec2(10.0, 0.0))],
        );
        run_frame(1.4, 76.0, vec![]);
        assert_eq!(child_rows(&ctx), 1, "move onto row flies out after dwell");
    }

    #[test]
    fn dyn9r_paragraph_menu_fresh_open_and_refocus_expiry() {
        // P2-3: fresh open clears every trace of the
        // last open (refocus / viewport / rows / drawn
        // offset included), and a refocus is due only
        // on set_frame + 1.
        let row = Id::new("dyn9r-row");
        let mut s = ParagraphMenuScroll {
            offset: 113.0,
            drawn_offset: 113.0,
            viewport: Some(egui::Rect::from_min_size(
                Pos2::new(117.0, 4.0),
                egui::vec2(284.0, 892.0),
            )),
            rows: vec![(row, egui::Rect::NOTHING)],
            last_focused: Some(row),
            swallow: vec![egui::Rect::NOTHING],
            hover_hold: Some(egui::Rect::NOTHING),
            keyboard_refocus: Some((row, 10)),
            keyboard_navigated: true,
            wheel_acc: 16.0,
            wheel_swallow_used: true,
            edge_suppress: Some((egui::Rect::NOTHING, Pos2::ZERO)),
            partial_rollback: Some((Pos2::ZERO, 101.0)),
            keyboard_scroll_hold: Some(Pos2::ZERO),
            ..Default::default()
        };
        s.reset_fresh_open(5.0);
        assert_eq!(s.offset, 5.0);
        assert_eq!(s.drawn_offset, 5.0);
        assert_eq!(s.viewport, None);
        assert!(s.rows.is_empty());
        assert_eq!(s.last_focused, None);
        assert!(s.swallow.is_empty());
        assert_eq!(s.hover_hold, None);
        assert_eq!(s.keyboard_refocus, None);
        assert!(!s.keyboard_navigated);
        assert_eq!(s.wheel_acc, 0.0);
        assert!(!s.wheel_swallow_used);
        assert_eq!(s.edge_suppress, None);
        assert_eq!(s.partial_rollback, None);
        assert_eq!(s.keyboard_scroll_hold, None);
        // Due exactly one frame after being set; a
        // same-frame pass keeps it, a later frame
        // drops it instead of ghost-focusing.
        s.keyboard_refocus = Some((row, 10));
        assert_eq!(s.take_due_refocus(10), None);
        assert_eq!(s.keyboard_refocus, Some((row, 10)));
        assert_eq!(s.take_due_refocus(11), Some(row));
        assert_eq!(s.keyboard_refocus, None);
        s.keyboard_refocus = Some((row, 10));
        assert_eq!(s.take_due_refocus(25), None);
        assert_eq!(s.keyboard_refocus, None, "stale refocus dropped");
    }

    #[test]
    fn dyn9r_first_arrow_intercept_vs_submenu_return() {
        // P2-4: mouse-opened, not yet navigated: the
        // first Down/Up is intercepted onto the
        // first/last row. After navigating (including
        // a submenu Left-return, where prev_in_rows is
        // false because last_focused names the submenu
        // row) Down advances from the returned row.
        assert!(menu_first_arrow_intercept(true, false, false, false, true));
        assert!(!menu_first_arrow_intercept(true, false, false, true, true));
        assert!(!menu_first_arrow_intercept(true, true, false, true, true));
        assert!(!menu_first_arrow_intercept(true, false, true, true, true));
        assert!(!menu_first_arrow_intercept(false, false, false, false, true));
        assert!(!menu_first_arrow_intercept(true, false, false, false, false));
    }

    #[test]
    fn dyn9r_menu_wheel_ignores_modifiers() {
        // P3: Ctrl/Cmd/Shift+wheel does not scroll the
        // panel; plain wheel keeps its notch size.
        let plain = menu_wheel_event_delta(
            egui::MouseWheelUnit::Line,
            -1.0,
            egui::Modifiers::NONE,
            860.0,
        );
        assert_eq!(plain, MENU_SCROLL_WHEEL_PER_LINE);
        for modifiers in [
            egui::Modifiers {
                ctrl: true,
                ..Default::default()
            },
            egui::Modifiers {
                command: true,
                ..Default::default()
            },
            egui::Modifiers {
                shift: true,
                ..Default::default()
            },
        ] {
            assert_eq!(
                menu_wheel_event_delta(
                    egui::MouseWheelUnit::Line,
                    -1.0,
                    modifiers,
                    860.0
                ),
                0.0
            );
        }
    }

    #[test]
    fn r5_menu_geometry_constants() {
        assert_eq!(menu_row_width("file"), 267.0);
        assert_eq!(menu_row_width("edit"), 256.0);
        assert_eq!(menu_row_width("themes"), 138.0);
        assert_eq!(menu_row_width("format"), 207.0);
        assert_eq!(menu_row_width("paragraph"), 284.0);
        assert_eq!(menu_row_width("view"), 267.0);
        assert_eq!(menu_row_width("help"), 272.0);
        assert_eq!(menu_row_width("file-export"), 302.0);
        assert_eq!(CTX_MENU_W + 2.0, 226.0);
        // Submenu delays run under Typora's ~409-420ms
        // end-to-end totals by the frame overhead, both
        // ways (R20 flyout 0.36 after the single-wake
        // 512-516ms regression; R21 close 0.38 after
        // 0.35 read r50 377 vs Typora 420).
        assert_eq!(SUBMENU_OPEN_DELAY, 0.36);
        assert_eq!(SUBMENU_CLOSE_DELAY, 0.38);
        // R20 flyout wake cadence: periodic short wakes
        // capped at 25 ms, never past the deadline,
        // never negative once it passes.
        assert_eq!(SUBMENU_DWELL_WAKE_INTERVAL, 0.025);
        assert_eq!(submenu_dwell_wake(0.36), 0.025);
        assert_eq!(submenu_dwell_wake(0.02), 0.02);
        assert_eq!(submenu_dwell_wake(0.0), 0.0);
        assert_eq!(submenu_dwell_wake(-0.1), 0.0);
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
    fn paragraph_menu_dx_zh_en_and_narrow() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 900.0));
        // zh: 39px button at x78, panel shifted one pitch.
        let zh = egui::Rect::from_min_size(egui::pos2(78.0, 0.0), egui::vec2(39.0, 28.0));
        assert_eq!(paragraph_menu_dx(zh, screen), 39.0);
        // English "Paragraph" button is wider: align panel
        // with the label like every other menu.
        let en = egui::Rect::from_min_size(egui::pos2(90.0, 0.0), egui::vec2(76.0, 28.0));
        assert_eq!(paragraph_menu_dx(en, screen), 0.0);
        // Narrow window: clamp so the 284px panel fits.
        let narrow = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 900.0));
        assert_eq!(paragraph_menu_dx(zh, narrow), 38.0);
        let tiny = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 900.0));
        assert_eq!(paragraph_menu_dx(zh, tiny), 0.0);
    }

    /// Merge regression guard (ui-a structure + ui-b semantics):
    /// View → Articles / File Tree must keep calling
    /// `show_files_mode` with the matching mode, and Paste as
    /// Plain Text must call the true plain-paste path. A merge
    /// that drops either side fails here instead of silently
    /// shipping a dead menu item.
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
