//! Settings page (Typora "Preferences").
//!
//! Layout measured from Typora 1.14.9 (1400x900, light theme,
//! shots/typora-settings-*-r2.png): full-window page under the
//! menu bar, `#fafafa` ground, "Preferences" header with a close
//! × at the top right separated by a vertical hairline, a left
//! category nav (200px, selected `#999999` white text, search
//! box above it), 24px page title, two-column rows (bold 13px
//! section label ~210px, controls right). Controls are plain
//! native shapes: 13px checkboxes (checked `#0075ff`), white
//! dropdowns/buttons/inputs ~22px tall with hairline border and
//! square corners, 13px body text.
//!
//! Category order matches Typora: File / Editor / Image /
//! Markdown / Export / Appearance / General, plus OpenMD's
//! Advanced page last (conf.user.json keys, D-67). Opening
//! Preferences lands on the last page used (D-77).
//!
//! Every change applies immediately and is written to
//! config.json — there is no Save/Cancel.

use crate::app::{
    request_anim_repaint, Ease, OpenMdApp, SettingsTab, TextFieldOwner, Tween,
};
use crate::i18n::{tr, tr_fmt, Lang};
use egui::{Align, Color32, Context, Layout, RichText, Ui};

const NAV_W: f32 = 200.0;
const LABEL_W: f32 = 210.0;
const BODY: f32 = 13.0;
const NAV_SELECTED: Color32 = Color32::from_rgb(0x99, 0x99, 0x99);

fn is_dark(app: &OpenMdApp) -> bool {
    let bg = app.theme.bg;
    (0.2126 * bg.r() as f32 + 0.7152 * bg.g() as f32 + 0.0722 * bg.b() as f32) < 128.0
}

#[derive(Clone, Copy)]
struct Colors {
    text: Color32,
    muted: Color32,
    bg: Color32,
    border: Color32,
    accent: Color32,
    dark: bool,
}
fn colors(app: &OpenMdApp) -> Colors {
    Colors {
        text: app.theme.text,
        muted: app.theme.muted,
        bg: app.theme.bg,
        border: app.theme.border,
        accent: app.theme.accent,
        dark: is_dark(app),
    }
}

/// The measured Night settings fill (#70717D, R9 D-132):
/// Typora paints the settings nav's selected row, the export
/// format list's selected row, the +/− toolbar under it and
/// the export right panel all in this one colour — far
/// brighter than the shared `panel_alt` token (#33383C in
/// Night), which also fills settings fields, the nav hover,
/// the license panel and much of the main UI, so the token
/// itself must not move; only these Night settings surfaces
/// get the measured colour.
const NIGHT_SETTINGS_FILL: Color32 = Color32::from_rgb(0x70, 0x71, 0x7d);

/// Export page right-panel (and +/− toolbar) fill: Night
/// #70717D, light themes #EEEEEE, other dark themes keep
/// `panel_alt` (no Typora measurement for them — Typora
/// ships no other dark theme).
fn export_panel_fill(theme_name: &str, dark: bool, panel_alt: Color32) -> Color32 {
    // Name + dark: a user theme may shadow "Night" with a
    // light palette (R9 review P3).
    if theme_name == "Night" && dark {
        NIGHT_SETTINGS_FILL
    } else if dark {
        panel_alt
    } else {
        Color32::from_rgb(0xee, 0xee, 0xee)
    }
}

/// Settings nav selected-row fill (R9 D-132 follow-up). Every
/// Typora Night settings page measures its selected nav row
/// at #70717D (x100-299, ~6.1-6.4k px per page), not Night's
/// `muted` token (#9DA2A6) the row used before. Settings
/// dialog only — the main UI never calls this. Light themes
/// keep #999999, other dark themes keep `muted`.
fn nav_selected_fill(theme_name: &str, dark: bool, muted: Color32) -> Color32 {
    if theme_name == "Night" && dark {
        NIGHT_SETTINGS_FILL
    } else if dark {
        muted
    } else {
        NAV_SELECTED
    }
}

/// Export format list selected-row fill (R9 D-132 follow-up):
/// #70717D in Night like the panel beside it; light themes
/// keep #F0F0F0, other dark themes keep `panel_alt`.
fn export_format_selected_fill(
    theme_name: &str,
    dark: bool,
    panel_alt: Color32,
) -> Color32 {
    if theme_name == "Night" && dark {
        NIGHT_SETTINGS_FILL
    } else if dark {
        panel_alt
    } else {
        Color32::from_rgb(0xf0, 0xf0, 0xf0)
    }
}

/// Export format row text (R9 D-132 follow-up): Typora's
/// selected row is white on the #70717D fill in Night; every
/// other row/theme keeps the theme text colour.
fn export_format_row_text(
    theme_name: &str,
    dark: bool,
    selected: bool,
    text: Color32,
) -> Color32 {
    if theme_name == "Night" && dark && selected {
        Color32::WHITE
    } else {
        text
    }
}

/// Export +/− toolbar icon colour (R9 D-132 follow-up):
/// Typora Night measures enabled icons white and disabled
/// ones #8D8D97 on the #70717D bar. `None` for other themes,
/// which keep the egui visuals' text/weak colours.
fn export_toolbar_icon(
    theme_name: &str,
    dark: bool,
    enabled: bool,
) -> Option<Color32> {
    if theme_name == "Night" && dark {
        Some(if enabled {
            Color32::WHITE
        } else {
            Color32::from_rgb(0x8d, 0x8d, 0x97)
        })
    } else {
        None
    }
}

fn on_fill(fill: Color32) -> Color32 {
    let lum = 0.2126 * fill.r() as f32 + 0.7152 * fill.g() as f32 + 0.0722 * fill.b() as f32;
    if lum > 150.0 {
        Color32::from_rgb(0x1a, 0x1d, 0x21)
    } else {
        Color32::WHITE
    }
}

/// Category nav row; while a settings search is active (D-113): Typora
/// keeps every category in place, greys the ones with no
/// match, and drops the selected fill (the current category
/// stays in normal text colour).
fn nav_row_search(
    ui: &mut Ui,
    app: &OpenMdApp,
    label: &str,
    selected: bool,
    dimmed: bool,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(NAV_W, 32.0), egui::Sense::click());
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, label)
    });
    let painter = ui.painter();
    let fg = if dimmed {
        if selected {
            app.theme.text
        } else if is_dark(app) {
            app.theme.muted
        } else {
            Color32::from_rgb(0x9a, 0x9a, 0x9a)
        }
    } else if selected {
        let fill = nav_selected_fill(app.theme.name, is_dark(app), app.theme.muted);
        painter.rect_filled(rect, 2.0, fill);
        Color32::WHITE
    } else {
        if resp.hovered() {
            painter.rect_filled(rect, 2.0, app.theme.panel_alt);
        }
        app.theme.text
    };
    if resp.has_focus() {
        painter.rect_stroke(
            rect.shrink(0.75),
            2.0,
            egui::Stroke::new(1.5_f32, app.theme.accent),
            egui::StrokeKind::Inside,
        );
    }
    painter.text(
        egui::Pos2::new(rect.left() + 12.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::new(BODY, egui::FontFamily::Proportional),
        fg,
    );
    resp.clicked()
}

/// Settings-search index (D-113): the section/control words of
/// each page in English and Chinese, so a query matches the
/// pages that contain it — not just the category names.
/// Typora greys the non-matching categories and, when nothing
/// matches anywhere, replaces the page with
/// `No results found for "<query>"`.
fn search_keywords(tab: SettingsTab) -> &'static str {
    match tab {
        SettingsTab::File => {
            "file startup restore session outline default extension autosave \
             recover drafts recent folders history drop folder hidden files \
             文件 启动 恢复 会话 大纲 默认扩展名 自动保存 恢复草稿 最近 历史 隐藏文件"
        }
        SettingsTab::Editor => {
            "editor indent paired symbols brackets autocomplete emoji instant \
             render copy line ending spellcheck spell dictionary typewriter \
             focus 编辑器 缩进 成对符号 括号 自动补全 即时渲染 复制 换行符 \
             拼写检查 词典 打字机 专注"
        }
        SettingsTab::Image => {
            "image insert upload uploader relative path escape url syntax \
             picgo ipic github custom command 图像 图片 插入 上传 上传服务 \
             相对路径 转义 语法 命令"
        }
        SettingsTab::Markdown => {
            "markdown syntax strict heading list extensions autolink math \
             subscript superscript highlight callouts diagrams smart \
             punctuation code block wrap line numbers 语法 严格 标题 列表 \
             扩展 自动链接 数学 公式 下标 上标 高亮 标注 图表 智能标点 代码块 换行 行号 空格 physics \
             latex delimiters code block math numbering svg mathml spaces line breaks br \
             preserve collapse 编号 序号"
        }
        SettingsTab::Export => {
            "export pdf html word docx openoffice rtf epub latex mediawiki \
             pandoc folder 导出 文件夹 路径"
        }
        SettingsTab::Appearance => {
            "appearance font size zoom status bar word count reading speed \
             toolbar theme dark 外观 字体大小 字号 缩放 状态栏 字数统计 \
             阅读速度 工具栏 主题 深色"
        }
        SettingsTab::General | SettingsTab::Advanced => {
            "general language license shortcuts dialogs advanced settings \
             debug anonymous server china 通用 语言 许可证 快捷键 对话框 \
             高级设置 调试 匿名 服务器 国内"
        }
    }
}

/// True when `query` (already trimmed) matches this page's
/// category label or its search index. Empty query matches all.
fn search_matches(tab: SettingsTab, label: &str, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty()
        || label.to_lowercase().contains(&q)
        || search_keywords(tab).to_lowercase().contains(&q)
}

fn note(ui: &mut Ui, muted: Color32, text: String) {
    ui.label(RichText::new(text).size(12.0).color(muted));
}

/// Typora/Chromium checkbox: 13px square, blue fill + white tick.
fn check(ui: &mut Ui, c: Colors, value: &mut bool, label: String) -> bool {
    check_enabled(ui, c, value, label, true)
}

fn check_enabled(
    ui: &mut Ui,
    c: Colors,
    value: &mut bool,
    label: String,
    enabled: bool,
) -> bool {
    let font = egui::FontId::new(BODY, egui::FontFamily::Proportional);
    let fg = if enabled { c.text } else { c.muted };
    let galley = ui
        .painter()
        .layout(label.clone(), font, fg, ui.available_width() - 24.0);
    let h = galley.size().y.max(20.0);
    let w = (21.0 + galley.size().x).min(ui.available_width());
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), sense);
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, *value, &label)
    });
    if enabled && resp.clicked() {
        *value = !*value;
    }
    let painter = ui.painter();
    let box_rect = egui::Rect::from_min_size(
        egui::Pos2::new(rect.left(), rect.top() + (h - 13.0) / 2.0),
        egui::vec2(13.0, 13.0),
    );
    if *value {
        painter.rect_filled(box_rect, 2.0, crate::theme::CHECK_BLUE);
        let ctr = box_rect.center();
        let tick = vec![
            egui::Pos2::new(ctr.x - 3.5, ctr.y + 0.5),
            egui::Pos2::new(ctr.x - 1.0, ctr.y + 3.0),
            egui::Pos2::new(ctr.x + 3.8, ctr.y - 3.2),
        ];
        painter.add(egui::Shape::line(
            tick,
            egui::Stroke::new(1.8_f32, Color32::WHITE),
        ));
    } else {
        painter.rect_filled(box_rect, 2.0, c.bg);
        painter.rect_stroke(
            box_rect.shrink(0.5),
            2.0,
            egui::Stroke::new(
                1.0_f32,
                if c.dark { c.border } else { Color32::from_rgb(0x76, 0x76, 0x76) },
            ),
            egui::StrokeKind::Inside,
        );
    }
    painter.galley(
        egui::Pos2::new(rect.left() + 21.0, rect.center().y - galley.size().y / 2.0),
        galley,
        fg,
    );
    enabled && resp.clicked()
}

/// Radio button (13px circle, blue dot when selected).
fn radio(ui: &mut Ui, c: Colors, selected: bool, label: String) -> bool {
    let font = egui::FontId::new(BODY, egui::FontFamily::Proportional);
    let galley = ui
        .painter()
        .layout(label.clone(), font, c.text, ui.available_width() - 24.0);
    let h = galley.size().y.max(20.0);
    let w = (21.0 + galley.size().x).min(ui.available_width());
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click());
    let painter = ui.painter();
    let ctr = egui::Pos2::new(rect.left() + 6.5, rect.center().y);
    painter.circle_filled(ctr, 6.5, c.bg);
    painter.circle_stroke(
        ctr,
        6.0,
        egui::Stroke::new(
            1.0_f32,
            if selected {
                crate::theme::CHECK_BLUE
            } else if c.dark {
                c.border
            } else {
                Color32::from_rgb(0x76, 0x76, 0x76)
            },
        ),
    );
    if selected {
        painter.circle_filled(ctr, 3.5, crate::theme::CHECK_BLUE);
    }
    painter.galley(
        egui::Pos2::new(rect.left() + 21.0, rect.center().y - galley.size().y / 2.0),
        galley,
        c.text,
    );
    resp.clicked()
}

/// Circled-? help glyph Typora shows at the control
/// column's right end on some settings rows (D-87).
fn help_glyph(ui: &Ui, muted: Color32, center: egui::Pos2) {
    let painter = ui.painter();
    painter.circle_stroke(center, 6.0, egui::Stroke::new(1.0_f32, muted));
    painter.text(
        center,
        egui::Align2::CENTER_CENTER,
        "?",
        egui::FontId::new(9.0, egui::FontFamily::Proportional),
        muted,
    );
}

/// Settings-search query for the current frame (D-52),
/// stashed by `show` so `row` can paint Typora's yellow
/// hit highlight behind matching sections.
/// Settings-search hit fill (D-52): light #FCF29E, Night
/// #968E3D (R8: ours was #5A521E, visibly darker).
fn settings_search_fill(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(0x96, 0x8e, 0x3d)
    } else {
        Color32::from_rgb(0xfc, 0xf2, 0x9e)
    }
}

fn settings_search_query(ctx: &Context) -> String {
    ctx.data_mut(|d| {
        d.get_temp::<String>(egui::Id::new("settings-search-query"))
            .unwrap_or_default()
    })
}

/// English keyword aliases for section labels, so an
/// English query ("image", "spell") highlights the same
/// sections Typora's search does on a Chinese UI (D-52).
fn label_aliases(label: &str) -> &'static str {
    const ALIASES: &[(&str, &str)] = &[
        ("图片", "image picture"),
        ("图像", "image picture"),
        ("上传", "upload uploader image"),
        ("拼写", "spell spellcheck dictionary"),
        ("字体", "font"),
        ("字号", "font size"),
        ("主题", "theme"),
        ("语言", "language"),
        ("导出", "export"),
        ("缩进", "indent"),
        ("语法", "syntax markdown"),
        ("扩展", "extensions"),
        ("代码", "code"),
        ("公式", "math formula"),
        ("智能标点", "smart punctuation"),
        ("快捷键", "shortcuts keybinding"),
        ("许可证", "license"),
        ("对话框", "dialogs"),
        ("高级", "advanced"),
        ("服务器", "server china"),
        ("启动", "startup restore session"),
        ("大纲", "outline"),
        ("保存", "save autosave"),
        ("历史", "history recent"),
        ("工具栏", "toolbar"),
        ("状态栏", "status bar word count"),
        ("缩放", "zoom"),
        ("外观", "appearance"),
        ("打字机", "typewriter focus"),
        ("即时渲染", "instant render"),
        ("自动补全", "autocomplete emoji"),
        ("成对", "paired symbols brackets"),
        ("换行", "line ending wrap"),
        ("复制", "copy"),
        ("标题", "heading"),
        ("列表", "list"),
        ("链接", "link autolink"),
        ("高亮", "highlight"),
        ("表格", "table"),
        ("文件", "file folder"),
    ];
    for (needle, aliases) in ALIASES {
        if label.contains(needle) {
            return aliases;
        }
    }
    ""
}

/// One search-highlight sub-block inside a settings row
/// (R7 D-52): Typora paints the yellow hit block per
/// form-group, not per whole section — on the Image page
/// searching "image" the insert dropdown and the three
/// checkboxes are separate bands, "prefer relative path"
/// stays unhighlighted and only its two sub-rows light
/// up. `keywords` is this group's search text (English +
/// Chinese); the band is the control column x-range with
/// 5px vertical padding, as measured.
fn hl<R>(ui: &mut Ui, keywords: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let query = settings_search_query(ui.ctx());
    let q = query.trim().to_lowercase();
    let hit = !q.is_empty() && keywords.to_lowercase().contains(&q);
    // Only a sub-block that actually hits suppresses the
    // whole-row band in `row` (R7 review D-52): counting
    // every hl group unconditionally meant a query matching
    // the row label but no sub-block (e.g. "syntax" on the
    // Image page) painted no highlight at all.
    if hit {
        ui.ctx().data_mut(|d| {
            let id = egui::Id::new("settings-hl-groups");
            let n: usize = d.get_temp(id).unwrap_or(0);
            d.insert_temp(id, n + 1);
        });
    }
    let bg_idx = hit.then(|| ui.painter().add(egui::Shape::Noop));
    let left = ui.max_rect().left() - 16.0;
    let out = ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 9.0;
        add(ui)
    });
    if let Some(idx) = bg_idx {
        let fill = settings_search_fill(ui.style().visuals.dark_mode);
        ui.painter().set(
            idx,
            egui::Shape::rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(left, out.response.rect.top() - 5.0),
                    egui::pos2(left + 550.0, out.response.rect.bottom() + 5.0),
                ),
                0.0,
                fill,
            ),
        );
    }
    out.inner
}

fn row<R>(

    ui: &mut Ui,
    muted: Color32,
    label: &str,
    note_text: Option<String>,
    first: bool,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    if !first {
        ui.add_space(26.0);
    }
    // A trailing \u{1} in the label marks rows where Typora
    // shows a circled-? help glyph at the control column's
    // right end (D-87); it is not part of the text.
    let (label, help) = match label.strip_suffix('\u{1}') {
        Some(l) => (l, true),
        None => (label, false),
    };
    let row_rect = ui.max_rect();
    let row_top = ui.cursor().top();
    // D-52: while a settings search is active, Typora
    // paints a yellow #FCF29E block behind the control
    // column of each matching section (x630-1179 at
    // 1400px wide, ~5px padding). Reserve a paint slot
    // under the row and fill it once the row height is
    // known.
    let query = settings_search_query(ui.ctx());
    let q = query.trim().to_lowercase();
    let search_hit = !q.is_empty()
        && (label.to_lowercase().contains(&q) || label_aliases(label).contains(&q));
    let bg_idx = search_hit.then(|| ui.painter().add(egui::Shape::Noop));
    let hl_groups_before: usize = ui.ctx().data_mut(|d| {
        d.get_temp(egui::Id::new("settings-hl-groups")).unwrap_or(0)
    });
    let row_out = ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 16.0;
        ui.vertical(|ui| {
            ui.set_width(LABEL_W);
            ui.spacing_mut().item_spacing.y = 5.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                // "Section  Learn more..." labels: bold section
                // plus underlined learn-more (D-55/D-87). Real
                // bold face: egui strong() only recolours.
                let (main, more) = match label.split_once("  ") {
                    Some((m, rest)) => (m, Some(rest)),
                    None => (label, None),
                };
                ui.label(
                    RichText::new(main)
                        .size(BODY)
                        .family(egui::FontFamily::Name(
                            crate::cjk_fonts::BOLD_FAMILY.into(),
                        )),
                );
                if let Some(more) = more {
                    let text = RichText::new(more).size(BODY - 1.0).color(muted);
                    // "Section  Learn more..." underlines; a
                    // parenthesised note does not (D-54/D-58).
                    ui.label(if more.starts_with('(') || more.starts_with('（') {
                        text
                    } else {
                        text.underline()
                    });
                }
            });
            if help {
                let center = egui::pos2(
                    (row_rect.left() + LABEL_W + 16.0 + 524.0).min(row_rect.right() - 24.0),
                    row_top + 8.0,
                );
                help_glyph(ui, muted, center);
            }
            if let Some(n) = note_text {
                note(ui, muted, n);
            }
        });
        ui.vertical(|ui| {
            ui.set_width((ui.available_width()).max(220.0));
            ui.spacing_mut().item_spacing.y = 9.0;
            add(ui)
        })
        .inner
    });
    let hl_groups_after: usize = ui.ctx().data_mut(|d| {
        d.get_temp(egui::Id::new("settings-hl-groups")).unwrap_or(0)
    });
    if let Some(idx) = bg_idx.filter(|_| hl_groups_after == hl_groups_before) {
        let fill = settings_search_fill(ui.style().visuals.dark_mode);
        let left = row_rect.left() + LABEL_W;
        ui.painter().set(
            idx,
            egui::Shape::rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(left, row_top - 5.0),
                    egui::pos2(
                        (left + 550.0).min(row_rect.right()),
                        row_out.response.rect.bottom() + 5.0,
                    ),
                ),
                0.0,
                fill,
            ),
        );
    }
    row_out.inner
}

fn combo_w(ui: &Ui) -> f32 {
    // R9 D-64/D-69: Typora's full-width select is 507px
    // (x646-1152 at 1400px wide); 510 put the trigger's
    // right edge and the popup highlight 3px past Typora's.
    ui.available_width().clamp(160.0, 507.0)
}

/// Which settings dropdown is open (D-99): the settings page
/// disables its own scrolling while one is open, so wheeling
/// outside the popup can no longer scroll the page out from
/// under it (Typora's native select behaves the same way).
fn combo_open_id(ctx: &Context) -> Option<&'static str> {
    ctx.data_mut(|d| d.get_temp::<Option<&'static str>>(egui::Id::new("settings-combo-open")))
        .flatten()
}
/// True while a settings dropdown popup is open; Esc then
/// closes the popup, not the whole Preferences page (D-99).
pub fn combo_is_open(ctx: &Context) -> bool {
    combo_open_id(ctx).is_some()
}

/// Is the pointer pressing/dragging the settings page's
/// scrollbar strip (flush with the page's right edge,
/// below the header)? `press_origin` is where the press
/// started, so dragging the handle away from the strip
/// still counts (dyn4 F R4-06).
pub fn settings_scrollbar_drag(
    primary_down: bool,
    press_origin: Option<egui::Pos2>,
    page_rect: egui::Rect,
    page_top_y: f32,
) -> bool {
    primary_down
        && press_origin.is_some_and(|p| {
            p.x >= page_rect.max.x - 16.0
                && p.x <= page_rect.max.x
                && p.y >= page_top_y
                && p.y <= page_rect.max.y
        })
}

/// Must a running settings wheel tween be cancelled
/// (dyn4 F R4-06)? The tween forces
/// `vertical_scroll_offset` every frame, so while it ran
/// it fought a scrollbar drag (the handle snapped back
/// until the tween ended), scrolled the page out from
/// under an open dropdown (D-99 only gated *new* wheel
/// input), and kept gliding behind a modal dialog.
pub fn wheel_tween_cancel(combo_open: bool, modal_over: bool, scrollbar_drag: bool) -> bool {
    combo_open || modal_over || scrollbar_drag
}

fn set_combo_open(ctx: &Context, id: Option<&'static str>) {
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::new("settings-combo-open"), id);
    });
}

/// Option value marking a non-selectable separator row in a
/// combo popup (D-69: Typora's spell list has one after
/// "Do not use spell check"). Never a real config value.
const COMBO_SEPARATOR: &str = "\u{2}separator";

/// Scroll offset a combo popup opens with (D-64): the
/// smallest offset that reveals the current item, i.e. no
/// scroll while it fits in the first viewport, then pinned
/// to the popup's bottom edge. Typora evidence (R8): current
/// = first item （系统语言） opens at the top; current =
/// 简体中文 (index 34 of 40, five items below it) opens with
/// the current row flush with the list bottom (highlight
/// y723-747 of the y227-748 list, R9), not centred and not
/// scrolled to the list end.
fn combo_initial_offset(
    hl_top: f32,
    hl_h: f32,
    popup_h: f32,
    content_h: f32,
) -> f32 {
    // R10 D-136: with per-label row heights (below) the
    // pinned row lands exactly flush with the list bottom
    // (Typora's 简体中文 y723-747 of the y227-748 list), so
    // the R9 +1 fudge — which compensated for the missing
    // 1px on each CJK row above it — is gone. Top-aligned
    // opens stay at 0.
    (hl_top + hl_h - popup_h).clamp(0.0, (content_h - popup_h).max(0.0))
}

/// Row height of one combo popup item (R10 D-136).
/// Typora/Chromium sizes each native-select item by its
/// label's font: CJK labels measure 25px, Thai 26px, and
/// Latin/Greek/Cyrillic/Hebrew (and the separator) 24px.
/// Evidence: the 2-item Chinese spaces list is 50px of
/// content (2x25, list bottom 807/840) where the 5-item
/// Latin theme list is 120px (5x24); the spell list's two
/// Chinese rows put 不使用 at y250-274 and English (US) at
/// y299-322 (25+25+24 separator); the language list's
/// 系统语言 is y228-252 with Bahasa Indonesia y253-276;
/// the upload list totals 122px (25+24+24+24+25, Chinese
/// first/last); End on ภาษาไทย highlights y722-747 (26px
/// flush with the list bottom). The old uniform 24px rows
/// plus a 1px highlight bleed matched single rows but left
/// every row below a CJK label 1px high per CJK row.
fn combo_row_h(label: &str) -> f32 {
    let mut h = 24.0f32;
    for c in label.chars() {
        let cp = c as u32;
        if (0x0e00..=0x0e7f).contains(&cp) {
            // Thai.
            return 26.0;
        }
        if (0x1100..=0x11ff).contains(&cp)
            || (0x2e80..=0x9fff).contains(&cp)
            || (0xa960..=0xa97f).contains(&cp)
            || (0xac00..=0xd7af).contains(&cp)
            || (0xf900..=0xfaff).contains(&cp)
            || (0xfe30..=0xfe6f).contains(&cp)
            || (0x20000..=0x2fa1f).contains(&cp)
        {
            h = 25.0;
        }
    }
    h
}

/// Base combo popup row height (Latin labels, D-136);
/// CJK/Thai labels are taller, see `combo_row_h`.
const COMBO_ROW_H: f32 = 24.0;

/// Step `hl` by `delta` *selectable* rows, skipping
/// separator rows and clamping to the first/last selectable
/// row (D-69). `delta` counts selectable rows, not index
/// displacement: R10 measured Typora's spell PgDn from
/// 不使用拼写检查 landing 18 selectable rows down on
/// Português (Portugal), i.e. index +19 across the
/// separator (D-133). `delta == 0` normalises a separator
/// index to the next selectable row (Home/End anchors).
fn combo_step(options: &[(&str, String)], hl: usize, delta: isize) -> usize {
    if options.is_empty() {
        return 0;
    }
    let last = options.len() - 1;
    let mut next = hl.min(last);
    if delta == 0 {
        if options[next].0 != COMBO_SEPARATOR {
            return next;
        }
        // Separator anchor: prefer the next selectable row,
        // fall back to the previous one at the list edge.
        let mut probe = next;
        while probe < last && options[probe].0 == COMBO_SEPARATOR {
            probe += 1;
        }
        if options[probe].0 != COMBO_SEPARATOR {
            return probe;
        }
        while next > 0 && options[next].0 == COMBO_SEPARATOR {
            next -= 1;
        }
        return next;
    }
    let dir: isize = if delta < 0 { -1 } else { 1 };
    let mut remaining = delta.unsigned_abs();
    while remaining > 0 {
        let stepped = next as isize + dir;
        if stepped < 0 || stepped > last as isize {
            break;
        }
        next = stepped as usize;
        if options[next].0 != COMBO_SEPARATOR {
            remaining -= 1;
        }
    }
    next
}

/// PageUp/PageDown step in selectable rows (D-133): Typora's
/// native select pages by the fully visible rows minus two
/// rows of overlap. R10 evidence: spell popup cap 500px
/// shows 20 complete rows (25+25+18x24 = 482px with the
/// per-label heights of D-136; the 21st row overflows),
/// PgDn moves +18; language cap 520px shows 21 complete
/// rows (25+20x24 = 505px), PgDn moves +19; PgUp returns
/// exactly. `floor(cap / 24)` yields the same complete-row
/// counts for both lists (and for an all-Latin relabel), so
/// the step derives from the cap alone. Short lists page
/// by their own content height (a 2-item list:
/// floor(48/24)-2 = 0, floored to 1 so PgDn still reaches
/// the second item; `combo_step` clamps at the last
/// selectable row, so the step is never 0/negative and
/// never overshoots).
fn combo_page_step(options_len: usize, popup_cap: f32) -> isize {
    let popup_h = (options_len as f32 * COMBO_ROW_H).min(popup_cap);
    ((popup_h / COMBO_ROW_H).floor() as isize - 2).max(1)
}

/// One keyboard event a combo handles, in arrival order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ComboKey {
    Down,
    Up,
    PageDown,
    PageUp,
    Home,
    End,
    /// Enter/Space: open when closed, commit+close when open.
    Activate,
    Escape,
    /// Tab/Shift+Tab while open: close like Escape, value
    /// stays, focus stays on the select (D-135). Only
    /// collected when the popup was open at frame start, so
    /// a closed combo's Tab still moves focus as usual.
    Tab,
}

/// Apply one frame's worth of combo key events in order
/// (D-134). Returns `(hl, committed, open, kb_moved,
/// just_opened)`: `committed` is the index whose value the
/// caller should apply once for the whole frame (open-state
/// navigation commits immediately per D-131, Esc never
/// rolls it back, hover is not involved here), so a frame
/// that queued several Down presses while a spell/language
/// switch blocked the previous frame still moves that many
/// rows but triggers the switch side effect only once.
fn combo_apply_keys(
    options: &[(&str, String)],
    mut hl: usize,
    mut committed: Option<usize>,
    mut open: bool,
    page_step: isize,
    keys: &[ComboKey],
) -> (usize, Option<usize>, bool, bool, bool) {
    let last = options.len() - 1;
    let mut kb_moved = false;
    let mut just_opened = false;
    for key in keys {
        match (open, key) {
            (true, ComboKey::Down)
            | (true, ComboKey::Up)
            | (true, ComboKey::PageDown)
            | (true, ComboKey::PageUp)
            | (true, ComboKey::Home)
            | (true, ComboKey::End) => {
                hl = match key {
                    ComboKey::Down => combo_step(options, hl, 1),
                    ComboKey::Up => combo_step(options, hl, -1),
                    ComboKey::PageDown => combo_step(options, hl, page_step),
                    ComboKey::PageUp => combo_step(options, hl, -page_step),
                    ComboKey::Home => combo_step(options, 0, 0),
                    _ => combo_step(options, last, 0),
                };
                committed = Some(hl);
                kb_moved = true;
            }
            (true, ComboKey::Activate) => {
                committed = Some(hl);
                open = false;
            }
            (true, ComboKey::Escape) | (true, ComboKey::Tab) => {
                // D-131: Esc only closes; a value committed
                // by navigation earlier (this frame or a
                // previous one) stays. D-135: Tab (and
                // Shift+Tab, measured on the Typora
                // reference) closes the same way; a Down
                // queued after it in the same frame then
                // edits this combo closed-state, matching
                // Typora's following-Down behaviour.
                open = false;
            }
            (false, ComboKey::Down)
            | (false, ComboKey::Up)
            | (false, ComboKey::PageDown)
            | (false, ComboKey::PageUp)
            | (false, ComboKey::Home)
            | (false, ComboKey::End) => {
                // Closed + focused = native select: arrows
                // change the value directly.
                let cur = committed.unwrap_or(0);
                let next = match key {
                    ComboKey::Down => combo_step(options, cur, 1),
                    ComboKey::Up => combo_step(options, cur, -1),
                    ComboKey::PageDown => combo_step(options, cur, page_step),
                    ComboKey::PageUp => combo_step(options, cur, -page_step),
                    ComboKey::Home => combo_step(options, 0, 0),
                    _ => combo_step(options, last, 0),
                };
                committed = Some(next);
                hl = next;
            }
            (false, ComboKey::Activate) => {
                open = true;
                hl = committed.unwrap_or(0);
                just_opened = true;
                kb_moved = false;
            }
            (false, ComboKey::Escape) | (false, ComboKey::Tab) => {}
        }
    }
    (hl, committed, open, kb_moved, just_opened)
}

/// Typora/Chromium `<select>`: 20px tall, square corners,
/// hairline border, small chevron (D-59). Hand-drawn instead of
/// egui's ComboBox so the popup supports keyboard navigation
/// (Up/Down/Home/End/PageUp/PageDown/Enter/Esc, D-99), stays
/// anchored, and matches the measured geometry exactly.
/// Returns true when the value changed.
fn combo_str(
    ui: &mut Ui,
    id: &'static str,
    value: &mut String,
    options: &[(&str, String)],
    width: f32,
) -> bool {
    // R9 D-64: Typora's language list viewport is 520px
    // (522px incl. borders, y227-748); the R7 518px cap
    // left the list 2px short.
    combo_str_capped(ui, id, value, options, width, 520.0)
}

/// `combo_str` with a measured popup viewport cap. The spell
/// list's cap is 500px (502px incl. borders, R8 D-69) where
/// the language list's is 520px; Typora/Chromium sizes the
/// two popups differently, so the cap is per-combo.
fn combo_str_capped(
    ui: &mut Ui,
    id: &'static str,
    value: &mut String,
    options: &[(&str, String)],
    width: f32,
    popup_cap: f32,
) -> bool {
    let c_text = ui.style().visuals.text_color();
    let dark = ui.style().visuals.dark_mode;
    let field = if dark {
        ui.style().visuals.extreme_bg_color
    } else {
        Color32::WHITE
    };
    // Typora's native select border is #767676, square corners
    // (D-59); the lighter #C8C8C8 hairline is for buttons/inputs.
    let border = if dark {
        ui.style().visuals.widgets.inactive.bg_stroke.color
    } else {
        Color32::from_rgb(0x76, 0x76, 0x76)
    };
    let selected_idx = options.iter().position(|(v, _)| *v == value.as_str());
    let selected_label = selected_idx
        .map(|i| options[i].1.clone())
        .unwrap_or_else(|| value.clone());
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(width, 20.0), egui::Sense::click());
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, &selected_label)
    });
    let ctx = ui.ctx().clone();
    let open = combo_open_id(&ctx) == Some(id);
    // R10 D-135: while the popup is open, Tab/Shift+Tab and
    // the vertical arrows belong to the combo — without the
    // focus lock egui's begin-pass focus navigation moves
    // focus to the next widget before our key handling runs
    // (Tab closed the popup but the following Down edited
    // the *next* dropdown). Closed, Tab moves focus as
    // usual and only the arrows stay locked (they change
    // the value, native-select style).
    if resp.has_focus() {
        ctx.memory_mut(|m| {
            m.set_focus_lock_filter(
                resp.id,
                egui::EventFilter {
                    tab: open,
                    horizontal_arrows: false,
                    vertical_arrows: true,
                    escape: open,
                },
            )
        });
    }
    let hl_id = egui::Id::new(("settings-combo-hl", id));
    // D-64: the dropdown opens with the current item
    // highlighted and scrolled into view (Typora's native
    // select; R6 measured no visible highlight when the
    // current language sat below the fold and the first
    // Down press jump-scrolled). `just_opened` forces the
    // popup scroll offset onto the current item on the
    // opening frame; `kb_moved` lets keyboard navigation
    // (only) scroll the highlight into view afterwards.
    let just_opened_id = egui::Id::new(("settings-combo-just-opened", id));
    let kb_moved_id = egui::Id::new(("settings-combo-kb-moved", id));
    let offset_id = egui::Id::new(("settings-combo-offset", id));
    let mut changed = false;

    if resp.clicked() && !crate::menus::menu_press_swallowed(&ctx) {
        resp.request_focus();
        if open {
            set_combo_open(&ctx, None);
        } else {
            set_combo_open(&ctx, Some(id));
            ctx.data_mut(|d| {
                d.insert_temp(hl_id, selected_idx.unwrap_or(0));
                d.insert_temp(just_opened_id, true);
                d.insert_temp(kb_moved_id, false);
            });
        }
    }

    // Keyboard: focused + closed = native select (arrows change
    // the value); open = arrows/Home/End/PageUp/PageDown move
    // the highlight AND commit it immediately (R9 D-131:
    // Typora's native select rewrites the trigger value on
    // End/Home without waiting for Enter, and Esc does not
    // roll it back). Mouse hover only moves the highlight.
    // While open, keys are handled regardless of egui focus
    // (arrow-key focus navigation would otherwise steal it
    // after the first press) and consumed so no button behind
    // the popup can activate.
    if (open || resp.has_focus()) && !options.is_empty() {
        // D-134: count key *events* in arrival order, not
        // `key_pressed` booleans. A spell/language commit
        // blocks the frame (dictionary load / i18n switch),
        // so at ~80ms/key several presses queue up and land
        // in one frame's event list; booleans merged them
        // into a single step (R10: Down x15 landed 8-11).
        // Repeat presses are separate pressed events and
        // count individually, matching native select.
        let keys: Vec<ComboKey> = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => match key {
                        egui::Key::ArrowDown => Some(ComboKey::Down),
                        egui::Key::ArrowUp => Some(ComboKey::Up),
                        egui::Key::PageDown => Some(ComboKey::PageDown),
                        egui::Key::PageUp => Some(ComboKey::PageUp),
                        egui::Key::Home => Some(ComboKey::Home),
                        egui::Key::End => Some(ComboKey::End),
                        egui::Key::Enter | egui::Key::Space => {
                            Some(ComboKey::Activate)
                        }
                        egui::Key::Escape => Some(ComboKey::Escape),
                        // D-135: plain Tab / Shift+Tab only;
                        // Ctrl+Tab etc. stay window shortcuts.
                        egui::Key::Tab
                            if open
                                && !modifiers.ctrl
                                && !modifiers.alt
                                && !modifiers.command =>
                        {
                            Some(ComboKey::Tab)
                        }
                        _ => None,
                    },
                    _ => None,
                })
                .collect()
        });
        if !keys.is_empty() {
            let hl: usize = ctx
                .data_mut(|d| d.get_temp(hl_id))
                .unwrap_or_else(|| selected_idx.unwrap_or(0));
            let page_step = combo_page_step(options.len(), popup_cap);
            let (hl, committed, now_open, kb_moved, just_opened) =
                combo_apply_keys(options, hl, selected_idx, open, page_step, &keys);
            ctx.data_mut(|d| {
                d.insert_temp(hl_id, hl);
                if kb_moved {
                    d.insert_temp(kb_moved_id, true);
                }
                if just_opened {
                    d.insert_temp(just_opened_id, true);
                    d.insert_temp(kb_moved_id, kb_moved);
                }
            });
            // D-131: keyboard navigation commits at once,
            // via the same `changed` path as a mouse pick,
            // so the caller applies/persists it this frame
            // (language switches live, spell dictionary
            // swaps) while the popup stays open. D-134:
            // the whole frame's queued presses commit only
            // their final row, so that side effect runs at
            // most once per frame however many steps queued.
            if let Some(idx) = committed {
                if options[idx].0 != COMBO_SEPARATOR
                    && value.as_str() != options[idx].0
                {
                    *value = options[idx].0.to_string();
                    changed = true;
                }
            }
            if now_open != open {
                set_combo_open(&ctx, now_open.then_some(id));
            }
            ctx.request_repaint();
            ctx.input_mut(|i| {
                i.events.retain(|e| {
                    !matches!(
                        e,
                        egui::Event::Key {
                            key: egui::Key::ArrowDown
                                | egui::Key::ArrowUp
                                | egui::Key::Home
                                | egui::Key::End
                                | egui::Key::PageDown
                                | egui::Key::PageUp
                                | egui::Key::Enter
                                | egui::Key::Space
                                | egui::Key::Escape,
                            pressed: true,
                            ..
                        }
                    ) && !(open
                        && matches!(
                            e,
                            egui::Event::Key {
                                key: egui::Key::Tab,
                                pressed: true,
                                modifiers,
                                ..
                            } if !modifiers.ctrl
                                && !modifiers.alt
                                && !modifiers.command
                        ))
                });
            });
            // R10 review P1: only request focus when we do
            // not already hold it. `request_focus` replaces
            // the FocusWidget, resetting the focus-lock
            // filter to defaults; the filter can only be
            // re-set on a later render frame, so at fast
            // key-repeat with a blocking commit the next
            // queued Down landed in a frame whose begin
            // pass used the default filter and spatial
            // navigation stole focus (closed combo landed
            // 2-3 of 15 Down presses). Holding focus, the
            // lock set above survives untouched.
            if !resp.has_focus() {
                resp.request_focus();
            }
        }
    }

    // Button face.
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, field);
    // R9: stroke on the rect edge itself (was shrink(0.5),
    // which inset the ink 1px on every side: a 507px-wide,
    // 20px-tall select measured 505x18). Typora's border
    // ink is the full rect (x646-1152, 20px tall).
    painter.rect_stroke(
        rect,
        0.0,
        egui::Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );
    if resp.has_focus() && !open {
        painter.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0_f32, Color32::from_rgb(0x66, 0xaf, 0xe9)),
            egui::StrokeKind::Inside,
        );
    }
    painter.text(
        egui::Pos2::new(rect.left() + 5.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        &selected_label,
        egui::FontId::new(BODY, egui::FontFamily::Proportional),
        c_text,
    );
    // Chevron (native select arrow).
    let cx = rect.right() - 11.0;
    let cy = rect.center().y;
    let chev = if dark { c_text } else { Color32::from_rgb(0x33, 0x33, 0x33) };
    painter.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(cx - 4.0, cy - 2.0),
            egui::pos2(cx + 4.0, cy - 2.0),
            egui::pos2(cx, cy + 3.0),
        ],
        chev,
        egui::Stroke::NONE,
    ));

    if open && combo_open_id(&ctx) == Some(id) {
        let hl: usize = ctx
            .data_mut(|d| d.get_temp(hl_id))
            .unwrap_or_else(|| selected_idx.unwrap_or(0));
        // R9 D-64: Typora's native select list is 522px
        // tall incl. borders. The spell list caps lower
        // (500px viewport, 502 incl. borders, D-69); see
        // `combo_str_capped`. R10 D-136: row heights are
        // per-label (`combo_row_h`), so a short Chinese
        // list is taller than 24px/row (spaces 50px) while
        // the capped long lists keep their 500/520px
        // viewports.
        // Freeze the heights at open time: committing a
        // language relabels the options live （系统语言 ->
        // "System language"), and Typora's native popup
        // keeps the geometry it opened with (its Bahasa
        // Indonesia row stays at y253-276 after the switch).
        let heights_id = egui::Id::new(("settings-combo-heights", id));
        let just_opened_now: bool = ctx
            .data_mut(|d| d.get_temp(just_opened_id))
            .unwrap_or(false);
        let row_hs: Vec<f32> = if just_opened_now {
            let hs: Vec<f32> =
                options.iter().map(|(_, label)| combo_row_h(label)).collect();
            ctx.data_mut(|d| d.insert_temp(heights_id, hs.clone()));
            hs
        } else {
            ctx.data_mut(|d| d.get_temp::<Vec<f32>>(heights_id))
                .filter(|hs| hs.len() == options.len())
                .unwrap_or_else(|| {
                    options.iter().map(|(_, label)| combo_row_h(label)).collect()
                })
        };
        let mut row_tops: Vec<f32> = Vec::with_capacity(options.len());
        let mut content_h = 0.0f32;
        for h in &row_hs {
            row_tops.push(content_h);
            content_h += h;
        }
        let popup_h = content_h.min(popup_cap);
        // Open below the button, or above when it would leave
        // the window (native select behaviour).
        let screen = ctx.screen_rect();
        // R9 D-64/D-69: Typora's list sits flush against the
        // trigger (language trigger y207-226, list y227-748;
        // spell list y224-725, trigger y726-745), it does not
        // overlap the trigger border.
        let below = rect.bottom() + popup_h + 2.0 <= screen.bottom() - 4.0;
        let popup_pos = if below {
            egui::pos2(rect.left(), rect.bottom())
        } else {
            egui::pos2(rect.left(), rect.top() - popup_h - 2.0)
        };
        let mut picked: Option<usize> = None;
        let mut hovered: Option<usize> = None;
        let area = egui::Area::new(egui::Id::new(("settings-combo-popup", id)))
            .fade_in(false)
            .order(egui::Order::Foreground)
            .fixed_pos(popup_pos)
            .show(&ctx, |ui| {
                egui::Frame::new()
                    .fill(field)
                    .stroke(egui::Stroke::new(1.0_f32, border))
                    .inner_margin(0.0)
                    .corner_radius(0.0)
                    .show(ui, |ui| {
                        ui.set_width(width - 2.0);
                        let mut scroll = egui::ScrollArea::vertical()
                            .max_height(popup_h)
                            .min_scrolled_height(popup_h)
                            .auto_shrink([false, false]);
                        // D-64: open with the smallest scroll
                        // that reveals the current item —
                        // top-aligned while it fits, then
                        // pinned to the list bottom (Typora
                        // R8; centring put 简体中文 124px
                        // above Typora's anchor).
                        let just_opened: bool = ui
                            .ctx()
                            .data_mut(|d| d.get_temp(just_opened_id))
                            .unwrap_or(false);
                        if just_opened {
                            let offset = combo_initial_offset(
                                row_tops[hl],
                                row_hs[hl],
                                popup_h,
                                content_h,
                            );
                            scroll = scroll.vertical_scroll_offset(offset);
                            ui.ctx().data_mut(|d| {
                                d.insert_temp(just_opened_id, false);
                                d.insert_temp(offset_id, offset);
                            });
                        } else {
                            // R9 D-131: keyboard navigation
                            // scrolls the highlight into view
                            // with the smallest offset that
                            // reveals it flush with the list
                            // edge (native select). egui's
                            // scroll_to_me left a 3px margin
                            // (Home row painted over the top
                            // border, End row cut at the
                            // bottom). Hover/wheel never set
                            // kb_moved, so they never fight it.
                            let kb_moved: bool = ui
                                .ctx()
                                .data_mut(|d| d.get_temp(kb_moved_id))
                                .unwrap_or(false);
                            if kb_moved {
                                let cur: f32 = ui
                                    .ctx()
                                    .data_mut(|d| d.get_temp(offset_id))
                                    .unwrap_or(0.0);
                                let hl_top = row_tops[hl];
                                let hl_bottom = hl_top + row_hs[hl];
                                let target = if hl_top < cur {
                                    hl_top
                                } else if hl_bottom > cur + popup_h {
                                    hl_bottom - popup_h
                                } else {
                                    cur
                                };
                                scroll = scroll.vertical_scroll_offset(target);
                                ui.ctx().data_mut(|d| {
                                    d.insert_temp(kb_moved_id, false);
                                    d.insert_temp(offset_id, target);
                                });
                            }
                        }
                        let scroll_out = scroll.show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            // R9 D-130/D-64: the highlight spans
                            // the list's full inner width when
                            // no scrollbar shows (Typora spaces
                            // list blue x806-1159 = inner width
                            // of the 356px select); a scrollable
                            // list reserves the 8px scrollbar
                            // (language/spell blue 497px =
                            // 507 - 2 border - 8 scrollbar).
                            // The old fixed width-10 left short
                            // lists 8px narrow.
                            let row_w = if content_h > popup_cap {
                                width - 10.0
                            } else {
                                width - 2.0
                            };
                            for (i, (opt_value, label)) in options.iter().enumerate() {
                                let (r, rresp) = ui.allocate_exact_size(
                                    egui::vec2(row_w, row_hs[i]),
                                    egui::Sense::click(),
                                );
                                if *opt_value == COMBO_SEPARATOR {
                                    // D-69: Typora's separator is
                                    // a full 24px row with a short
                                    // #979797 rule (x+4..x+91,
                                    // vertically centred), not a
                                    // full-width line. Not
                                    // hoverable or clickable.
                                    let y = r.center().y;
                                    ui.painter().line_segment(
                                        [
                                            egui::pos2(r.left() + 4.0, y),
                                            egui::pos2(r.left() + 91.0, y),
                                        ],
                                        egui::Stroke::new(
                                            1.0_f32,
                                            if dark {
                                                ui.style()
                                                    .visuals
                                                    .widgets
                                                    .inactive
                                                    .bg_stroke
                                                    .color
                                            } else {
                                                Color32::from_rgb(0x97, 0x97, 0x97)
                                            },
                                        ),
                                    );
                                    continue;
                                }
                                if rresp.hovered() {
                                    hovered = Some(i);
                                }
                                if i == hl {
                                    // R10 D-136: the highlight is
                                    // exactly the row (25px CJK,
                                    // 26px Thai, 24px Latin); the
                                    // R9 1px bleed is gone now
                                    // that row heights carry the
                                    // extra pixel.
                                    ui.painter().rect_filled(
                                        r,
                                        0.0,
                                        if dark {
                                            Color32::from_rgb(0x2a, 0x4a, 0x7a)
                                        } else {
                                            // Typora's native-select
                                            // highlight (D-64/D-69;
                                            // was #1E90FF).
                                            Color32::from_rgb(0x19, 0x67, 0xd2)
                                        },
                                    );
                                }
                                ui.painter().text(
                                    egui::Pos2::new(r.left() + 5.0, r.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    label,
                                    egui::FontId::new(
                                        BODY,
                                        egui::FontFamily::Proportional,
                                    ),
                                    if i == hl {
                                        Color32::WHITE
                                    } else {
                                        c_text
                                    },
                                );
                                if rresp.clicked() {
                                    picked = Some(i);
                                }
                            }
                        });
                        ui.ctx().data_mut(|d| {
                            d.insert_temp(offset_id, scroll_out.state.offset.y)
                        });
                    });
            });
        // R9 review P2: a stationary pointer must not roll the
        // keyboard highlight back (hover would overwrite hl
        // every frame, so Down could never advance past the
        // row under the mouse and Enter would revert the
        // D-131 committed value). Native select: hover only
        // moves the highlight when the pointer actually moves.
        let ptr_id = egui::Id::new(("settings-combo-ptr", id));
        let ptr_pos = ctx.input(|i| i.pointer.hover_pos());
        let ptr_moved = ctx.data_mut(|d| {
            let prev: Option<egui::Pos2> = d.get_temp(ptr_id).flatten();
            d.insert_temp(ptr_id, ptr_pos);
            prev != ptr_pos
        });
        if ptr_moved {
            if let Some(i) = hovered {
                if i != hl {
                    ctx.data_mut(|d| d.insert_temp(hl_id, i));
                }
            }
        }
        if let Some(i) = picked.filter(|_| !crate::menus::menu_press_swallowed(&ctx)) {
            if value.as_str() != options[i].0 {
                *value = options[i].0.to_string();
                changed = true;
            }
            set_combo_open(&ctx, None);
        } else {
            // Click outside button + popup closes (native).
            let clicked_outside = !crate::menus::menu_press_swallowed(&ctx)
                && ctx.input(|i| {
                i.pointer.any_click()
                    && i.pointer
                        .interact_pos()
                        .is_some_and(|p| !rect.contains(p) && !area.response.rect.contains(p))
            });
            if clicked_outside {
                set_combo_open(&ctx, None);
            }
        }
    }
    changed
}

fn btn(ui: &mut Ui, label: String) -> bool {
    ui.button(RichText::new(label).size(BODY)).clicked()
}

/// Open conf.user.json in the system editor and record a
/// visible result under `msg_id` (D-52): the status bar is
/// covered by the Preferences page, and a system opener with
/// no handler (headless/portal-less) fails silently, so the
/// click must leave feedback on the page itself — the file
/// path either way.
fn conf_open_click(app: &mut OpenMdApp, l: Lang, ctx: &Context, msg_id: &'static str) {
    let msg = match crate::config::ensure_conf_user_file(&app.config) {
        Ok(path) => match crate::util::open_in_system(&path) {
            Ok(()) => tr_fmt(l, "msg.opened", &[&path.display().to_string()]),
            Err(e) => tr_fmt(
                l,
                "msg.open_failed_path",
                &[&path.display().to_string(), &e],
            ),
        },
        Err(e) => tr_fmt(
            l,
            "msg.open_failed_path",
            &[
                &crate::config::conf_user_path().display().to_string(),
                &e.to_string(),
            ],
        ),
    };
    app.status_msg = msg.clone();
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(msg_id), msg));
    ctx.request_repaint();
}

fn conf_open_note(ui: &mut Ui, muted: Color32, ctx: &Context, msg_id: &'static str) {
    let msg: Option<String> = ctx.data_mut(|d| d.get_temp(egui::Id::new(msg_id)));
    if let Some(msg) = msg {
        note(ui, muted, msg);
    }
}

/// Temp-data ids for the D-52 conf-open feedback notes.
const CONF_OPEN_MSG_IDS: [&str; 2] = [
    "settings-advanced-open-msg",
    "settings-shortcuts-open-msg",
];

/// Clear last visit's conf-open feedback (R6 review): the
/// result note used to survive close/reopen forever, so a
/// stale "opened / failed" line greeted every return to
/// the Advanced page.
fn clear_conf_open_feedback(ctx: &Context) {
    ctx.data_mut(|d| {
        for id in CONF_OPEN_MSG_IDS {
            d.remove::<String>(egui::Id::new(id));
        }
    });
}

fn settings_was_open_id() -> egui::Id {
    egui::Id::new("settings-was-open")
}

/// Set while the visible page was reached by settings
/// search auto-jump (D-113) rather than a nav click: the
/// jump must not rewrite the persisted last tab (R6
/// review), so on close the tab returns to the persisted
/// one. A manual nav click clears it and persists.
fn settings_search_jumped_id() -> egui::Id {
    egui::Id::new("settings-search-jumped")
}

fn slider_row(ui: &mut Ui, label: String, slider: egui::Slider<'_>) -> bool {
    // Typora range input: ~4px grey rail, ~14px knob (D-57).
    ui.spacing_mut().slider_rail_height = 4.0;
    ui.style_mut().visuals.handle_shape = egui::style::HandleShape::Circle;
    let dark = ui.style().visuals.dark_mode;
    let rail = if dark {
        Color32::from_rgb(0x55, 0x55, 0x5c)
    } else {
        Color32::from_rgb(0xd8, 0xd8, 0xd8)
    };
    let knob = if dark {
        Color32::from_rgb(0xe8, 0xe8, 0xec)
    } else {
        Color32::from_rgb(0x33, 0x33, 0x33)
    };
    let widgets = &mut ui.style_mut().visuals.widgets;
    widgets.inactive.bg_fill = rail;
    widgets.inactive.fg_stroke.color = knob;
    widgets.hovered.bg_fill = rail;
    widgets.hovered.fg_stroke.color = knob;
    widgets.active.bg_fill = rail;
    widgets.active.fg_stroke.color = knob;
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let font = egui::FontId::new(BODY, egui::FontFamily::Proportional);
        let color = ui.style().visuals.text_color();
        let galley = ui.painter().layout(label, font, color, 150.0);
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(150.0, galley.size().y.max(24.0)),
            egui::Sense::hover(),
        );
        let pos = egui::Pos2::new(rect.left(), rect.center().y - galley.size().y / 2.0);
        ui.painter().galley(pos, galley, color);
        ui.spacing_mut().slider_width = 200.0;
        changed = ui.add(slider).changed();
    });
    changed
}

pub fn show(app: &mut OpenMdApp, ctx: &Context, l: Lang) {
    // Open/close transitions (every close path funnels
    // through here next frame): clear the D-52 feedback
    // note on both close and reopen, and undo a search
    // auto-jump so it never becomes the persisted tab.
    let was_open = ctx
        .data_mut(|d| d.get_temp::<bool>(settings_was_open_id()))
        .unwrap_or(false);
    if !app.settings_open {
        if was_open {
            clear_conf_open_feedback(ctx);
            let jumped = ctx
                .data_mut(|d| d.get_temp::<bool>(settings_search_jumped_id()))
                .unwrap_or(false);
            if jumped {
                app.settings_tab =
                    SettingsTab::from_code(&app.config.last_settings_tab);
                ctx.data_mut(|d| {
                    d.remove::<bool>(settings_search_jumped_id())
                });
            }
            ctx.data_mut(|d| d.insert_temp(settings_was_open_id(), false));
        }
        return;
    }
    if !was_open {
        clear_conf_open_feedback(ctx);
        ctx.data_mut(|d| d.insert_temp(settings_was_open_id(), true));
    }
    app.spell.ensure_init();
    let screen = ctx.screen_rect();
    let page_rect = egui::Rect::from_min_max(
        egui::Pos2::new(screen.min.x, screen.min.y + 28.0),
        screen.max,
    );
    let dark = is_dark(app);
    let ground = app.theme.panel;
    let mut close = false;
    let mut changed = false;
    let search_id = egui::Id::new("settings-search");
    let mut query: String = ctx.data_mut(|d| d.get_temp(search_id).unwrap_or_default());

    egui::Area::new(egui::Id::new("openmd-preferences"))
        // No egui fade-in: Typora's page replaces in one
        // frame (R12 settings appearance). default_size
        // keeps the first-ever open from painting one
        // clipped sizing-pass frame at the default area
        // size before settling (R13 D-163).
        .fade_in(false)
        .default_size(page_rect.size())
        .order(egui::Order::Foreground)
        .fixed_pos(page_rect.min)
        .show(ctx, |ui| {
            // A press that just closed a menu over
            // Preferences must not reach the controls
            // under it (combo trigger included).
            crate::menus::disable_for_menu_press(ui);
            ui.set_min_size(page_rect.size());
            ui.set_max_size(page_rect.size());
            let painter = ui.painter().clone();
            painter.rect_filled(page_rect, 0.0, ground);
            {
                let v = &mut ui.style_mut().visuals;
                let field = if dark { app.theme.panel_alt } else { Color32::WHITE };
                let hairline =
                    if dark { app.theme.border } else { Color32::from_rgb(0xc8, 0xc8, 0xc8) };
                for w in [
                    &mut v.widgets.inactive,
                    &mut v.widgets.hovered,
                    &mut v.widgets.active,
                    &mut v.widgets.open,
                ] {
                    w.weak_bg_fill = field;
                    w.bg_fill = field;
                    w.bg_stroke = egui::Stroke::new(1.0_f32, hairline);
                    // Typora's controls are square-cornered (D-59).
                    w.corner_radius = egui::CornerRadius::same(0);
                }
                v.widgets.hovered.weak_bg_fill =
                    if dark { app.theme.panel } else { Color32::from_rgb(0xf2, 0xf2, 0xf2) };
                v.selection.bg_fill = app.theme.accent;
                v.selection.stroke.color = on_fill(app.theme.accent);
                v.extreme_bg_color = field;
            }
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
            ui.spacing_mut().icon_width = 14.0;
            ui.spacing_mut().icon_spacing = 8.0;
            // Dropdowns/inputs 19px tall in Typora (D-59,
            // border-to-border); 17 + 1px padding each side.
            ui.spacing_mut().interact_size.y = 17.0;
            ui.spacing_mut().button_padding = egui::vec2(12.0, 1.0);

            let left_margin = (page_rect.width() * 0.071).clamp(24.0, 110.0);
            // ---- header: "Preferences" .... | × ----
            ui.horizontal(|ui| {
                ui.add_space(left_margin);
                ui.add_space(2.0);
                ui.vertical(|ui| {
                    ui.add_space(11.0);
                    ui.label(RichText::new(tr(l, "settings.title")).size(15.0));
                    ui.add_space(12.0);
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(18.0);
                    let (rect, resp) =
                        ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::click());
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            true,
                            tr(l, "dlg.close"),
                        )
                    });
                    // Vertical hairline left of × (Typora, D-77).
                    let sep_x = rect.left() - 14.0;
                    ui.painter().line_segment(
                        [
                            egui::Pos2::new(sep_x, rect.top() + 2.0),
                            egui::Pos2::new(sep_x, rect.bottom() - 2.0),
                        ],
                        egui::Stroke::new(
                            1.0_f32,
                            if dark {
                                app.theme.border
                            } else {
                                Color32::from_rgb(0xd2, 0xd2, 0xd2)
                            },
                        ),
                    );
                    let ctr = rect.center();
                    let col = if resp.hovered() { app.theme.text } else { app.theme.muted };
                    let p = ui.painter();
                    p.line_segment(
                        [
                            egui::Pos2::new(ctr.x - 6.0, ctr.y - 6.0),
                            egui::Pos2::new(ctr.x + 6.0, ctr.y + 6.0),
                        ],
                        egui::Stroke::new(1.6_f32, col),
                    );
                    p.line_segment(
                        [
                            egui::Pos2::new(ctr.x + 6.0, ctr.y - 6.0),
                            egui::Pos2::new(ctr.x - 6.0, ctr.y + 6.0),
                        ],
                        egui::Stroke::new(1.6_f32, col),
                    );
                    if resp.clicked() {
                        close = true;
                    }
                });
            });
            let sep_y = ui.cursor().min.y;
            painter.line_segment(
                [
                    egui::Pos2::new(page_rect.min.x, sep_y),
                    egui::Pos2::new(page_rect.max.x, sep_y),
                ],
                egui::Stroke::new(
                    1.0_f32,
                    if dark {
                        app.theme.border
                    } else {
                        Color32::from_rgb(0xd2, 0xd2, 0xd2)
                    },
                ),
            );
            // Search box / page title sit ~60px below the
            // header rule in Typora (y146 at 900px window
            // height, D-59); the spacers live inside the two
            // columns below so the right column's scroll
            // area can start at the header rule and its
            // scrollbar handle rides the full page height
            // like Typora's (R6 D-23: handle top y97).

            // Settings search (D-113): matching categories stay
            // in normal colour, the rest grey out in place; no
            // match anywhere replaces the page (below).
            let tabs = [
                (SettingsTab::File, "settings.file"),
                (SettingsTab::Editor, "settings.editor"),
                (SettingsTab::Image, "settings.image"),
                (SettingsTab::Markdown, "settings.markdown"),
                (SettingsTab::Export, "settings.export"),
                (SettingsTab::Appearance, "settings.appearance"),
                (SettingsTab::General, "settings.general"),
            ];
            let searching = !query.trim().is_empty();
            let matched: Vec<bool> = tabs
                .iter()
                .map(|(tab, key)| search_matches(*tab, &tr(l, key), &query))
                .collect();
            let no_results = searching && !matched.iter().any(|m| *m);
            if searching && !no_results {
                // Land on the first matching page when the
                // current one has no match.
                let current = tabs.iter().position(|(t, _)| *t == app.settings_tab);
                if current.is_none_or(|i| !matched[i]) {
                    if let Some(i) = matched.iter().position(|m| *m) {
                        // Search-driven jump: show the page
                        // but do not persist it as the last
                        // tab (R6 review) — close restores
                        // the persisted tab, a manual nav
                        // click takes over and persists.
                        app.settings_tab = tabs[i].0;
                        ctx.data_mut(|d| {
                            d.insert_temp(settings_search_jumped_id(), true)
                        });
                    }
                }
            }

            // Stash for row()'s search-hit highlight (D-52).
            ctx.data_mut(|d| {
                d.insert_temp(
                    egui::Id::new("settings-search-query"),
                    query.clone(),
                )
            });
            ui.horizontal_top(|ui| {
                ui.add_space(left_margin);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.add_space(60.0);
                    let resp = egui::TextEdit::singleline(&mut query)
                        .hint_text(tr(l, "settings.search_for"))
                        .desired_width(NAV_W - 12.0)
                        .margin(egui::vec2(6.0, 1.5))
                        .show(ui)
                        .response;
                    app.register_other_text_field(resp.id, TextFieldOwner::Settings);
                    if resp.has_focus() {
                        // Focus border (R6 D-113): the page's
                        // widget-stroke override above erased
                        // the TextEdit's own focus frame;
                        // Typora's is the sidebar-search blue
                        // #428BCA (D-33).
                        ui.painter().rect_stroke(
                            resp.rect.shrink(0.5),
                            0.0,
                            egui::Stroke::new(
                                1.0_f32,
                                if dark {
                                    crate::theme::blend(
                                        app.theme.accent,
                                        Color32::WHITE,
                                        0.25,
                                    )
                                } else {
                                    Color32::from_rgb(0x42, 0x8b, 0xca)
                                },
                            ),
                            egui::StrokeKind::Inside,
                        );
                    }
                    if searching {
                        // Clear (⊗) inside the box's right end,
                        // as in Typora (D-113).
                        let clear_rect = egui::Rect::from_center_size(
                            egui::pos2(resp.rect.right() - 12.0, resp.rect.center().y),
                            egui::vec2(20.0, resp.rect.height()),
                        );
                        let clear_resp = ui.interact(
                            clear_rect,
                            egui::Id::new("settings-search-clear"),
                            egui::Sense::click(),
                        );
                        clear_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                true,
                                tr(l, "search.close"),
                            )
                        });
                        let ctr = clear_rect.center();
                        let fill = if clear_resp.hovered() {
                            Color32::from_rgb(0x8a, 0x8a, 0x8a)
                        } else {
                            Color32::from_rgb(0xb5, 0xb5, 0xb5)
                        };
                        let p = ui.painter();
                        p.circle_filled(ctr, 6.0, fill);
                        let x_stroke = egui::Stroke::new(1.4_f32, Color32::WHITE);
                        p.line_segment(
                            [
                                egui::pos2(ctr.x - 2.6, ctr.y - 2.6),
                                egui::pos2(ctr.x + 2.6, ctr.y + 2.6),
                            ],
                            x_stroke,
                        );
                        p.line_segment(
                            [
                                egui::pos2(ctr.x + 2.6, ctr.y - 2.6),
                                egui::pos2(ctr.x - 2.6, ctr.y + 2.6),
                            ],
                            x_stroke,
                        );
                        if clear_resp.clicked() {
                            query.clear();
                            resp.request_focus();
                            ctx.request_repaint();
                        }
                    }
                    ui.add_space(16.0);
                    for (i, (tab, key)) in tabs.iter().enumerate() {
                        let label = tr(l, key);
                        let dimmed = searching && !matched[i];
                        if nav_row_search(
                            ui,
                            app,
                            &label,
                            app.settings_tab == *tab,
                            dimmed,
                        ) {
                            app.settings_tab = *tab;
                            if dimmed {
                                // Jumping to a greyed category
                                // leaves the search behind.
                                query.clear();
                            }
                            ctx.request_repaint();
                            // Manual choice: persists, and any
                            // earlier search jump is superseded.
                            ctx.data_mut(|d| {
                                d.remove::<bool>(settings_search_jumped_id())
                            });
                            app.config.last_settings_tab = tab.code().to_string();
                            changed = true;
                        }
                    }
                });
                ui.add_space(113.0);
                ui.vertical(|ui| {
                    let avail = ui.available_width();
                    ui.set_width(avail);
                    if no_results {
                        // Typora: no page title, just the
                        // centred message (D-113; the wording
                        // stays English in every UI language).
                        // The rect now starts at the header
                        // rule (R6 D-23 scroll restructure),
                        // which also lands the message on
                        // Typora's y530-538 instead of +25px.
                        let rect = egui::Rect::from_min_max(
                            ui.cursor().min,
                            egui::pos2(
                                page_rect.max.x,
                                page_rect.max.y,
                            ),
                        );
                        ui.painter().text(
                            egui::pos2(
                                rect.center().x,
                                rect.top() + (rect.height() * 0.55),
                            ),
                            egui::Align2::CENTER_CENTER,
                            format!("No results found for \"{}\"", query.trim()),
                            egui::FontId::new(BODY, egui::FontFamily::Proportional),
                            app.theme.text,
                        );
                        ui.allocate_exact_size(
                            egui::vec2(
                                rect.width(),
                                rect.height().min(ui.available_height()),
                            ),
                            egui::Sense::hover(),
                        );
                        return;
                    }
                    let title_key = match app.settings_tab {
                        SettingsTab::File => "settings.file",
                        SettingsTab::General => "settings.general",
                        SettingsTab::Editor => "settings.editor",
                        SettingsTab::Markdown => "settings.markdown",
                        SettingsTab::Export => "settings.export",
                        SettingsTab::Image => "settings.image",
                        SettingsTab::Appearance => "settings.appearance",
                        SettingsTab::Advanced => "settings.general",
                    };
                    // Export page title stays "Export" in Typora zh.
                    let title = if app.settings_tab == SettingsTab::Export
                        && matches!(l, Lang::ZhCn | Lang::ZhTw)
                    {
                        "Export".to_string()
                    } else {
                        tr(l, title_key)
                    };
                    // R6 D-23: the scroll area spans from
                    // just under the header rule to the
                    // window bottom (handle top y97, 8px
                    // #AEAEAE flush right, as Typora), with
                    // the title inside it — Typora scrolls
                    // the title away too. File/Editor/
                    // Markdown pages are taller than the
                    // viewport in Typora and always show the
                    // handle; the other pages fit at 900px
                    // and show none.
                    ui.add_space(13.0);
                    let body_h =
                        (page_rect.max.y - ui.cursor().min.y).max(160.0);
                    // While a dropdown is open the page must not
                    // scroll under it (D-99); the popup list
                    // still scrolls on its own.
                    let combo_open = combo_open_id(ctx).is_some();
                    let always_bar = matches!(
                        app.settings_tab,
                        SettingsTab::File
                            | SettingsTab::Editor
                            | SettingsTab::Markdown
                    );
                    // Wheel scrolling is driven by a fixed-
                    // duration tween like the document's
                    // (R15 D-178): egui's exponential
                    // smoothing landed a 3-notch settings
                    // scroll in 1 visible step / ~66 ms,
                    // where Typora takes 5 steps / ~229 ms.
                    // 185 ms since dyn7 C (R18: settle 242
                    // vs Typora 210, first change +40 ms;
                    // the half-frame advance in Tween::new
                    // removes the dead first frame).
                    // State lives in ctx temp data: the
                    // running tween, the last idle offset
                    // (scrollbar drags sync it), the last
                    // measured max offset and the tab it
                    // belongs to.
                    let wheel_id = egui::Id::new("settings-wheel-anim");
                    let (mut wheel_anim, mut wheel_offset, wheel_max, wheel_tab): (
                        Option<Tween>,
                        f32,
                        f32,
                        SettingsTab,
                    ) = ctx
                        .data(|d| d.get_temp(wheel_id))
                        .unwrap_or((None, 0.0, f32::MAX, app.settings_tab));
                    if wheel_tab != app.settings_tab {
                        wheel_anim = None;
                    }
                    let page_top = ui.cursor().min;
                    let page_wheel_rect = egui::Rect::from_min_max(
                        page_top,
                        egui::pos2(page_rect.max.x, page_rect.max.y),
                    );
                    // A modal over the settings page (every
                    // dialog except Settings itself, which
                    // `any_modal_dialog_open` includes) or a
                    // scrollbar drag cancels a running wheel
                    // tween and gates new wheel input, like
                    // an open dropdown (dyn4 F R4-06): the
                    // tween forces the scroll offset every
                    // frame, so it fought the drag and
                    // glided on behind dialogs.
                    let modal_over = app.confirm_modal_open()
                        || app.pending_load.is_some()
                        || app.about_open
                        || app.rename_target.is_some()
                        || app.delete_target.is_some()
                        || app.new_file_open
                        || app.draft_prompt.is_some()
                        || app.untitled_draft_prompt.is_some()
                        || app.table_picker_open
                        || app.pandoc_notice.is_some()
                        || app.md_reference_open
                        || app.word_count_open
                        || app.qo_open;
                    let scrollbar_drag = ctx.input(|i| {
                        settings_scrollbar_drag(
                            i.pointer.primary_down(),
                            i.pointer.press_origin(),
                            page_rect,
                            page_top.y,
                        )
                    });
                    if wheel_tween_cancel(combo_open, modal_over, scrollbar_drag) {
                        if let Some(anim) = wheel_anim.take() {
                            // Freeze at the current value;
                            // the idle sync below then
                            // follows egui's own offset
                            // (the drag's, once it moves).
                            wheel_offset = anim.value().0.max(0.0);
                        }
                    }
                    if !combo_open && !modal_over && !scrollbar_drag {
                        let (hover, raw, point_only) = ctx.input(|i| {
                            let mut point_only = true;
                            let mut any = false;
                            for e in &i.events {
                                if let egui::Event::MouseWheel {
                                    unit,
                                    delta,
                                    modifiers,
                                } = e
                                {
                                    any = true;
                                    if modifiers.ctrl
                                        || modifiers.command
                                        || modifiers.shift
                                        || *unit != egui::MouseWheelUnit::Point
                                        || delta.length() >= 8.0
                                    {
                                        point_only = false;
                                    }
                                }
                            }
                            (
                                i.pointer.hover_pos(),
                                i.raw_scroll_delta,
                                any && point_only,
                            )
                        });
                        if raw.y != 0.0
                            && hover.is_some_and(|p| page_wheel_rect.contains(p))
                            && !ctx.input(|i| {
                                i.modifiers.ctrl || i.modifiers.command || i.modifiers.shift
                            })
                        {
                            let cur = wheel_anim
                                .map(|a| a.value().0)
                                .unwrap_or(wheel_offset);
                            let base = wheel_anim.map(|a| a.to).unwrap_or(cur);
                            let to = (base - raw.y).clamp(0.0, wheel_max.max(0.0));
                            if point_only {
                                wheel_anim = None;
                                wheel_offset = to;
                                // Force one frame at the new
                                // offset via a zero-length
                                // tween below.
                                wheel_anim = Some(Tween::new(to, to, 1.0, Ease::OutQuad));
                            } else if (to - cur).abs() >= 0.5 {
                                wheel_anim =
                                    Some(Tween::new(cur, to, 185.0, Ease::OutQuad));
                            }
                            request_anim_repaint(ctx);
                        }
                    }
                    let mut scroll_area = egui::ScrollArea::vertical()
                        .max_height(body_h)
                        .auto_shrink([false, false])
                        .scroll_bar_visibility(if always_bar {
                            egui::containers::scroll_area::ScrollBarVisibility::AlwaysVisible
                        } else {
                            egui::containers::scroll_area::ScrollBarVisibility::VisibleWhenNeeded
                        })
                        .scroll_source(egui::containers::scroll_area::ScrollSource {
                            scroll_bar: !combo_open && !modal_over,
                            drag: !combo_open && !modal_over,
                            // Driven by the tween above.
                            mouse_wheel: false,
                        });
                    if let Some(anim) = wheel_anim {
                        let (value, done) = anim.value();
                        scroll_area = scroll_area.vertical_scroll_offset(value.max(0.0));
                        if done {
                            wheel_anim = None;
                            wheel_offset = value.max(0.0);
                        } else {
                            request_anim_repaint(ctx);
                        }
                    }
                    let scroll_out = scroll_area.show(ui, |ui| {
                            ui.add_space(47.0);
                            ui.label(RichText::new(title).size(24.0));
                            // R9 D-64: 21 (was 22) puts the
                            // first-row select on Typora's
                            // y207-226 (file/image/general),
                            // so its list opens at y227.
                            ui.add_space(21.0);
                            // Export's right panel reaches x1383
                            // in Typora (D-56); other pages cap
                            // at the measured 928px column. The
                            // scrollbar itself rides the window
                            // edge (D-101).
                            let cap = if app.settings_tab == SettingsTab::Export {
                                // 964: panel right edge x1383
                                // at 1400px wide (D-56).
                                964.0
                            } else {
                                928.0
                            };
                            ui.set_width((ui.available_width() - 10.0).min(cap));
                            if page(app, ui, l, ctx) {
                                changed = true;
                            }
                            // Typora's File/Editor pages run
                            // past the fold (handle 771/745px
                            // of the 803px track at 900px
                            // tall, R6 D-23); OpenMD's denser
                            // rows fit, so pad the bottom to
                            // the same scroll range instead of
                            // a full-height handle.
                            let bottom_pad = match app.settings_tab {
                                SettingsTab::File => 188.0,
                                SettingsTab::Editor => 126.0,
                                // Markdown (R7/R8 D-23): with
                                // the math/spaces sections
                                // restored the handle was 515px
                                // vs Typora's 447px; Typora's
                                // page bottom margin accounts
                                // for the rest of the scroll
                                // range. R8 added the missing
                                // 「导出与打印」 row (+33px of
                                // content) and cut this pad by
                                // 25px so the scrolled-to-bottom
                                // last row lands on Typora's
                                // y769–788 (was y747–763) while
                                // the handle stays ~451px.
                                SettingsTab::Markdown => 105.0,
                                _ => 30.0,
                            };
                            ui.add_space(bottom_pad);
                        });
                    let measured_max =
                        (scroll_out.content_size.y - scroll_out.inner_rect.height()).max(0.0);
                    if wheel_anim.is_none() {
                        // Idle: follow scrollbar drags and
                        // tab switches from egui's own state.
                        wheel_offset = scroll_out.state.offset.y;
                    }
                    ctx.data_mut(|d| {
                        d.insert_temp(
                            wheel_id,
                            (wheel_anim, wheel_offset, measured_max, app.settings_tab),
                        )
                    });
                });
            });
        });
    ctx.data_mut(|d| d.insert_temp(search_id, query));
    if changed {
        app.apply_config_live(ctx);
    }
    if close {
        app.settings_open = false;
        crate::config::load_conf_advanced(&mut app.config);
        app.bindings = crate::keybindings::load_bindings();
        app.apply_config_live(ctx);
    }
}

fn page(app: &mut OpenMdApp, ui: &mut Ui, l: Lang, ctx: &Context) -> bool {
    let c = colors(app);
    let mut changed = false;
    match app.settings_tab {
        SettingsTab::File => {
            row(ui, c.muted, &tr(l, "settings.startup_option"), None, true, |ui| {
                let mut v = app.config.startup_option.clone();
                if combo_str(
                    ui,
                    "startup-option",
                    &mut v,
                    &[
                        ("new_file", tr(l, "settings.startup_new")),
                        ("restore", tr(l, "settings.startup_restore")),
                        ("blank", tr(l, "settings.startup_blank")),
                    ],
                    combo_w(ui),
                ) {
                    app.config.startup_option = v;
                    app.config.restore_session = app.config.startup_option == "restore";
                    changed = true;
                }
            });
            row(ui, c.muted, &format!("{}\u{1}", tr(l, "settings.outline")), None, false, |ui| {
                if check(
                    ui,
                    c,
                    &mut app.config.outline_collapsible,
                    tr(l, "settings.outline_collapsible"),
                ) {
                    changed = true;
                }
            });
            row(ui, c.muted, &tr(l, "settings.default_ext"), None, false, |ui| {
                let mut v = app.config.default_file_extension.clone();
                let options: Vec<(&str, String)> = crate::fileindex::MARKDOWN_EXTS
                    .iter()
                    .map(|e| {
                        (
                            *e,
                            if *e == "md" {
                                "Markdown (.md)".to_string()
                            } else if *e == "txt" || *e == "text" {
                                format!("Plain Text (.{e})")
                            } else {
                                format!("Markdown (.{e})")
                            },
                        )
                    })
                    .collect();
                if combo_str(ui, "default-ext", &mut v, &options, combo_w(ui)) {
                    app.config.default_file_extension = v;
                    changed = true;
                }
            });
            row(ui, c.muted, &tr(l, "settings.sec_save"), None, false, |ui| {
                let mut autosave = app.config.autosave_minutes > 0;
                if check(ui, c, &mut autosave, tr(l, "settings.autosave_check")) {
                    app.config.autosave_minutes = if autosave {
                        app.config.autosave_interval_minutes.max(1)
                    } else {
                        0
                    };
                    changed = true;
                }
                if autosave {
                    let mut mins = app.config.autosave_minutes;
                    if slider_row(
                        ui,
                        tr(l, "settings.autosave"),
                        egui::Slider::new(&mut mins, 1..=60),
                    ) {
                        app.config.autosave_minutes = mins;
                        app.config.autosave_interval_minutes = mins;
                        changed = true;
                    }
                }
                if check(
                    ui,
                    c,
                    &mut app.config.autosave_on_switch,
                    tr(l, "settings.autosave_switch"),
                ) {
                    changed = true;
                }
                if btn(ui, tr(l, "settings.recover_drafts")) {
                    app.untitled_draft_queue = OpenMdApp::scan_untitled_drafts();
                    app.advance_untitled_draft_prompt();
                    app.settings_open = false;
                }
            });
            row(ui, c.muted, &format!("{}\u{1}", tr(l, "settings.recent_dirs")), None, false, |ui| {
                if check(
                    ui,
                    c,
                    &mut app.config.record_history,
                    tr(l, "settings.record_history"),
                ) {
                    changed = true;
                }
                if btn(ui, tr(l, "settings.clear_history")) {
                    app.clear_recent_files();
                }
            });
            row(
                ui,
                c.muted,
                &tr(l, "settings.drop_title"),
                None,
                false,
                |ui| {
                    for (label_key, field, id) in [
                        ("settings.drop_folder", &mut app.config.drop_folder_action, "drop-folder"),
                        (
                            "settings.drop_markdown",
                            &mut app.config.drop_markdown_action,
                            "drop-md",
                        ),
                        (
                            "settings.drop_importable",
                            &mut app.config.drop_importable_action,
                            "drop-import",
                        ),
                    ] {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(tr(l, label_key)).size(BODY));
                            let mut v = field.clone();
                            if combo_str(
                                ui,
                                id,
                                &mut v,
                                &[
                                    ("open", tr(l, "settings.drop_open")),
                                    ("import", tr(l, "settings.drop_import")),
                                    ("ignore", tr(l, "settings.drop_ignore")),
                                ],
                                240.0,
                            ) {
                                *field = v;
                                changed = true;
                            }
                        });
                    }
                },
            );
            row(
                ui,
                c.muted,
                &tr(l, "settings.tree_lib"),
                Some(tr(l, "settings.tree_lib_note")),
                false,
                |ui| {
                    if check(
                        ui,
                        c,
                        &mut app.config.show_hidden_files,
                        tr(l, "settings.show_hidden"),
                    ) {
                        app.tree_stale = true;
                        changed = true;
                    }
                    for (label_key, field, id) in [
                        (
                            "settings.file_tree_label",
                            &mut app.config.file_tree_filter,
                            "tree-filter",
                        ),
                        (
                            "settings.library_label",
                            &mut app.config.articles_filter,
                            "lib-filter",
                        ),
                    ] {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(tr(l, label_key)).size(BODY));
                            let mut v = field.clone();
                            if combo_str(
                                ui,
                                id,
                                &mut v,
                                &[
                                    ("supported", tr(l, "settings.filter_supported")),
                                    ("markdown", tr(l, "settings.filter_markdown")),
                                    ("all", tr(l, "settings.filter_all")),
                                ],
                                320.0,
                            ) {
                                *field = v;
                                app.tree_stale = true;
                                app.articles_dirty = true;
                                changed = true;
                            }
                        });
                    }
                },
            );
        }
        SettingsTab::Editor => {
            note(ui, c.muted, tr(l, "settings.restart_note"));
            ui.add_space(10.0);
            row(
                ui,
                c.muted,
                &tr(l, "settings.default_indent"),
                Some(tr(l, "settings.default_indent_note")),
                true,
                |ui| {
                    ui.horizontal(|ui| {
                        let mut indent = app.config.default_indent.to_string();
                        if combo_str(
                            ui,
                            "default-indent",
                            &mut indent,
                            &[
                                ("2", "2".to_string()),
                                ("3", "3".to_string()),
                                ("4", "4".to_string()),
                                ("8", "8".to_string()),
                            ],
                            64.0,
                        ) {
                            if let Ok(n) = indent.parse::<u8>() {
                                app.config.default_indent = n;
                                app.config.tab_width = n;
                                changed = true;
                            }
                        }
                        if ui.available_width() > 560.0 {
                            // Preview box x836 at 1400px wide
                            // (D-54: was 804, 32px left of Typora).
                            ui.add_space(110.0);
                        }
                        // Indent preview box, as in Typora.
                        let preview = format!(
                            "> Quote\n- List item\n{}1. sub-bullet\n{}line2",
                            " ".repeat(app.config.default_indent as usize),
                            " ".repeat(app.config.default_indent as usize + 2)
                        );
                        egui::Frame::new()
                            .stroke(egui::Stroke::new(1.0_f32, c.border))
                            .inner_margin(egui::Margin::same(8))
                            .show(ui, |ui| {
                                // Typora preview box 344px wide
                                // (326 + 16 margin + 2 stroke, D-54).
                                ui.set_min_width(326.0);
                                ui.label(RichText::new(preview).size(12.0).monospace());
                            });
                    });
                    if check(
                        ui,
                        c,
                        &mut app.config.align_indent,
                        tr(l, "settings.align_indent"),
                    ) {
                        changed = true;
                    }
                },
            );
            row(ui, c.muted, &tr(l, "settings.paired_symbols"), None, false, |ui| {
                if check(
                    ui,
                    c,
                    &mut app.config.auto_pair_brackets,
                    tr(l, "settings.match_brackets"),
                ) {
                    changed = true;
                }
                if check(
                    ui,
                    c,
                    &mut app.config.match_markdown_chars,
                    tr(l, "settings.match_md_chars"),
                ) {
                    changed = true;
                }
            });
            row(ui, c.muted, &tr(l, "settings.autocomplete"), None, false, |ui| {
                if check(
                    ui,
                    c,
                    &mut app.config.emoji_completion,
                    tr(l, "settings.emoji_completion"),
                ) {
                    changed = true;
                }
            });
            row(ui, c.muted, &tr(l, "settings.instant_render"), None, false, |ui| {
                if check(
                    ui,
                    c,
                    &mut app.config.instant_render,
                    tr(l, "settings.instant_render_check"),
                ) {
                    changed = true;
                }
            });
            row(ui, c.muted, &tr(l, "settings.default_copy"), None, false, |ui| {
                if check(
                    ui,
                    c,
                    &mut app.config.copy_plain_as_markdown,
                    tr(l, "settings.copy_plain_md"),
                ) {
                    changed = true;
                }
                if check(
                    ui,
                    c,
                    &mut app.config.copy_cut_whole_line,
                    tr(l, "settings.copy_whole_line"),
                ) {
                    changed = true;
                }
            });
            row(
                ui,
                c.muted,
                &tr(l, "settings.default_line_ending"),
                Some(tr(l, "settings.default_line_ending_note")),
                false,
                |ui| {
                    ui.horizontal(|ui| {
                        if radio(
                            ui,
                            c,
                            app.config.default_line_ending == "lf",
                            tr(l, "edit.line_ending_lf"),
                        ) {
                            app.config.default_line_ending = "lf".to_string();
                            changed = true;
                        }
                        ui.add_space(40.0);
                        if radio(
                            ui,
                            c,
                            app.config.default_line_ending == "crlf",
                            tr(l, "edit.line_ending_crlf"),
                        ) {
                            app.config.default_line_ending = "crlf".to_string();
                            changed = true;
                        }
                    });
                },
            );
            // R9 D-69: Typora's spell trigger sits at
            // y726-745; the editor page's cumulative row
            // pitch left ours 12px high (y714-733). This gap
            // lands it on Typora's anchor (bottom pad cut by
            // the same amount, handle unchanged).
            ui.add_space(12.0);
            row(
                ui,
                c.muted,
                &format!(
                    "{}  {}",
                    tr(l, "settings.sec_spell"),
                    tr(l, "settings.spell_default_note")
                ),
                None,
                false,
                |ui| {
                let mut spell_value = if !app.config.spellcheck {
                    "off".to_string()
                } else {
                    app.config.spell_language.clone()
                };
                // D-69 (R8): Typora's exact list — auto /
                // 不使用拼写检查 / separator / its 32
                // languages in its own order (not
                // alphabetical: Limba Română before
                // Nederlands before Magyar, فارسی before
                // العربية, 한국어/中文/日本語/עברית last).
                // Installed dictionaries outside that list
                // (user-dropped) and a current value outside
                // it stay selectable, appended after it.
                let mut owned: Vec<(String, String)> =
                    crate::spell::TYPORA_SPELL_LANGUAGES
                        .iter()
                        .map(|s| {
                            (
                                s.to_string(),
                                crate::spell::language_display_name(s),
                            )
                        })
                        .collect();
                let mut extras: Vec<String> = app
                    .spell_installed_languages()
                    .into_iter()
                    .filter(|s| {
                        !crate::spell::TYPORA_SPELL_LANGUAGES
                            .contains(&s.as_str())
                    })
                    .collect();
                if spell_value != "auto"
                    && spell_value != "off"
                    && !crate::spell::TYPORA_SPELL_LANGUAGES
                        .contains(&spell_value.as_str())
                    && !extras.contains(&spell_value)
                {
                    extras.push(spell_value.clone());
                }
                extras.sort_by(|a, b| {
                    crate::spell::language_display_name(a)
                        .cmp(&crate::spell::language_display_name(b))
                });
                for s in extras {
                    let label = crate::spell::language_display_name(&s);
                    owned.push((s, label));
                }
                let mut options: Vec<(&str, String)> = vec![
                    ("auto", tr(l, "settings.spell_auto")),
                    ("off", tr(l, "settings.spell_off_option")),
                    (COMBO_SEPARATOR, String::new()),
                ];
                for (v, label) in &owned {
                    options.push((v.as_str(), label.clone()));
                }
                // D-69: Typora's spell popup viewport is
                // 500px (502 incl. borders), not the
                // language list's 520px.
                if combo_str_capped(
                    ui,
                    "spell-language",
                    &mut spell_value,
                    &options,
                    combo_w(ui),
                    500.0,
                ) {
                    if spell_value == "off" {
                        app.config.spellcheck = false;
                        changed = true;
                    } else {
                        app.config.spellcheck = true;
                        app.set_spell_language(&spell_value);
                        changed = true;
                    }
                }
                // Typora shows no dictionary row when a
                // dictionary is present (D-54/D-69); keep the
                // download affordance only when it is missing.
                if !app.spell.available() {
                ui.horizontal(|ui| {
                    let dict = if app.spell.available() {
                        app.spell.dict_name.clone()
                    } else {
                        tr_fmt(l, "status.spell_missing_lang", &[&app.spell.language.clone()])
                    };
                    ui.label(RichText::new(tr_fmt(l, "settings.spell_dict", &[&dict])).size(BODY));
                    let label =
                        format!("{} ({})", tr(l, "settings.spell_download"), app.spell.language);
                    if ui
                        .add_enabled(
                            app.spell_download_rx.is_none(),
                            egui::Button::new(RichText::new(label).size(BODY)),
                        )
                        .clicked()
                    {
                        app.spell_download();
                    }
                });
                }
            });
            row(ui, c.muted, &tr(l, "settings.typewriter"), None, false, |ui| {
                if check(
                    ui,
                    c,
                    &mut app.config.typewriter_center,
                    tr(l, "settings.typewriter_center"),
                ) {
                    changed = true;
                }
                if btn(ui, tr(l, "settings.exit_typewriter_focus")) {
                    app.typewriter_mode = false;
                    app.focus_mode = false;
                }
            });
        }
        SettingsTab::Image => {
            row(
                ui,
                c.muted,
                &format!(
                    "{}  {}",
                    tr(l, "settings.sec_insert_image"),
                    tr(l, "settings.learn_more")
                ),
                None,
                true,
                |ui| {
                    hl(ui, "image insert 插入图片 图像", |ui| {
                    let mut v = app.config.image_insert_rule.clone();
                    if combo_str(
                        ui,
                        "image-rule",
                        &mut v,
                        &[
                            ("none", tr(l, "settings.img_rule_none")),
                            ("copy_folder", tr(l, "settings.img_rule_copy")),
                            ("upload", tr(l, "settings.img_rule_upload")),
                        ],
                        combo_w(ui),
                    ) {
                        app.config.image_insert_rule = v;
                        app.config.image_upload_on_insert =
                            app.config.image_insert_rule == "upload";
                        changed = true;
                    }
                    if app.config.image_insert_rule == "copy_folder" {
                        ui.label(RichText::new(tr(l, "settings.img_copy_folder")).size(BODY));
                        let mut folder =
                            app.config.image_copy_to_folder.clone().unwrap_or_default();
                        let resp = egui::TextEdit::singleline(&mut folder)
                            .desired_width(combo_w(ui))
                            .show(ui)
                            .response;
                        app.register_other_text_field(resp.id, TextFieldOwner::Settings);
                        if resp.changed() {
                            app.config.image_copy_to_folder = if folder.trim().is_empty() {
                                None
                            } else {
                                Some(folder.trim().to_string())
                            };
                            changed = true;
                        }
                    }
                    });
                    ui.add_space(10.0);
                    hl(ui, "image 图片 本地位置 网络位置 yaml 上传图片", |ui| {
                    if check(
                        ui,
                        c,
                        &mut app.config.image_apply_local,
                        tr(l, "settings.img_apply_local"),
                    ) {
                        changed = true;
                    }
                    if check(
                        ui,
                        c,
                        &mut app.config.image_apply_network,
                        tr(l, "settings.img_apply_network"),
                    ) {
                        changed = true;
                    }
                    if check(
                        ui,
                        c,
                        &mut app.config.image_yaml_upload,
                        tr(l, "settings.img_yaml_upload"),
                    ) {
                        changed = true;
                    }
                    });
                },
            );
            // Typora's Image page sections sit lower than the
            // shared row rhythm (D-55: syntax row −16px, upload
            // row −26px at 900px tall); pad this page only.
            ui.add_space(6.0);
            row(
                ui,
                c.muted,
                &format!(
                    "{}  {}\u{1}",
                    tr(l, "settings.img_syntax"),
                    tr(l, "settings.learn_more")
                ),
                None,
                false,
                |ui| {
                    hl(ui, "relative path 相对路径", |ui| {
                    if check(
                        ui,
                        c,
                        &mut app.config.image_use_relative_path,
                        tr(l, "settings.img_relative"),
                    ) {
                        changed = true;
                    }
                    });
                    hl(ui, "image 图片 relative prefix escape url 转义", |ui| {
                    let mut prefix = app.config.image_relative_prefix;
                    if check_enabled(
                        ui,
                        c,
                        &mut prefix,
                        tr(l, "settings.img_relative_prefix"),
                        app.config.image_use_relative_path,
                    ) {
                        app.config.image_relative_prefix = prefix;
                        changed = true;
                    }
                    if check(
                        ui,
                        c,
                        &mut app.config.image_escape_url,
                        tr(l, "settings.img_escape_url"),
                    ) {
                        changed = true;
                    }
                    });
                },
            );
            ui.add_space(10.0);
            row(
                ui,
                c.muted,
                &format!(
                    "{}  {}",
                    tr(l, "settings.upload_service"),
                    tr(l, "settings.learn_more")
                ),
                None,
                false,
                |ui| {
                    hl(ui, "image upload uploader 上传服务 图片 picgo ipic github", |ui| {
                    ui.horizontal(|ui| {
                        // Label column + wide dropdown, as in
                        // Typora (D-55). R6: dropdown left
                        // edge x808 vs Typora's 783 with the
                        // right edge already aligned at 1158 —
                        // the label column was 25px too wide
                        // and the dropdown 25px too narrow.
                        let (label_rect, _) = ui.allocate_exact_size(
                            egui::vec2(121.0, 18.0),
                            egui::Sense::hover(),
                        );
                        ui.painter().text(
                            egui::Pos2::new(label_rect.left(), label_rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            tr(l, "settings.img_uploader"),
                            egui::FontId::new(BODY, egui::FontFamily::Proportional),
                            c.text,
                        );
                        let mut v = if app.config.image_upload_on_insert
                            || app.config.image_insert_rule == "upload"
                        {
                            app.config.image_uploader.clone()
                        } else {
                            "none".to_string()
                        };
                        if combo_str(
                            ui,
                            "image-uploader",
                            &mut v,
                            &[
                                ("none", tr(l, "settings.uploader_none")),
                                ("picgo", tr(l, "settings.img_uploader_picgo")),
                                ("ipic", tr(l, "settings.uploader_ipic")),
                                ("github", tr(l, "settings.uploader_github")),
                                ("custom", tr(l, "settings.img_uploader_custom")),
                            ],
                            // Right edge x1158 at 1400px wide
                            // (D-55), left edge x783 (R6).
                            (combo_w(ui) - 134.0).max(200.0),
                        ) {
                            if v == "none" {
                                app.config.image_upload_on_insert = false;
                                if app.config.image_insert_rule == "upload" {
                                    app.config.image_insert_rule = "none".to_string();
                                }
                            } else {
                                app.config.image_uploader = v;
                                app.config.image_upload_on_insert = true;
                                app.config.image_insert_rule = "upload".to_string();
                            }
                            changed = true;
                        }
                    });
                    let uploader_active = app.config.image_upload_on_insert
                        || app.config.image_insert_rule == "upload";
                    if uploader_active && app.config.image_uploader == "github" {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(tr(l, "settings.github_repo_field"))
                                    .size(BODY),
                            );
                            let resp = egui::TextEdit::singleline(
                                &mut app.config.image_github_repo,
                            )
                            .hint_text("owner/repo")
                            .desired_width(240.0)
                            .show(ui)
                            .response;
                            app.register_other_text_field(
                                resp.id,
                                TextFieldOwner::Settings,
                            );
                            if resp.changed() {
                                changed = true;
                            }
                        });
                        note(ui, c.muted, tr(l, "settings.github_token_note"));
                    }
                    if uploader_active && app.config.image_uploader == "ipic" {
                        note(ui, c.muted, tr(l, "settings.ipic_note"));
                    }
                    // Typora reveals the command box only for a
                    // custom uploader (D-55).
                    if uploader_active && app.config.image_uploader == "custom" {
                    ui.label(RichText::new(tr(l, "settings.img_uploader_command")).size(BODY));
                    let resp =
                        egui::TextEdit::singleline(&mut app.config.image_uploader_command)
                            .desired_width(combo_w(ui))
                            .show(ui)
                            .response;
                    app.register_other_text_field(resp.id, TextFieldOwner::Settings);
                    if resp.changed() {
                        changed = true;
                    }
                    }
                    });
                },
            );
        }
        SettingsTab::Markdown => {
            note(ui, c.muted, tr(l, "settings.restart_note"));
            ui.add_space(10.0);
            row(
                ui,
                c.muted,
                &format!("{}\u{1}", tr(l, "settings.md_syntax")),
                Some(tr(l, "settings.md_syntax_note")),
                true,
                |ui| {
                    ui.horizontal(|ui| {
                        if check(
                            ui,
                            c,
                            &mut app.config.markdown_strict,
                            tr(l, "settings.strict_mode"),
                        ) {
                            changed = true;
                        }
                        ui.label(
                            RichText::new(tr(l, "settings.learn_more"))
                                .size(BODY)
                                .underline(),
                        );
                    });
                    for (label_key, field, id, options) in [
                        (
                            "settings.heading_style",
                            &mut app.config.heading_style,
                            "heading-style",
                            vec![("atx", "atx (#)".to_string()), ("setext", "setext (===)".to_string())],
                        ),
                        (
                            "settings.unordered_list",
                            &mut app.config.unordered_marker,
                            "unordered-marker",
                            vec![
                                ("-", "-".to_string()),
                                ("*", "*".to_string()),
                                ("+", "+".to_string()),
                            ],
                        ),
                        (
                            "settings.ordered_list",
                            &mut app.config.ordered_list_style,
                            "ordered-style",
                            vec![
                                ("sequential", tr(l, "settings.ordered_sequential")),
                                ("ones", tr(l, "settings.ordered_ones")),
                            ],
                        ),
                    ] {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(tr(l, label_key)).size(BODY));
                            let mut v = field.clone();
                            if combo_str(ui, id, &mut v, &options, 320.0) {
                                *field = v;
                                changed = true;
                            }
                        });
                    }
                },
            );
            row(ui, c.muted, &format!("{}\u{1}", tr(l, "settings.extensions2")), None, false, |ui| {
                if check(ui, c, &mut app.config.autolink, tr(l, "settings.autolink")) {
                    changed = true;
                }
                if check(
                    ui,
                    c,
                    &mut app.config.extensions.inline_math,
                    tr(l, "settings.inline_math2"),
                ) {
                    changed = true;
                }
                if check(
                    ui,
                    c,
                    &mut app.config.extensions.subscript,
                    tr(l, "settings.subscript2"),
                ) {
                    changed = true;
                }
                if check(
                    ui,
                    c,
                    &mut app.config.extensions.superscript,
                    tr(l, "settings.superscript2"),
                ) {
                    changed = true;
                }
                if check(
                    ui,
                    c,
                    &mut app.config.extensions.highlight,
                    tr(l, "settings.highlight2"),
                ) {
                    changed = true;
                }
                if check(
                    ui,
                    c,
                    &mut app.config.extensions.callouts,
                    tr(l, "settings.callouts2"),
                ) {
                    changed = true;
                }
                ui.horizontal(|ui| {
                    if check(
                        ui,
                        c,
                        &mut app.config.extensions.diagrams,
                        tr(l, "settings.diagrams2"),
                    ) {
                        changed = true;
                    }
                    if btn(ui, tr(l, "settings.diagram_options")) {
                        let id = egui::Id::new("diagram-options-open");
                        let cur: bool =
                            ui.ctx().data_mut(|d| d.get_temp(id).unwrap_or(false));
                        ui.ctx().data_mut(|d| d.insert_temp(id, !cur));
                    }
                });
                // Diagram Options expands in place: theme
                // selection wired to the renderer (D-67).
                let diagram_open: bool = ui
                    .ctx()
                    .data_mut(|d| d.get_temp(egui::Id::new("diagram-options-open")).unwrap_or(false));
                if diagram_open {
                    ui.horizontal(|ui| {
                        ui.add_space(21.0);
                        ui.label(RichText::new(tr(l, "settings.diagram_theme")).size(BODY));
                        let mut v = app.config.diagram_theme.clone();
                        if combo_str(
                            ui,
                            "diagram-theme",
                            &mut v,
                            &[
                                ("auto", tr(l, "settings.diagram_theme_auto")),
                                ("light", tr(l, "settings.diagram_theme_light")),
                                ("dark", tr(l, "settings.diagram_theme_dark")),
                            ],
                            240.0,
                        ) {
                            app.config.diagram_theme = v;
                            changed = true;
                        }
                    });
                }
            });
            ui.add_space(30.0);
            row(
                ui,
                c.muted,
                &format!(
                    "{}  {}\u{1}",
                    tr(l, "settings.smart_punct2"),
                    tr(l, "settings.learn_more")
                ),
                None,
                false,
                |ui| {
                    let mut mode = if app.config.smart_punctuation {
                        "typing".to_string()
                    } else {
                        "off".to_string()
                    };
                    if combo_str(
                        ui,
                        "smart-mode",
                        &mut mode,
                        &[
                            ("typing", tr(l, "settings.smart_on_typing")),
                            ("off", tr(l, "settings.smart_off")),
                        ],
                        combo_w(ui),
                    ) {
                        app.config.smart_punctuation = mode == "typing";
                        changed = true;
                    }
                    ui.horizontal(|ui| {
                        if check(
                            ui,
                            c,
                            &mut app.config.smart_quotes,
                            tr(l, "edit.smart_quotes"),
                        ) {
                            changed = true;
                        }
                        ui.label(RichText::new("\"abc\"").size(BODY).color(c.muted));
                        ui.label(RichText::new("'abc'").size(BODY).color(c.muted));
                    });
                    if check(
                        ui,
                        c,
                        &mut app.config.smart_dashes,
                        tr(l, "edit.smart_dashes"),
                    ) {
                        changed = true;
                    }
                    // Typora's fifth Markdown-page ? sits on
                    // the Unicode punctuation line itself
                    // (D-87), at the row glyphs' x.
                    let unicode_top = ui.cursor().top();
                    let unicode_left = ui.max_rect().left();
                    if check(
                        ui,
                        c,
                        &mut app.config.unicode_punctuation,
                        tr(l, "settings.unicode_punct"),
                    ) {
                        changed = true;
                    }
                    help_glyph(
                        ui,
                        c.muted,
                        egui::pos2(unicode_left + 524.0, unicode_top + 8.0),
                    );
                },
            );
            ui.add_space(20.0);
            row(ui, c.muted, &format!("{}\u{1}", tr(l, "settings.code_block_sec")), None, false, |ui| {
                if check(
                    ui,
                    c,
                    &mut app.config.code_line_numbers,
                    tr(l, "settings.code_line_numbers"),
                ) {
                    changed = true;
                }
                if check(ui, c, &mut app.config.code_wrap, tr(l, "settings.code_wrap")) {
                    changed = true;
                }
                if check(
                    ui,
                    c,
                    &mut app.config.code_shift_tab_indent,
                    tr(l, "settings.code_shift_tab"),
                ) {
                    changed = true;
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new(tr(l, "settings.code_indent")).size(BODY));
                    let mut v = app.config.code_indent.to_string();
                    if combo_str(
                        ui,
                        "code-indent",
                        &mut v,
                        &[
                            ("2", "2".to_string()),
                            ("4", "4".to_string()),
                            ("8", "8".to_string()),
                        ],
                        320.0,
                    ) {
                        if let Ok(n) = v.parse::<u8>() {
                            app.config.code_indent = n;
                            changed = true;
                        }
                    }
                });
                // Below-the-fold code rows in Typora
                // (R7 D-23): default language + auto-add.
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let (label_rect, _) = ui.allocate_exact_size(
                        egui::vec2(235.0, 18.0),
                        egui::Sense::hover(),
                    );
                    ui.painter().text(
                        egui::Pos2::new(label_rect.left(), label_rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        tr(l, "settings.code_default_lang"),
                        egui::FontId::new(BODY, egui::FontFamily::Proportional),
                        c.text,
                    );
                    let resp = egui::TextEdit::singleline(
                        &mut app.config.code_default_language,
                    )
                    .hint_text(tr(l, "settings.code_default_lang_empty"))
                    .desired_width(265.0)
                    .show(ui)
                    .response;
                    app.register_other_text_field(resp.id, TextFieldOwner::Settings);
                    if resp.changed() {
                        changed = true;
                    }
                });
                let auto_top = ui.cursor().top();
                let auto_left = ui.max_rect().left();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let (label_rect, _) = ui.allocate_exact_size(
                        egui::vec2(235.0, 18.0),
                        egui::Sense::hover(),
                    );
                    ui.painter().text(
                        egui::Pos2::new(label_rect.left(), label_rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        tr(l, "settings.code_auto_lang"),
                        egui::FontId::new(BODY, egui::FontFamily::Proportional),
                        c.text,
                    );
                    let mut v = app.config.code_auto_language.clone();
                    if combo_str(
                        ui,
                        "code-auto-language",
                        &mut v,
                        &[
                            ("markdown", tr(l, "settings.code_auto_lang_markdown")),
                            ("never", tr(l, "settings.code_auto_lang_never")),
                        ],
                        265.0,
                    ) {
                        app.config.code_auto_language = v;
                        changed = true;
                    }
                });
                help_glyph(ui, c.muted, egui::pos2(auto_left + 524.0, auto_top + 8.0));
            });
            // Math + spaces sections below the fold in
            // Typora (R7 D-23): without them the Markdown
            // page fit one screen and its scrollbar handle
            // was full-height (802px vs Typora's 447px).
            ui.add_space(28.0);
            row(
                ui,
                c.muted,
                &format!(
                    "{}  {}",
                    tr(l, "settings.math_sec"),
                    tr(l, "settings.learn_more")
                ),
                None,
                false,
                |ui| {
                  hl(ui, "math formula latex delimiters code block physics legacy numbering svg mathml plain html 公式 数学 编号", |ui| {
                    if check(
                        ui,
                        c,
                        &mut app.config.extensions.inline_math,
                        tr(l, "settings.inline_math2"),
                    ) {
                        changed = true;
                    }
                    if check(
                        ui,
                        c,
                        &mut app.config.math_latex_delimiters,
                        tr(l, "settings.math_latex_delim"),
                    ) {
                        changed = true;
                    }
                    if check(
                        ui,
                        c,
                        &mut app.config.math_code_block,
                        tr(l, "settings.math_code_block"),
                    ) {
                        changed = true;
                    }
                    // Typora's ? glyphs on the physics /
                    // legacy lines, at the row glyph x.
                    for (field, key) in [
                        (&mut app.config.math_physics, "settings.math_physics"),
                        (&mut app.config.math_legacy_inline, "settings.math_legacy"),
                    ] {
                        let top = ui.cursor().top();
                        let left = ui.max_rect().left();
                        if check(ui, c, field, tr(l, key)) {
                            changed = true;
                        }
                        help_glyph(ui, c.muted, egui::pos2(left + 524.0, top + 8.0));
                    }
                    ui.add_space(6.0);
                    for (label_key, field, id, options) in [
                        (
                            "settings.math_auto_number",
                            &mut app.config.math_auto_number,
                            "math-auto-number",
                            vec![
                                ("none", tr(l, "settings.math_auto_number_none")),
                                ("auto", tr(l, "settings.math_auto_number_auto")),
                            ],
                        ),
                        (
                            "settings.math_plain_html",
                            &mut app.config.math_plain_html,
                            "math-plain-html",
                            vec![
                                ("svg", tr(l, "settings.math_plain_svg")),
                                ("mathml", tr(l, "settings.math_plain_mathml")),
                            ],
                        ),
                    ] {
                        let top = ui.cursor().top();
                        let left = ui.max_rect().left();
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let (label_rect, _) = ui.allocate_exact_size(
                                egui::vec2(245.0, 18.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().text(
                                egui::Pos2::new(label_rect.left(), label_rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                tr(l, label_key),
                                egui::FontId::new(BODY, egui::FontFamily::Proportional),
                                c.text,
                            );
                            let mut v = field.clone();
                            if combo_str(ui, id, &mut v, &options, 265.0) {
                                *field = v;
                                changed = true;
                            }
                        });
                        help_glyph(ui, c.muted, egui::pos2(left + 524.0, top + 8.0));
                    }
                    ui.add_space(6.0);
                    if btn(ui, tr(l, "settings.math_enable_both")) {
                        app.config.extensions.inline_math = true;
                        app.config.math_code_block = true;
                        changed = true;
                    }
                  });
                },
            );
            // R9 D-23: 16 (was 28). 20px-tall selects grew
            // the page content and pushed the math section
            // 12px above Typora's at bottom scroll (handle
            // 444 vs 447); trimming this gap restores the
            // math rows and handle while the last row stays
            // anchored at y769-788 by the bottom pad.
            ui.add_space(16.0);
            row(
                ui,
                c.muted,
                &format!(
                    "{}  {}",
                    tr(l, "settings.spaces_sec"),
                    tr(l, "settings.learn_more")
                ),
                None,
                false,
                |ui| {
                  hl(ui, "spaces line breaks br preserve collapse indent editing export print 空格 换行 缩进 导出 打印", |ui| {
                    let top = ui.cursor().top();
                    let left = ui.max_rect().left();
                    if check(
                        ui,
                        c,
                        &mut app.config.first_line_indent,
                        tr(l, "settings.first_indent2"),
                    ) {
                        changed = true;
                    }
                    help_glyph(ui, c.muted, egui::pos2(left + 524.0, top + 8.0));
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let (label_rect, _) = ui.allocate_exact_size(
                            egui::vec2(160.0, 20.0),
                            egui::Sense::hover(),
                        );
                        ui.painter().text(
                            egui::Pos2::new(label_rect.left(), label_rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            tr(l, "settings.spaces_editing"),
                            egui::FontId::new(BODY, egui::FontFamily::Proportional),
                            c.text,
                        );
                        if check(
                            ui,
                            c,
                            &mut app.config.spaces_show_br,
                            tr(l, "settings.spaces_show_br"),
                        ) {
                            changed = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        // R9 D-130: Typora's spaces select is
                        // 356px wide at x805-1160 (list blue
                        // x806-1159); ours was 340px at x806.
                        ui.add_space(159.0);
                        let mut v = app.config.spaces_mode.clone();
                        if combo_str(
                            ui,
                            "spaces-mode",
                            &mut v,
                            &[
                                ("preserve", tr(l, "settings.spaces_preserve")),
                                ("collapse", tr(l, "settings.spaces_collapse")),
                            ],
                            356.0,
                        ) {
                            app.config.spaces_mode = v;
                            changed = true;
                        }
                    });
                    // D-23 (R8): Typora's last Markdown row,
                    // 「导出与打印」 with the same preserve/
                    // collapse dropdown (default preserve),
                    // 33px below the editing dropdown (R9:
                    // 20px-tall selects, so the gap is 4px
                    // where 18px selects needed 7px). The
                    // choice persists as `spaces_export_mode`;
                    // export/print rendering does not consume
                    // it yet (no Typora behaviour evidence).
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let (label_rect, _) = ui.allocate_exact_size(
                            egui::vec2(159.0, 20.0),
                            egui::Sense::hover(),
                        );
                        ui.painter().text(
                            egui::Pos2::new(label_rect.left(), label_rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            tr(l, "settings.spaces_export"),
                            egui::FontId::new(BODY, egui::FontFamily::Proportional),
                            c.text,
                        );
                        let mut v = app.config.spaces_export_mode.clone();
                        if combo_str(
                            ui,
                            "spaces-export-mode",
                            &mut v,
                            &[
                                ("preserve", tr(l, "settings.spaces_preserve")),
                                ("collapse", tr(l, "settings.spaces_collapse")),
                            ],
                            356.0,
                        ) {
                            app.config.spaces_export_mode = v;
                            changed = true;
                        }
                    });
                  });
                },
            );
        }
        SettingsTab::Export => {
            // Typora's export list/panel top sits 5px above the
            // other pages' first row (y203 vs y208 at 900px
            // tall, D-56); the toolbar under the list follows.
            ui.add_space(-5.0);
            // Typora: format list on the left, per-format settings
            // in a grey panel on the right (D-56).
            // 14 built-ins (Typora; no separate Pandoc entry,
            // D-56) plus user profiles added with +, in the
            // user's saved order.
            let builtins: [(&str, String); 14] = [
                ("general", tr(l, "settings.export_general")),
                ("pdf", "PDF".to_string()),
                ("html", "HTML".to_string()),
                ("html-plain", "HTML (without Styles)".to_string()),
                ("image", "Image".to_string()),
                ("docx", "Word (.docx)".to_string()),
                ("odt", "OpenOffice".to_string()),
                ("rtf", "RTF".to_string()),
                ("epub", "Epub".to_string()),
                ("latex", "LaTeX".to_string()),
                ("mediawiki", "Media Wiki".to_string()),
                ("rst", "reStructuredText".to_string()),
                ("textile", "Textile".to_string()),
                ("opml", "OPML".to_string()),
            ];
            let mut formats: Vec<(String, String)> = builtins
                .iter()
                .map(|(id, label)| (id.to_string(), label.clone()))
                .collect();
            for profile in &app.config.export_profiles {
                formats.push((profile.id.clone(), profile.label.clone()));
            }
            if !app.config.export_order.is_empty() {
                let order = app.config.export_order.clone();
                formats.sort_by_key(|(id, _)| {
                    order.iter().position(|o| o == id).unwrap_or(usize::MAX)
                });
            }
            if app.export_settings_format == "pandoc"
                || !formats.iter().any(|(id, _)| id == &app.export_settings_format)
            {
                app.export_settings_format = "general".to_string();
            }
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(150.0);
                    ui.spacing_mut().item_spacing.y = 1.0;
                    for (id, label) in &formats {
                        let selected = &app.export_settings_format == id;
                        let (rect, resp) = ui.allocate_exact_size(
                            egui::vec2(150.0, 24.0),
                            egui::Sense::click(),
                        );
                        if selected {
                            ui.painter().rect_filled(
                                rect,
                                2.0,
                                export_format_selected_fill(
                                    app.theme.name,
                                    c.dark,
                                    app.theme.panel_alt,
                                ),
                            );
                        }
                        ui.painter().text(
                            egui::Pos2::new(rect.left() + 8.0, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            label,
                            egui::FontId::new(BODY, egui::FontFamily::Proportional),
                            export_format_row_text(app.theme.name, c.dark, selected, c.text),
                        );
                        if resp.clicked() {
                            app.export_settings_format = id.clone();
                        }
                    }
                    // + / - / up / down / pencil toolbar (Typora:
                    // one light-grey bar, +/− left, ↑/↓/✎ right).
                    // R6 D-56: toolbar y559-580 vs Typora's
                    // 554-579 — the list/panel tops already
                    // align, so close the gap under the list
                    // and make the bar Typora's 26px #EEEEEE.
                    ui.add_space(1.0);
                    let bar_rect = egui::Rect::from_min_size(
                        ui.cursor().min,
                        egui::vec2(150.0, 26.0),
                    );
                    // Same fill mapping as the right panel
                    // (Night #70717D / dark panel_alt / light
                    // #EEEEEE), so reuse its helper.
                    ui.painter().rect_filled(
                        bar_rect,
                        3.0,
                        export_panel_fill(app.theme.name, c.dark, app.theme.panel_alt),
                    );
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        // Night toolbar icons carry their own
                        // measured colours (white / #8D8D97);
                        // egui's disabled fade would blend the
                        // disabled ones toward the bar, so turn
                        // it off for this row only.
                        if app.theme.name == "Night" && c.dark {
                            ui.visuals_mut().disabled_alpha = 1.0;
                        }
                        let theme_name = app.theme.name;
                        let theme_dark = c.dark;
                        let selected_id = app.export_settings_format.clone();
                        let is_custom = app
                            .config
                            .export_profiles
                            .iter()
                            .any(|pr| pr.id == selected_id);
                        let tool = |ui: &mut Ui, glyph: &str, enabled: bool| {
                            let mut text = RichText::new(glyph).size(13.0);
                            if let Some(color) =
                                export_toolbar_icon(theme_name, theme_dark, enabled)
                            {
                                text = text.color(color);
                            }
                            ui.add_enabled(
                                enabled,
                                egui::Button::new(text)
                                    .frame(false)
                                    .min_size(egui::vec2(22.0, 26.0)),
                            )
                            .clicked()
                        };
                        if tool(ui, "+", true) {
                            // Duplicate the selected format as a
                            // custom profile (general duplicates
                            // as PDF, the first real format).
                            let base = if selected_id == "general" {
                                "pdf".to_string()
                            } else if is_custom {
                                app.config
                                    .export_profiles
                                    .iter()
                                    .find(|pr| pr.id == selected_id)
                                    .map(|pr| pr.base.clone())
                                    .unwrap_or_else(|| "pdf".to_string())
                            } else {
                                selected_id.clone()
                            };
                            // Duplicating 通用 (no format) makes a
                            // PDF profile; label it as such.
                            let base_label = if selected_id == "general" {
                                "PDF".to_string()
                            } else {
                                formats
                                    .iter()
                                    .find(|(id, _)| id == &selected_id)
                                    .map(|(_, label)| label.clone())
                                    .unwrap_or_else(|| base.clone())
                            };
                            let mut n = app.config.export_profiles.len() + 1;
                            let mut id = format!("custom-{n}");
                            while app.config.export_profiles.iter().any(|pr| pr.id == id) {
                                n += 1;
                                id = format!("custom-{n}");
                            }
                            app.config.export_profiles.push(
                                crate::config::ExportProfile {
                                    id: id.clone(),
                                    label: format!("{base_label} Copy"),
                                    base,
                                    args: String::new(),
                                },
                            );
                            if !app.config.export_order.is_empty() {
                                app.config.export_order.push(id.clone());
                            }
                            app.export_settings_format = id;
                            changed = true;
                        }
                        if tool(ui, "−", is_custom) {
                            app.config
                                .export_profiles
                                .retain(|pr| pr.id != selected_id);
                            app.config
                                .export_order
                                .retain(|id| id != &selected_id);
                            app.export_settings_format = "general".to_string();
                            changed = true;
                        }
                        ui.add_space(40.0);
                        let pos = formats
                            .iter()
                            .position(|(id, _)| id == &selected_id);
                        if tool(ui, "↑", pos.is_some_and(|i| i > 0)) {
                            let i = pos.unwrap();
                            let mut order: Vec<String> =
                                formats.iter().map(|(id, _)| id.clone()).collect();
                            order.swap(i, i - 1);
                            app.config.export_order = order;
                            changed = true;
                        }
                        if tool(
                            ui,
                            "↓",
                            pos.is_some_and(|i| i + 1 < formats.len()),
                        ) {
                            let i = pos.unwrap();
                            let mut order: Vec<String> =
                                formats.iter().map(|(id, _)| id.clone()).collect();
                            order.swap(i, i + 1);
                            app.config.export_order = order;
                            changed = true;
                        }
                        // Pencil painted by hand: the font has
                        // no U+270E (rendered as tofu).
                        let pencil_clicked = {
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(22.0, 26.0),
                                egui::Sense::click(),
                            );
                            let color =
                                export_toolbar_icon(theme_name, theme_dark, is_custom)
                                    .unwrap_or_else(|| {
                                        if is_custom {
                                            ui.style().visuals.text_color()
                                        } else {
                                            ui.style().visuals.weak_text_color()
                                        }
                                    });
                            let c = rect.center();
                            let painter = ui.painter();
                            painter.line_segment(
                                [
                                    egui::pos2(c.x - 3.5, c.y + 3.5),
                                    egui::pos2(c.x + 3.5, c.y - 3.5),
                                ],
                                egui::Stroke::new(2.4_f32, color),
                            );
                            painter.line_segment(
                                [
                                    egui::pos2(c.x - 5.2, c.y + 5.2),
                                    egui::pos2(c.x - 3.5, c.y + 3.5),
                                ],
                                egui::Stroke::new(1.2_f32, color),
                            );
                            painter.line_segment(
                                [
                                    egui::pos2(c.x + 2.2, c.y - 4.8),
                                    egui::pos2(c.x + 4.8, c.y - 2.2),
                                ],
                                egui::Stroke::new(1.2_f32, color),
                            );
                            is_custom && resp.clicked()
                        };
                        if pencil_clicked {
                            let id = egui::Id::new("export-rename-open");
                            let cur: bool =
                                ui.ctx().data_mut(|d| d.get_temp(id).unwrap_or(false));
                            ui.ctx().data_mut(|d| d.insert_temp(id, !cur));
                        }
                    });
                    // Rename field for the selected custom profile.
                    let rename_open: bool = ui.ctx().data_mut(|d| {
                        d.get_temp(egui::Id::new("export-rename-open"))
                            .unwrap_or(false)
                    });
                    if rename_open {
                        let mut label = app
                            .config
                            .export_profiles
                            .iter()
                            .find(|pr| pr.id == app.export_settings_format)
                            .map(|pr| pr.label.clone());
                        if let Some(label) = &mut label {
                            ui.label(
                                RichText::new(tr(l, "settings.export_profile_name"))
                                    .size(12.0)
                                    .color(c.muted),
                            );
                            let resp = egui::TextEdit::singleline(label)
                                .desired_width(150.0)
                                .show(ui)
                                .response;
                            app.register_other_text_field(
                                resp.id,
                                TextFieldOwner::Settings,
                            );
                            if resp.changed() {
                                if let Some(profile) = app
                                    .config
                                    .export_profiles
                                    .iter_mut()
                                    .find(|pr| pr.id == app.export_settings_format)
                                {
                                    profile.label = label.clone();
                                }
                                changed = true;
                            }
                        }
                    }
                });
                // Panel left edge x586 at 1400px wide (D-56:
                // was 594; +8 item spacing = 16px gap).
                ui.add_space(8.0);
                let panel_fill =
                    export_panel_fill(app.theme.name, c.dark, app.theme.panel_alt);
                egui::Frame::new()
                    .fill(panel_fill)
                    .inner_margin(egui::Margin {
                        left: 16,
                        right: 16,
                        top: 14,
                        bottom: 24,
                    })
                    .corner_radius(4.0)
                    .show(ui, |ui| {
                        ui.set_width((ui.available_width()).max(300.0));
                        ui.spacing_mut().item_spacing.y = 22.0;
                        ui.vertical(|ui| {
                        let export_format = app.export_settings_format.clone();
                        match export_format.as_str() {
                            "general" => {
                                // Typora two-column rows: label
                                // ~218px, control 482px (D-56).
                                let label_col = |ui: &mut Ui, text: String| {
                                    let (r, _) = ui.allocate_exact_size(
                                        egui::vec2(218.0, 18.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().text(
                                        egui::Pos2::new(r.left(), r.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        text,
                                        egui::FontId::new(
                                            BODY,
                                            egui::FontFamily::Proportional,
                                        ),
                                        c.text,
                                    );
                                };
                                ui.horizontal(|ui| {
                                    label_col(
                                        ui,
                                        tr(l, "settings.export_default_folder"),
                                    );
                                    let folder =
                                        app.config.export_folder.clone().unwrap_or_default();
                                    let _ = &folder;
                                    let mut v = if app.config.export_folder.is_none() {
                                        "auto".to_string()
                                    } else {
                                        "custom".to_string()
                                    };
                                    if combo_str(
                                        ui,
                                        "export-folder-mode",
                                        &mut v,
                                        &[
                                            ("auto", tr(l, "settings.export_auto")),
                                            ("custom", tr(l, "settings.export_folder")),
                                        ],
                                        482.0,
                                    ) && v == "auto"
                                    {
                                        app.config.export_folder = None;
                                        changed = true;
                                    }
                                    if v == "custom" && app.config.export_folder.is_none() {
                                        app.config.export_folder = Some(String::new());
                                        changed = true;
                                    }
                                });
                                // Path box only for a custom folder;
                                // Typora's default view has none (D-56).
                                if app.config.export_folder.is_some() {
                                    ui.horizontal(|ui| {
                                        ui.add_space(218.0);
                                        let mut folder = app
                                            .config
                                            .export_folder
                                            .clone()
                                            .unwrap_or_default();
                                        let resp = egui::TextEdit::singleline(&mut folder)
                                            .hint_text(tr(l, "settings.export_folder"))
                                            .desired_width(482.0)
                                            .show(ui)
                                            .response;
                                        app.register_other_text_field(
                                            resp.id,
                                            TextFieldOwner::Settings,
                                        );
                                        if resp.changed() {
                                            app.config.export_folder = Some(folder);
                                            changed = true;
                                        }
                                    });
                                }
                                ui.horizontal(|ui| {
                                    // "Pandoc 路径  了解更多..." label.
                                    let (r, _) = ui.allocate_exact_size(
                                        egui::vec2(218.0, 18.0),
                                        egui::Sense::hover(),
                                    );
                                    let font = egui::FontId::new(
                                        BODY,
                                        egui::FontFamily::Proportional,
                                    );
                                    let main = tr(l, "settings.pandoc_path");
                                    let galley = ui.painter().layout_no_wrap(
                                        main.clone(),
                                        font.clone(),
                                        c.text,
                                    );
                                    let main_w = galley.size().x;
                                    ui.painter().galley(
                                        egui::Pos2::new(
                                            r.left(),
                                            r.center().y - galley.size().y / 2.0,
                                        ),
                                        galley,
                                        c.text,
                                    );
                                    let more = tr(l, "settings.learn_more");
                                    let galley2 = ui.painter().layout_no_wrap(
                                        more,
                                        egui::FontId::new(
                                            BODY - 1.0,
                                            egui::FontFamily::Proportional,
                                        ),
                                        c.muted,
                                    );
                                    let pos2 = egui::Pos2::new(
                                        r.left() + main_w + 12.0,
                                        r.center().y - galley2.size().y / 2.0,
                                    );
                                    let w2 = galley2.size().x;
                                    ui.painter().galley(pos2, galley2, c.muted);
                                    ui.painter().line_segment(
                                        [
                                            egui::pos2(
                                                pos2.x,
                                                r.center().y + 8.0,
                                            ),
                                            egui::pos2(
                                                pos2.x + w2,
                                                r.center().y + 8.0,
                                            ),
                                        ],
                                        egui::Stroke::new(1.0_f32, c.muted),
                                    );
                                    let resp =
                                        egui::TextEdit::singleline(&mut app.config.pandoc_path)
                                            .hint_text(tr(l, "settings.pandoc_auto_detect"))
                                            .desired_width(482.0)
                                            .show(ui)
                                            .response;
                                    app.register_other_text_field(
                                        resp.id,
                                        TextFieldOwner::Settings,
                                    );
                                    if resp.changed() {
                                        changed = true;
                                    }
                                    // Folder button (Typora, D-56):
                                    // pick the pandoc executable.
                                    let (fr, fresp) = ui.allocate_exact_size(
                                        egui::vec2(22.0, 18.0),
                                        egui::Sense::click(),
                                    );
                                    let fc = if fresp.hovered() {
                                        c.text
                                    } else {
                                        c.muted
                                    };
                                    let p = ui.painter();
                                    // Folder glyph: tab + body.
                                    p.rect_stroke(
                                        egui::Rect::from_min_size(
                                            egui::pos2(fr.left() + 2.0, fr.top() + 5.0),
                                            egui::vec2(18.0, 11.0),
                                        ),
                                        1.0,
                                        egui::Stroke::new(1.4_f32, fc),
                                        egui::StrokeKind::Inside,
                                    );
                                    p.line_segment(
                                        [
                                            egui::pos2(fr.left() + 2.0, fr.top() + 5.0),
                                            egui::pos2(fr.left() + 8.0, fr.top() + 2.0),
                                        ],
                                        egui::Stroke::new(1.4_f32, fc),
                                    );
                                    p.line_segment(
                                        [
                                            egui::pos2(fr.left() + 8.0, fr.top() + 2.0),
                                            egui::pos2(fr.left() + 13.0, fr.top() + 2.0),
                                        ],
                                        egui::Stroke::new(1.4_f32, fc),
                                    );
                                    if fresp.clicked() {
                                        app.pick_pandoc_path_dialog();
                                    }
                                });
                                ui.horizontal(|ui| {
                                    label_col(ui, tr(l, "settings.after_export"));
                                    if check(
                                        ui,
                                        c,
                                        &mut app.config.export_open_folder_after,
                                        tr(l, "settings.open_export_folder"),
                                    ) {
                                        changed = true;
                                    }
                                });
                            }
                            "pdf" => {
                                if check(
                                    ui,
                                    c,
                                    &mut app.config.pdf_include_styles,
                                    tr(l, "settings.pdf_styles"),
                                ) {
                                    changed = true;
                                }
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(tr(l, "settings.pdf_page_size"))
                                            .size(BODY),
                                    );
                                    let mut size = app.config.pdf_page_size.clone();
                                    if combo_str(
                                        ui,
                                        "pdf-page-size",
                                        &mut size,
                                        &[
                                            ("A4", "A4".to_string()),
                                            ("A5", "A5".to_string()),
                                            ("Letter", "Letter".to_string()),
                                            ("Legal", "Legal".to_string()),
                                        ],
                                        140.0,
                                    ) {
                                        app.config.pdf_page_size = size;
                                        changed = true;
                                    }
                                });
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(tr(l, "settings.pdf_margin")).size(BODY),
                                    );
                                    if ui
                                        .add(
                                            egui::DragValue::new(&mut app.config.pdf_margin_mm)
                                                .range(5.0..=50.0)
                                                .speed(0.5),
                                        )
                                        .changed()
                                    {
                                        changed = true;
                                    }
                                });
                                if check(
                                    ui,
                                    c,
                                    &mut app.config.pdf_page_numbers,
                                    tr(l, "settings.pdf_page_numbers"),
                                ) {
                                    changed = true;
                                }
                                let mut field_ids = Vec::new();
                                for (label_key, field) in [
                                    ("settings.pdf_header", &mut app.config.pdf_header),
                                    ("settings.pdf_footer", &mut app.config.pdf_footer),
                                ] {
                                    ui.label(RichText::new(tr(l, label_key)).size(BODY));
                                    let resp = egui::TextEdit::singleline(field)
                                        .desired_width(combo_w(ui))
                                        .show(ui)
                                        .response;
                                    field_ids.push(resp.id);
                                    if resp.changed() {
                                        changed = true;
                                    }
                                }
                                for id in field_ids {
                                    app.register_other_text_field(id, TextFieldOwner::Settings);
                                }
                            }
                            "html" | "html-plain" => {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(tr(l, "settings.html_images")).size(BODY),
                                    );
                                    let mut mode = app.config.html_image_mode.clone();
                                    if combo_str(
                                        ui,
                                        "html-image-mode",
                                        &mut mode,
                                        &[
                                            ("embed", tr(l, "settings.html_images_embed")),
                                            ("copy", tr(l, "settings.html_images_copy")),
                                            ("keep", tr(l, "settings.html_images_keep")),
                                        ],
                                        240.0,
                                    ) {
                                        app.config.html_image_mode = mode;
                                        changed = true;
                                    }
                                });
                                if check(
                                    ui,
                                    c,
                                    &mut app.config.html_sanitize,
                                    tr(l, "settings.html_sanitize"),
                                ) {
                                    changed = true;
                                }
                            }
                            other => {
                                note(ui, c.muted, tr(l, "settings.export_format_note"));
                                ui.label(
                                    RichText::new(tr(l, "settings.export_extra_args"))
                                        .size(BODY),
                                );
                                let mut args = app
                                    .config
                                    .export_profiles
                                    .iter()
                                    .find(|pr| pr.id == other)
                                    .map(|pr| pr.args.clone())
                                    .or_else(|| {
                                        app.config
                                            .export_extra_args
                                            .get(other)
                                            .cloned()
                                    })
                                    .unwrap_or_default();
                                let resp = egui::TextEdit::singleline(&mut args)
                                    .hint_text("--toc --number-sections")
                                    .desired_width(combo_w(ui))
                                    .show(ui)
                                    .response;
                                app.register_other_text_field(
                                    resp.id,
                                    TextFieldOwner::Settings,
                                );
                                if resp.changed() {
                                    if let Some(profile) = app
                                        .config
                                        .export_profiles
                                        .iter_mut()
                                        .find(|pr| pr.id == other)
                                    {
                                        profile.args = args;
                                    } else if args.trim().is_empty() {
                                        app.config.export_extra_args.remove(other);
                                    } else {
                                        app.config
                                            .export_extra_args
                                            .insert(other.to_string(), args);
                                    }
                                    changed = true;
                                }
                            }
                        }
                        });
                    });
            });
        }
        SettingsTab::Appearance => {
            row(ui, c.muted, &tr(l, "settings.font_size_sec"), None, true, |ui| {
                ui.horizontal(|ui| {
                    if radio(ui, c, app.config.font_size_auto, tr(l, "settings.font_auto")) {
                        app.config.font_size_auto = true;
                        changed = true;
                    }
                    ui.add_space(60.0);
                    if radio(ui, c, !app.config.font_size_auto, tr(l, "settings.font_custom")) {
                        app.config.font_size_auto = false;
                        changed = true;
                    }
                });
                if !app.config.font_size_auto {
                    if slider_row(
                        ui,
                        tr(l, "settings.font_size"),
                        egui::Slider::new(&mut app.config.font_size, 11.0..=22.0)
                            .fixed_decimals(1),
                    ) {
                        changed = true;
                    }
                    // No line-height / tab-width / first-line
                    // indent rows here (D-57): Typora's
                    // Appearance page has none. They live in
                    // conf.user.json advanced settings
                    // (lineHeight / firstLineIndent); tab width
                    // follows Editor → Default Indent.
                }
            });
            row(ui, c.muted, &tr(l, "settings.zoom_sec"), None, false, |ui| {
                ui.horizontal(|ui| {
                    let mut zoom_label = format!("{}%", (app.zoom * 100.0).round() as i32);
                    if combo_str(
                        ui,
                        "zoom-preset",
                        &mut zoom_label,
                        &[
                            ("50%", "50%".to_string()),
                            ("75%", "75%".to_string()),
                            ("100%", "100%".to_string()),
                            ("125%", "125%".to_string()),
                            ("150%", "150%".to_string()),
                            ("200%", "200%".to_string()),
                        ],
                        210.0,
                    ) {
                        if let Ok(pct) = zoom_label.trim_end_matches('%').parse::<f32>() {
                            app.set_zoom(pct / 100.0);
                            changed = true;
                        }
                    }
                    if btn(ui, tr(l, "settings.reset")) {
                        app.set_zoom(1.0);
                        changed = true;
                    }
                });
                if check(
                    ui,
                    c,
                    &mut app.config.ctrl_wheel_zoom,
                    tr(l, "settings.ctrl_wheel_zoom"),
                ) {
                    changed = true;
                }
            });
            // Appearance section gaps run denser than
            // Typora's (D-57); pad this page's rows so the
            // theme row lands on Typora's y after the
            // line-height/tab-width rows were removed.
            ui.add_space(12.0);
            row(ui, c.muted, &tr(l, "settings.status_bar_sec"), None, false, |ui| {
                if check(
                    ui,
                    c,
                    &mut app.config.show_status_bar,
                    tr(l, "settings.show_status_bar"),
                ) {
                    if !app.config.show_status_bar {
                        app.close_word_count_panel();
                    }
                    changed = true;
                }
            });
            ui.add_space(6.0);
            row(ui, c.muted, &tr(l, "settings.word_count_sec"), None, false, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(tr(l, "settings.reading_speed")).size(BODY));
                    if ui
                        .add_sized(
                            [58.0, 20.0],
                            egui::DragValue::new(&mut app.config.reading_speed_wpm)
                                .range(1..=10000),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                    ui.label(RichText::new(tr(l, "settings.words_per_minute")).size(BODY));
                    ui.add_space(24.0);
                    // Reset split button: main segment resets,
                    // caret segment opens the same action as a
                    // menu (Typora morphology, D-57).
                    ui.spacing_mut().item_spacing.x = 0.0;
                    if btn(ui, tr(l, "settings.reset")) {
                        app.config.reading_speed_wpm = 382;
                        changed = true;
                    }
                    let caret = ui.add_sized(
                        [22.0, 22.0],
                        egui::Button::new(RichText::new("▾").size(11.0)),
                    );
                    let menu_id = egui::Id::new("reading-speed-reset-menu");
                    if caret.clicked() {
                        let cur: bool =
                            ui.ctx().data_mut(|d| d.get_temp(menu_id).unwrap_or(false));
                        ui.ctx().data_mut(|d| d.insert_temp(menu_id, !cur));
                    }
                    let menu_open: bool =
                        ui.ctx().data_mut(|d| d.get_temp(menu_id).unwrap_or(false));
                    if menu_open {
                        let pos = egui::pos2(caret.rect.left() - 90.0, caret.rect.bottom());
                        egui::Area::new(menu_id.with("area"))
                            .fade_in(false)
                            .order(egui::Order::Foreground)
                            .fixed_pos(pos)
                            .show(ui.ctx(), |ui| {
                                egui::Frame::new()
                                    .fill(if c.dark {
                                        app.theme.panel_alt
                                    } else {
                                        Color32::WHITE
                                    })
                                    .stroke(egui::Stroke::new(1.0_f32, c.border))
                                    .inner_margin(4.0)
                                    .show(ui, |ui| {
                                        if ui
                                            .button(
                                                RichText::new(format!(
                                                    "{} (382)",
                                                    tr(l, "settings.reset")
                                                ))
                                                .size(BODY),
                                            )
                                            .clicked()
                                        {
                                            app.config.reading_speed_wpm = 382;
                                            changed = true;
                                            ui.ctx().data_mut(|d| {
                                                d.insert_temp(menu_id, false)
                                            });
                                        }
                                    });
                            });
                    }
                });
            });
            ui.add_space(4.0);
            row(ui, c.muted, &tr(l, "settings.toolbar_sec"), None, false, |ui| {
                if check(
                    ui,
                    c,
                    &mut app.config.floating_toolbar,
                    tr(l, "settings.show_toolbar"),
                ) {
                    changed = true;
                }
            });
            ui.add_space(11.0);
            row(
                ui,
                c.muted,
                &format!(
                    "{}  {}\u{1}",
                    tr(l, "settings.theme_sec"),
                    tr(l, "settings.learn_more")
                ),
                None,
                false,
                |ui| {
                    ui.horizontal(|ui| {
                        let (label_rect, _) = ui.allocate_exact_size(
                            egui::vec2(75.0, 18.0),
                            egui::Sense::hover(),
                        );
                        ui.painter().text(
                            egui::Pos2::new(label_rect.left(), label_rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            tr(l, "settings.theme"),
                            egui::FontId::new(BODY, egui::FontFamily::Proportional),
                            c.text,
                        );
                        let mut theme_name = app.config.theme.clone();
                        let names = crate::user_themes::all_theme_names();
                        let options: Vec<(&str, String)> =
                            names.iter().map(|n| (n.as_str(), n.clone())).collect();
                        if combo_str(
                            ui,
                            "settings-theme",
                            &mut theme_name,
                            &options,
                            // Right edge x1155 at 1400px wide
                            // (D-57: was +16px past Typora).
                            (combo_w(ui) - 91.0).max(200.0),
                        ) {
                            app.config.theme = theme_name;
                            changed = true;
                        }
                    });
                    if check(
                        ui,
                        c,
                        &mut app.config.dark_theme_separate,
                        tr(l, "settings.dark_theme_separate"),
                    ) {
                        changed = true;
                    }
                    if app.config.dark_theme_separate {
                        let mut dark_name = app.config.dark_theme.clone();
                        let names = crate::user_themes::all_theme_names();
                        let options: Vec<(&str, String)> =
                            names.iter().map(|n| (n.as_str(), n.clone())).collect();
                        ui.horizontal(|ui| {
                            ui.add_space(75.0);
                            if combo_str(
                                ui,
                                "dark-theme",
                                &mut dark_name,
                                &options,
                                (combo_w(ui) - 91.0).max(200.0),
                            ) {
                                app.config.dark_theme = dark_name;
                                changed = true;
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        if btn(ui, tr(l, "settings.open_theme_folder")) {
                            let dir = crate::user_themes::themes_dir();
                            let _ = std::fs::create_dir_all(&dir);
                            if let Err(e) = crate::util::open_in_system(&dir) {
                                app.status_msg = tr_fmt(
                                    l,
                                    "msg.open_failed_path",
                                    &[&dir.display().to_string(), &e],
                                );
                            }
                        }
                        ui.add_space(60.0);
                        if btn(ui, tr(l, "settings.get_themes")) {
                            ctx.open_url(egui::OpenUrl::new_tab(
                                "https://github.com/xiaoyangtx996/OpenMD",
                            ));
                        }
                    });
                },
            );
        }
        SettingsTab::General => {
            // Typora's General page exactly (D-52/D-58):
            // Language / License / Shortcuts / Dialogs /
            // Advanced Settings / Server. Everything else
            // (search service, monochrome emoji, file-list cap,
            // flags, window options, default font) lives in
            // conf.user.json, opened by "Open Advanced
            // Settings" below and re-read when Preferences
            // closes.
            row(
                ui,
                c.muted,
                &format!(
                    "{}  {}",
                    tr(l, "settings.language"),
                    tr(l, "settings.language_immediate")
                ),
                None,
                true,
                |ui| {
                    // System language first, then Typora's
                    // picker order (D-64).
                    let mut options: Vec<(&str, String)> =
                        vec![("system", tr(l, "settings.system_language"))];
                    let langs = crate::i18n::all_langs();
                    let codes: Vec<String> =
                        langs.iter().map(|c| c.code().to_string()).collect();
                    for (cand, code) in langs.iter().zip(&codes) {
                        options.push((code.as_str(), cand.display_name().to_string()));
                    }
                    let mut v = app.config.language.clone();
                    if combo_str(ui, "settings-language", &mut v, &options, combo_w(ui)) {
                        app.config.language = v;
                        app.lang = crate::i18n::Lang::from_code(&app.config.language);
                        changed = true;
                    }
                    if app.config.language != "system" && !app.lang.is_fully_translated() {
                        note(ui, c.muted, tr(l, "settings.language_partial"));
                    }
                },
            );
            row(ui, c.muted, &tr(l, "settings.license_info"), None, false, |ui| {
                let panel_fill = if c.dark {
                    app.theme.panel_alt
                } else {
                    Color32::from_rgb(0xf5, 0xf5, 0xf5)
                };
                egui::Frame::new()
                    .fill(panel_fill)
                    .inner_margin(egui::Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_min_width(480.0);
                        ui.label(RichText::new(tr(l, "settings.license_open_source")).size(BODY));
                        ui.add_space(8.0);
                        if btn(ui, tr(l, "settings.view_license")) {
                            ctx.open_url(egui::OpenUrl::new_tab(
                                "https://github.com/xiaoyangtx996/OpenMD/blob/main/LICENSE",
                            ));
                        }
                    });
            });
            row(ui, c.muted, &tr(l, "settings.shortcuts_sec"), None, false, |ui| {
                if btn(ui, tr(l, "settings.custom_shortcuts")) {
                    conf_open_click(app, l, ctx, "settings-shortcuts-open-msg");
                }
                conf_open_note(ui, c.muted, ctx, "settings-shortcuts-open-msg");
            });
            row(ui, c.muted, &tr(l, "settings.dialogs_sec"), None, false, |ui| {
                if btn(ui, tr(l, "settings.reset_dialogs")) {
                    app.external_dismissed = None;
                    app.dialog_focused_for = None;
                    app.status_msg = tr(l, "msg.done");
                }
            });
            row(ui, c.muted, &tr(l, "settings.advanced_sec"), None, false, |ui| {
                if check(
                    ui,
                    c,
                    &mut app.config.debug_mode,
                    tr(l, "settings.debug_mode"),
                ) {
                    app.dev_tools_open = app.config.debug_mode;
                    changed = true;
                }
                if check(
                    ui,
                    c,
                    &mut app.config.anonymous_usage_data,
                    tr(l, "settings.anonymous_data"),
                ) {
                    changed = true;
                }
                ui.horizontal(|ui| {
                    if btn(ui, tr(l, "settings.open_advanced")) {
                        // Typora opens conf.user.json for
                        // editing (D-52); it is re-read when
                        // Preferences closes. The result is
                        // shown under the buttons.
                        conf_open_click(app, l, ctx, "settings-advanced-open-msg");
                    }
                    if btn(ui, tr(l, "settings.reset_advanced")) {
                        app.config.debug_mode = false;
                        app.dev_tools_open = false;
                        app.config.anonymous_usage_data = false;
                        app.config.search_service = "google".to_string();
                        app.config.monocolor_emoji = false;
                        app.config.max_fetch_count = 500;
                        app.config.advanced_flags.clear();
                        app.config.default_font_family = "standard".to_string();
                        app.config.confirm_on_exit = true;
                        app.config.auto_hide_menu_bar = false;
                        app.config.line_height = 1.6;
                        app.config.first_line_indent = false;
                        crate::config::reset_conf_advanced();
                        changed = true;
                    }
                });
                conf_open_note(ui, c.muted, ctx, "settings-advanced-open-msg");
            });
            row(ui, c.muted, &tr(l, "settings.server_sec"), None, false, |ui| {
                if check(
                    ui,
                    c,
                    &mut app.config.china_server,
                    tr(l, "settings.china_server"),
                ) {
                    changed = true;
                }
            });
        }
        SettingsTab::Advanced => {
            // Legacy last-page value: advanced settings live in
            // conf.user.json now (D-52); land on General.
            app.settings_tab = SettingsTab::General;
            app.config.last_settings_tab = "general".to_string();
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combo_row_heights_follow_label_script() {
        // R10 D-136 measured Typora rows: CJK 25, Thai 26,
        // Latin/Greek/Cyrillic/Hebrew/separator 24.
        assert_eq!(combo_row_h("保留连续的空格与单个换行"), 25.0);
        assert_eq!(combo_row_h("忽略连续的空格与单个换行"), 25.0);
        assert_eq!(combo_row_h("简体中文"), 25.0);
        assert_eq!(combo_row_h("日本語"), 25.0);
        assert_eq!(combo_row_h("한국어"), 25.0);
        assert_eq!(combo_row_h("ภาษาไทย"), 26.0);
        assert_eq!(combo_row_h("English (US)"), 24.0);
        assert_eq!(combo_row_h("Ελληνικά"), 24.0);
        assert_eq!(combo_row_h("Русский Язык"), 24.0);
        assert_eq!(combo_row_h("עברית"), 24.0);
        assert_eq!(combo_row_h(""), 24.0);
        // Spaces list content: 2x25 = 50 (list bottom +2).
        assert_eq!(
            combo_row_h("保留连续的空格与单个换行")
                + combo_row_h("忽略连续的空格与单个换行"),
            50.0
        );
    }

    #[test]
    fn combo_initial_offset_pins_flush_without_fudge() {
        // Language list, current 简体中文 (index 34): tops at
        // 817 (系统语言 25 + 33 Latin rows), 25 tall, 520px
        // viewport -> offset 322, highlight flush with the
        // list bottom (y723-747 of y227-748).
        assert_eq!(combo_initial_offset(817.0, 25.0, 520.0, 967.0), 322.0);
        // Fits in the first viewport: no scroll (spell
        // 不使用 at top 25 in a 500px viewport).
        assert_eq!(combo_initial_offset(25.0, 25.0, 500.0, 900.0), 0.0);
        // Last row clamps to the maximum scroll (Thai End).
        assert_eq!(combo_initial_offset(941.0, 26.0, 520.0, 967.0), 447.0);
    }

    #[test]
    fn export_panel_fill_night_only() {
        // R9 D-132: Night export panel #70717D (Typora
        // measured); every other theme keeps its old fill —
        // light #EEEEEE, other dark themes their panel_alt.
        let night_alt = Color32::from_rgb(0x33, 0x38, 0x3c);
        assert_eq!(
            export_panel_fill("Night", true, night_alt),
            Color32::from_rgb(0x70, 0x71, 0x7d)
        );
        for name in ["Github", "Newsprint", "Pixyll", "Whitey"] {
            assert_eq!(
                export_panel_fill(name, false, Color32::from_rgb(0xf8, 0xf8, 0xf8)),
                Color32::from_rgb(0xee, 0xee, 0xee),
                "{name} export panel unchanged"
            );
        }
        let slate_alt = Color32::from_rgb(0x26, 0x2e, 0x3a);
        assert_eq!(export_panel_fill("Slate", true, slate_alt), slate_alt);
    }

    #[test]
    fn night_settings_fill_family_night_only() {
        // R9 D-132 follow-up: the nav selected row, export
        // format selected row and +/− toolbar share the
        // panel's #70717D in Night only; other themes keep
        // their old fills, and the selected-row text / toolbar
        // icons take Typora's white / #8D8D97 in Night only.
        let fill = Color32::from_rgb(0x70, 0x71, 0x7d);
        let night_muted = Color32::from_rgb(0x9d, 0xa2, 0xa6);
        let night_alt = Color32::from_rgb(0x33, 0x38, 0x3c);
        assert_eq!(nav_selected_fill("Night", true, night_muted), fill);
        assert_eq!(
            export_format_selected_fill("Night", true, night_alt),
            fill
        );
        for name in ["Github", "Newsprint", "Pixyll", "Whitey"] {
            assert_eq!(
                nav_selected_fill(name, false, night_muted),
                Color32::from_rgb(0x99, 0x99, 0x99),
                "{name} nav selected unchanged"
            );
            assert_eq!(
                export_format_selected_fill(name, false, night_alt),
                Color32::from_rgb(0xf0, 0xf0, 0xf0),
                "{name} format selected unchanged"
            );
            assert_eq!(export_toolbar_icon(name, false, true), None);
            assert_eq!(export_toolbar_icon(name, false, false), None);
        }
        assert_eq!(
            nav_selected_fill("Slate", true, night_muted),
            night_muted
        );
        assert_eq!(
            export_format_selected_fill("Slate", true, night_alt),
            night_alt
        );
        let text = Color32::from_rgb(0xb8, 0xbf, 0xc6);
        assert_eq!(
            export_format_row_text("Night", true, true, text),
            Color32::WHITE
        );
        assert_eq!(export_format_row_text("Night", true, false, text), text);
        assert_eq!(export_format_row_text("Github", false, true, text), text);
        assert_eq!(
            export_toolbar_icon("Night", true, true),
            Some(Color32::WHITE)
        );
        assert_eq!(
            export_toolbar_icon("Night", true, false),
            Some(Color32::from_rgb(0x8d, 0x8d, 0x97))
        );
        // A user theme shadowing "Night" with a light palette
        // keeps the light fills (R9 review P3).
        assert_eq!(
            export_panel_fill("Night", false, night_alt),
            Color32::from_rgb(0xee, 0xee, 0xee)
        );
        assert_eq!(
            nav_selected_fill("Night", false, night_muted),
            Color32::from_rgb(0x99, 0x99, 0x99)
        );
        assert_eq!(
            export_format_selected_fill("Night", false, night_alt),
            Color32::from_rgb(0xf0, 0xf0, 0xf0)
        );
        assert_eq!(export_format_row_text("Night", false, true, text), text);
        assert_eq!(export_toolbar_icon("Night", false, true), None);
    }

    #[test]
    fn combo_opens_with_minimal_scroll_to_current_item() {
        // D-64/D-136: language list, 40 items, per-label
        // row heights (content 967px), 520px viewport.
        // First item opens at the top; 简体中文 (index 34,
        // top 817, 25px tall) pins flush to the list bottom
        // (offset 322, Typora's y723-747 of y227-748), not
        // centred and not scrolled to the end (max 447).
        assert_eq!(combo_initial_offset(0.0, 25.0, 520.0, 967.0), 0.0);
        assert_eq!(combo_initial_offset(241.0, 24.0, 520.0, 967.0), 0.0);
        assert_eq!(combo_initial_offset(817.0, 25.0, 520.0, 967.0), 322.0);
        assert_eq!(combo_initial_offset(941.0, 26.0, 520.0, 967.0), 447.0);
        // Short lists never scroll (spaces: 2x25px).
        assert_eq!(combo_initial_offset(25.0, 25.0, 50.0, 50.0), 0.0);
    }

    #[test]
    fn combo_keyboard_steps_skip_separator() {
        // D-69: auto / off / separator / languages.
        let options: Vec<(&str, String)> = vec![
            ("auto", "auto".to_string()),
            ("off", "off".to_string()),
            (COMBO_SEPARATOR, String::new()),
            ("en_US", "English (US)".to_string()),
            ("en_GB", "English (UK)".to_string()),
        ];
        assert_eq!(combo_step(&options, 1, 1), 3);
        assert_eq!(combo_step(&options, 3, -1), 1);
        assert_eq!(combo_step(&options, 0, -1), 0);
        assert_eq!(combo_step(&options, 4, 1), 4);
        assert_eq!(combo_step(&options, 0, 10), 4);
        assert_eq!(combo_step(&options, 4, -10), 0);
        assert_eq!(combo_step(&options, 0, 0), 0);
        assert_eq!(combo_step(&options, 4, 0), 4);
    }

    #[test]
    fn combo_page_step_matches_typora_viewport() {
        // D-133 (R10): floor(cap/24)-2 selectable rows —
        // spell cap 500 -> 18, language cap 520 -> 19.
        assert_eq!(combo_page_step(35, 500.0), 18);
        assert_eq!(combo_page_step(40, 520.0), 19);
        // Short lists page by content height, never 0/neg:
        // the 2-item spaces list steps 1 (to the 2nd item).
        assert_eq!(combo_page_step(2, 520.0), 1);
        assert_eq!(combo_page_step(1, 520.0), 1);
        assert_eq!(combo_page_step(3, 520.0), 1);
        assert_eq!(combo_page_step(5, 520.0), 3);
        // Spell-shaped list (auto/off/separator/32 langs):
        // PgDn from off (1) moves 18 selectable rows across
        // the separator to index 20 (Português (Portugal)),
        // PgUp returns exactly to off.
        let mut owned: Vec<(String, String)> = vec![
            ("auto".to_string(), String::new()),
            ("off".to_string(), String::new()),
            (COMBO_SEPARATOR.to_string(), String::new()),
        ];
        for i in 0..32 {
            owned.push((format!("lang{i}"), String::new()));
        }
        let options: Vec<(&str, String)> =
            owned.iter().map(|(v, l)| (v.as_str(), l.clone())).collect();
        let step = combo_page_step(options.len(), 500.0);
        assert_eq!(combo_step(&options, 1, step), 20);
        assert_eq!(combo_step(&options, 20, -step), 1);
        // Language-shaped list: PgDn from system (0) +19,
        // PgUp back to 0; spaces list PgDn clamps to item 2.
        let lang: Vec<(&str, String)> =
            (0..40).map(|_| ("x", String::new())).collect();
        let step = combo_page_step(lang.len(), 520.0);
        assert_eq!(combo_step(&lang, 0, step), 19);
        assert_eq!(combo_step(&lang, 19, -step), 0);
        let spaces: Vec<(&str, String)> =
            vec![("keep", String::new()), ("collapse", String::new())];
        assert_eq!(
            combo_step(&spaces, 0, combo_page_step(spaces.len(), 520.0)),
            1
        );
        assert_eq!(
            combo_step(&spaces, 1, combo_page_step(spaces.len(), 520.0)),
            1
        );
    }

    #[test]
    fn combo_queued_keys_each_step_once() {
        // D-134: a frame that queued 15 Down presses (spell
        // list shape, starting at off=1) moves 15 selectable
        // rows to index 17 and commits only that row; 15 Up
        // presses in one frame return exactly to off.
        let mut owned: Vec<(String, String)> = vec![
            ("auto".to_string(), String::new()),
            ("off".to_string(), String::new()),
            (COMBO_SEPARATOR.to_string(), String::new()),
        ];
        for i in 0..32 {
            owned.push((format!("lang{i}"), String::new()));
        }
        let options: Vec<(&str, String)> =
            owned.iter().map(|(v, l)| (v.as_str(), l.clone())).collect();
        let downs = vec![ComboKey::Down; 15];
        let (hl, committed, open, kb_moved, _) =
            combo_apply_keys(&options, 1, Some(1), true, 18, &downs);
        assert_eq!((hl, committed, open, kb_moved), (17, Some(17), true, true));
        let ups = vec![ComboKey::Up; 15];
        let (hl, committed, open, _, _) =
            combo_apply_keys(&options, hl, committed, true, 18, &ups);
        assert_eq!((hl, committed, open), (1, Some(1), true));
        // Order matters within a frame: Down,Down,Up nets +1;
        // PgDn then PgUp returns to the start.
        let (hl, committed, ..) = combo_apply_keys(
            &options,
            1,
            Some(1),
            true,
            18,
            &[ComboKey::Down, ComboKey::Down, ComboKey::Up],
        );
        assert_eq!((hl, committed), (3, Some(3)));
        let (hl, committed, ..) = combo_apply_keys(
            &options,
            1,
            Some(1),
            true,
            18,
            &[ComboKey::PageDown, ComboKey::PageUp],
        );
        assert_eq!((hl, committed), (1, Some(1)));
        // D-131 preserved: Down+Esc same frame keeps the
        // committed row; Esc alone commits nothing new
        // (hover highlight at 3 does not leak into value).
        let (_, committed, open, ..) = combo_apply_keys(
            &options,
            1,
            Some(1),
            true,
            18,
            &[ComboKey::Down, ComboKey::Escape],
        );
        assert_eq!((committed, open), (Some(3), false));
        let (_, committed, open, ..) =
            combo_apply_keys(&options, 3, Some(1), true, 18, &[ComboKey::Escape]);
        assert_eq!((committed, open), (Some(1), false));
        // Enter commits the (hovered) highlight and closes;
        // closed-state arrows step the value; Activate opens
        // and a same-frame Down still counts.
        let (_, committed, open, ..) =
            combo_apply_keys(&options, 3, Some(1), true, 18, &[ComboKey::Activate]);
        assert_eq!((committed, open), (Some(3), false));
        let (hl, committed, open, ..) = combo_apply_keys(
            &options,
            1,
            Some(1),
            false,
            18,
            &[ComboKey::Down, ComboKey::Down, ComboKey::Down],
        );
        assert_eq!((hl, committed, open), (5, Some(5), false));
        let (hl, committed, open, _, just_opened) = combo_apply_keys(
            &options,
            1,
            Some(1),
            false,
            18,
            &[ComboKey::Activate, ComboKey::Down],
        );
        assert_eq!(
            (hl, committed, open, just_opened),
            (3, Some(3), true, true)
        );
        // D-135: Tab closes like Esc (committed value
        // stays); a Down queued after it edits this combo
        // closed-state, as in Typora.
        let (_, committed, open, ..) =
            combo_apply_keys(&options, 3, Some(1), true, 18, &[ComboKey::Tab]);
        assert_eq!((committed, open), (Some(1), false));
        let (hl, committed, open, ..) = combo_apply_keys(
            &options,
            1,
            Some(1),
            true,
            18,
            &[ComboKey::Down, ComboKey::Tab, ComboKey::Down],
        );
        assert_eq!((hl, committed, open), (4, Some(4), false));
        // Home/End in a queued batch win by position.
        let (hl, committed, ..) = combo_apply_keys(
            &options,
            1,
            Some(1),
            true,
            18,
            &[ComboKey::Down, ComboKey::Down, ComboKey::End],
        );
        assert_eq!((hl, committed), (34, Some(34)));
    }

    #[test]
    fn conf_open_feedback_cleared_and_search_jump_not_persisted() {
        // D-52/R6: the advanced-settings feedback note is
        // cleared on close/reopen instead of greeting every
        // return.
        let ctx = egui::Context::default();
        for id in CONF_OPEN_MSG_IDS {
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::new(id), "opened".to_string())
            });
        }
        clear_conf_open_feedback(&ctx);
        for id in CONF_OPEN_MSG_IDS {
            let msg: Option<String> =
                ctx.data_mut(|d| d.get_temp(egui::Id::new(id)));
            assert_eq!(msg, None, "{id} cleared");
        }
        // D-113/R6: the search auto-jump block must not
        // write the persisted last tab (manual nav still
        // does — that write lives outside this segment).
        let src = include_str!("settings.rs");
        let jump = src
            .split("Search-driven jump")
            .nth(1)
            .expect("search jump block")
            .split("ui.horizontal_top")
            .next()
            .expect("search jump segment");
        assert!(
            !jump.contains("last_settings_tab"),
            "search jump must not persist the tab"
        );
        assert!(jump.contains("settings_search_jumped_id"));
    }

    #[test]
    fn settings_search_fill_matches_typora() {
        // D-52: light band #FCF29E (R8 verified), Night band
        // #968E3D (R8附注; was #5A521E).
        assert_eq!(
            settings_search_fill(false),
            Color32::from_rgb(0xfc, 0xf2, 0x9e)
        );
        assert_eq!(
            settings_search_fill(true),
            Color32::from_rgb(0x96, 0x8e, 0x3d)
        );
    }

    #[test]
    fn settings_search_matches_pages_and_no_results() {
        // D-113: "search" matches nothing (Typora shows
        // `No results found for "search"`).
        for tab in [
            SettingsTab::File,
            SettingsTab::Editor,
            SettingsTab::Image,
            SettingsTab::Markdown,
            SettingsTab::Export,
            SettingsTab::Appearance,
            SettingsTab::General,
        ] {
            assert!(!search_matches(tab, "通用", "search"), "{tab:?}");
            assert!(search_matches(tab, "通用", ""), "{tab:?}");
        }
        // Category names and page contents match, both languages.
        assert!(search_matches(SettingsTab::General, "通用", "通用"));
        assert!(search_matches(SettingsTab::General, "通用", "language"));
        assert!(search_matches(SettingsTab::Editor, "编辑器", "拼写"));
        assert!(search_matches(SettingsTab::Appearance, "外观", "theme"));
        assert!(!search_matches(SettingsTab::File, "文件", "theme"));
    }

    #[test]
    fn markdown_page_help_glyphs_match_typora_count() {
        // D-87 (R5): Typora's Markdown settings page shows
        // five circled-? glyphs (syntax preferences,
        // extensions, smart punctuation, Unicode
        // punctuation, code block); OpenMD showed none.
        // Four ride the row-label \u{1} marker, the fifth is
        // drawn on the Unicode punctuation line itself.
        let src = include_str!("settings.rs");
        // The search-keyword table also matches on the tab,
        // so pick the segment that holds the page rows.
        let page = src
            .split("SettingsTab::Markdown => {")
            .find(|seg| seg.contains("settings.md_syntax"))
            .expect("markdown page")
            .split("SettingsTab::Export => {")
            .next()
            .expect("markdown page body");
        assert_eq!(
            page.matches("\\u{1}").count(),
            4,
            "four row help glyphs on the Markdown page"
        );
        for key in [
            "settings.md_syntax",
            "settings.extensions2",
            "settings.smart_punct2",
            "settings.code_block_sec",
        ] {
            assert!(page.contains(key), "{key} row present");
        }
        assert!(
            page.contains("unicode_left + 524.0"),
            "Unicode punctuation line help glyph at row x"
        );
        // File page keeps its two glyphs (outline, recent
        // directories), as measured.
        let file = src
            .split("SettingsTab::File => {")
            .find(|seg| seg.contains("settings.outline"))
            .expect("file page")
            .split("SettingsTab::Editor => {")
            .next()
            .expect("file page body");
        assert_eq!(file.matches("\\u{1}").count(), 2);
    }

    #[test]
    fn search_highlight_aliases_match_english_queries() {
        // D-52: an English query highlights the Chinese
        // sections Typora's search highlights.
        assert!(label_aliases("插入图片时...").contains("image"));
        assert!(label_aliases("上传服务设定").contains("image"));
        assert!(label_aliases("拼写检查").contains("spell"));
        assert_eq!(label_aliases("不存在的章节"), "");
    }

    #[test]
    fn dyn4_wheel_tween_cancel_conditions() {
        // R4-06: combo open / modal over settings /
        // scrollbar drag each cancel the wheel tween;
        // none of them leaves it running.
        assert!(wheel_tween_cancel(true, false, false));
        assert!(wheel_tween_cancel(false, true, false));
        assert!(wheel_tween_cancel(false, false, true));
        assert!(!wheel_tween_cancel(false, false, false));

        let page = egui::Rect::from_min_max(
            egui::pos2(200.0, 0.0),
            egui::pos2(1400.0, 900.0),
        );
        // Press starting in the right-edge strip below
        // the header is a scrollbar drag...
        assert!(settings_scrollbar_drag(
            true,
            Some(egui::pos2(1395.0, 400.0)),
            page,
            97.0
        ));
        // ...but not a press on page content, in the
        // header, or with the button up.
        assert!(!settings_scrollbar_drag(
            true,
            Some(egui::pos2(800.0, 400.0)),
            page,
            97.0
        ));
        assert!(!settings_scrollbar_drag(
            true,
            Some(egui::pos2(1395.0, 50.0)),
            page,
            97.0
        ));
        assert!(!settings_scrollbar_drag(
            false,
            Some(egui::pos2(1395.0, 400.0)),
            page,
            97.0
        ));
        assert!(!settings_scrollbar_drag(true, None, page, 97.0));
    }
}
