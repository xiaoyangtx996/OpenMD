//! Themes: token structs + two built-in themes + HTML export CSS.
//!
//! All colors and CSS here are written from scratch for OpenMD; nothing is
//! copied from Typora's theme files.

use egui::{Color32, Context, Visuals};

/// Design tokens for one theme. The app renders from these; `css()` below
/// is the matching stylesheet embedded into exported HTML.
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeTokens {
    pub name: &'static str,
    pub bg: Color32,
    pub panel: Color32,
    pub panel_alt: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub code_bg: Color32,
    pub code_text: Color32,
    pub border: Color32,
    pub heading: Color32,
    pub link: Color32,
    pub quote_bar: Color32,
    pub quote_bg: Color32,
    pub selection: Color32,
    /// Highlight (`==...==`) background.
    pub highlight: Color32,
    pub dark: bool,
    /// User-theme overrides (v19-c): `None` keeps the app setting /
    /// built-in layout. Typora themes restyle fonts, measure and
    /// code colours, not just palette colours.
    pub content_width: Option<f32>,
    pub font_size: Option<f32>,
    pub line_height: Option<f32>,
    /// "serif" | "sansSerif" | "monospace" (mapped in user_themes).
    pub font_family: Option<&'static str>,
    /// Syntect theme name for code blocks (validated at use).
    pub code_theme: Option<&'static str>,
}

/// Github-like light theme (own palette, inspired by light GitHub-style docs).
pub fn github_theme() -> ThemeTokens {
    ThemeTokens {
        name: "Github",
        bg: Color32::from_rgb(0xff, 0xff, 0xff),
        panel: Color32::from_rgb(0xfa, 0xfa, 0xfa),
        panel_alt: Color32::from_rgb(0xf6, 0xf8, 0xfa),
        text: Color32::from_rgb(0x1f, 0x23, 0x28),
        muted: Color32::from_rgb(0x65, 0x6d, 0x76),
        accent: Color32::from_rgb(0x09, 0x65, 0xd6),
        code_bg: Color32::from_rgb(0xed, 0xf0, 0xf2),
        code_text: Color32::from_rgb(0x1f, 0x23, 0x28),
        border: Color32::from_rgb(0xd0, 0xd7, 0xde),
        heading: Color32::from_rgb(0x1f, 0x23, 0x28),
        link: Color32::from_rgb(0x09, 0x65, 0xd6),
        quote_bar: Color32::from_rgb(0xd0, 0xd7, 0xde),
        quote_bg: Color32::from_rgb(0xf6, 0xf8, 0xfa),
        selection: Color32::from_rgb(0xb6, 0xd7, 0xff),
        highlight: Color32::from_rgb(0xff, 0xf3, 0xb0),
        dark: false,
        content_width: None,
        font_size: None,
        line_height: None,
        font_family: None,
        code_theme: None,
    }
}

/// Night dark theme (own palette).
pub fn night_theme() -> ThemeTokens {
    ThemeTokens {
        name: "Night",
        bg: Color32::from_rgb(0x36, 0x3b, 0x40),
        panel: Color32::from_rgb(0x2e, 0x30, 0x33),
        panel_alt: Color32::from_rgb(0x2a, 0x2d, 0x30),
        text: Color32::from_rgb(0xe6, 0xe6, 0xe6),
        muted: Color32::from_rgb(0xa0, 0xa7, 0xad),
        accent: Color32::from_rgb(0x6e, 0xa8, 0xfe),
        code_bg: Color32::from_rgb(0x28, 0x2c, 0x31),
        code_text: Color32::from_rgb(0xe6, 0xe6, 0xe6),
        border: Color32::from_rgb(0x4d, 0x55, 0x5c),
        heading: Color32::from_rgb(0xf0, 0xf0, 0xf0),
        link: Color32::from_rgb(0x6e, 0xa8, 0xfe),
        quote_bar: Color32::from_rgb(0x55, 0x5d, 0x64),
        quote_bg: Color32::from_rgb(0x2e, 0x33, 0x36),
        selection: Color32::from_rgb(0x2f, 0x5d, 0x8a),
        highlight: Color32::from_rgb(0x6b, 0x5d, 0x00),
        dark: true,
        content_width: None,
        font_size: None,
        line_height: None,
        font_family: None,
        code_theme: None,
    }
}

/// Sepia: warm paper light theme (own palette).
pub fn sepia_theme() -> ThemeTokens {
    ThemeTokens {
        name: "Sepia",
        bg: Color32::from_rgb(0xf7, 0xf0, 0xdd),
        panel: Color32::from_rgb(0xef, 0xe4, 0xcb),
        panel_alt: Color32::from_rgb(0xe9, 0xdb, 0xbd),
        text: Color32::from_rgb(0x43, 0x36, 0x24),
        muted: Color32::from_rgb(0x8a, 0x7a, 0x5c),
        accent: Color32::from_rgb(0xa3, 0x5a, 0x1c),
        code_bg: Color32::from_rgb(0xe6, 0xd6, 0xb4),
        code_text: Color32::from_rgb(0x43, 0x36, 0x24),
        border: Color32::from_rgb(0xd8, 0xc6, 0xa3),
        heading: Color32::from_rgb(0x35, 0x2a, 0x18),
        link: Color32::from_rgb(0xa3, 0x5a, 0x1c),
        quote_bar: Color32::from_rgb(0xc9, 0xa8, 0x6a),
        quote_bg: Color32::from_rgb(0xf1, 0xe7, 0xd2),
        selection: Color32::from_rgb(0xe8, 0xd3, 0xa8),
        highlight: Color32::from_rgb(0xff, 0xe6, 0x9e),
        dark: false,
        content_width: None,
        font_size: None,
        line_height: None,
        font_family: None,
        code_theme: None,
    }
}

/// Slate: cool blue-grey dark theme (own palette).
pub fn slate_theme() -> ThemeTokens {
    ThemeTokens {
        name: "Slate",
        bg: Color32::from_rgb(0x1e, 0x24, 0x2e),
        panel: Color32::from_rgb(0x17, 0x1c, 0x24),
        panel_alt: Color32::from_rgb(0x26, 0x2e, 0x3a),
        text: Color32::from_rgb(0xd6, 0xde, 0xe8),
        muted: Color32::from_rgb(0x8b, 0x98, 0xa8),
        accent: Color32::from_rgb(0x5e, 0xb8, 0xd6),
        code_bg: Color32::from_rgb(0x16, 0x1b, 0x23),
        code_text: Color32::from_rgb(0xd6, 0xde, 0xe8),
        border: Color32::from_rgb(0x38, 0x43, 0x52),
        heading: Color32::from_rgb(0xec, 0xf2, 0xf8),
        link: Color32::from_rgb(0x5e, 0xb8, 0xd6),
        quote_bar: Color32::from_rgb(0x3d, 0x6b, 0x7d),
        quote_bg: Color32::from_rgb(0x22, 0x2a, 0x36),
        selection: Color32::from_rgb(0x2c, 0x4a, 0x5e),
        highlight: Color32::from_rgb(0x5e, 0x52, 0x14),
        dark: true,
        content_width: None,
        font_size: None,
        line_height: None,
        font_family: None,
        code_theme: None,
    }
}

/// Forest: deep green dark theme (own palette).
pub fn forest_theme() -> ThemeTokens {
    ThemeTokens {
        name: "Forest",
        bg: Color32::from_rgb(0x1c, 0x26, 0x1e),
        panel: Color32::from_rgb(0x15, 0x1e, 0x17),
        panel_alt: Color32::from_rgb(0x24, 0x32, 0x26),
        text: Color32::from_rgb(0xdc, 0xe8, 0xdc),
        muted: Color32::from_rgb(0x94, 0xa8, 0x94),
        accent: Color32::from_rgb(0x7f, 0xc8, 0x7a),
        code_bg: Color32::from_rgb(0x14, 0x1c, 0x15),
        code_text: Color32::from_rgb(0xdc, 0xe8, 0xdc),
        border: Color32::from_rgb(0x36, 0x47, 0x38),
        heading: Color32::from_rgb(0xee, 0xf6, 0xee),
        link: Color32::from_rgb(0x7f, 0xc8, 0x7a),
        quote_bar: Color32::from_rgb(0x4a, 0x7a, 0x4e),
        quote_bg: Color32::from_rgb(0x21, 0x2e, 0x23),
        selection: Color32::from_rgb(0x2e, 0x52, 0x32),
        highlight: Color32::from_rgb(0x5c, 0x54, 0x16),
        dark: true,
        content_width: None,
        font_size: None,
        line_height: None,
        font_family: None,
        code_theme: None,
    }
}

/// Look a theme up by name; user themes (from `themes/` in the platform config directory)
/// win over built-ins; unknown names fall back to Github.
pub fn theme_by_name(name: &str) -> ThemeTokens {
    if let Some(t) = crate::user_themes::load_user_theme(name) {
        return t;
    }
    match name {
        "Night" => night_theme(),
        "Sepia" => sepia_theme(),
        "Slate" => slate_theme(),
        "Forest" => forest_theme(),
        _ => github_theme(),
    }
}

/// Names of the built-in themes, in menu order.
pub fn theme_names() -> [&'static str; 5] {
    ["Github", "Night", "Sepia", "Slate", "Forest"]
}

/// Apply a theme to the egui context (visuals + base text sizes).
pub fn apply_theme(ctx: &Context, tokens: &ThemeTokens, font_size: f32) {
    let mut visuals = if tokens.dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    visuals.window_fill = tokens.bg;
    visuals.panel_fill = tokens.panel;
    visuals.extreme_bg_color = tokens.bg;
    visuals.faint_bg_color = tokens.panel_alt;
    visuals.code_bg_color = tokens.code_bg;
    visuals.override_text_color = Some(tokens.text);
    visuals.widgets.noninteractive.bg_fill = tokens.panel;
    visuals.widgets.noninteractive.fg_stroke.color = tokens.text;
    visuals.widgets.inactive.bg_fill = tokens.panel_alt;
    visuals.widgets.inactive.fg_stroke.color = tokens.text;
    visuals.widgets.hovered.bg_fill = blend(tokens.panel_alt, tokens.accent, 0.16);
    visuals.widgets.hovered.weak_bg_fill = blend(tokens.panel, tokens.accent, 0.14);
    visuals.widgets.active.weak_bg_fill = blend(tokens.panel, tokens.accent, 0.22);
    visuals.widgets.active.bg_fill = tokens.panel_alt;
    visuals.selection.bg_fill = tokens.selection;
    visuals.hyperlink_color = tokens.link;
    visuals.window_stroke.color = tokens.border;
    visuals.widgets.noninteractive.bg_stroke.color = tokens.border;
    // Text inputs draw their frame from the widget strokes; without
    // these, a white input on a near-white panel is invisible
    // (the settings folder fields).
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, tokens.border);
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, tokens.muted);
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, tokens.accent);
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    use egui::{FontFamily, FontId, TextStyle};
    let body = FontId::new(font_size, FontFamily::Proportional);
    style.text_styles.insert(TextStyle::Body, body);
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(font_size, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(font_size + 6.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(font_size, FontFamily::Monospace),
    );
    style.text_styles.insert(
        TextStyle::Small,
        FontId::new((font_size - 2.0).max(9.0), FontFamily::Proportional),
    );
    // Hover/selection transitions (Typora fades chrome states
    // over ~0.15s instead of snapping).
    style.animation_time = 0.15;
    // Dialog/popover padding: egui's 8px default reads cramped
    // next to Typora's roomier dialogs.
    style.spacing.window_margin = egui::Margin::same(14);
    // Scroll bars (Typora-like): a constant ~8px mid-grey handle
    // that is always visible, deepens on hover without widening
    // or turning black, over a faint track. egui's floating style
    // with equal dormant/hover widths gives exactly that; the
    // handle colour is the text colour at partial opacity, which
    // reads as mid-grey on both light and dark themes.
    style.spacing.scroll = egui::style::ScrollStyle {
        floating: true,
        bar_width: 8.0,
        floating_width: 8.0,
        floating_allocated_width: 8.0,
        handle_min_length: 24.0,
        bar_inner_margin: 2.0,
        bar_outer_margin: 0.0,
        foreground_color: true,
        dormant_background_opacity: 0.05,
        active_background_opacity: 0.08,
        interact_background_opacity: 0.12,
        dormant_handle_opacity: 0.32,
        active_handle_opacity: 0.45,
        interact_handle_opacity: 0.65,
    };
    ctx.set_style(style);
}

/// Linear blend of two colours (`t` of `b` into `a`).
pub fn blend(a: Color32, b: Color32, t: f32) -> Color32 {
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

fn hex(c: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

/// Standalone CSS for HTML export, generated from the same tokens.
/// Written from scratch for OpenMD (not Typora's CSS).
pub fn theme_css(tokens: &ThemeTokens) -> String {
    format!(
        r#"body {{ font-family: -apple-system, "Segoe UI", Helvetica, Arial, sans-serif; background: {bg}; color: {text}; line-height: {line_height}; max-width: {content_width}px; margin: 0 auto; padding: 36px 20px; font-size: {font_size}px; }}
h1, h2, h3, h4, h5, h6 {{ color: {heading}; line-height: 1.25; margin: 1.2em 0 0.6em; font-weight: 600; }}
h1 {{ font-size: 2em; border-bottom: 1px solid {border}; padding-bottom: 0.3em; }}
h2 {{ font-size: 1.5em; border-bottom: 1px solid {border}; padding-bottom: 0.3em; }}
h3 {{ font-size: 1.25em; }} h4 {{ font-size: 1em; }} h5 {{ font-size: 0.875em; }} h6 {{ font-size: 0.85em; color: {muted}; }}
p {{ margin: 0.6em 0; }}
a {{ color: {link}; text-decoration: none; }} a:hover {{ text-decoration: underline; }}
code {{ font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; background: {code_bg}; color: {code_text}; padding: 0.2em 0.4em; border-radius: 4px; font-size: 0.9em; }}
pre {{ background: {code_bg}; padding: 16px; border-radius: 6px; overflow-x: auto; }} pre code {{ background: none; padding: 0; }}
blockquote {{ border-left: 4px solid {quote_bar}; background: {quote_bg}; margin: 0.8em 0; padding: 0.2em 1em; color: {muted}; }}
table {{ border-collapse: collapse; margin: 0.8em 0; }} th, td {{ border: 1px solid {border}; padding: 6px 13px; }} th {{ background: {panel_alt}; }}
hr {{ border: none; border-top: 1px solid {border}; margin: 1.5em 0; }}
ul, ol {{ padding-left: 2em; }} li {{ margin: 0.25em 0; }}
img {{ max-width: 100%; }}
mark {{ background: {highlight}; padding: 0.1em 0.2em; border-radius: 3px; }}
.callout {{ background: {panel_alt}; margin: 0.8em 0; padding: 0.4em 1em; border-left: 4px solid {accent}; border-radius: 0 4px 4px 0; }}
.callout .callout-title {{ font-weight: 600; margin-bottom: 0.2em; }}
.diagram {{ background: {panel_alt}; padding: 12px; border-radius: 6px; overflow-x: auto; }}
.diagram svg {{ display: block; margin: 0 auto; }}
.math-display {{ text-align: center; margin: 0.8em 0; }}
.footnotes {{ font-size: 0.9em; color: {muted}; border-top: 1px solid {border}; margin-top: 2em; padding-top: 0.5em; }}
"#,
        bg = hex(tokens.bg),
        text = hex(tokens.text),
        heading = hex(tokens.heading),
        border = hex(tokens.border),
        muted = hex(tokens.muted),
        link = hex(tokens.link),
        code_bg = hex(tokens.code_bg),
        code_text = hex(tokens.code_text),
        panel_alt = hex(tokens.panel_alt),
        quote_bar = hex(tokens.quote_bar),
        quote_bg = hex(tokens.quote_bg),
        highlight = hex(tokens.highlight),
        accent = hex(tokens.accent),
        line_height = tokens.line_height.unwrap_or(1.6),
        content_width = tokens.content_width.unwrap_or(860.0),
        font_size = tokens.font_size.unwrap_or(16.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_differ() {
        let g = github_theme();
        let n = night_theme();
        assert_ne!(g.bg, n.bg);
        assert_ne!(g.text, n.text);
        assert!(!g.dark);
        assert!(n.dark);
    }

    #[test]
    fn theme_lookup_falls_back_to_github() {
        assert_eq!(theme_by_name("Night").name, "Night");
        assert_eq!(theme_by_name("Github").name, "Github");
        assert_eq!(theme_by_name("nope").name, "Github");
        assert_eq!(theme_names().len(), 5);
        for name in theme_names() {
            assert_eq!(theme_by_name(name).name, name);
        }
    }

    #[test]
    fn theme_css_contains_tokens_and_no_typora_markers() {
        let css = theme_css(&github_theme());
        assert!(css.contains("max-width: 860px"));
        assert!(css.contains("#ffffff"));
        assert!(!css.to_lowercase().contains("typora"));
        let dark = theme_css(&night_theme());
        assert!(dark.contains("#363b40"));
        assert_ne!(css, dark);
    }
}
