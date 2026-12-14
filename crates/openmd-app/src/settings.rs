//! Settings window (Typora "Preferences").
//!
//! Layout follows Typora's Preferences, observed by running the
//! reference copy: a left-hand category nav (selected item filled
//! grey, white text), a large page title, bold section headings,
//! controls indented under their heading, explanatory text in small
//! muted type, and generous spacing between sections. Label/control
//! rows (sliders, text fields) share one label column so controls
//! line up down the page in all three UI languages.
//!
//! Every change applies immediately and is written to config.json —
//! there is no Save/Cancel.

use crate::app::{OpenMdApp, SettingsTab, TextFieldOwner};
use crate::i18n::{tr, tr_fmt, Lang};
use egui::{Align, Color32, Context, Layout, RichText, Ui};

const NAV_W: f32 = 156.0;
const INDENT: f32 = 16.0;
const LABEL_W: f32 = 205.0;
const CONTROL_W: f32 = 330.0;

/// Control width that fits the current page width: at the
/// window's minimum size the fixed 330px control + 205px label
/// column overflowed the right page and was clipped.
fn control_w(ui: &Ui) -> f32 {
    (ui.available_width() - LABEL_W - 24.0).clamp(140.0, CONTROL_W)
}
const BODY: f32 = 14.0;

fn on_fill(fill: Color32) -> Color32 {
    let lum = 0.2126 * fill.r() as f32 + 0.7152 * fill.g() as f32 + 0.0722 * fill.b() as f32;
    if lum > 150.0 {
        Color32::from_rgb(0x1a, 0x1d, 0x21)
    } else {
        Color32::WHITE
    }
}

/// One category row in the left nav.
fn nav_row(ui: &mut Ui, app: &OpenMdApp, label: &str, selected: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(NAV_W, 34.0), egui::Sense::click());
    // Screen-reader identity (v19-c): custom-painted rows had no
    // accesskit label at all.
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, label)
    });
    let painter = ui.painter();
    let fg = if selected {
        // Typora fills the selected category mid-grey.
        painter.rect_filled(rect, 4.0, app.theme.muted);
        on_fill(app.theme.muted)
    } else {
        if resp.hovered() {
            painter.rect_filled(rect, 4.0, app.theme.panel_alt);
        }
        app.theme.text
    };
    if resp.has_focus() {
        // Visible keyboard focus (v19-c): Tabbing the category nav
        // previously showed nothing at all.
        painter.rect_stroke(
            rect.shrink(0.75),
            4.0,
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

/// Bold section heading; `first` suppresses the top gap.
fn section(ui: &mut Ui, title: &str, first: bool) {
    if !first {
        ui.add_space(18.0);
    }
    ui.label(RichText::new(title).size(15.0).strong());
    ui.add_space(7.0);
}

/// Controls under a section heading, indented as in Typora.
fn indented<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.horizontal_top(|ui| {
        ui.add_space(INDENT);
        ui.vertical(|ui| {
            ui.set_width((ui.available_width() - INDENT).max(220.0));
            ui.spacing_mut().item_spacing.y = 7.0;
            add(ui)
        })
        .inner
    })
    .inner
}

/// Small muted explanatory text under a control.
fn note(ui: &mut Ui, app: &OpenMdApp, text: String) {
    ui.label(RichText::new(text).size(12.5).color(app.theme.muted));
}

fn check(ui: &mut Ui, value: &mut bool, label: String) -> bool {
    ui.checkbox(value, RichText::new(label).size(BODY)).changed()
}

/// Left-aligned label in the shared label column (wraps if long).
fn label_col(ui: &mut Ui, label: String) {
    // Fixed-width column: controls start at the same x on every row,
    // and over-long labels wrap inside the column instead of
    // pushing their control right (EN labels are the long ones).
    // Laid out manually because egui's Label in a horizontal layout
    // sizes to its text and ignores the column width.
    let font = egui::FontId::new(BODY, egui::FontFamily::Proportional);
    let color = ui.style().visuals.text_color();
    let galley = ui.painter().layout(label, font, color, LABEL_W);
    let h = galley.size().y.max(26.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(LABEL_W, h), egui::Sense::hover());
    let pos = egui::Pos2::new(rect.left(), rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(pos, galley, color);
}

/// Label column + slider, so sliders align down the page.
fn slider_row(ui: &mut Ui, label: String, slider: egui::Slider<'_>) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        label_col(ui, label);
        ui.spacing_mut().slider_width =
            (ui.available_width() - 90.0).clamp(100.0, 215.0);
        changed = ui.add(slider).changed();
    });
    changed
}

/// Label column + single-line text field. Returns the response so
/// the caller can register the field / read `changed()`.
fn text_row(ui: &mut Ui, label: String, text: &mut String) -> egui::Response {
    let mut resp = None;
    ui.horizontal_top(|ui| {
        label_col(ui, label);
        resp = Some(
            egui::TextEdit::singleline(text)
                .desired_width(control_w(ui))
                .show(ui)
                .response,
        );
    });
    resp.expect("text field shown")
}

pub fn show(app: &mut OpenMdApp, ctx: &Context, l: Lang) {
    if !app.settings_open {
        return;
    }
    // The Editor tab shows the loaded dictionary / error: a real
    // use, so run the deferred construction.
    app.spell.ensure_init();
    let mut open = true;
    let mut close = false;
    egui::Window::new(tr(l, "settings.title")).id(egui::Id::new(("openmd-window", "settings.title", 1)))
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_size([800.0, 624.0])
        .min_size([660.0, 460.0])
        .show(ctx, |ui| {
            // Typora-style controls: white fields/buttons with a
            // hairline border, pale hover, accent selection.
            {
                let v = &mut ui.style_mut().visuals;
                v.widgets.inactive.bg_fill = app.theme.panel_alt; // slider rail
                v.widgets.inactive.weak_bg_fill = app.theme.bg;
                v.widgets.hovered.weak_bg_fill = app.theme.panel_alt;
                v.widgets.active.weak_bg_fill = app.theme.panel_alt;
                v.selection.bg_fill = app.theme.accent;
                v.selection.stroke.color = on_fill(app.theme.accent);
            }
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
            ui.spacing_mut().icon_width = 16.0;
            ui.spacing_mut().icon_spacing = 8.0;
            ui.spacing_mut().interact_size.y = 27.0;
            ui.spacing_mut().button_padding = egui::vec2(13.0, 6.0);

            let content_h = (ui.available_height() - 66.0).max(200.0);
            ui.horizontal_top(|ui| {
                ui.set_height(content_h);
                // ---- left category nav ----
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add_space(4.0);
                    for (tab, key) in [
                        (SettingsTab::General, "settings.general"),
                        (SettingsTab::Editor, "settings.editor"),
                        (SettingsTab::Markdown, "settings.markdown"),
                        (SettingsTab::Export, "settings.export"),
                        (SettingsTab::Image, "settings.image"),
                        (SettingsTab::Appearance, "settings.appearance"),
                        (SettingsTab::Advanced, "settings.advanced"),
                    ] {
                        if nav_row(ui, app, &tr(l, key), app.settings_tab == tab) {
                            app.settings_tab = tab;
                        }
                    }
                });
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(10.0);
                // ---- right page ----
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    let title_key = match app.settings_tab {
                        SettingsTab::General => "settings.general",
                        SettingsTab::Editor => "settings.editor",
                        SettingsTab::Markdown => "settings.markdown",
                        SettingsTab::Export => "settings.export",
                        SettingsTab::Image => "settings.image",
                        SettingsTab::Appearance => "settings.appearance",
                        SettingsTab::Advanced => "settings.advanced",
                    };
                    ui.label(RichText::new(tr(l, title_key)).size(21.0).strong());
                    ui.add_space(10.0);
                    let mut changed = false;
                    egui::ScrollArea::vertical()
                        .max_height(content_h - 54.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width() - 14.0);
                            changed = page(app, ui, l);
                        });
                    if changed {
                        app.apply_config_live(ctx);
                    }
                });
            });
            ui.separator();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button(RichText::new(tr(l, "dlg.close")).size(BODY)).clicked() {
                    close = true;
                }
            });
        });
    app.settings_open = open && !close;
}

/// One settings page; returns whether the config changed.
fn page(app: &mut OpenMdApp, ui: &mut Ui, l: Lang) -> bool {
    let mut changed = false;
    match app.settings_tab {
        SettingsTab::General => {
            section(ui, &tr(l, "settings.language"), true);
            indented(ui, |ui| {
                let mut lang = app.lang;
                egui::ComboBox::from_id_salt("settings-language")
                    .width((ui.available_width() - 24.0).clamp(160.0, CONTROL_W))
                    .selected_text(RichText::new(lang.display_name()).size(BODY))
                    .show_ui(ui, |ui| {
                        for l in crate::i18n::all_langs() {
                            ui.selectable_value(&mut lang, l, l.display_name());
                        }
                    });
                if lang != app.lang {
                    app.set_language(lang);
                }
                note(ui, app, tr(l, "settings.language_note"));
            });
            section(ui, &tr(l, "settings.sec_startup"), false);
            indented(ui, |ui| {
                if check(ui, &mut app.config.restore_session, tr(l, "settings.restore_session")) {
                    changed = true;
                }
            });
            section(ui, &tr(l, "settings.sec_save"), false);
            indented(ui, |ui| {
                if slider_row(
                    ui,
                    tr(l, "settings.autosave"),
                    egui::Slider::new(&mut app.config.autosave_minutes, 0..=60),
                ) {
                    changed = true;
                }
                if check(ui, &mut app.config.confirm_on_exit, tr(l, "settings.confirm_exit")) {
                    changed = true;
                }
            });
            section(ui, &tr(l, "settings.sec_window"), false);
            indented(ui, |ui| {
                if check(ui, &mut app.config.auto_hide_menu_bar, tr(l, "settings.auto_hide_menu")) {
                    changed = true;
                }
            });
            section(ui, &tr(l, "settings.default_font"), false);
            indented(ui, |ui| {
                let mut family = app.config.default_font_family.clone();
                egui::ComboBox::from_id_salt("settings-default-font")
                    .width((ui.available_width() - 24.0).clamp(160.0, CONTROL_W))
                    .selected_text(RichText::new(&family).size(BODY))
                    .show_ui(ui, |ui| {
                        for f in ["standard", "serif", "sansSerif", "monospace"] {
                            ui.selectable_value(&mut family, f.to_string(), f);
                        }
                    });
                if family != app.config.default_font_family {
                    app.config.default_font_family = family;
                    changed = true;
                }
            });
        }
        SettingsTab::Editor => {
            section(ui, &tr(l, "settings.sec_typography"), true);
            indented(ui, |ui| {
                if slider_row(
                    ui,
                    tr(l, "settings.font_size"),
                    egui::Slider::new(&mut app.config.font_size, 11.0..=22.0).fixed_decimals(1),
                ) {
                    changed = true;
                }
                if slider_row(
                    ui,
                    tr(l, "settings.line_height"),
                    egui::Slider::new(&mut app.config.line_height, 1.0..=2.5).fixed_decimals(2),
                ) {
                    changed = true;
                }
                if slider_row(
                    ui,
                    tr(l, "settings.tab_width"),
                    egui::Slider::new(&mut app.config.tab_width, 2..=8),
                ) {
                    changed = true;
                }
                if check(ui, &mut app.config.first_line_indent, tr(l, "settings.first_indent")) {
                    changed = true;
                }
            });
            section(ui, &tr(l, "settings.sec_spell"), false);
            indented(ui, |ui| {
                if check(ui, &mut app.config.spellcheck, tr(l, "settings.spellcheck")) {
                    changed = true;
                }
                // Dictionary language: built-in en_US plus every
                // Hunspell dictionary found on the system / in the
                // user folder.
                ui.horizontal(|ui| {
                    label_col(ui, tr(l, "settings.spell_language"));
                    let mut spell_lang = app.config.spell_language.clone();
                    let mut spell_langs = app.spell_language_options();
                    if !spell_langs.contains(&spell_lang) {
                        // Keep a configured-but-missing language
                        // visible/selectable.
                        spell_langs.push(spell_lang.clone());
                        spell_langs.sort();
                    }
                    egui::ComboBox::from_id_salt("settings-spell-language")
                        .width(200.0)
                        .selected_text(RichText::new(&spell_lang).size(BODY))
                        .show_ui(ui, |ui| {
                            for lang in &spell_langs {
                                ui.selectable_value(&mut spell_lang, lang.clone(), lang);
                            }
                        });
                    if spell_lang != app.config.spell_language {
                        app.set_spell_language(&spell_lang);
                    }
                });
                ui.horizontal(|ui| {
                    let dict = if app.spell.available() {
                        app.spell.dict_name.clone()
                    } else {
                        tr_fmt(l, "status.spell_missing_lang", &[&app.spell.language.clone()])
                    };
                    ui.label(RichText::new(tr_fmt(l, "settings.spell_dict", &[&dict])).size(BODY));
                    // The button names the language it will actually
                    // download (the selected one), and is disabled
                    // while a download is in flight.
                    let label = format!("{} ({})", tr(l, "settings.spell_download"), app.config.spell_language);
                    if ui
                        .add_enabled(app.spell_download_rx.is_none(), egui::Button::new(RichText::new(label).size(BODY)))
                        .clicked()
                    {
                        app.spell_download();
                    }
                });
                if !app.spell.available() {
                    let mut msg = tr_fmt(l, "settings.spell_dict_missing", &[&app.spell.language.clone()]);
                    if let Some(err) = &app.spell.error {
                        msg.push_str(&format!(" ({err})"));
                    }
                    note(ui, app, msg);
                }
            });
            section(ui, &tr(l, "settings.sec_editing"), false);
            indented(ui, |ui| {
                if check(ui, &mut app.config.auto_pair_brackets, tr(l, "settings.auto_pair")) {
                    changed = true;
                }
                if check(ui, &mut app.config.smart_punctuation, tr(l, "settings.smart_punct")) {
                    changed = true;
                }
                if check(ui, &mut app.config.code_line_numbers, tr(l, "settings.code_line_numbers")) {
                    changed = true;
                }
            });
        }
        SettingsTab::Markdown => {
            section(ui, &tr(l, "settings.sec_extensions"), true);
            indented(ui, |ui| {
                note(ui, app, tr(l, "settings.extensions_title"));
                if check(ui, &mut app.config.extensions.inline_math, tr(l, "settings.inline_math")) {
                    changed = true;
                }
                if check(ui, &mut app.config.extensions.subscript, tr(l, "settings.subscript")) {
                    changed = true;
                }
                if check(ui, &mut app.config.extensions.superscript, tr(l, "settings.superscript")) {
                    changed = true;
                }
                if check(ui, &mut app.config.extensions.highlight, tr(l, "settings.highlight")) {
                    changed = true;
                }
                if check(ui, &mut app.config.extensions.diagrams, tr(l, "settings.diagrams")) {
                    changed = true;
                }
                if check(ui, &mut app.config.extensions.callouts, tr(l, "settings.callouts")) {
                    changed = true;
                }
            });
        }
        SettingsTab::Export => {
            section(ui, &tr(l, "settings.general"), true);
            indented(ui, |ui| {
                let mut folder = app.config.export_folder.clone().unwrap_or_default();
                let resp = text_row(ui, tr(l, "settings.export_folder"), &mut folder);
                app.register_other_text_field(resp.id, TextFieldOwner::Settings);
                if resp.changed() {
                    app.config.export_folder = if folder.trim().is_empty() {
                        None
                    } else {
                        Some(folder.trim().to_string())
                    };
                    changed = true;
                }
            });
            section(ui, &tr(l, "settings.sec_pdf"), false);
            indented(ui, |ui| {
                if check(ui, &mut app.config.pdf_include_styles, tr(l, "settings.pdf_styles")) {
                    changed = true;
                }
                ui.horizontal(|ui| {
                    label_col(ui, tr(l, "settings.pdf_page_size"));
                    let mut size = app.config.pdf_page_size.clone();
                    egui::ComboBox::from_id_salt("pdf-page-size")
                        .width(140.0)
                        .selected_text(RichText::new(size.clone()).size(BODY))
                        .show_ui(ui, |ui| {
                            for name in ["A4", "A5", "Letter", "Legal"] {
                                ui.selectable_value(&mut size, name.to_string(), name);
                            }
                        });
                    if size != app.config.pdf_page_size {
                        app.config.pdf_page_size = size;
                        changed = true;
                    }
                });
                ui.horizontal(|ui| {
                    label_col(ui, tr(l, "settings.pdf_margin"));
                    if ui
                        .add(egui::DragValue::new(&mut app.config.pdf_margin_mm).range(5.0..=50.0).speed(0.5))
                        .changed()
                    {
                        changed = true;
                    }
                });
                if check(ui, &mut app.config.pdf_page_numbers, tr(l, "settings.pdf_page_numbers")) {
                    changed = true;
                }
                let mut field_ids = Vec::new();
                for (label_key, field) in [
                    ("settings.pdf_header", &mut app.config.pdf_header),
                    ("settings.pdf_footer", &mut app.config.pdf_footer),
                ] {
                    let resp = text_row(ui, tr(l, label_key), field);
                    field_ids.push(resp.id);
                    if resp.changed() {
                        changed = true;
                    }
                }
                for id in field_ids {
                    app.register_other_text_field(id, TextFieldOwner::Settings);
                }
            });
            section(ui, &tr(l, "settings.sec_html"), false);
            indented(ui, |ui| {
                ui.horizontal(|ui| {
                    label_col(ui, tr(l, "settings.html_images"));
                    let mut mode = app.config.html_image_mode.clone();
                    egui::ComboBox::from_id_salt("html-image-mode")
                        .width(240.0)
                        .selected_text(RichText::new(tr(
                            l,
                            match mode.as_str() {
                                "copy" => "settings.html_images_copy",
                                "keep" => "settings.html_images_keep",
                                _ => "settings.html_images_embed",
                            },
                        ))
                        .size(BODY))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut mode, "embed".to_string(), tr(l, "settings.html_images_embed"));
                            ui.selectable_value(&mut mode, "copy".to_string(), tr(l, "settings.html_images_copy"));
                            ui.selectable_value(&mut mode, "keep".to_string(), tr(l, "settings.html_images_keep"));
                        });
                    if mode != app.config.html_image_mode {
                        app.config.html_image_mode = mode;
                        changed = true;
                    }
                });
                if check(ui, &mut app.config.html_sanitize, tr(l, "settings.html_sanitize")) {
                    changed = true;
                }
            });
        }
        SettingsTab::Image => {
            section(ui, &tr(l, "settings.sec_insert_image"), true);
            indented(ui, |ui| {
                if check(ui, &mut app.config.image_use_relative_path, tr(l, "settings.img_relative")) {
                    changed = true;
                }
                let mut folder = app.config.image_copy_to_folder.clone().unwrap_or_default();
                let resp = text_row(ui, tr(l, "settings.img_copy_folder"), &mut folder);
                app.register_other_text_field(resp.id, TextFieldOwner::Settings);
                if resp.changed() {
                    app.config.image_copy_to_folder = if folder.trim().is_empty() {
                        None
                    } else {
                        Some(folder.trim().to_string())
                    };
                    changed = true;
                }
                note(ui, app, tr(l, "settings.img_copy_hint"));
            });
            section(ui, &tr(l, "settings.sec_upload"), false);
            indented(ui, |ui| {
                if check(ui, &mut app.config.image_upload_on_insert, tr(l, "settings.img_picgo")) {
                    changed = true;
                }
                note(ui, app, tr(l, "settings.img_picgo_hint"));
                ui.horizontal(|ui| {
                    label_col(ui, tr(l, "settings.img_uploader"));
                    let mut uploader = app.config.image_uploader.clone();
                    egui::ComboBox::from_id_salt("image-uploader")
                        .width(240.0)
                        .selected_text(RichText::new(tr(
                            l,
                            if uploader == "custom" {
                                "settings.img_uploader_custom"
                            } else {
                                "settings.img_uploader_picgo"
                            },
                        ))
                        .size(BODY))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut uploader, "picgo".to_string(), tr(l, "settings.img_uploader_picgo"));
                            ui.selectable_value(&mut uploader, "custom".to_string(), tr(l, "settings.img_uploader_custom"));
                        });
                    if uploader != app.config.image_uploader {
                        app.config.image_uploader = uploader;
                        changed = true;
                    }
                });
                let resp = text_row(ui, tr(l, "settings.img_uploader_command"), &mut app.config.image_uploader_command);
                app.register_other_text_field(resp.id, TextFieldOwner::Settings);
                if resp.changed() {
                    changed = true;
                }
            });
        }
        SettingsTab::Appearance => {
            section(ui, &tr(l, "settings.theme"), true);
            indented(ui, |ui| {
                let mut theme_name = app.config.theme.clone();
                egui::ComboBox::from_id_salt("settings-theme")
                    .width((ui.available_width() - 24.0).clamp(160.0, CONTROL_W))
                    .selected_text(RichText::new(&theme_name).size(BODY))
                    .show_ui(ui, |ui| {
                        for name in crate::user_themes::all_theme_names() {
                            ui.selectable_value(&mut theme_name, name.clone(), name);
                        }
                    });
                if theme_name != app.config.theme {
                    app.config.theme = theme_name;
                    changed = true;
                }
            });
            section(ui, &tr(l, "settings.sec_interface"), false);
            indented(ui, |ui| {
                if check(ui, &mut app.config.floating_toolbar, tr(l, "settings.floating_toolbar")) {
                    changed = true;
                }
            });
        }
        SettingsTab::Advanced => {
            section(ui, &tr(l, "settings.sec_keybindings"), true);
            indented(ui, |ui| {
                note(ui, app, tr(l, "settings.advanced_keys_hint"));
                ui.horizontal(|ui| {
                    if ui.button(RichText::new(tr(l, "settings.advanced_open_keys")).size(BODY)).clicked() {
                        let path = crate::keybindings::keybindings_path();
                        if !path.exists() {
                            match crate::keybindings::write_default_user_file() {
                                Ok(p) => {
                                    app.status_msg =
                                        tr_fmt(l, "msg.keys_created", &[&p.display().to_string()])
                                }
                                Err(e) => {
                                    app.status_msg = tr_fmt(
                                        l,
                                        "msg.open_failed_path",
                                        &[&path.display().to_string(), &e.to_string()],
                                    )
                                }
                            }
                        }
                        // Only open when a file is there; a failed
                        // create already reported why.
                        if path.exists() {
                            if let Err(e) = crate::util::open_in_system(&path) {
                                app.status_msg = tr_fmt(
                                    l,
                                    "msg.open_failed_path",
                                    &[&path.display().to_string(), &e],
                                );
                            }
                        }
                    }
                    if ui.button(RichText::new(tr(l, "settings.advanced_reload_keys")).size(BODY)).clicked() {
                        app.bindings = crate::keybindings::load_bindings();
                        app.status_msg = tr(l, "msg.keys_reloaded");
                    }
                });
            });
            section(ui, &tr(l, "settings.sec_files"), false);
            indented(ui, |ui| {
                note(ui, app, tr(l, "settings.advanced_themes_hint"));
                ui.horizontal(|ui| {
                    if ui.button(RichText::new(tr(l, "settings.advanced_open_themes")).size(BODY)).clicked() {
                        let dir = crate::user_themes::themes_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        if let Err(e) = crate::util::open_in_system(&dir) {
                            app.status_msg =
                                tr_fmt(l, "msg.open_failed_path", &[&dir.display().to_string(), &e]);
                        }
                    }
                    if ui.button(RichText::new(tr(l, "settings.advanced_open_config")).size(BODY)).clicked() {
                        let path = crate::config::config_path();
                        // First run: no config file yet — write the
                        // current settings so there is a file to
                        // open instead of an error.
                        if !path.exists() {
                            app.persist_config();
                        }
                        if let Err(e) = crate::util::open_in_system(&path) {
                            app.status_msg =
                                tr_fmt(l, "msg.open_failed_path", &[&path.display().to_string(), &e]);
                        }
                    }
                });
            });
            section(ui, &tr(l, "settings.sec_paths"), false);
            indented(ui, |ui| {
                for (label_key, path) in [
                    ("settings.config_path", crate::config::config_path()),
                    ("settings.keybindings_path", crate::keybindings::keybindings_path()),
                    ("settings.themes_path", crate::user_themes::themes_dir()),
                ] {
                    ui.label(RichText::new(tr(l, label_key)).size(12.5).strong().color(app.theme.muted));
                    ui.label(
                        RichText::new(path.display().to_string())
                            .size(12.5)
                            .monospace()
                            .color(app.theme.muted),
                    );
                }
            });
        }
    }
    changed
}
