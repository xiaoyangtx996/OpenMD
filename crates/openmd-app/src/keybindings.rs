//! Custom keyboard shortcuts, Typora `conf.user.json` style.
//!
//! The file `conf.user.json` in the platform config directory
//! (see `crate::config::config_dir`) maps a command name to a
//! shortcut string, e.g. `{"save": "Ctrl+S", "quick_open": "Ctrl+P"}`.
//! It is read at startup (and on demand from Settings → Advanced);
//! unknown commands and unparsable shortcuts are ignored, so a bad
//! file can never break the built-in defaults. Restarting is not
//! strictly required — "Reload keybindings" in Settings re-reads it —
//! but the file is documented as restart-effective, matching Typora.

use egui::{Key, KeyboardShortcut, Modifiers};
use std::collections::HashMap;
use std::path::PathBuf;

/// Path of the user keybindings file:
/// `<platform config dir>/conf.user.json` (never relative to the
/// launch directory; see `crate::config::config_dir`).
pub fn keybindings_path() -> PathBuf {
    crate::config::config_dir().join("conf.user.json")
}

/// Default shortcuts for every bindable command, following the Typora
/// shortcut list (typora-study.md §13) for the commands OpenMD has.
pub fn default_bindings() -> HashMap<String, KeyboardShortcut> {
    let cmd = Modifiers::COMMAND;
    let shift = Modifiers::SHIFT;
    let alt = Modifiers::ALT;
    let none = Modifiers::NONE;
    let mut m: HashMap<String, KeyboardShortcut> = HashMap::new();
    let mut put = |name: &str, mods: Modifiers, key: Key| {
        m.insert(name.to_string(), KeyboardShortcut::new(mods, key));
    };
    // File
    put("new_document", cmd, Key::N);
    put("new_window", cmd | shift, Key::N);
    put("next_window", cmd, Key::Tab);
    put("open_file", cmd, Key::O);
    put("quick_open", cmd, Key::P);
    put("save", cmd, Key::S);
    put("save_as", cmd | shift, Key::S);
    put("settings", cmd, Key::Comma);
    put("close_document", cmd, Key::W);
    put("reopen_closed", cmd | shift, Key::T);
    put("file_search", cmd | shift, Key::F);
    put("print", alt | shift, Key::P);
    put("export_previous", cmd | shift, Key::E);
    // Edit
    put("undo", cmd, Key::Z);
    put("redo", cmd | shift, Key::Z);
    // Ctrl+Y is the other universal redo chord (Windows / Typora).
    put("redo_alt", cmd, Key::Y);
    put("cut", cmd, Key::X);
    put("copy", cmd, Key::C);
    put("paste", cmd, Key::V);
    // Typora: Ctrl+C itself copies as HTML (rich); the menu item
    // "Copy as HTML Code" has no default shortcut (D-63). The
    // command stays bindable via conf.user.json.
    put("copy_markdown", cmd | shift, Key::C);
    put("find", cmd, Key::F);
    put("replace", cmd, Key::H);
    put("select_all", cmd, Key::A);
    put("paste_plain", cmd | shift, Key::V);
    put("move_row_up", alt, Key::ArrowUp);
    put("move_row_down", alt, Key::ArrowDown);
    // Paragraph
    put("heading_1", cmd, Key::Num1);
    put("heading_2", cmd, Key::Num2);
    put("heading_3", cmd, Key::Num3);
    put("heading_4", cmd, Key::Num4);
    put("heading_5", cmd, Key::Num5);
    put("heading_6", cmd, Key::Num6);
    put("paragraph", cmd, Key::Num0);
    put("insert_table", cmd, Key::T);
    put("table_insert_row", cmd, Key::Enter);
    put("table_delete_row", cmd | shift, Key::Backspace);
    put("table_insert_col", cmd | alt, Key::Enter);
    put("table_delete_col", cmd | alt, Key::Backspace);
    put("insert_code_block", cmd | shift, Key::K);
    put("insert_math_block", cmd | shift, Key::M);
    put("quote_block", cmd | shift, Key::Q);
    put("task_list", cmd | shift, Key::X);
    // Format
    put("bold", cmd, Key::B);
    put("italic", cmd, Key::I);
    put("inline_code", cmd | shift, Key::Backtick);
    put("insert_link", cmd, Key::K);
    put("insert_image", cmd | shift, Key::I);
    put("strikethrough", alt | shift, Key::Num5);
    put("underline", cmd, Key::U);
    put("clear_format", cmd, Key::Backslash);
    put("ordered_list", cmd | shift, Key::OpenBracket);
    put("unordered_list", cmd | shift, Key::CloseBracket);
    // Low-frequency Typora chords (v13). Plain Ctrl+= / Ctrl+- are
    // heading promote/demote; zoom keeps the Shift variants above.
    put("heading_promote", cmd, Key::Equals);
    put("heading_demote", cmd, Key::Minus);
    put("list_indent", cmd, Key::CloseBracket);
    put("list_outdent", cmd, Key::OpenBracket);
    put("select_line", cmd, Key::L);
    put("select_word", cmd, Key::D);
    // Typora View semantics (typora-study.md §13): Ctrl+Shift+1
    // Outline, Ctrl+Shift+2 Articles, Ctrl+Shift+3 File Tree.
    // OpenMD has no separate flat Articles view, so Articles opens
    // the file-list sidebar (same panel as File Tree, distinct
    // bindable command). Search keeps a bindable command on
    // Ctrl+Shift+F, aliasing file_search (both open Search).
    put("panel_outline", cmd | shift, Key::Num1);
    put("panel_articles", cmd | shift, Key::Num2);
    put("panel_files", cmd | shift, Key::Num3);
    put("panel_search", cmd | shift, Key::F);
    // View
    put("toggle_sidebar", cmd | shift, Key::L);
    put("toggle_source_mode", cmd, Key::Slash);
    put("focus_mode", none, Key::F8);
    put("typewriter_mode", none, Key::F9);
    put("toggle_fullscreen", none, Key::F11);
    put("dev_tools", shift, Key::F12);
    put("zoom_in", cmd | shift, Key::Equals);
    put("zoom_out", cmd | shift, Key::Minus);
    put("zoom_reset", cmd | shift, Key::Num0);
    m
}

/// All bindable command names, in a stable order for documentation.
pub fn command_names() -> Vec<&'static str> {
    vec![
        "new_document", "new_window", "next_window", "open_file", "quick_open", "save", "save_as", "settings",
        "close_document", "reopen_closed", "file_search", "undo", "redo",
        "redo_alt", "cut", "copy", "paste", "copy_html",
        "copy_markdown", "find", "replace", "select_all", "heading_1",
        "heading_2", "heading_3", "heading_4", "heading_5", "heading_6",
        "paragraph", "insert_table", "insert_code_block", "insert_math_block",
        "quote_block", "bold", "italic", "inline_code", "insert_link",
        "insert_image", "strikethrough", "underline", "clear_format",
        "ordered_list", "unordered_list", "toggle_sidebar",
        "toggle_source_mode", "focus_mode", "typewriter_mode",
        "toggle_fullscreen", "zoom_in", "zoom_out", "zoom_reset",
        "table_insert_row", "table_delete_row", "table_insert_col",
        "table_delete_col", "heading_promote",
        "heading_demote", "list_indent", "list_outdent", "select_line",
        "select_word", "panel_outline", "panel_articles", "panel_files",
        "panel_search", "print", "export_previous", "paste_plain",
        "move_row_up", "move_row_down", "task_list", "dev_tools",
    ]
}

/// Parse one shortcut string such as `"Ctrl+Shift+S"`, `"F8"` or
/// `"Alt+Shift+5"`. Modifiers are `Ctrl`/`Cmd`, `Shift`, `Alt`; the last
/// segment is the key. Returns `None` for an unparsable string.
pub fn parse_shortcut(s: &str) -> Option<KeyboardShortcut> {
    let parts: Vec<&str> = s.split('+').map(|p| p.trim()).collect();
    if parts.is_empty() {
        return None;
    }
    let mut mods = Modifiers::NONE;
    for part in &parts[..parts.len() - 1] {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "cmd" | "command" => mods |= Modifiers::COMMAND,
            "shift" => mods |= Modifiers::SHIFT,
            "alt" => mods |= Modifiers::ALT,
            _ => return None,
        }
    }
    let key = parse_key(parts[parts.len() - 1])?;
    Some(KeyboardShortcut::new(mods, key))
}

/// Format a shortcut back to its canonical string form.
pub fn format_shortcut(sc: &KeyboardShortcut) -> String {
    let mut parts: Vec<String> = Vec::new();
    if sc.modifiers.command {
        parts.push("Ctrl".to_string());
    }
    // Typora writes Alt before Shift (Alt+Shift+P, Alt+Shift+5).
    if sc.modifiers.alt {
        parts.push("Alt".to_string());
    }
    if sc.modifiers.shift {
        parts.push("Shift".to_string());
    }
    parts.push(
        match sc.logical_key {
            Key::OpenBracket => "[".to_string(),
            Key::CloseBracket => "]".to_string(),
            Key::Backslash => "\\".to_string(),
            Key::Slash => "/".to_string(),
            Key::Comma => "Comma".to_string(),
            Key::Backtick => "`".to_string(),
            Key::Equals => "=".to_string(),
            Key::Minus => "-".to_string(),
            Key::Period => ".".to_string(),
            Key::Num0 => "0".to_string(),
            Key::Num1 => "1".to_string(),
            Key::Num2 => "2".to_string(),
            Key::Num3 => "3".to_string(),
            Key::Num4 => "4".to_string(),
            Key::Num5 => "5".to_string(),
            Key::Num6 => "6".to_string(),
            Key::Num7 => "7".to_string(),
            Key::Num8 => "8".to_string(),
            Key::Num9 => "9".to_string(),
            Key::ArrowUp => "Up Arrow".to_string(),
            Key::ArrowDown => "Down Arrow".to_string(),
            Key::ArrowLeft => "Left Arrow".to_string(),
            Key::ArrowRight => "Right Arrow".to_string(),
            other => format!("{:?}", other),
        },
    );
    parts.join("+")
}

fn parse_key(s: &str) -> Option<Key> {
    let lower = s.to_ascii_lowercase();
    match lower.as_str() {
        "a" => Some(Key::A),
        "b" => Some(Key::B),
        "c" => Some(Key::C),
        "d" => Some(Key::D),
        "e" => Some(Key::E),
        "f" => Some(Key::F),
        "g" => Some(Key::G),
        "h" => Some(Key::H),
        "i" => Some(Key::I),
        "j" => Some(Key::J),
        "k" => Some(Key::K),
        "l" => Some(Key::L),
        "m" => Some(Key::M),
        "n" => Some(Key::N),
        "o" => Some(Key::O),
        "p" => Some(Key::P),
        "q" => Some(Key::Q),
        "r" => Some(Key::R),
        "s" => Some(Key::S),
        "t" => Some(Key::T),
        "u" => Some(Key::U),
        "v" => Some(Key::V),
        "w" => Some(Key::W),
        "x" => Some(Key::X),
        "y" => Some(Key::Y),
        "z" => Some(Key::Z),
        "0" | "num0" => Some(Key::Num0),
        "1" | "num1" => Some(Key::Num1),
        "2" | "num2" => Some(Key::Num2),
        "3" | "num3" => Some(Key::Num3),
        "4" | "num4" => Some(Key::Num4),
        "5" | "num5" => Some(Key::Num5),
        "6" | "num6" => Some(Key::Num6),
        "7" | "num7" => Some(Key::Num7),
        "8" | "num8" => Some(Key::Num8),
        "9" | "num9" => Some(Key::Num9),
        "f1" => Some(Key::F1),
        "f2" => Some(Key::F2),
        "f3" => Some(Key::F3),
        "f4" => Some(Key::F4),
        "f5" => Some(Key::F5),
        "f6" => Some(Key::F6),
        "f7" => Some(Key::F7),
        "f8" => Some(Key::F8),
        "f9" => Some(Key::F9),
        "f10" => Some(Key::F10),
        "f11" => Some(Key::F11),
        "f12" => Some(Key::F12),
        "slash" | "/" => Some(Key::Slash),
        "openbracket" | "[" => Some(Key::OpenBracket),
        "closebracket" | "]" => Some(Key::CloseBracket),
        "backslash" | "\\" => Some(Key::Backslash),
        "comma" | "," => Some(Key::Comma),
        "period" | "." => Some(Key::Period),
        "equals" | "=" => Some(Key::Equals),
        "minus" | "-" => Some(Key::Minus),
        "backtick" | "`" => Some(Key::Backtick),
        "backspace" => Some(Key::Backspace),
        "enter" => Some(Key::Enter),
        "escape" | "esc" => Some(Key::Escape),
        "space" => Some(Key::Space),
        "tab" => Some(Key::Tab),
        "home" => Some(Key::Home),
        "end" => Some(Key::End),
        "pageup" => Some(Key::PageUp),
        "pagedown" => Some(Key::PageDown),
        "delete" => Some(Key::Delete),
        "insert" => Some(Key::Insert),
        "arrowup" | "up" => Some(Key::ArrowUp),
        "arrowdown" | "down" => Some(Key::ArrowDown),
        "arrowleft" | "left" => Some(Key::ArrowLeft),
        "arrowright" | "right" => Some(Key::ArrowRight),
        _ => None,
    }
}

/// Effective bindings: defaults overridden by the user file (if any).
/// Unknown command names and unparsable shortcuts are skipped.
pub fn load_bindings() -> HashMap<String, KeyboardShortcut> {
    let mut map = default_bindings();
    crate::config::migrate_legacy_config();
    let text = std::fs::read_to_string(keybindings_path()).or_else(|_| {
        // Compat read: pre-v12 location, if migration could not copy.
        crate::config::legacy_config_dir()
            .map(|d| d.join("conf.user.json"))
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
            .and_then(std::fs::read_to_string)
    });
    let Ok(text) = text else {
        return map;
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else {
        return map;
    };
    let Some(obj) = json.as_object() else {
        return map;
    };
    // Accept a bare map, {"keybindings": {...}} and Typora's
    // {"keyBinding": {...}} (the advanced keys beside it are
    // applied by config::load_conf_advanced, D-52).
    let obj = obj
        .get("keyBinding")
        .or_else(|| obj.get("keybindings"))
        .and_then(|v| v.as_object())
        .unwrap_or(obj);
    apply_user_bindings(&mut map, obj);
    map
}

/// Pre-v18 default chords for the panel commands, before the
/// Ctrl+Shift+1/2/3 remap to Typora View semantics (1 Outline,
/// 2 Articles, 3 File Tree; Search moved to Ctrl+Shift+F).
/// `write_default_user_file` used to write every default into
/// conf.user.json, so an old generated file pins these three
/// chords explicitly: without migration they override the new
/// defaults (the remap silently does nothing) and collide with
/// the new panel_articles / panel_files chords.
fn legacy_panel_default(name: &str) -> Option<KeyboardShortcut> {
    let cmd_shift = Modifiers::COMMAND | Modifiers::SHIFT;
    match name {
        "panel_files" => Some(KeyboardShortcut::new(cmd_shift, Key::Num1)),
        "panel_outline" => Some(KeyboardShortcut::new(cmd_shift, Key::Num2)),
        "panel_search" => Some(KeyboardShortcut::new(cmd_shift, Key::Num3)),
        _ => None,
    }
}

/// Apply user-file entries over `map` (the defaults). Unknown
/// commands and unparsable shortcuts are skipped. An entry for
/// a panel command that exactly equals its pre-v18 default is
/// treated as never-customised (see [`legacy_panel_default`])
/// and skipped, so the new Typora-semantics default applies;
/// any other value — including deliberately re-binding a panel
/// command to a different chord — is honoured as written.
fn apply_user_bindings(
    map: &mut HashMap<String, KeyboardShortcut>,
    obj: &serde_json::Map<String, serde_json::Value>,
) {
    for (name, val) in obj {
        let Some(s) = val.as_str() else { continue };
        if !command_names().contains(&name.as_str()) {
            continue;
        }
        if let Some(sc) = parse_shortcut(s) {
            if legacy_panel_default(name) == Some(sc) {
                continue;
            }
            map.insert(name.clone(), sc);
        }
    }
}

/// Write a starter user file with the defaults (used by Settings →
/// Advanced "Create / open keybindings file" when no file exists yet).
pub fn write_default_user_file() -> std::io::Result<PathBuf> {
    let path = keybindings_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let defaults = default_bindings();
    let mut obj = serde_json::Map::new();
    for name in command_names() {
        if let Some(sc) = defaults.get(name) {
            obj.insert(
                name.to_string(),
                serde_json::Value::String(format_shortcut(sc)),
            );
        }
    }
    let text = serde_json::to_string_pretty(&serde_json::Value::Object(obj))
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&path, text)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_shortcut_forms() {
        let sc = parse_shortcut("Ctrl+Shift+S").unwrap();
        assert!(sc.modifiers.command && sc.modifiers.shift);
        assert_eq!(sc.logical_key, Key::S);
        let f8 = parse_shortcut("F8").unwrap();
        assert_eq!(f8.modifiers, Modifiers::NONE);
        assert_eq!(f8.logical_key, Key::F8);
        let alt = parse_shortcut("Alt+Shift+5").unwrap();
        assert!(alt.modifiers.alt && alt.modifiers.shift);
        assert_eq!(alt.logical_key, Key::Num5);
        assert_eq!(parse_shortcut("Ctrl+/").unwrap().logical_key, Key::Slash);
        assert_eq!(parse_shortcut("Ctrl+,").unwrap().logical_key, Key::Comma);
    }

    #[test]
    fn parse_shortcut_rejects_garbage() {
        assert!(parse_shortcut("").is_none());
        assert!(parse_shortcut("Ctrl+NoSuchKey").is_none());
        assert!(parse_shortcut("Meta+S").is_none());
        assert!(parse_shortcut("Ctrl+").is_none());
    }

    #[test]
    fn format_roundtrips() {
        for name in [
            "save", "quick_open", "focus_mode", "strikethrough", "underline",
            "clear_format", "ordered_list", "unordered_list", "heading_1",
            "heading_promote", "heading_demote", "list_indent", "panel_files",
            "panel_outline", "panel_articles", "panel_search",
            "zoom_in", "zoom_out", "zoom_reset",
        ] {
            let sc = default_bindings()[name];
            let back = parse_shortcut(&format_shortcut(&sc)).unwrap();
            assert_eq!(back, sc, "{}", name);
        }
    }

    #[test]
    fn legacy_panel_defaults_in_user_file_are_migrated() {
        // v18 review: an old conf.user.json generated by
        // write_default_user_file pins panel_files=Ctrl+Shift+1,
        // panel_outline=Ctrl+Shift+2, panel_search=Ctrl+Shift+3.
        // Those exact entries must not override the v18 remap
        // (1 Outline, 2 Articles, 3 File Tree, Search on F) nor
        // duplicate-bind the new chords.
        let obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({
                "panel_files": "Ctrl+Shift+1",
                "panel_outline": "Ctrl+Shift+2",
                "panel_search": "Ctrl+Shift+3",
                "save": "Ctrl+Alt+S"
            }))
            .unwrap();
        let mut map = default_bindings();
        apply_user_bindings(&mut map, &obj);
        assert_eq!(format_shortcut(&map["panel_outline"]), "Ctrl+Shift+1");
        assert_eq!(format_shortcut(&map["panel_articles"]), "Ctrl+Shift+2");
        assert_eq!(format_shortcut(&map["panel_files"]), "Ctrl+Shift+3");
        assert_eq!(format_shortcut(&map["panel_search"]), "Ctrl+Shift+F");
        // Unrelated customisations in the same file still apply.
        assert_eq!(format_shortcut(&map["save"]), "Ctrl+Alt+S");
        // No duplicate chord among the panel commands.
        let chords: Vec<_> = [
            "panel_outline",
            "panel_articles",
            "panel_files",
            "panel_search",
        ]
        .iter()
        .map(|n| map[*n])
        .collect();
        for i in 0..chords.len() {
            for j in i + 1..chords.len() {
                assert_ne!(chords[i], chords[j]);
            }
        }
        // A panel command deliberately bound to a non-legacy
        // chord is honoured, even one of the remapped chords
        // assigned to a different command than the old default.
        let obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({
                "panel_files": "Ctrl+Shift+9",
                "panel_search": "Ctrl+Shift+1"
            }))
            .unwrap();
        let mut map = default_bindings();
        apply_user_bindings(&mut map, &obj);
        assert_eq!(format_shortcut(&map["panel_files"]), "Ctrl+Shift+9");
        assert_eq!(format_shortcut(&map["panel_search"]), "Ctrl+Shift+1");
    }

    #[test]
    fn defaults_cover_typora_section_13() {
        let d = default_bindings();
        for name in command_names() {
            // copy_html intentionally has no default chord:
            // Typora binds Copy as HTML to Ctrl+C itself (D-63);
            // the command stays user-bindable via conf.user.json.
            if name == "copy_html" {
                continue;
            }
            assert!(d.contains_key(name), "missing default for {}", name);
        }
        assert_eq!(d["quick_open"].logical_key, Key::P);
        assert_eq!(d["focus_mode"].logical_key, Key::F8);
        assert_eq!(d["typewriter_mode"].logical_key, Key::F9);
        assert_eq!(d["settings"].logical_key, Key::Comma);
        // High-frequency chords: Ctrl+Y redo, Ctrl+Shift+T reopen,
        // and the plain clipboard trio the Edit menu advertises.
        assert_eq!(d["redo_alt"].logical_key, Key::Y);
        assert!(d["redo_alt"].modifiers.command && !d["redo_alt"].modifiers.shift);
        assert_eq!(d["reopen_closed"].logical_key, Key::T);
        assert!(d["reopen_closed"].modifiers.command && d["reopen_closed"].modifiers.shift);
        assert_eq!(d["cut"].logical_key, Key::X);
        assert_eq!(d["copy"].logical_key, Key::C);
        assert_eq!(d["paste"].logical_key, Key::V);
        assert_eq!(d["select_all"].logical_key, Key::A);
        // v13 low-frequency chords + human-readable menu labels.
        assert_eq!(format_shortcut(&d["heading_1"]), "Ctrl+1");
        assert_eq!(format_shortcut(&d["zoom_in"]), "Ctrl+Shift+=");
        assert_eq!(format_shortcut(&d["heading_promote"]), "Ctrl+=");
        // Typora View semantics: 1 Outline, 2 Articles, 3 File Tree.
        assert_eq!(format_shortcut(&d["panel_outline"]), "Ctrl+Shift+1");
        assert_eq!(format_shortcut(&d["panel_articles"]), "Ctrl+Shift+2");
        assert_eq!(format_shortcut(&d["panel_files"]), "Ctrl+Shift+3");
        assert_eq!(format_shortcut(&d["panel_search"]), "Ctrl+Shift+F");
        assert_eq!(d["select_line"].logical_key, Key::L);
        assert_eq!(d["select_word"].logical_key, Key::D);
    }
}
