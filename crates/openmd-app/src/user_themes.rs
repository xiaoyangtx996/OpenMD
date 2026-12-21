//! Custom user themes, Typora-style.
//!
//! A user theme is a `.css`-style token file in the user themes folder
//! (`themes/` in the platform config directory,
//! see `crate::config::config_dir`), written from scratch for OpenMD —
//! never a copy of Typora's theme CSS. Format (own token vocabulary):
//!
//! ```css
//! /* Autumn.css — a warm light theme */
//! base: Github;
//! --bg: #fff8ec;
//! --text: #3a2e1f;
//! --accent: #b45309;
//! ```
//!
//! Recognised tokens: `base` (a built-in theme name, any case),
//! `dark` (`true`/`false`), the colour tokens `bg`, `panel`,
//! `panel_alt`, `text`, `muted`, `accent`, `code_bg`, `code_text`,
//! `border`, `heading`, `link`, `quote_bar`, `quote_bg`,
//! `selection`, `highlight` (hyphenated spellings like
//! `--code-bg` work too, as do `<name>_color` aliases), and the
//! layout tokens `content_width` (px), `font_size` (pt),
//! `line_height`, `font_family` (serif/sans/mono family names) and
//! `code_theme` (a syntect theme name). Colours accept `#rgb`,
//! `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb()`/`rgba()`,
//! `hsl()`/`hsla()`, basic named colours, `var(--other)` references
//! to tokens in the same file, and a trailing `!important`. The
//! app re-reads the file while running, so edits apply live. A file named
//! `<Theme>.css` appears in the Themes menu after restart (the app
//! re-scans the folder on every theme lookup, so no restart is strictly
//! needed). Overrides:
//!
//! * `base.user.css` — applied on top of every theme (global override).
//! * `<Theme>.user.css` — applied on top of that one theme only.
//!
//! Files are read with plain `std::fs`; no CSS engine is involved.

use crate::theme::{
    ThemeTokens, forest_theme, github_theme, newsprint_theme, night_theme, pixyll_theme,
    sepia_theme, slate_theme, whitey_theme,
};
use egui::Color32;
use std::collections::HashMap;
use std::path::PathBuf;

/// The user themes folder: `<platform config dir>/themes/`
/// (never relative to the launch directory).
pub fn themes_dir() -> PathBuf {
    crate::config::config_dir().join("themes")
}

/// Legacy (pre-v12) themes folder, read as a compat fallback when
/// migration could not copy it into [`themes_dir`].
fn legacy_themes_dir() -> Option<PathBuf> {
    crate::config::legacy_config_dir().map(|d| d.join("themes"))
}

/// Names of user themes found in the themes folder (file stem of each
/// `*.css` except `base.user.css` and `*.user.css` overrides), sorted.
pub fn list_user_theme_names() -> Vec<String> {
    crate::config::migrate_legacy_config();
    let mut names = Vec::new();
    let dirs = [Some(themes_dir()), legacy_themes_dir()];
    for dir in dirs.into_iter().flatten() {
        list_theme_names_in(&dir, &mut names);
    }
    names.sort();
    names.dedup();
    names
}

fn list_theme_names_in(dir: &std::path::Path, names: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("css") {
            continue;
        }
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if stem == "base.user" || stem.ends_with(".user") {
            continue;
        }
        if !stem.is_empty() {
            names.push(stem);
        }
    }
}

/// All theme names in menu order: built-ins first, then user themes.
pub fn all_theme_names() -> Vec<String> {
    let mut names: Vec<String> = crate::theme::theme_names()
        .iter()
        .map(|s| s.to_string())
        .collect();
    names.extend(list_user_theme_names());
    names
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// Parse `#rgb` / `#rrggbb` into a colour.
pub fn parse_hex_color(s: &str) -> Option<Color32> {
    let h = s.trim().trim_start_matches('#');
    match h.len() {
        3 => {
            let r = u8::from_str_radix(&h[0..1].repeat(2), 16).ok()?;
            let g = u8::from_str_radix(&h[1..2].repeat(2), 16).ok()?;
            let b = u8::from_str_radix(&h[2..3].repeat(2), 16).ok()?;
            Some(Color32::from_rgb(r, g, b))
        }
        4 => {
            let r = u8::from_str_radix(&h[0..1].repeat(2), 16).ok()?;
            let g = u8::from_str_radix(&h[1..2].repeat(2), 16).ok()?;
            let b = u8::from_str_radix(&h[2..3].repeat(2), 16).ok()?;
            let a = u8::from_str_radix(&h[3..4].repeat(2), 16).ok()?;
            Some(Color32::from_rgba_unmultiplied(r, g, b, a))
        }
        6 => {
            let r = u8::from_str_radix(&h[0..2], 16).ok()?;
            let g = u8::from_str_radix(&h[2..4], 16).ok()?;
            let b = u8::from_str_radix(&h[4..6], 16).ok()?;
            Some(Color32::from_rgb(r, g, b))
        }
        8 => {
            let r = u8::from_str_radix(&h[0..2], 16).ok()?;
            let g = u8::from_str_radix(&h[2..4], 16).ok()?;
            let b = u8::from_str_radix(&h[4..6], 16).ok()?;
            let a = u8::from_str_radix(&h[6..8], 16).ok()?;
            Some(Color32::from_rgba_unmultiplied(r, g, b, a))
        }
        _ => None,
    }
}


/// Parse a CSS colour value: hex, `rgb()`/`rgba()` (comma or
/// space/slash syntax, % channels), `hsl()`/`hsla()`, basic named
/// colours, and `var(--token[, fallback])` referencing another
/// token in the same file (depth-limited, cycle-safe).
pub fn parse_color(value: &str, tokens: &HashMap<String, String>) -> Option<Color32> {
    parse_color_depth(value, tokens, 0)
}

/// Strip a trailing `!important` (any case, optional space
/// after `!`): CSS is case-insensitive here, and `!IMPORTANT`
/// used to poison the whole value (v19 fix2).
fn strip_important(value: &str) -> &str {
    let v = value.trim();
    let lower = v.to_ascii_lowercase();
    for suffix in ["!important", "! important"] {
        if lower.ends_with(suffix) {
            return v[..v.len() - suffix.len()].trim();
        }
    }
    v
}

fn parse_color_depth(value: &str, tokens: &HashMap<String, String>, depth: usize) -> Option<Color32> {
    if depth > 8 {
        return None;
    }
    let v = strip_important(value);
    let lower = v.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("var(").and_then(|r| r.strip_suffix(')')) {
        let (name, fallback) = match rest.split_once(',') {
            Some((n, f)) => (n.trim(), Some(f.trim())),
            None => (rest.trim(), None),
        };
        // Token keys are stored lowercased/underscored; the
        // reference must normalise the same way (`var(--Code-Bg)`).
        let key = name
            .trim_start_matches('-')
            .to_ascii_lowercase()
            .replace('-', "_");
        if let Some(target) = tokens.get(&key) {
            if let Some(c) = parse_color_depth(target, tokens, depth + 1) {
                return Some(c);
            }
        }
        return fallback.and_then(|f| parse_color_depth(f, tokens, depth + 1));
    }
    if v.starts_with('#') {
        return parse_hex_color(v);
    }
    for fname in ["rgba(", "rgb(", "hsla(", "hsl("] {
        if let Some(rest) = lower.strip_prefix(fname).and_then(|r| r.strip_suffix(')')) {
            let parts: Vec<&str> = rest
                .split(|c| c == ',' || c == '/' || c == ' ')
                .filter(|p| !p.trim().is_empty())
                .collect();
            if parts.len() < 3 {
                return None;
            }
            let alpha = if parts.len() >= 4 {
                parse_alpha(parts[3])?
            } else {
                255
            };
            if fname.starts_with("rgb") {
                let ch = |p: &str| -> Option<u8> {
                    let p = p.trim();
                    if let Some(pct) = p.strip_suffix('%') {
                        Some((pct.parse::<f32>().ok()? / 100.0 * 255.0).round().clamp(0.0, 255.0) as u8)
                    } else {
                        Some(p.parse::<f32>().ok()?.round().clamp(0.0, 255.0) as u8)
                    }
                };
                return Some(Color32::from_rgba_unmultiplied(
                    ch(parts[0])?,
                    ch(parts[1])?,
                    ch(parts[2])?,
                    alpha,
                ));
            }
            // hsl: hue degrees, saturation/lightness percent.
            let h = parts[0].trim().trim_end_matches("deg").parse::<f32>().ok()?;
            let pct = |p: &str| -> Option<f32> {
                Some(p.trim().trim_end_matches('%').parse::<f32>().ok()? / 100.0)
            };
            let (sat, light) = (pct(parts[1])?.clamp(0.0, 1.0), pct(parts[2])?.clamp(0.0, 1.0));
            let c = (1.0 - (2.0 * light - 1.0).abs()) * sat;
            let hp = ((h % 360.0) + 360.0) % 360.0 / 60.0;
            let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
            let (r, g, b) = match hp as u32 {
                0 => (c, x, 0.0),
                1 => (x, c, 0.0),
                2 => (0.0, c, x),
                3 => (0.0, x, c),
                4 => (x, 0.0, c),
                _ => (c, 0.0, x),
            };
            let m = light - c / 2.0;
            let to_u8 = |f: f32| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u8;
            return Some(Color32::from_rgba_unmultiplied(
                to_u8(r),
                to_u8(g),
                to_u8(b),
                alpha,
            ));
        }
    }
    let named = match lower.as_str() {
        "white" => (255, 255, 255, 255),
        "black" => (0, 0, 0, 255),
        "red" => (255, 0, 0, 255),
        "green" => (0, 128, 0, 255),
        "blue" => (0, 0, 255, 255),
        "gray" | "grey" => (128, 128, 128, 255),
        "silver" => (192, 192, 192, 255),
        "maroon" => (128, 0, 0, 255),
        "purple" => (128, 0, 128, 255),
        "fuchsia" | "magenta" => (255, 0, 255, 255),
        "lime" => (0, 255, 0, 255),
        "olive" => (128, 128, 0, 255),
        "yellow" => (255, 255, 0, 255),
        "navy" => (0, 0, 128, 255),
        "teal" => (0, 128, 128, 255),
        "aqua" | "cyan" => (0, 255, 255, 255),
        "orange" => (255, 165, 0, 255),
        "transparent" => (0, 0, 0, 0),
        _ => return None,
    };
    Some(Color32::from_rgba_unmultiplied(named.0, named.1, named.2, named.3))
}

fn parse_alpha(p: &str) -> Option<u8> {
    let p = p.trim();
    if let Some(pct) = p.strip_suffix('%') {
        Some((pct.parse::<f32>().ok()? / 100.0 * 255.0).round().clamp(0.0, 255.0) as u8)
    } else {
        Some((p.parse::<f32>().ok()? * 255.0).round().clamp(0.0, 255.0) as u8)
    }
}

/// Extract `name: value;` pairs from a token file. Comments (`/* */`
/// and `//`) are stripped; `--name` and `name` are both accepted, and
/// pairs may sit inside or outside braces.
pub fn parse_token_file(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    // Strip /* ... */ and // comments (index-based: the char
    // iterator cannot be borrowed twice inside the comment loops).
    let raw: Vec<char> = text.chars().collect();
    let mut no_block = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < raw.len() {
        if raw[i] == '/' && i + 1 < raw.len() && raw[i + 1] == '*' {
            i += 2;
            while i + 1 < raw.len() && !(raw[i] == '*' && raw[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else if raw[i] == '/' && i + 1 < raw.len() && raw[i + 1] == '/' {
            while i < raw.len() && raw[i] != '\n' {
                i += 1;
            }
        } else {
            no_block.push(raw[i]);
            i += 1;
        }
    }
    for decl in no_block.split(';') {
        // A selector prefix (`:root {`, `body {`) may precede the
        // first declaration; its colon must not be taken as the
        // name/value split (v19-c).
        let decl = decl.rsplit('{').next().unwrap_or(decl);
        let Some((name, value)) = decl.split_once(':') else {
            continue;
        };
        let name = name.trim().trim_start_matches("--").trim();
        let value = value.trim().trim_matches(|c| c == '{' || c == '}').trim();
        if name.is_empty() || value.is_empty() {
            continue;
        }
        // Skip selector text that leaked in (e.g. "body { --bg").
        let name = name.rsplit(|c| c == '{' || c == ' ' || c == '\n').next().unwrap_or(name);
        let name = name.trim().trim_start_matches('-').trim();
        if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            // CSS spelling is hyphenated (`--code-bg`); the token
            // vocabulary is underscored. Normalise so both work
            // (v19-c: hyphenated tokens were silently ignored).
            let key = name.to_ascii_lowercase().replace('-', "_");
            let value = strip_important(value);
            out.insert(key, value.to_string());
        }
    }
    out
}

fn apply_tokens(mut theme: ThemeTokens, tokens: &HashMap<String, String>) -> ThemeTokens {
    let color = |theme: &mut ThemeTokens, key: &str, slot: fn(&mut ThemeTokens, Color32)| {
        // `<key>`, then the common `<key>_color` alias spelling.
        let value = tokens
            .get(key)
            .or_else(|| tokens.get(&format!("{key}_color")));
        if let Some(v) = value.and_then(|s| parse_color(s, tokens)) {
            slot(theme, v);
        }
    };
    color(&mut theme, "bg", |t, c| t.bg = c);
    color(&mut theme, "panel", |t, c| t.panel = c);
    color(&mut theme, "panel_alt", |t, c| t.panel_alt = c);
    color(&mut theme, "text", |t, c| t.text = c);
    color(&mut theme, "muted", |t, c| t.muted = c);
    color(&mut theme, "accent", |t, c| t.accent = c);
    color(&mut theme, "code_bg", |t, c| t.code_bg = c);
    color(&mut theme, "code_text", |t, c| t.code_text = c);
    color(&mut theme, "border", |t, c| t.border = c);
    color(&mut theme, "heading", |t, c| t.heading = c);
    color(&mut theme, "link", |t, c| t.link = c);
    color(&mut theme, "quote_bar", |t, c| t.quote_bar = c);
    color(&mut theme, "quote_bg", |t, c| t.quote_bg = c);
    color(&mut theme, "selection", |t, c| t.selection = c);
    color(&mut theme, "highlight", |t, c| t.highlight = c);
    color(&mut theme, "code_comment", |t, c| t.code_comment = c);
    color(&mut theme, "code_keyword", |t, c| t.code_keyword = c);
    color(&mut theme, "code_string", |t, c| t.code_string = c);
    color(&mut theme, "code_number", |t, c| t.code_number = c);
    color(&mut theme, "code_function", |t, c| t.code_function = c);
    color(&mut theme, "code_builtin", |t, c| t.code_builtin = c);
    if let Some(dark) = tokens.get("dark") {
        theme.dark = dark.trim().eq_ignore_ascii_case("true");
    }
    // Layout tokens (v19-c): a theme can restyle the measure,
    // type size/leading, family class and code colours, not just
    // the palette. Values clamp to renderable ranges; a bad value
    // leaves the previous layer's setting alone.
    let number = |key: &str| -> Option<f32> {
        let raw = tokens.get(key)?;
        let num: String = raw
            .trim()
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
            .collect();
        num.parse::<f32>().ok().filter(|v| v.is_finite())
    };
    if let Some(w) = number("content_width") {
        theme.content_width = Some(w.clamp(480.0, 1600.0));
    }
    if let Some(f) = number("font_size") {
        theme.font_size = Some(f.clamp(10.0, 24.0));
    }
    if let Some(l) = number("line_height") {
        theme.line_height = Some(l.clamp(1.0, 2.5));
    }
    if let Some(fam) = tokens.get("font_family") {
        let fam = fam.to_ascii_lowercase();
        // Only a recognised family class overrides the previous
        // layer: an unknown name (Papyrus, Comic Sans MS, ...)
        // used to fall through to sansSerif and clobber a
        // serif/mono setting from the base theme (v19 fix2).
        let class = if fam.contains("mono")
            || fam.contains("consolas")
            || fam.contains("menlo")
            || fam.contains("courier")
        {
            Some("monospace")
        } else if fam.contains("sans")
            || fam.contains("helvetica")
            || fam.contains("open sans")
            || fam.contains("arial")
            || fam.contains("system-ui")
        {
            Some("sansSerif")
        } else if fam.contains("serif")
            || fam.contains("georgia")
            || fam.contains("times")
            || fam.contains("merriweather")
            || fam.contains("vollkorn")
            || fam.contains("palatino")
            || fam.contains("garamond")
            || fam.contains("book antiqua")
        {
            Some("serif")
        } else {
            None
        };
        if let Some(class) = class {
            theme.font_family = Some(class);
        }
    }
    if let Some(ct) = tokens.get("code_theme") {
        let ct = ct.trim().trim_matches(|c| c == '"' || c == '\'');
        if !ct.is_empty() && ct.len() <= 64 {
            theme.code_theme = Some(leak(ct.to_string()));
        }
    }
    theme
}

fn read_tokens(path: &PathBuf) -> HashMap<String, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_token_file(&text),
        Err(_) => HashMap::new(),
    }
}

/// Load a user theme by name, or `None` when there is no such file.
/// Resolution order: `base` token (default Github) → theme file →
/// `base.user.css` → `<Theme>.user.css`.
pub fn load_user_theme(name: &str) -> Option<ThemeTokens> {
    crate::config::migrate_legacy_config();
    let mut dir = themes_dir();
    let mut path = dir.join(format!("{}.css", name));
    if !path.is_file() {
        // Compat read from the pre-v12 location.
        if let Some(legacy) = legacy_themes_dir() {
            let legacy_path = legacy.join(format!("{}.css", name));
            if legacy_path.is_file() {
                dir = legacy;
                path = legacy_path;
            }
        }
    }
    if !path.is_file() {
        return None;
    }
    let tokens = read_tokens(&path);
    let base = tokens
        .get("base")
        .map(|s| s.trim())
        .unwrap_or("Github");
    let mut theme = match base.to_ascii_lowercase().as_str() {
        "newsprint" => newsprint_theme(),
        "night" => night_theme(),
        "pixyll" => pixyll_theme(),
        "whitey" => whitey_theme(),
        "sepia" => sepia_theme(),
        "slate" => slate_theme(),
        "forest" => forest_theme(),
        _ => github_theme(),
    };
    theme.name = leak(name.to_string());
    theme = apply_tokens(theme, &tokens);
    // Global override, then per-theme override.
    let base_user = read_tokens(&dir.join("base.user.css"));
    theme = apply_tokens(theme, &base_user);
    let theme_user = read_tokens(&dir.join(format!("{}.user.css", name)));
    theme = apply_tokens(theme, &theme_user);
    Some(theme)
}

/// Cheap fingerprint of the files that make up theme `name`
/// (theme + overrides, mtime + length). The app polls this on its
/// heartbeat so editing a theme file applies live instead of
/// needing a restart / theme switch (v19-c).
pub fn theme_stamp(name: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let dirs = [Some(themes_dir()), legacy_themes_dir()];
    for dir in dirs.into_iter().flatten() {
        for file in [
            format!("{name}.css"),
            "base.user.css".to_string(),
            format!("{name}.user.css"),
        ] {
            let path = dir.join(file);
            path.hash(&mut h);
            match std::fs::metadata(&path) {
                Ok(m) => {
                    m.len().hash(&mut h);
                    m.modified().ok().hash(&mut h);
                }
                Err(_) => 0u8.hash(&mut h),
            }
        }
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hex_colors() {
        assert_eq!(parse_hex_color("#ffffff"), Some(Color32::from_rgb(255, 255, 255)));
        assert_eq!(parse_hex_color("#000"), Some(Color32::from_rgb(0, 0, 0)));
        assert_eq!(parse_hex_color("#f80"), Some(Color32::from_rgb(255, 136, 0)));
        assert_eq!(parse_hex_color("not-a-color"), None);
        assert_eq!(parse_hex_color("#12345"), None);
    }

    #[test]
    fn parse_token_file_handles_comments_and_prefixes() {
        let text = "/* a theme */\nbase: Night;\nbody { --bg: #112233; --text: #aabbcc; }\n// trailing\n--accent: #ff0000;";
        let t = parse_token_file(text);
        assert_eq!(t.get("base").map(|s| s.as_str()), Some("Night"));
        assert_eq!(t.get("bg").map(|s| s.as_str()), Some("#112233"));
        assert_eq!(t.get("text").map(|s| s.as_str()), Some("#aabbcc"));
        assert_eq!(t.get("accent").map(|s| s.as_str()), Some("#ff0000"));
    }

    #[test]
    fn apply_tokens_overrides_only_listed_slots() {
        let mut tokens = HashMap::new();
        tokens.insert("bg".to_string(), "#010203".to_string());
        tokens.insert("dark".to_string(), "true".to_string());
        let theme = apply_tokens(github_theme(), &tokens);
        assert_eq!(theme.bg, Color32::from_rgb(1, 2, 3));
        assert_eq!(theme.text, github_theme().text);
        assert!(theme.dark);
    }

    #[test]
    fn hyphenated_tokens_and_css_colours_parse() {
        // v19-c: `--code-bg: rgb(...)` used to be silently ignored
        // (hyphen name + non-hex colour), as were var()/hsl/alpha.
        let text = ":root { --code-bg: rgb(10, 20, 30); --bg: var(--code-bg); \
                    --text: hsl(0, 100%, 50%); --accent: #11223344; \
                    --link: rgba(0 128 255 / 50%); --border: teal !important; \
                    --muted: var(--missing, #010203); }";
        let t = parse_token_file(text);
        let theme = apply_tokens(github_theme(), &t);
        assert_eq!(theme.code_bg, Color32::from_rgb(10, 20, 30));
        assert_eq!(theme.bg, Color32::from_rgb(10, 20, 30));
        assert_eq!(theme.text, Color32::from_rgb(255, 0, 0));
        assert_eq!(theme.accent.a(), 0x44);
        assert_eq!(theme.link, Color32::from_rgba_unmultiplied(0, 128, 255, 128));
        assert_eq!(theme.border, Color32::from_rgb(0, 128, 128));
        assert_eq!(theme.muted, Color32::from_rgb(1, 2, 3));
    }

    #[test]
    fn layout_tokens_apply_and_clamp() {
        let text = "content-width: 720px; font-size: 30pt; line-height: 1.9; \
                    font-family: Georgia, serif; code-theme: base16-ocean.dark;";
        let t = parse_token_file(text);
        let theme = apply_tokens(github_theme(), &t);
        assert_eq!(theme.content_width, Some(720.0));
        assert_eq!(theme.font_size, Some(24.0)); // clamped
        assert_eq!(theme.line_height, Some(1.9));
        assert_eq!(theme.font_family, Some("serif"));
        assert_eq!(theme.code_theme, Some("base16-ocean.dark"));
        // Bad values leave the slot alone.
        let t2 = parse_token_file("content_width: wide; font_size: huge;");
        let theme2 = apply_tokens(github_theme(), &t2);
        assert_eq!(theme2.content_width, github_theme().content_width);
        assert_eq!(theme2.font_size, None);
    }

    #[test]
    fn important_case_and_var_key_case_and_unknown_font() {
        // v19 fix2 suggestions: !IMPORTANT (any case),
        // var(--Code-Bg) key normalisation, unknown font_family
        // must not clobber the previous layer.
        let text = "--code-bg: #0a141e !IMPORTANT; --bg: var(--Code-Bg); \
                    --text: #010203 ! Important;";
        let t = parse_token_file(text);
        let theme = apply_tokens(github_theme(), &t);
        assert_eq!(theme.code_bg, Color32::from_rgb(10, 20, 30));
        assert_eq!(theme.bg, Color32::from_rgb(10, 20, 30));
        assert_eq!(theme.text, Color32::from_rgb(1, 2, 3));
        let mut base = github_theme();
        base.font_family = Some("serif");
        let t2 = parse_token_file("font-family: Papyrus, fantasy;");
        assert_eq!(apply_tokens(base.clone(), &t2).font_family, Some("serif"));
        let t3 = parse_token_file("font-family: Helvetica Neue;");
        assert_eq!(apply_tokens(base, &t3).font_family, Some("sansSerif"));
    }

    #[test]
    fn var_cycles_do_not_hang() {
        let t = parse_token_file("--bg: var(--text); --text: var(--bg);");
        let theme = apply_tokens(github_theme(), &t);
        assert_eq!(theme.bg, github_theme().bg);
    }
}
