//! Block and inline rendering for the WYSIWYG view.
//!
//! Rendered blocks are clickable: clicking a block swaps it for a source
//! `TextEdit`; losing focus (or Enter on single-line blocks) commits the
//! edit through `Document::replace_range` and re-parses.

use crate::app::{
    OpenMdApp, TableDrag, TableLayout, TableToolbarAction, placeholder_cursor_after_change,
};
use crate::util::char_range_to_byte_range;
use crate::virtual_list::{OVERSCAN_PX, VIRTUALIZE_MIN_BLOCKS, visible_range};
use egui::{Align2, Color32, FontFamily, FontId, Pos2, RichText, Ui};
use openmd_markdown::{Block, BlockKind, CalloutKind, InlineSpan};
use std::sync::OnceLock;

/// The one process-wide syntect syntax set, shared by the editor
/// renderer and HTML export (v15: export used to load its own
/// duplicate `OnceLock` pair, paying the set load and the
/// per-language regex compilation twice). `SyntaxSet` is `Sync`,
/// so parallel export highlighting can share it across threads.
pub(crate) fn syntax_set() -> &'static syntect::parsing::SyntaxSet {
    static SET: OnceLock<syntect::parsing::SyntaxSet> = OnceLock::new();
    SET.get_or_init(|| {
        // syntect's defaults have no TypeScript / Dockerfile /
        // PowerShell syntax (fences fell back to JS/sh
        // approximations); add small built-in definitions (v19).
        let mut builder = syntect::parsing::SyntaxSet::load_defaults_newlines().into_builder();
        for def in [TYPESCRIPT_SYNTAX, DOCKERFILE_SYNTAX, POWERSHELL_SYNTAX] {
            match syntect::parsing::SyntaxDefinition::load_from_str(def, true, None) {
                Ok(syntax) => builder.add(syntax),
                Err(e) => debug_assert!(false, "built-in syntax failed to load: {e:?}"),
            }
        }
        builder.build()
    })
}

const TYPESCRIPT_SYNTAX: &str = r#"
name: TypeScript
file_extensions: [ts, mts, cts, tsx]
scope: source.ts
contexts:
  main:
    - match: '//.*$'
      scope: comment.line.double-slash.ts
    - match: '/\*'
      scope: comment.block.ts
      push:
        - meta_scope: comment.block.ts
        - match: '\*/'
          scope: comment.block.ts
          pop: true
    - match: '`'
      scope: string.template.ts
      push:
        - meta_scope: string.template.ts
        - match: '\\.'
          scope: constant.character.escape.ts
        - match: '`'
          scope: string.template.ts
          pop: true
    - match: '"(\\.|[^"\\])*"'
      scope: string.quoted.double.ts
    - match: "'(\\\\.|[^'\\\\])*'"
      scope: string.quoted.single.ts
    - match: '@[A-Za-z_$][\w$]*'
      scope: meta.decorator.ts
    - match: '\b(interface|type|enum|namespace|declare|abstract|implements|extends|readonly|public|private|protected|static|async|await|function|return|if|else|for|while|do|switch|case|break|continue|new|delete|typeof|instanceof|in|of|class|const|let|var|import|export|from|default|try|catch|finally|throw|yield|void|keyof|infer|is|as|satisfies|override|get|set)\b'
      scope: keyword.control.ts
    - match: '\b(true|false|null|undefined|this|super|NaN|Infinity)\b'
      scope: constant.language.ts
    - match: '\b(string|number|boolean|any|unknown|never|object|symbol|bigint|Promise|Array|Record|Map|Set|Date|Error)\b'
      scope: support.type.ts
    - match: '\b[A-Z][A-Za-z0-9_$]*\b'
      scope: entity.name.type.ts
    - match: '\b\d[\d_]*(\.\d+)?([eE][+-]?\d+)?n?\b|\b0[xX][0-9a-fA-F_]+\b'
      scope: constant.numeric.ts
    - match: '[A-Za-z_$][\w$]*(?=\s*\()'
      scope: entity.name.function.ts
"#;

const DOCKERFILE_SYNTAX: &str = r#"
name: Dockerfile
file_extensions: [dockerfile]
scope: source.dockerfile
contexts:
  main:
    - match: '#.*$'
      scope: comment.line.number-sign.dockerfile
    - match: '^(?i)\s*(FROM|RUN|CMD|LABEL|MAINTAINER|EXPOSE|ENV|ADD|COPY|ENTRYPOINT|VOLUME|USER|WORKDIR|ARG|ONBUILD|STOPSIGNAL|HEALTHCHECK|SHELL)\b'
      scope: keyword.control.dockerfile
    - match: '--[A-Za-z][\w-]*'
      scope: variable.parameter.dockerfile
    - match: '\$\{[^}]*\}|\$[A-Za-z_][A-Za-z0-9_]*'
      scope: variable.other.dockerfile
    - match: '"(\\.|[^"\\])*"'
      scope: string.quoted.double.dockerfile
    - match: "'[^']*'"
      scope: string.quoted.single.dockerfile
    - match: '\b\d+(/(tcp|udp))?\b'
      scope: constant.numeric.dockerfile
"#;

const POWERSHELL_SYNTAX: &str = r#"
name: PowerShell
file_extensions: [ps1, psm1]
scope: source.powershell
contexts:
  main:
    - match: '<#'
      scope: comment.block.powershell
      push:
        - meta_scope: comment.block.powershell
        - match: '#>'
          scope: comment.block.powershell
          pop: true
    - match: '#.*$'
      scope: comment.line.number-sign.powershell
    - match: '"(\\.|[^"\\])*"'
      scope: string.quoted.double.powershell
    - match: "'([^']|'')*'"
      scope: string.quoted.single.powershell
    - match: '\$[A-Za-z_][\w:]*'
      scope: variable.other.powershell
    - match: '\b(function|param|begin|process|end|if|elseif|else|foreach|for|while|do|until|switch|try|catch|finally|throw|return|break|continue|class|enum|using|namespace|in|filter|workflow|configuration|trap|data|dynamicparam)\b'
      scope: keyword.control.powershell
    - match: '-(eq|ne|gt|ge|lt|le|like|notlike|match|notmatch|contains|notcontains|in|notin|and|or|not|xor|band|bor|bnot|is|isnot|as|replace|split|join|f)\b'
      scope: keyword.operator.powershell
    - match: '\s-[A-Za-z][\w-]*'
      scope: variable.parameter.powershell
    - match: '\b[A-Z][a-z]+-[A-Z][A-Za-z]+\b'
      scope: entity.name.function.powershell
    - match: '\b\d+(\.\d+)?\b'
      scope: constant.numeric.powershell
"#;

/// The one process-wide syntect theme set (see [`syntax_set`]).
pub(crate) fn theme_set() -> &'static syntect::highlighting::ThemeSet {
    static SET: OnceLock<syntect::highlighting::ThemeSet> = OnceLock::new();
    SET.get_or_init(syntect::highlighting::ThemeSet::load_defaults)
}

/// Highlight the first code block(s) now (startup prep
/// thread), filling `hl_cache` so the first frame hits it.
/// First use otherwise lands on that frame: measured central
/// segment 44.8 ms for a small document with a fence in view
/// vs 2.0 ms without — almost all of it syntect's first
/// highlight for the language (syntax/theme set load is only
/// ~6 ms; the per-language regex compilation dominates).
///
/// v15 shrink: the old bound (first 16 blocks / 32 KiB) made
/// prep the critical path for 132 kB–1 MB documents — measured
/// prewarm 140–160 ms, pushing prep past GL creation, even
/// though only the first screenful is ever painted. Now only
/// what the first viewport can show is warmed: at most 3 code
/// blocks among the first 32 blocks, de-duplicated by language
/// (the regex compile is per language, so a second block of
/// the same language buys nothing at startup), and a block
/// larger than 8 KiB is warmed on a 2 KiB line-aligned prefix
/// only — enough to compile the language's regexes; the full
/// block then highlights on the first frame with warm regexes.
/// `main` also only calls this for documents up to 1 MB.
pub(crate) fn prewarm_code_highlights(app: &mut OpenMdApp) {
    const MAX_BLOCKS_SCANNED: usize = 32;
    const MAX_LANGS: usize = 3;
    const FULL_BLOCK_MAX: usize = 8 * 1024;
    const PREFIX_MAX: usize = 2 * 1024;
    let mut jobs: Vec<(String, String)> = Vec::new();
    let mut seen_langs: Vec<String> = Vec::new();
    for block in app.parsed.blocks.iter().take(MAX_BLOCKS_SCANNED) {
        if jobs.len() >= MAX_LANGS {
            break;
        }
        if let BlockKind::CodeBlock { lang } = &block.kind {
            let lang = lang.as_deref().unwrap_or("text");
            // De-duplicate by the canonical syntect token, so
            // `rust` and `rs` (same compiled regexes) count once.
            let token = canonical_syntax_token(
                &lang
                    .trim()
                    .trim_start_matches('.')
                    .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase(),
            )
            .to_string();
            if seen_langs.contains(&token) {
                continue;
            }
            seen_langs.push(token);
            let inner = openmd_markdown::code_block_content(block);
            let inner = if inner.len() > FULL_BLOCK_MAX {
                // Line-aligned prefix: syntect highlights whole
                // lines, and a mid-line cut could split a UTF-8
                // sequence or a multi-line construct.
                let mut cut = PREFIX_MAX.min(inner.len());
                while cut > 0 && !inner.is_char_boundary(cut) {
                    cut -= 1;
                }
                let cut = inner[..cut].rfind('\n').map(|p| p + 1).unwrap_or(cut);
                inner[..cut].to_string()
            } else {
                inner
            };
            // Same tab expansion as render_code, so the cache
            // key matches the first frame's lookup exactly.
            let display = if inner.contains('\t') {
                inner.replace('\t', &" ".repeat(app.config.tab_width.max(1) as usize))
            } else {
                inner
            };
            jobs.push((lang.to_string(), display));
        }
    }
    if jobs.is_empty() {
        return;
    }
    for (lang, code) in &jobs {
        let _ = highlight(app, lang, code);
    }
    crate::startup_prof::mark("syntect_prewarm_done");
}


/// Resolve a fence info-string language to a syntect syntax.
/// syntect knows canonical names/extensions (js, rs, py…); the
/// aliases authors actually write in fences (javascript, tsx,
/// shell, c++, golang, yml, …) are mapped first, case-insensitively
/// and ignoring a leading dot or trailing attributes (`rust,ignore`
/// / `python title=x` take the first token). Unknown languages
/// fall back to plain text.
fn syntax_for_lang(lang: &str) -> &'static syntect::parsing::SyntaxReference {
    let token = lang
        .trim()
        .trim_start_matches('.')
        .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let canonical = canonical_syntax_token(&token);
    syntax_set()
        .find_syntax_by_token(canonical)
        .or_else(|| syntax_set().find_syntax_by_extension(canonical))
        .or_else(|| syntax_set().find_syntax_by_token(&token))
        .unwrap_or_else(|| syntax_set().find_syntax_plain_text())
}

/// Fence-language alias -> syntect token. Identity for anything
/// not listed (syntect then tries it as-is).
fn canonical_syntax_token(lang: &str) -> &str {
    match lang {
        "javascript" | "mjs" | "cjs" | "jsx" | "node" => "js",
        "typescript" | "mts" | "cts" | "tsx" => "ts",
        "python" | "python3" | "py3" => "py",
        "rust" => "rs",
        "golang" => "go",
        "shell" | "bash" | "zsh" | "sh-session" | "console" | "terminal" => "sh",
        "powershell" | "pwsh" => "ps1",
        "docker" => "dockerfile",
        "c++" | "cpp" | "cxx" | "cc" | "hpp" => "cpp",
        "c#" | "csharp" | "cs" => "cs",
        "f#" | "fsharp" => "fs",
        "objective-c" | "objc" => "m",
        "yml" => "yaml",
        "toml" => "toml",
        "md" | "markdown" => "md",
        "htm" | "xhtml" => "html",
        "xml" | "svg" | "rss" | "atom" => "xml",
        "json5" | "jsonc" => "json",
        "dockerfile" => "dockerfile",
        "makefile" | "make" | "mk" => "makefile",
        "cmake" => "cmake",
        "sql" | "mysql" | "postgres" | "postgresql" | "sqlite" => "sql",
        "rb" | "ruby" | "erb" => "rb",
        "php" => "php",
        "java" => "java",
        "kotlin" | "kt" | "kts" => "kt",
        "swift" => "swift",
        "scala" => "scala",
        "haskell" | "hs" => "hs",
        "ocaml" | "ml" => "ml",
        "erlang" | "erl" => "erl",
        "elixir" | "ex" | "exs" => "ex",
        "clojure" | "clj" | "cljs" => "clj",
        "lisp" | "elisp" | "scheme" | "racket" => "lisp",
        "perl" | "pl" => "pl",
        "lua" => "lua",
        "r" => "r",
        "julia" | "jl" => "jl",
        "dart" => "dart",
        "groovy" | "gradle" => "groovy",
        "vue" => "vue",
        "svelte" => "svelte",
        "scss" | "sass" | "less" => "scss",
        "tex" | "latex" => "tex",
        "diff" | "patch" => "diff",
        "ini" | "conf" | "cfg" | "properties" => "ini",
        "vim" | "viml" | "vimscript" => "vim",
        "asm" | "assembly" | "nasm" => "asm",
        "proto" | "protobuf" => "proto",
        "graphql" | "gql" => "graphql",
        "zig" => "zig",
        "nim" => "nim",
        "crystal" | "cr" => "cr",
        "d" => "d",
        "pascal" | "pas" => "pas",
        "fortran" | "f90" => "f90",
        "matlab" => "matlab",
        "verilog" | "sv" | "systemverilog" => "sv",
        "vhdl" => "vhdl",
        "text" | "txt" | "plain" | "plaintext" | "none" | "" => "txt",
        other => other,
    }
}

/// Languages offered by the code-block language selector.
pub const CODE_LANGUAGES: &[&str] = &[
    "text", "rust", "python", "javascript", "typescript", "tsx", "go",
    "java", "c", "cpp", "csharp", "ruby", "php", "swift", "kotlin",
    "scala", "haskell", "lua", "perl", "r", "julia", "dart", "sh",
    "bash", "powershell", "sql", "html", "css", "scss", "json", "yaml",
    "toml", "xml", "markdown", "dockerfile", "makefile", "diff",
    "latex", "vue", "zig", "elixir", "erlang", "clojure",
];

/// Highlighted lines for one code block: per line, (color, text) runs.
type HlLines = Vec<Vec<(Color32, String)>>;

/// Fast non-cryptographic hash of a code block for the highlight
/// cache key (FxHash-style rotate/multiply over 8-byte chunks).
/// The old key `format!`-copied the whole block on every lookup —
/// every frame, for every visible code block — just to probe the
/// map. A 64-bit hash plus the exact length makes a collision
/// a non-event in practice — but note the cached value holds
/// the highlighted *text runs*, so a collision would display
/// the other block's text (not merely wrong colours) until
/// the cache clears.
fn code_hash(code: &str) -> u64 {
    let bytes = code.as_bytes();
    let mut hash: u64 = 0x51_7c_c1_b7_27_22_0a_95;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap_or([0; 8]));
        hash = (hash.rotate_left(5) ^ word).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    let mut tail: u64 = 0;
    for (i, &b) in chunks.remainder().iter().enumerate() {
        tail |= (b as u64) << (i * 8);
    }
    hash = (hash.rotate_left(5) ^ tail).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    hash ^ (bytes.len() as u64).wrapping_mul(0x9e_37_79_b9_7f_4a_7c_15)
}

fn highlight(app: &mut OpenMdApp, lang: &str, code: &str) -> std::sync::Arc<HlLines> {
    // The key includes the theme: light and dark syntect themes produce
    // different colors for the same code, and a theme switch must not
    // reuse stale highlights. (theme, lang, code hash, code len) —
    // no per-frame copy of the block text (v15).
    let key = (
        app.theme.name,
        app.theme.code_theme,
        lang.to_string(),
        code_hash(code),
        code.len(),
    );
    if let Some(pos) = app.hl_cache.iter().position(|(k, _)| *k == key) {
        // LRU touch; Arc clone is the whole hit cost now.
        let entry = app.hl_cache.remove(pos);
        let hit = entry.1.clone();
        app.hl_cache.push(entry);
        return hit;
    }
    let mut out: HlLines = Vec::new();
    let syntax = syntax_for_lang(lang);
    // A user theme's `code_theme` token picks the syntect theme;
    // unknown names fall back to the light/dark default.
    let default_theme = if app.theme.dark {
        "base16-ocean.dark"
    } else {
        "InspiredGitHub"
    };
    let theme_name = app
        .theme
        .code_theme
        .filter(|name| theme_set().themes.contains_key(*name))
        .unwrap_or(default_theme);
    let theme = &theme_set().themes[theme_name];
    let mut hl = syntect::easy::HighlightLines::new(syntax, theme);
    for line in syntect::util::LinesWithEndings::from(code) {
        let mut runs: Vec<(Color32, String)> = Vec::new();
        match hl.highlight_line(line, syntax_set()) {
            Ok(styles) => {
                for (style, text) in styles {
                    runs.push((
                        Color32::from_rgb(style.foreground.r, style.foreground.g, style.foreground.b),
                        text.to_string(),
                    ));
                }
            }
            Err(_) => {
                runs.push((app.theme.code_text, line.to_string()));
            }
        }
        out.push(runs);
    }
    let out = std::sync::Arc::new(out);
    // Bounded by entry count and total highlighted source bytes
    // (proxy for heap; runs allocate more). A single block over
    // budget is not cached, so the budget is a real invariant.
    if key.4 <= (2 << 20) {
        app.hl_cache.push((key, out.clone()));
        let mut bytes: usize = app.hl_cache.iter().map(|(k, _)| k.4).sum();
        while app.hl_cache.len() > 256 || bytes > (2 << 20) {
            bytes -= app.hl_cache[0].0 .4;
            app.hl_cache.remove(0);
        }
    }
    out
}

/// Render all blocks (Preview, or the right half of Split).
///
/// Large documents are virtualized: only the blocks intersecting the
/// viewport (plus an overscan margin) are laid out and drawn; the rest
/// are reserved with a single `add_space` per side, sized from the
/// cached per-block heights (estimates until a block has been rendered
/// once, measured after that). Small documents take the old
/// render-everything path unchanged.
///
/// `viewport` is the ScrollArea viewport in content coordinates
/// (`show_viewport`): `viewport.min.y` is the scroll offset.

/// Font + line height `span_richtext` uses for a span, shared so
/// recorded selection geometry matches the painted text.
fn span_font(app: &OpenMdApp, span: &InlineSpan, size: f32, strong: bool) -> (FontId, f32) {
    let size = match span.size_pct {
        Some(pct) => size * pct as f32 / 100.0,
        None => size,
    };
    let bold = span.bold || strong;
    let family = if span.code {
        if bold {
            egui::FontFamily::Name(crate::cjk_fonts::MONO_BOLD_FAMILY.into())
        } else {
            FontFamily::Monospace
        }
    } else if bold {
        crate::cjk_fonts::bold_family_of(&app.body_font_family())
    } else {
        app.body_font_family()
    };
    (FontId::new(size, family), size * app.line_height_mult())
}

/// Record one painted text run for document-selection
/// hit-testing/highlight. `piece` is the byte range of
/// `span.text` this run shows.
fn record_span_segment(
    app: &mut OpenMdApp,
    rect: egui::Rect,
    span: &InlineSpan,
    piece: std::ops::Range<usize>,
    size: f32,
    strong: bool,
) {
    if !app.sel_record || piece.start >= piece.end {
        return;
    }
    let logical: std::sync::Arc<str> = span.text[piece.clone()].into();
    let display: std::sync::Arc<str> = if span.code {
        logical.clone()
    } else {
        let stripped = strip_emoji_modifiers(&logical);
        let shaped = crate::shaping::shape_for_display(&stripped);
        if shaped.as_ref() == &*logical {
            logical.clone()
        } else {
            shaped.into_owned().into()
        }
    };
    let (font, line_height) = span_font(app, span, size, strong);
    let source_slice = app
        .text
        .get(span.source_start..span.source_end)
        .unwrap_or("");
    let mapped =
        crate::docsel::map_logical_range_to_source(&span.text, source_slice, piece);
    let src_start = span.source_start + mapped.start;
    let src_end = span.source_start + mapped.end;
    app.sel_segments.push(crate::docsel::TextSegment {
        rect,
        display,
        logical,
        font,
        italics: span.italic,
        line_height,
        src: src_start..src_end.max(src_start),
    });
}

/// Record a raw-source text run (code lines, YAML/HTML source,
/// math fallback) whose logical text is a source slice.
fn record_raw_segment(
    app: &mut OpenMdApp,
    rect: egui::Rect,
    text: &str,
    src: std::ops::Range<usize>,
    font: FontId,
    line_height: f32,
) {
    if !app.sel_record || text.is_empty() {
        return;
    }
    let text: std::sync::Arc<str> = text.into();
    app.sel_segments.push(crate::docsel::TextSegment {
        rect,
        display: text.clone(),
        logical: text,
        font,
        italics: false,
        line_height,
        src,
    });
}

/// Paint the cross-block selection highlight (and caret) over
/// the just-rendered document.
fn paint_doc_selection(app: &mut OpenMdApp, ui: &mut Ui) {
    let Some(sel) = app.doc_sel else { return };
    let range = sel.range();
    let painter = ui.painter();
    if range.start >= range.end {
        // Collapsed caret: a thin accent bar at the offset.
        let ctx = ui.ctx().clone();
        let pos = ctx.fonts(|fonts| {
            app.sel_segments
                .iter()
                .find(|s| range.start >= s.src.start && range.start <= s.src.end)
                .map(|s| crate::docsel::segment_caret_pos(fonts, &app.text, s, range.start))
        });
        if let Some(pos) = pos {
            let h = app.font_size() * app.zoom * app.line_height_mult();
            painter.rect_filled(
                egui::Rect::from_min_size(pos, egui::vec2(2.0, h)),
                0.0,
                app.theme.accent,
            );
        }
        return;
    }
    let fill = app.theme.selection;
    let fill = Color32::from_rgba_unmultiplied(fill.r(), fill.g(), fill.b(), 150);
    // Whole-block tint for non-text blocks fully inside the range.
    for b in &app.sel_block_rects {
        if b.paint_whole && b.src.start >= range.start && b.src.end <= range.end {
            painter.rect_filled(b.rect, 2.0, fill);
        }
    }
    let ctx = ui.ctx().clone();
    let rects: Vec<egui::Rect> = ctx.fonts(|fonts| {
        app.sel_segments
            .iter()
            .flat_map(|seg| {
                crate::docsel::segment_highlight_rects(fonts, &app.text, seg, &range)
            })
            .collect()
    });
    for rect in rects {
        painter.rect_filled(rect, 1.0, fill);
    }
}

pub fn render_blocks(app: &mut OpenMdApp, ui: &mut Ui, interactive: bool, viewport: egui::Rect) {
    if interactive {
        // Cross-block selection: pointer state machine first
        // (last frame's geometry), then record this frame's
        // geometry while blocks render, then paint the highlight
        // over the fresh geometry.
        let clip = ui.clip_rect();
        app.doc_sel_pointer(ui, clip);
        app.sel_segments.clear();
        app.sel_block_rects.clear();
        app.sel_record = true;
    }
    render_blocks_column(app, ui, interactive, viewport);
    if interactive {
        paint_doc_selection(app, ui);
        app.sel_record = false;
        app.sel_suppress_click = false;
    }
}

fn render_blocks_column(app: &mut OpenMdApp, ui: &mut Ui, interactive: bool, viewport: egui::Rect) {
    // Centre the document column and cap its width (Typora-style):
    // on a wide window the text stays at a readable measure
    // instead of stretching edge to edge.
    // A user theme's `content_width` token restyles the measure.
    let max_content_width = app.theme.content_width.unwrap_or(860.0);
    let avail = ui.available_width();
    if avail > max_content_width + 32.0 {
        let margin = (avail - max_content_width) / 2.0;
        ui.horizontal(|ui| {
            ui.add_space(margin);
            ui.vertical(|ui| {
                ui.set_width(max_content_width);
                render_blocks_inner(app, ui, interactive, viewport);
            });
        });
    } else {
        render_blocks_inner(app, ui, interactive, viewport);
    }
}

fn render_blocks_inner(app: &mut OpenMdApp, ui: &mut Ui, interactive: bool, viewport: egui::Rect) {
    app.inner_click = false;
    app.task_rects.clear();
    app.footnote_rects.clear();
    app.link_rects.clear();
    if app.editing.is_none() && !app.editing_placeholder {
        app.edit_focused = false;
    }
    app.spell_word_rects.clear();
    app.images.clear_frame_rects();
    let count = app.parsed.blocks.len();
    // Table toolbar rects are NOT cleared here: render_table needs
    // last frame's rects to decide hover (the toolbar is wider than
    // a narrow table, so its right-hand buttons sit outside the
    // table rect — hovering them must keep the toolbar up). Each
    // table refreshes its own rects when rendered; here we only
    // prune rects whose block is gone or no longer a table.
    let now_frame = ui.ctx().cumulative_frame_nr();
    app.table_toolbar_rects.retain(|(bidx, _, _, frame)| {
        *bidx < count
            && matches!(app.parsed.blocks[*bidx].kind, BlockKind::Table)
            && crate::app::table_toolbar_rect_fresh(*frame, now_frame)
    });
    if count == 0 {
        // Empty document: an editable placeholder block. Clicking it
        // (or just typing — it takes focus on an empty start) begins
        // the document; the first real character commits and turns
        // into a normal block editor. Merely showing the placeholder
        // never dirties the document.
        ui.add_space(24.0);
        if !interactive {
            ui.label(
                RichText::new(app.t("render.empty_doc")).color(app.theme.muted),
            );
            return;
        }
        if !app.editing_placeholder {
            app.editing_placeholder = true;
            app.edit_buf = app.text.clone();
            app.prev_edit_buf = app.edit_buf.clone();
        }
        let hint = app.t("render.start_typing");
        let font = FontId::new(
            app.font_size() * app.zoom,
            app.body_font_family(),
        );
        let out = egui::TextEdit::multiline(&mut app.edit_buf)
            .font(font)
            .hint_text(RichText::new(hint).color(app.theme.muted))
            .desired_width(f32::INFINITY)
            .desired_rows(3)
            .frame(false)
            .show(ui);
        if app.placeholder_focus_requested {
            out.response.request_focus();
            app.placeholder_focus_requested = false;
        }
        app.edit_focused = out.response.has_focus();
        if !app.doc_editor_ids.contains(&out.response.id) {
            app.doc_editor_ids.push(out.response.id);
        }
        if out.response.changed() {
            let prev_buf = app.prev_edit_buf.clone();
            let mut transform_cursor: Option<usize> = None;
            if let Some((text, cursor)) = app.typing_transform(
                &prev_buf,
                &app.edit_buf.clone(),
                false,
            ) {
                app.edit_buf = text;
                transform_cursor = Some(cursor);
                let mut state = out.state.clone();
                state.cursor.set_char_range(Some(
                    egui::text::CCursorRange::one(egui::text::CCursor::new(cursor)),
                ));
                state.store(ui.ctx(), out.response.id);
            }
            if app.prev_edit_buf != app.edit_buf {
                app.prev_edit_buf = app.edit_buf.clone();
            }
            // First non-whitespace character: commit and become a
            // real block (whitespace alone stays in the placeholder
            // so leading blank lines do not create phantom blocks).
            if app.edit_buf.chars().any(|c| !c.is_whitespace()) {
                // Cursor from the buffer diff, not out.cursor_range:
                // when several fast-typed characters land in one
                // frame, the reported cursor can lag at the first
                // character, and seeding the block editor with it
                // inserts the following typing mid-word, pushing
                // the batched tail to the end (reordering).
                let cursor_byte = match transform_cursor {
                    Some(cursor_char) => app
                        .edit_buf
                        .char_indices()
                        .nth(cursor_char)
                        .map(|(b, _)| b)
                        .unwrap_or(app.edit_buf.len()),
                    None => placeholder_cursor_after_change(&prev_buf, &app.edit_buf),
                };
                let buf = app.edit_buf.clone();
                app.begin_empty_edit(&buf, cursor_byte);
            }
        }
        return;
    }
    let avail_w = ui.available_width().max(50.0);
    app.virt_ensure(avail_w);
    if app.virt_width_pending {
        // Deferred width rebuild (resize drag): wake for the
        // settling frame even if no further input arrives.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(120));
    }
    let total_est = app
        .virt_prefix
        .last()
        .copied()
        .unwrap_or(0.0)
        + app.virt_footnote_est;
    let virtualize =
        count > VIRTUALIZE_MIN_BLOCKS && total_est > viewport.height() * 1.5;
    if !virtualize {
        for idx in 0..count {
            render_block_row(app, ui, idx, interactive);
        }
        render_footnotes(app, ui);
        return;
    }

    // -- virtualized path -------------------------------------------------
    app.scroll_offset_y = viewport.min.y;
    let vis_top = (viewport.min.y - OVERSCAN_PX).max(0.0);
    let vis_bottom = viewport.max.y + OVERSCAN_PX;
    let (mut first, mut last) = visible_range(&app.virt_prefix, vis_top, vis_bottom);
    // The block being edited and any scroll-to target must be rendered
    // even when they are outside the viewport, so editing and
    // search/outline jumps keep working.
    if let Some(e) = app.editing {
        first = first.min(e);
        last = last.max(e + 1);
    }
    if let Some(s) = app.scroll_to {
        first = first.min(s);
        last = last.max(s + 1);
    }
    let last = last.min(count);
    let first = first.min(last);
    // Tables outside the rendered range will not refresh their
    // toolbar rects this frame; drop them now so a click at their
    // old screen coordinates cannot edit an off-screen table
    // (v19 review B-1). The editing/scroll-to blocks are inside
    // first..last by construction above.
    app.table_toolbar_rects
        .retain(|(bidx, _, _, _)| (first..last).contains(bidx));
    if app.virt_prefix[first] > 0.0 {
        ui.add_space(app.virt_prefix[first]);
    }
    let mut delta_above = 0.0f32;
    let mut heights_changed = false;
    for idx in first..last {
        let is_editing = app.editing == Some(idx);
        let est = app.virt_heights.get(idx).copied().unwrap_or(0.0);
        // Was this block fully above the visible top (overscan
        // region) under the old prefix sums? Its height correction
        // shifts everything below it, so it feeds the scroll
        // anchor compensation.
        let above_viewport = app
            .virt_prefix
            .get(idx + 1)
            .is_some_and(|bottom| *bottom <= viewport.min.y + 0.5);
        let kind_dbg = if virt_debug_enabled() {
            format!("{:?}", app.parsed.blocks[idx].kind)
        } else {
            String::new()
        };
        let h = render_block_row(app, ui, idx, interactive);
        if !is_editing {
            // Measured height replaces the estimate; the prefix sums
            // are rebuilt below, so the layout converges on the true
            // geometry as blocks scroll into view.
            if idx < app.virt_heights.len() && app.virt_heights[idx] != h {
                app.virt_heights[idx] = h;
                heights_changed = true;
            }
            if above_viewport {
                delta_above += h - est;
            }
            if virt_debug_enabled() {
                virt_debug_log(idx, &kind_dbg, est, h);
            }
        }
    }
    // Footnotes live at the very end of the document; render them only
    // when the last block is on screen.
    let mut footnote_h = 0.0;
    if last == count && !app.parsed.footnotes.is_empty() {
        let top = ui.cursor().min.y;
        render_footnotes(app, ui);
        footnote_h = ui.cursor().min.y - top;
    }
    if delta_above.abs() > 0.5 && viewport.min.y > 0.0 {
        app.virt_scroll_adjust += delta_above;
    }
    if heights_changed || app.virt_prefix.len() != count + 1 {
        app.virt_rebuild_prefix();
    }
    // A reparse can happen mid-frame (e.g. an editor committing on
    // lost focus, or a table toolbar button applying an edit while it
    // is being rendered): it clears the height cache, so the prefix
    // sums no longer match this frame's block count. In that case skip
    // the suffix reservation — the next frame re-estimates and lays
    // the document out again. Indexing a 1-element prefix here used
    // to panic.
    if app.virt_prefix.len() != count + 1 {
        return;
    }
    let total = app
        .virt_prefix
        .last()
        .copied()
        .unwrap_or(0.0)
        + app.virt_footnote_est;
    let consumed = app.virt_prefix[last] + footnote_h;
    if total > consumed {
        ui.add_space(total - consumed);
    }
    if virt_debug_enabled() {
        virt_frame_log(viewport, first, last, total);
    }
}

/// Render one top-level block (or its source editor when it is being
/// edited) plus the click interaction and the 8 px gap after it.
/// Returns the block's measured height including the gap.
fn render_block_row(app: &mut OpenMdApp, ui: &mut Ui, idx: usize, interactive: bool) -> f32 {
    let top = ui.cursor().min.y;
    if interactive && app.editing == Some(idx) {
        let top_y = ui.cursor().min.y;
        render_editor(app, ui, idx);
        ui.add_space(8.0);
        // Typewriter mode: keep the block being edited centred. (The
        // editing branch returns early, so this cannot live in the
        // shared code below.)
        if app.typewriter_mode {
            let rect = egui::Rect::from_min_max(
                egui::pos2(ui.min_rect().min.x, top_y),
                egui::pos2(ui.max_rect().max.x, ui.cursor().min.y),
            );
            if std::env::var_os("OPENMD_TYPEWRITER_DEBUG").is_some() {
                static COUNT: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
                    eprintln!(
                        "[typewriter] idx {idx} rect {:?} avail {:?}",
                        rect,
                        ui.available_rect_before_wrap()
                    );
                }
            }
            ui.scroll_to_rect(rect, Some(egui::Align::Center));
        }
        return ui.cursor().min.y - top;
    }
    let mut idx = idx;
    let mut block = app.parsed.blocks[idx].clone();
    let top_y = ui.cursor().min.y;
    let x0 = ui.cursor().min.x;
    render_block(app, ui, &block, idx, interactive);
    let bottom = ui.cursor().min.y;
    let rect = egui::Rect::from_min_max(
        egui::pos2(x0, top_y),
        egui::pos2(ui.max_rect().max.x, bottom.max(top_y + 1.0)),
    );
    if app.sel_record && interactive {
        // Non-text blocks snap selection endpoints to their edges
        // and tint whole when fully selected; text blocks
        // highlight per text run.
        let paint_whole = match &block.kind {
            BlockKind::Diagram { .. }
            | BlockKind::Math { .. }
            | BlockKind::Hr
            | BlockKind::Yaml
            | BlockKind::Toc
            | BlockKind::Html => true,
            BlockKind::Paragraph => {
                block.spans.iter().any(|sp| sp.image.is_some())
                    && block
                        .spans
                        .iter()
                        .all(|sp| sp.image.is_some() || sp.text.trim().is_empty())
            }
            _ => false,
        };
        app.sel_block_rects.push(crate::docsel::BlockRect {
            idx,
            rect,
            src: block.source_start..block.source_end,
            paint_whole,
        });
    }
    if interactive {
        if app.scroll_to == Some(idx) {
            ui.scroll_to_rect(rect, Some(egui::Align::Center));
            app.scroll_to = None;
        }
        // Typewriter mode: keep the block being edited centred.
        if app.typewriter_mode && app.editing == Some(idx) {
            ui.scroll_to_rect(rect, Some(egui::Align::Center));
        }
        let resp = ui.interact(rect, egui::Id::new(("openmd-block", idx)), egui::Sense::click());
        if resp.hovered() {
            if let Some(pos) = ui.input(|i| i.pointer.hover_pos()) {
                if app
                    .diagram_links
                    .iter()
                    .any(|(bidx, r, _)| *bidx == idx && r.contains(pos))
                    || app
                        .link_rects
                        .iter()
                        .any(|(bidx, r, _)| *bidx == idx && r.contains(pos))
                    || app
                        .table_toolbar_rects
                        .iter()
                        .any(|(bidx, _, r, f)| {
                            *bidx == idx
                                && crate::app::table_toolbar_rect_fresh(
                                    *f,
                                    ui.ctx().cumulative_frame_nr(),
                                )
                                && r.contains(pos)
                        })
                {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                } else if app
                    .task_rects
                    .iter()
                    .any(|(bidx, _, r)| *bidx == idx && r.contains(pos))
                {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                } else if app.editing != Some(idx) {
                    // I-beam over document text, like Typora;
                    // the arrow cursor made Preview feel like a
                    // read-only web page.
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
                }
            }
        }
        if resp.clicked() && !app.inner_click && !app.sel_suppress_click {
            // Route the click: the row interact is topmost for clicks,
            // so inner widgets never see them — the image widget and its
            // hover buttons are unreachable directly. Use the press
            // position against the rects recorded while rendering:
            // a handle or the slider row owns the click (do nothing),
            // an image toggles selection (second click edits source),
            // anywhere else opens the source editor as before.
            let mut handled = false;
            if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                if let Some((tidx, action)) =
                    app.table_toolbar_hit(pos, ui.ctx().cumulative_frame_nr())
                {
                    let idx = tidx;
                    // Table hover toolbar (+Row/−Row/+Col/−Col): the
                    // buttons were rendered inside the block, under
                    // this row interact, so their clicked() never
                    // fires — dispatch by coordinate like the other
                    // inner widgets below.
                    match action {
                        TableToolbarAction::AddRow => app.table_edit(
                            idx,
                            crate::util::table_add_row as fn(&str) -> String,
                        ),
                        TableToolbarAction::DelRow => app.table_edit(
                            idx,
                            crate::util::table_del_row as fn(&str) -> String,
                        ),
                        TableToolbarAction::AddCol => app.table_edit(
                            idx,
                            crate::util::table_add_col as fn(&str) -> String,
                        ),
                        TableToolbarAction::DelCol => app.table_edit(
                            idx,
                            crate::util::table_del_col as fn(&str) -> String,
                        ),
                    }
                    handled = true;
                } else if let Some(label) = app
                    .footnote_rects
                    .iter()
                    .find(|(bidx, rect, _)| *bidx == idx && rect.contains(pos))
                    .map(|(_, _, label)| label.clone())
                {
                    // Footnote reference: jump to the definition
                    // (rendered in the end-of-document section;
                    // scroll to its block, which sits at/near the
                    // section) instead of entering the editor.
                    let target = app
                        .parsed
                        .blocks
                        .iter()
                        .position(|b| {
                            matches!(&b.kind, BlockKind::FootnoteDef { label: l } if *l == label)
                        })
                        .unwrap_or_else(|| app.parsed.blocks.len().saturating_sub(1));
                    app.scroll_to = Some(target);
                    handled = true;
                } else if let Some(range) = app
                    .task_rects
                    .iter()
                    .find(|(bidx, _, rect)| *bidx == idx && rect.contains(pos))
                    .map(|(_, range, _)| range.clone())
                {
                    // Task checkbox: toggle [ ]/[x] instead of
                    // entering the block editor. (The row interact
                    // is topmost, so the checkbox widget itself never
                    // sees the click — route by coordinate, like
                    // image clicks below.)
                    app.toggle_task_range(range);
                    handled = true;
                } else if let Some(url) = app
                    .diagram_links
                    .iter()
                    .find(|(bidx, rect, _)| *bidx == idx && rect.contains(pos))
                    .map(|(_, _, url)| url.clone())
                {
                    // Class-diagram click/link target: open it
                    // instead of entering the source editor.
                    let ctx = ui.ctx().clone();
                    app.open_link(&ctx, &url);
                    handled = true;
                } else if let Some(url) = app
                    .link_rects
                    .iter()
                    .find(|(bidx, rect, _)| *bidx == idx && rect.contains(pos))
                    .map(|(_, _, url)| url.clone())
                {
                    // Inline link (explicit or autolinked bare URL):
                    // follow it instead of entering the source
                    // editor. Clicks anywhere else in the block
                    // still edit, as before.
                    let ctx = ui.ctx().clone();
                    app.open_link(&ctx, &url);
                    handled = true;
                } else if let Some(url) = app.images.retry_at(idx, pos) {
                    // Failed image's retry button (recorded while
                    // rendering; the row is topmost for clicks).
                    let doc_dir = app.doc_dir();
                    let root_url = app.parsed.front_matter.root_url.clone();
                    app.images
                        .retry_image(doc_dir.as_deref(), root_url.as_deref(), &url);
                    ui.ctx().request_repaint();
                    handled = true;
                } else if app.images.handle_hit(idx, pos) || app.images.controls_hit(idx, pos) {
                    handled = true;
                } else if let Some((url, source_start)) = app.images.image_at(idx, pos) {
                    handled = true;
                    if app.images.is_selected(idx, &url, source_start) {
                        app.start_editing(idx);
                    } else {
                        app.images.select(idx, &url, source_start);
                    }
                } else if let Some(offset) = table_cell_click_offset(app, &block, pos) {
                    // Table cell: open the block source editor with
                    // the cursor inside the clicked cell. Without
                    // this the editor opened at the end of the block
                    // and typing appended after the last row,
                    // corrupting the table (`| a | b |ZZ`).
                    app.start_editing(idx);
                    if app.editing.is_some() {
                        // start_editing may have committed another
                        // block first and re-resolved the index; the
                        // offset is within this table's source, so
                        // clamp it to the actual edit buffer.
                        let mut byte = offset.min(app.edit_buf.len());
                        while byte > 0 && !app.edit_buf.is_char_boundary(byte) {
                            byte -= 1;
                        }
                        app.edit_cursor = Some(byte..byte);
                        // Applied after the just-started end-of-block
                        // placement in render_editor, so it wins.
                        app.pending_edit_cursor =
                            Some(egui::text::CCursorRange::one(egui::text::CCursor::new(
                                app.edit_buf[..byte].chars().count(),
                            )));
                    }
                    handled = true;
                } else if let Some((row, col)) = table_cell_row_col(app, &block, pos) {
                    // Rendered cell exists but the source row is
                    // ragged (missing trailing cells): pad it and
                    // edit inside the new cell instead of falling
                    // back to whole-block editing.
                    let ncols = table_ncols(&block);
                    app.table_pad_and_edit(idx, row, col, ncols);
                    handled = true;
                }
            }
            if !handled {
                // Inline expansion (v18-b): place the cursor at
                // the clicked source offset (Typora), not the
                // end of the block. The hit test runs on this
                // frame's rendered segments, before start_editing
                // possibly commits another block; the offset is
                // kept relative to this block's source, which a
                // commit above it does not change.
                let click_byte = if crate::inline_edit::supports(&block.kind) {
                    ui.input(|i| i.pointer.interact_pos())
                        .and_then(|pos| app.hit_test_offset(ui, pos))
                        .map(|hit| {
                            crate::inline_edit::click_cursor_byte(
                                block.source_start..block.source_end,
                                hit,
                                &block.source,
                            )
                        })
                } else {
                    None
                };
                app.start_editing(idx);
                if let Some(byte) = click_byte {
                    if app.editing.is_some() {
                        let byte = byte.min(app.edit_buf.len());
                        let mut byte = byte;
                        while byte > 0 && !app.edit_buf.is_char_boundary(byte) {
                            byte -= 1;
                        }
                        app.edit_cursor = Some(byte..byte);
                        // Applied after the just-started
                        // end-of-block placement in render_editor,
                        // so it wins (same route as table cells).
                        app.pending_edit_cursor =
                            Some(egui::text::CCursorRange::one(egui::text::CCursor::new(
                                app.edit_buf[..byte].chars().count(),
                            )));
                    }
                }
            }
        }
        // Table right-click menu (insert/delete/move rows and columns).
        // The block's own response is the one that receives the click
        // (egui gives it to the topmost response), so the menu is
        // driven from here, not from a separate interact in the table
        // renderer.
        if matches!(block.kind, BlockKind::Table) {
            if resp.secondary_clicked() {
                if let Some(pos) = ui.input(|i| i.pointer.latest_pos()) {
                    // Outside the selection, the table menu wins
                    // over the selection menu.
                    let off = app.hit_test_offset(ui, pos);
                    app.clear_doc_sel_for_context_menu(off);
                    // Right-click retargets (B-3): commit an edit
                    // in progress on another block and focus this
                    // one, so menu actions cannot act on the
                    // previously edited block. A live selection
                    // keeps its own menu and is left alone.
                    if app.doc_sel_range().is_none() {
                        if let Some(new_idx) = app.retarget_block(idx) {
                            if new_idx != idx {
                                idx = new_idx;
                                block = app.parsed.blocks[idx].clone();
                            }
                        }
                    } else {
                        app.focus_block = Some(idx);
                    }
                    let key = table_inst_key(&block);
                    if let Some(layout) = app.table_layouts.get(&key) {
                        let (row, col) = table_cell_at(layout, pos);
                        app.table_menu_target = Some((idx, row, col));
                        app.inner_click = true;
                    }
                }
            }
            resp.context_menu(|ui| {
                if doc_sel_context_menu(app, ui) {
                    return;
                }
                // Same row styling as the generic block context
                // menu (v17 fix2: table items, alignment
                // included, used stock buttons).
                use crate::menus::{row, sep, style_of, Row};
                let st = style_of(app);
                let k = "ctx-menu";
                let w = 230.0;
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                let target = app.table_menu_target.filter(|(bidx, _, _)| *bidx == idx);
                let Some((bidx, row_idx, col)) = target else {
                    // No cell resolved (grip column / toolbar
                    // strip): still show a menu instead of an
                    // empty invisible popup.
                    if row(ui, &st, k, w, Row::new(&app.t("render.edit_source"))).clicked() {
                        app.start_editing(idx);
                        ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.copy"))).clicked() {
                        app.context_copy_block(idx);
                        ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("edit.copy_markdown"))).clicked() {
                        app.context_copy_markdown_block(idx);
                        ui.close();
                    }
                    return;
                };
                let nbody = block.rows.len().saturating_sub(1);
                let ncols = table_ncols(&block);
                if let Some(r) = row_idx {
                    if row(ui, &st, k, w, Row::new(&app.t("table.menu_insert_row_above"))).clicked() {
                        app.table_edit(bidx, |src| crate::util::table_insert_row_at(src, r));
                        app.table_menu_target = None;
                        ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("table.menu_insert_row_below"))).clicked() {
                        app.table_edit(bidx, |src| crate::util::table_insert_row_at(src, r + 1));
                        app.table_menu_target = None;
                        ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("table.menu_delete_row"))).clicked() {
                        app.table_edit(bidx, |src| crate::util::table_delete_row_at(src, r));
                        app.table_menu_target = None;
                        ui.close();
                    }
                    if r > 0 && row(ui, &st, k, w, Row::new(&app.t("table.menu_move_row_up"))).clicked() {
                        app.table_edit(bidx, |src| crate::util::table_move_row(src, r, r - 1));
                        app.table_menu_target = None;
                        ui.close();
                    }
                    if r + 1 < nbody && row(ui, &st, k, w, Row::new(&app.t("table.menu_move_row_down"))).clicked() {
                        app.table_edit(bidx, |src| crate::util::table_move_row(src, r, r + 1));
                        app.table_menu_target = None;
                        ui.close();
                    }
                }
                if let Some(c) = col {
                    if row_idx.is_some() {
                        sep(ui, &st, k, w);
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("table.menu_insert_col_left"))).clicked() {
                        app.table_edit(bidx, |src| crate::util::table_insert_col_at(src, c));
                        app.table_menu_target = None;
                        ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("table.menu_insert_col_right"))).clicked() {
                        app.table_edit(bidx, |src| crate::util::table_insert_col_at(src, c + 1));
                        app.table_menu_target = None;
                        ui.close();
                    }
                    if row(ui, &st, k, w, Row::new(&app.t("table.menu_delete_col"))).clicked() {
                        app.table_edit(bidx, |src| crate::util::table_delete_col_at(src, c));
                        app.table_menu_target = None;
                        ui.close();
                    }
                    if c > 0 && row(ui, &st, k, w, Row::new(&app.t("table.menu_move_col_left"))).clicked() {
                        app.table_edit(bidx, |src| crate::util::table_move_col(src, c, c - 1));
                        app.table_menu_target = None;
                        ui.close();
                    }
                    if c + 1 < ncols && row(ui, &st, k, w, Row::new(&app.t("table.menu_move_col_right"))).clicked() {
                        app.table_edit(bidx, |src| crate::util::table_move_col(src, c, c + 1));
                        app.table_menu_target = None;
                        ui.close();
                    }
                    sep(ui, &st, k, w);
                    for (label_key, token) in [
                        ("table.menu_align_left", ":---"),
                        ("table.menu_align_center", ":---:"),
                        ("table.menu_align_right", "---:"),
                    ] {
                        if row(ui, &st, k, w, Row::new(&app.t(label_key))).clicked() {
                            app.table_edit(bidx, |src| {
                                crate::util::table_set_col_align(src, c, token)
                            });
                            app.table_menu_target = None;
                            ui.close();
                        }
                    }
                }
            });
        } else {
            // Spell right-click menu, driven from the row response
            // via the misspelled-word rects recorded while
            // rendering (the word label never sees the click).
            if resp.secondary_clicked() {
                if let Some(pos) = ui.input(|i| i.pointer.latest_pos()) {
                    // Outside the selection, the spell/block menu
                    // wins over the selection menu.
                    let off = app.hit_test_offset(ui, pos);
                    app.clear_doc_sel_for_context_menu(off);
                    // Right-click retargets (B-3): the Format /
                    // Paragraph / Insert submenus reuse the
                    // menu-bar items, which act on the editing /
                    // focused block — commit an edit on another
                    // block and focus this one first, or choosing
                    // Heading/Bold/Insert here would rewrite the
                    // block being edited elsewhere. A live
                    // selection keeps its own menu.
                    let committed_other =
                        app.editing.is_some_and(|e| e != idx)
                            && app.doc_sel_range().is_none();
                    if app.doc_sel_range().is_none() {
                        if let Some(new_idx) = app.retarget_block(idx) {
                            idx = new_idx;
                        }
                    } else {
                        app.focus_block = Some(idx);
                    }
                    // Spell offsets were recorded against the
                    // pre-commit text; after committing another
                    // block they may point at the wrong word, so
                    // fall back to the generic menu this once.
                    app.spell_menu_target = if committed_other {
                        None
                    } else {
                        app.spell_word_rects
                            .iter()
                            .find(|(r, _, _, _)| r.contains(pos))
                            .map(|(_, w, s, e)| (idx, w.clone(), *s, *e))
                    };
                }
            }
            resp.context_menu(|ui| {
                if doc_sel_context_menu(app, ui) {
                    return;
                }
                // Generic block menu when the right-click was not
                // on a misspelled word. Previously the closure
                // returned without adding any widget in that
                // case, so egui opened an empty (invisible)
                // popup and right-click appeared to do nothing
                // on ordinary paragraphs/headings/code.
                let spell_target = app
                    .spell_menu_target
                    .clone()
                    .filter(|(bidx, _, _, _)| *bidx == idx);
                let Some((_, word, src_start, src_end)) = spell_target else {
                    // Typora-style context menu: same row styling
                    // as the menu bar (shortcut right-aligned,
                    // accent hover), Cut greyed without a
                    // selection, Paste landing after this block.
                    use crate::menus::{row, sc, sep, style_of, Row};
                    let st = style_of(app);
                    let k = "ctx-menu";
                    let w = 230.0;
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    if row(ui, &st, k, w, Row::new(&app.t("render.edit_source"))).clicked() {
                        app.start_editing(idx);
                        ui.close();
                    }
                    sep(ui, &st, k, w);
                    let can_cut = app.context_can_cut();
                    if row(
                        ui,
                        &st,
                        k,
                        w,
                        Row::new(&app.t("edit.cut"))
                            .shortcut(sc(app, "cut"))
                            .enabled(can_cut),
                    )
                    .clicked()
                    {
                        app.edit_cut();
                        ui.close();
                    }
                    if row(
                        ui,
                        &st,
                        k,
                        w,
                        Row::new(&app.t("edit.copy")).shortcut(sc(app, "copy")),
                    )
                    .clicked()
                    {
                        app.context_copy_block(idx);
                        ui.close();
                    }
                    if row(
                        ui,
                        &st,
                        k,
                        w,
                        Row::new(&app.t("edit.copy_markdown"))
                            .shortcut(sc(app, "copy_markdown")),
                    )
                    .clicked()
                    {
                        app.context_copy_markdown_block(idx);
                        ui.close();
                    }
                    if row(
                        ui,
                        &st,
                        k,
                        w,
                        Row::new(&app.t("edit.paste")).shortcut(sc(app, "paste")),
                    )
                    .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        app.context_paste_block(&ctx, idx);
                        ui.close();
                    }
                    sep(ui, &st, k, w);
                    // Format / Paragraph / Insert submenus
                    // (Typora's right-click structure, v19),
                    // acting on this block / the selection.
                    crate::menus::submenu(ui, &st, k, w, &app.t("menu.format"), |ui| {
                        crate::menus::format_items(app, ui, &st);
                    });
                    crate::menus::submenu(ui, &st, k, w, &app.t("menu.paragraph"), |ui| {
                        crate::menus::paragraph_items(app, ui, &st);
                    });
                    crate::menus::submenu(ui, &st, k, w, &app.t("menu.insert"), |ui| {
                        crate::menus::insert_items(app, ui, &st);
                    });
                    sep(ui, &st, k, w);
                    if row(
                        ui,
                        &st,
                        k,
                        w,
                        Row::new(&app.t("edit.select_all"))
                            .shortcut(sc(app, "select_all")),
                    )
                    .clicked()
                    {
                        app.context_select_all();
                        ui.close();
                    }
                    return;
                };
                let suggestions = app.spell_suggest(&word);
                if suggestions.is_empty() {
                    ui.label(app.t("spell.no_suggestions"));
                }
                for sug in suggestions {
                    if ui.button(&sug).clicked() {
                        app.replace_source_range(src_start..src_end, &word, &sug);
                        app.spell_menu_target = None;
                        ui.close();
                    }
                }
                if ui.button(app.t("spell.add_to_dictionary")).clicked() {
                    app.spell_add_to_dictionary(&word);
                    app.spell_menu_target = None;
                    ui.close();
                }
                if ui.button(app.t("spell.ignore")).clicked() {
                    app.spell_ignore(&word);
                    app.spell_menu_target = None;
                    ui.close();
                }
            });
        }
    }
    // Preview Select All: tint every block so the selection is
    // visible (Copy/Cut then act on the whole document).
    if app.preview_select_all && interactive {
        let accent = app.theme.accent;
        ui.painter().rect_filled(
            rect,
            2.0,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 46),
        );
    }
    // Focus mode: wash out every block except the active one with a
    // translucent layer of the background colour.
    if app.focus_mode && app.active_block() != Some(idx) {
        let bg = app.theme.bg;
        ui.painter().rect_filled(
            rect,
            0.0,
            Color32::from_rgba_unmultiplied(bg.r(), bg.g(), bg.b(), 95),
        );
    }
    ui.add_space(8.0);
    ui.cursor().min.y - top
}


/// Context menu for a cross-block selection (Copy/Cut/Paste/
/// Select All on the selection, Typora-style). Returns true when
/// shown, replacing the block/spell/table menu.
fn doc_sel_context_menu(app: &mut OpenMdApp, ui: &mut Ui) -> bool {
    if app.doc_sel_range().is_none() {
        return false;
    }
    use crate::menus::{row, sc, sep, style_of, Row};
    let st = style_of(app);
    let k = "ctx-menu";
    let w = 230.0;
    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
    if row(ui, &st, k, w, Row::new(&app.t("edit.copy")).shortcut(sc(app, "copy"))).clicked() {
        app.edit_copy();
        ui.close();
    }
    if row(
        ui,
        &st,
        k,
        w,
        Row::new(&app.t("edit.copy_markdown")).shortcut(sc(app, "copy_markdown")),
    )
    .clicked()
    {
        app.copy_markdown();
        ui.close();
    }
    if row(ui, &st, k, w, Row::new(&app.t("edit.cut")).shortcut(sc(app, "cut"))).clicked() {
        app.edit_cut();
        ui.close();
    }
    if row(ui, &st, k, w, Row::new(&app.t("edit.paste")).shortcut(sc(app, "paste"))).clicked() {
        let ctx = ui.ctx().clone();
        app.context_paste_selection(&ctx);
        ui.close();
    }
    sep(ui, &st, k, w);
    crate::menus::submenu(ui, &st, k, w, &app.t("menu.format"), |ui| {
        crate::menus::format_items(app, ui, &st);
    });
    crate::menus::submenu(ui, &st, k, w, &app.t("menu.paragraph"), |ui| {
        crate::menus::paragraph_items(app, ui, &st);
    });
    crate::menus::submenu(ui, &st, k, w, &app.t("menu.insert"), |ui| {
        crate::menus::insert_items(app, ui, &st);
    });
    sep(ui, &st, k, w);
    if row(
        ui,
        &st,
        k,
        w,
        Row::new(&app.t("edit.select_all")).shortcut(sc(app, "select_all")),
    )
    .clicked()
    {
        app.context_select_all();
        ui.close();
    }
    true
}

fn render_footnotes(app: &mut OpenMdApp, ui: &mut Ui) {
    if app.parsed.footnotes.is_empty() {
        return;
    }
    // Footnote definitions render out of source order at the end
    // of the document, but their text runs record selection
    // geometry with their true source offsets (v19): dragging
    // within the footnote area selects/copies the definition
    // text. (Hit-testing is by screen geometry, so the
    // out-of-order source position is not a problem.)
    ui.separator();
    ui.label(
        RichText::new(app.t("render.footnotes"))
            .small()
            .family(crate::cjk_fonts::bold_family_of(&app.body_font_family()))
            .color(app.theme.muted),
    );
    // Definitions are collected here once, in first-reference
    // order, numbered to match the superscript references;
    // duplicate definitions of one label show only the first.
    let mut seen = std::collections::HashSet::new();
    let notes: Vec<_> = app
        .parsed
        .footnotes
        .iter()
        .filter(|f| seen.insert(f.label.clone()))
        .cloned()
        .collect();
    for (i, fnote) in notes.iter().enumerate() {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let label = RichText::new(format!("{}. ", i + 1))
                .small()
                .color(app.theme.link);
            if ui.link(label).clicked() {
                // Clicking the number edits the definition source.
                if let Some(bi) = app.parsed.blocks.iter().position(|b| {
                    matches!(&b.kind, BlockKind::FootnoteDef { label: l } if *l == fnote.label)
                }) {
                    app.inner_click = true;
                    app.start_editing(bi);
                }
            }
            render_span_widgets(app, ui, &fnote.spans, app.font_size() - 1.0, false);
        });
    }
}

/// `OPENMD_VIRT_DEBUG=1` enables one-line-per-block stderr logging of
/// measured heights (calibration aid; off by default).
fn virt_debug_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("OPENMD_VIRT_DEBUG").is_some())
}

fn virt_debug_log(idx: usize, kind: &str, est: f32, measured: f32) {
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 2000 {
        eprintln!("[virt] block {idx} {kind} est {est:.1} measured {measured:.1}");
    }
}

fn virt_frame_log(viewport: egui::Rect, first: usize, last: usize, total: f32) {
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 300 {
        eprintln!(
            "[virt-frame] viewport {:.0}..{:.0} range {first}..{last} total {total:.0}",
            viewport.min.y, viewport.max.y
        );
    }
}

fn render_editor(app: &mut OpenMdApp, ui: &mut Ui, idx: usize) {
    let block = app.parsed.blocks[idx].clone();
    let rows = block.source.lines().count().max(1).min(30);
    // Typora-like in-place editing (small cut of the whole-block
    // source-frame item): no blue focus frame, proportional font
    // at the block's rendered size for prose; code/diagram/table
    // keep monospace where alignment carries meaning.
    let mono = matches!(
        block.kind,
        BlockKind::CodeBlock { .. }
            | BlockKind::Diagram { .. }
            | BlockKind::Table
            | BlockKind::Html
    );
    let font = if mono {
        FontId::monospace(app.font_size() * app.zoom)
    } else {
        let size = match &block.kind {
            BlockKind::Heading(1) => app.font_size() + 13.0,
            BlockKind::Heading(2) => app.font_size() + 9.0,
            BlockKind::Heading(3) => app.font_size() + 5.0,
            BlockKind::Heading(4) => app.font_size() + 2.0,
            BlockKind::Heading(6) => app.font_size() - 1.0,
            _ => app.font_size(),
        } * app.zoom;
        FontId::new(size, app.body_font_family())
    };
    // Inline marker expansion (v18-b): for text blocks the
    // focused block keeps its rendered styling and only gains
    // dimmed Markdown markers (`#`, `**`, `[]()`, `-`, `>`, …);
    // blur hides them again. The buffer stays the block source,
    // so cursor/selection offsets are source offsets unchanged.
    // Non-text blocks (code/table/math/diagram/…) and oversized
    // blocks keep the plain editor above. See inline_edit.rs.
    let inline_expand = crate::inline_edit::supports(&block.kind);
    let edit_theme = crate::inline_edit::EditTheme {
        body_family: app.body_font_family(),
        bold_family: crate::cjk_fonts::bold_family_of(&app.body_font_family()),
        size: app.font_size() * app.zoom,
        heading_sizes: [
            (app.font_size() + 13.0) * app.zoom,
            (app.font_size() + 9.0) * app.zoom,
            (app.font_size() + 5.0) * app.zoom,
            (app.font_size() + 2.0) * app.zoom,
            app.font_size() * app.zoom,
            (app.font_size() - 1.0) * app.zoom,
        ],
        line_height_mult: app.line_height_mult(),
        text: app.theme.text,
        muted: app.theme.muted,
        heading: app.theme.heading,
        link: app.theme.link,
        code_bg: app.theme.code_bg,
        code_text: app.theme.code_text,
        highlight: app.theme.highlight,
    };
    let kind_for_layout = block.kind.clone();
    let ext_for_layout = app.ext;
    let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| {
        let text = buf.as_str();
        let mut job = if text.len() <= crate::inline_edit::MAX_STYLED_BYTES {
            crate::inline_edit::layout_job(text, &kind_for_layout, &ext_for_layout, &edit_theme)
        } else {
            // Oversized block: plain editor, but at the
            // block's own size — a giant heading must not
            // shrink to body size on focus (v19-a).
            let size = match &kind_for_layout {
                BlockKind::Heading(level) => {
                    edit_theme.heading_sizes[(*level).clamp(1, 6) as usize - 1]
                }
                _ => edit_theme.size,
            };
            egui::text::LayoutJob::simple(
                text.to_string(),
                FontId::new(size, edit_theme.body_family.clone()),
                edit_theme.text,
                wrap_width,
            )
        };
        job.wrap.max_width = wrap_width;
        ui.fonts(|f| f.layout_job(job))
    };
    // A quote keeps its bar + indent while editing, and a
    // level-1/2 heading keeps its rule, so focus/blur does not
    // shift the block vertically or horizontally.
    let is_quote = matches!(block.kind, BlockKind::BlockQuote);
    let frame_margin = if is_quote {
        egui::Margin {
            left: 16,
            right: 0,
            top: 2,
            bottom: 2,
        }
    } else {
        egui::Margin::ZERO
    };
    let out = egui::Frame::new()
        .inner_margin(frame_margin)
        .show(ui, |ui| {
            let editor = egui::TextEdit::multiline(&mut app.edit_buf)
                .font(font)
                .frame(false)
                .desired_width(f32::INFINITY)
                .desired_rows(rows);
            if inline_expand {
                editor.layouter(&mut layouter).show(ui)
            } else {
                editor.show(ui)
            }
        })
        .inner;
    if is_quote {
        let rect = out.response.rect;
        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(rect.min.x - 16.0, rect.min.y - 2.0),
                egui::vec2(3.0, rect.height() + 4.0),
            ),
            0.0,
            app.theme.quote_bar,
        );
    }
    if matches!(block.kind, BlockKind::Heading(1 | 2)) {
        ui.separator();
    }
    // Typing transforms (auto-pair / smart punctuation / tab
    // width); disabled inside code/diagram blocks.
    if out.response.changed() {
        let in_code = matches!(
            block.kind,
            openmd_markdown::BlockKind::CodeBlock { .. }
                | openmd_markdown::BlockKind::Diagram { .. }
        );
        if let Some((text, cursor)) = app.typing_transform(
            &app.prev_edit_buf.clone(),
            &app.edit_buf.clone(),
            in_code,
        ) {
            app.edit_buf = text;
            let mut state = out.state.clone();
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(cursor),
                )));
            state.store(ui.ctx(), out.response.id);
        }
    }
    if app.prev_edit_buf != app.edit_buf {
        app.prev_edit_buf = app.edit_buf.clone();
    }
    // Placeholder -> block-editor transition frame: this editor
    // is shown before it holds keyboard focus (focus is requested
    // below, after `show`), so text events arriving this frame
    // would be dropped — or, with a stale cursor, land out of
    // order. Buffer them at the pending cursor, in order. When
    // the editor did receive the typing, `changed()` is true and
    // nothing is buffered twice.
    if app.edit_just_started && !out.response.changed() {
        let typed: String = ui.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Text(t) => Some(t.as_str()),
                    // IME commit in the transition frame must not
                    // be dropped either (composition result).
                    egui::Event::Ime(egui::ImeEvent::Commit(t)) => Some(t.as_str()),
                    _ => None,
                })
                .collect()
        });
        if !typed.is_empty() {
            let cursor_char = app
                .pending_edit_cursor
                .map(|r| r.primary.index)
                .unwrap_or_else(|| app.edit_buf.chars().count());
            let byte = app
                .edit_buf
                .char_indices()
                .nth(cursor_char)
                .map(|(b, _)| b)
                .unwrap_or(app.edit_buf.len());
            app.edit_buf.insert_str(byte, &typed);
            app.prev_edit_buf = app.edit_buf.clone();
            let new_char = cursor_char + typed.chars().count();
            app.pending_edit_cursor = Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(new_char),
            ));
        }
    }
    app.edit_focused = out.response.has_focus();
    app.edit_widget_id = Some(out.response.id);
    // Keep Escape (and, while the completion popup is open,
    // Tab) from surrendering focus in egui's Focus::begin_pass
    // next frame (B1): TextEdit's own filter has escape=false,
    // which is why Esc used to commit the edit before any
    // handler could open the popup. Set after `show`, which
    // installs its own filter; ours wins for the next frame.
    ui.ctx().memory_mut(|m| {
        m.set_focus_lock_filter(
            out.response.id,
            egui::EventFilter {
                tab: app.completion.is_some(),
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: true,
            },
        );
    });
    if !app.doc_editor_ids.contains(&out.response.id) {
        app.doc_editor_ids.push(out.response.id);
    }
    if app.edit_focused {
        app.edit_surface = crate::app::EditSurface::Preview;
    }
    // Geometry for drag-out-of-editor selection conversion.
    app.editor_geom = Some(crate::docsel::EditorGeom {
        galley: out.galley.clone(),
        galley_pos: out.galley_pos,
        rect: out.response.rect,
        src_start: app.editing_range.start,
        block_idx: idx,
    });
    // A programmatic selection (Select All / paste) set edit_cursor
    // and pending_edit_cursor together; the widget still reports the
    // old cursor this frame, so keep the programmatic one until the
    // pending cursor has been applied below.
    if app.pending_edit_cursor.is_none() {
        app.edit_cursor = out.cursor_range.map(|r| {
        let range = r.as_sorted_char_range();
            let (s, e) = char_range_to_byte_range(&app.edit_buf, range.start, range.end);
            s..e
        });
    }
    // Record the selection's screen rect for the floating toolbar.
    app.edit_selection_rect = out.cursor_range.and_then(|r| {
        let range = r.as_sorted_char_range();
        if range.start >= range.end {
            return None;
        }
        let a = out.galley.pos_from_cursor(egui::text::CCursor::new(range.start));
        let b = out.galley.pos_from_cursor(egui::text::CCursor::new(range.end));
        let rect = a.union(b).translate(out.galley_pos.to_vec2());
        Some(rect)
    });
    // Typing that already landed in this first editor frame
    // (placeholder -> block switch: focus carries over and the
    // next characters arrive before this code runs) makes the
    // pending cursor stale: applying it would move the cursor
    // back into the middle of the batched text and the following
    // characters would insert there, reordering the input
    // ("au" + pending 2, then "tof" already in, then "oc"
    // inserted at 2). Keep the cursor where the typing left it.
    let just_started_typed = app.edit_just_started && out.response.changed();
    if app.edit_just_started {
        out.response.request_focus();
        if !just_started_typed {
            // Put the cursor at the end of the block source.
            let mut state = out.state.clone();
            let end = egui::text::CCursor::new(app.edit_buf.chars().count());
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(end)));
            state.store(ui.ctx(), out.response.id);
        }
        app.edit_just_started = false;
    }
    // Cursor placement requested by programmatic edits (smart paste,
    // format inserts, select-all): apply it now, then forget it.
    // A stale pending cursor from the placeholder switch (above)
    // is dropped instead.
    if let Some(range) = app.pending_edit_cursor.take() {
        if just_started_typed {
            // dropped: see above
        } else {
            let mut state = out.state.clone();
            state.cursor.set_char_range(Some(range));
            state.store(ui.ctx(), out.response.id);
        }
    }
    if out.response.lost_focus() {
        // Defence in depth (B1): Escape is normally consumed in
        // handle_shortcuts before rendering, so focus is never
        // lost to it. If an Escape still lands here (a path
        // that skipped handle_shortcuts), it must open/close
        // completion or cancel — never commit — and focus goes
        // back to the editor when the popup opens.
        if !app.ime_composing && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            if app.completion.is_some() {
                // Just opened this frame (handle_shortcuts) or
                // focus was stolen: keep the popup, take focus
                // back. Esc-to-close is handled pre-render.
                out.response.request_focus();
                return;
            }
            if app.word_count_open {
                app.word_count_open = false;
                out.response.request_focus();
                return;
            }
            if app.try_open_completion() {
                out.response.request_focus();
                return;
            }
            app.cancel_edit();
            return;
        }
        app.completion = None;
        app.commit_edit();
        return;
    }
    // Esc completion popup (emoji / math): arrows + Enter/Tab
    // pick, Escape closes, typing closes (reopen with Esc).
    if app.completion.is_some() {
        // Enter/Tab pick the item even though the TextEdit also
        // saw the key (Enter inserts a newline first — undo that
        // by checking the keys before the changed-close below;
        // apply_completion replaces start..cursor, and the stray
        // newline sits after the cursor, so remove it there).
        let pick_key = ui.input(|i| {
            i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Tab)
        });
        if out.response.changed() && !pick_key {
            app.completion = None;
        } else {
            let (down, up, enter, tab, esc) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowDown),
                    i.key_pressed(egui::Key::ArrowUp),
                    i.key_pressed(egui::Key::Enter),
                    i.key_pressed(egui::Key::Tab),
                    i.key_pressed(egui::Key::Escape),
                )
            });
            if esc {
                app.completion = None;
                return;
            }
            if let Some(comp) = &mut app.completion {
                if down {
                    comp.selected = (comp.selected + 1).min(comp.items.len() - 1);
                }
                if up {
                    comp.selected = comp.selected.saturating_sub(1);
                }
            }
            if enter || tab {
                let selected = app.completion.as_ref().map(|c| c.selected).unwrap_or(0);
                app.apply_completion(selected);
                return;
            }
            // Popup under the editor.
            if let Some(comp) = app.completion.clone() {
                let mut clicked: Option<usize> = None;
                egui::Area::new(egui::Id::new("openmd-completion"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(egui::pos2(
                        out.response.rect.min.x,
                        out.response.rect.max.y + 2.0,
                    ))
                    .show(ui.ctx(), |ui| {
                        egui::Frame::new()
                            .fill(app.theme.panel)
                            .stroke(egui::Stroke::new(1.0_f32, app.theme.border))
                            .corner_radius(4.0)
                            .inner_margin(egui::Margin::symmetric(4, 3))
                            .show(ui, |ui| {
                                ui.vertical(|ui| {
                                    for (i, (label, _)) in comp.items.iter().enumerate() {
                                        let btn = ui.add_sized(
                                            [180.0, 22.0],
                                            egui::Button::new(label)
                                                .frame(i == comp.selected)
                                                .fill(if i == comp.selected {
                                                    app.theme.panel_alt
                                                } else {
                                                    Color32::TRANSPARENT
                                                }),
                                        );
                                        if btn.clicked() {
                                            clicked = Some(i);
                                        }
                                    }
                                });
                            });
                    });
                if let Some(i) = clicked {
                    app.apply_completion(i);
                }
            }
            return;
        }
    }
    // While an IME composition is active, Escape cancels the
    // composition and Enter confirms a candidate — neither may
    // cancel/commit the block edit. Otherwise Escape first tries
    // to open emoji/math completion (Typora), and only cancels
    // the edit when there is nothing to complete.
    if !app.ime_composing && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        if app.try_open_completion() {
            return;
        }
        app.cancel_edit();
        return;
    }
    if !app.ime_composing
        && ui.input(|i| i.key_pressed(egui::Key::Enter))
        && matches!(block.kind, BlockKind::Heading(_))
    {
        // Enter in a heading starts the next paragraph and keeps
        // editing (v17-c; this used to commit + exit, dropping the
        // following keystrokes for keyboard-only users).
        app.heading_enter_new_paragraph();
    }
}

fn render_block(app: &mut OpenMdApp, ui: &mut Ui, block: &Block, idx: usize, interactive: bool) {
    let theme = app.theme.clone();
    match &block.kind {
        BlockKind::Heading(level) => {
            let size = match level {
                1 => app.font_size() + 13.0,
                2 => app.font_size() + 9.0,
                3 => app.font_size() + 5.0,
                4 => app.font_size() + 2.0,
                5 => app.font_size(),
                _ => app.font_size() - 1.0,
            } * app.zoom;
            render_aligned_spans(app, ui, block, size, true);
            if *level <= 2 {
                ui.separator();
            }
        }
        BlockKind::Paragraph => {
            let size = app.font_size() * app.zoom;
            // A paragraph holding a single image (plus whitespace)
            // centres it, Typora-style; inline images among text
            // keep flowing with the text.
            let mut images = block.spans.iter().filter(|sp| sp.image.is_some());
            let single_image = match (images.next(), images.next()) {
                (Some(sp), None)
                    if block
                        .spans
                        .iter()
                        .all(|o| o.image.is_some() || o.text.trim().is_empty()) =>
                {
                    Some(sp)
                }
                _ => None,
            };
            if let Some(sp) = single_image {
                if let Some(img) = &sp.image {
                    let img = img.clone();
                    let start = sp.source_start;
                    ui.vertical_centered(|ui| {
                        render_image(app, ui, &img, start);
                    });
                    return;
                }
            }
            if app.config.first_line_indent {
                // First-line indent: 2 em spacer before the first span
                // (wrapped lines stay flush left).
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(size * 2.0);
                    render_span_widgets(app, ui, &block.spans, size, false);
                });
            } else {
                render_aligned_spans(app, ui, block, size, false);
            }
        }
        BlockKind::BlockQuote => {
            // Typora-style quote: full-width, no background block,
            // a grey vertical bar and grey text. (Callouts keep
            // their tinted background below, so the two stay
            // visually distinct.)
            let saved_text = app.theme.text;
            app.theme.text = theme.muted;
            let resp = egui::Frame::new()
                .inner_margin(egui::Margin {
                    left: 16,
                    right: 0,
                    top: 2,
                    bottom: 2,
                })
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    for child in &block.children {
                        render_block(app, ui, child, idx, false);
                    }
                    if block.children.is_empty() {
                        render_spans(app, ui, &block.spans, app.font_size() * app.zoom, false);
                    }
                });
            app.theme.text = saved_text;
            let rect = resp.response.rect;
            ui.painter().rect_filled(
                egui::Rect::from_min_size(rect.min, egui::vec2(3.0, rect.height())),
                0.0,
                theme.quote_bar,
            );
        }
        BlockKind::List { ordered, start } => {
            render_list(app, ui, block, *ordered, *start, 0, interactive, idx);
        }
        BlockKind::DefinitionList => {
            // Term bold in heading colour, definitions indented —
            // the `<dl>` layout HTML/PDF/Pandoc export. Consecutive
            // terms sharing one definition render it once.
            let mut idx2 = 0;
            while idx2 < block.items.len() {
                let item = &block.items[idx2];
                let mut group_end = idx2 + 1;
                if !item.children.is_empty() {
                    while group_end < block.items.len() {
                        let other = &block.items[group_end];
                        let same = other.children.len() == item.children.len()
                            && other.children.iter().zip(item.children.iter()).all(|(a, b)| {
                                a.source_start == b.source_start
                                    && a.source_end == b.source_end
                            });
                        if !same {
                            break;
                        }
                        group_end += 1;
                    }
                }
                for term in &block.items[idx2..group_end] {
                    render_spans(
                        app,
                        ui,
                        &term.spans,
                        app.font_size() * app.zoom,
                        true,
                    );
                }
                idx2 = group_end;
                for child in &item.children {
                    ui.indent(
                        egui::Id::new(("deflist", idx, child.source_start)),
                        |ui| {
                            render_block(app, ui, child, idx, false);
                        },
                    );
                }
            }
        }
        BlockKind::CodeBlock { lang } => {
            render_code(app, ui, block, lang.as_deref(), idx, interactive);
        }
        BlockKind::Table => {
            render_table(app, ui, block, idx, interactive);
        }
        BlockKind::Hr => {
            ui.separator();
        }
        BlockKind::FootnoteDef { .. } => {
            // Definitions render once, in the footnotes section at
            // the end of the document (see render_footnotes), not
            // duplicated at their source position.
        }
        BlockKind::Yaml => {
            egui::Frame::new()
                .fill(theme.panel_alt)
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        for (range, is_match) in
                            raw_search_segments(&block.source, block, &app.search)
                        {
                            let mut rt = RichText::new(&block.source[range.clone()])
                                .monospace()
                                .size(app.font_size() - 1.0)
                                .color(theme.muted);
                            if let Some(is_current) = is_match {
                                let (bg, fg) = match_colors(is_current);
                                rt = rt.background_color(bg).color(fg);
                            }
                            let resp = ui.label(rt);
                            record_raw_segment(
                                app,
                                resp.rect,
                                &block.source[range.clone()],
                                (block.source_start + range.start)
                                    ..(block.source_start + range.end),
                                FontId::monospace(app.font_size() - 1.0),
                                (app.font_size() - 1.0) * 1.45,
                            );
                        }
                    });
                });
        }
        BlockKind::Toc => {
            ui.label(
                RichText::new(app.t("render.contents"))
                    .strong()
                    .family(crate::cjk_fonts::bold_family_of(&app.body_font_family()))
                    .color(theme.heading),
            );
            for h in app.parsed.headings.clone() {
                let indent = (h.level.saturating_sub(1)) as f32 * 16.0;
                ui.horizontal(|ui| {
                    ui.add_space(indent);
                    if ui.link(RichText::new(&h.text).color(theme.link)).clicked() {
                        app.inner_click = true;
                        let map = app.parsed.source_map();
                        if let Some(bi) = map.block_index_at_offset(h.source_start) {
                            app.scroll_to = Some(bi);
                        }
                    }
                });
            }
        }
        BlockKind::Html => {
            // Safe-subset HTML parsed into child blocks at parse
            // time (div/p/span style/img/table/…); inert content
            // (script/style/comments) has no children and renders
            // as nothing — never executed, never shown as code.
            // Exception: while searching, an inert block whose
            // source contains a match shows the highlighted source
            // so the match is visible (find-highlight).
            if block.children.is_empty()
                && app.search.open
                && !app.search.query.is_empty()
                && app
                    .search
                    .has_match_in(block.source_start, block.source_end)
            {
            egui::Frame::new()
                .fill(theme.panel_alt)
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        for (range, is_match) in
                            raw_search_segments(&block.source, block, &app.search)
                        {
                            let mut rt = RichText::new(&block.source[range.clone()])
                                .monospace()
                                .size(app.font_size() - 1.0)
                                .color(theme.muted);
                            if let Some(is_current) = is_match {
                                let (bg, fg) = match_colors(is_current);
                                rt = rt.background_color(bg).color(fg);
                            }
                            let resp = ui.label(rt);
                            record_raw_segment(
                                app,
                                resp.rect,
                                &block.source[range.clone()],
                                (block.source_start + range.start)
                                    ..(block.source_start + range.end),
                                FontId::monospace(app.font_size() - 1.0),
                                (app.font_size() - 1.0) * 1.45,
                            );
                        }
                    });
                });
            } else {
                for child in &block.children {
                    render_block(app, ui, child, idx, false);
                }
            }
        }
        BlockKind::Math { tex } => {
            let size = app.font_size() * app.zoom;
            if !crate::tex_draw::draw_math_block(ui, tex, size, theme.text) {
                // Unparseable TeX: show the literal source.
                let resp = ui.label(
                    RichText::new(&block.source)
                        .monospace()
                        .size(size)
                        .color(theme.muted),
                );
                record_raw_segment(
                    app,
                    resp.rect,
                    &block.source.clone(),
                    block.source_start..block.source_end,
                    FontId::monospace(size),
                    size * 1.45,
                );
            }
        }
        BlockKind::Diagram { lang } => {
            render_diagram(app, ui, block, lang, idx, interactive);
        }
        BlockKind::Callout { kind, title, fold } => {
            let accent = callout_accent(*kind, theme.dark);
            let shown_title = title.as_deref().unwrap_or_else(|| kind.label());
            let resp = egui::Frame::new()
                .fill(theme.panel_alt)
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    // Custom titles are inline Markdown: the fold
                    // header shows the stripped text, the plain
                    // header renders the spans.
                    let title_spans = openmd_markdown::parse_inline_fragment(
                        shown_title,
                        &app.ext,
                    );
                    let plain_title: String =
                        title_spans.iter().map(|s| s.text.as_str()).collect();
                    let header = RichText::new(plain_title)
                        .strong()
                        .family(crate::cjk_fonts::bold_family_of(
                            &app.body_font_family(),
                        ))
                        .size(app.font_size() * app.zoom)
                        .color(accent);
                    match fold {
                        // Foldable (Obsidian `-`/`+`): collapsing
                        // header, collapsed by default for `-`.
                        Some(collapsed) => {
                            egui::CollapsingHeader::new(header)
                                .id_salt(("callout", idx, block.source_start))
                                .default_open(!collapsed)
                                .show(ui, |ui| {
                                    for child in &block.children {
                                        render_block(app, ui, child, idx, false);
                                    }
                                    if block.children.is_empty() {
                                        render_spans(
                                            app,
                                            ui,
                                            &block.spans,
                                            app.font_size() * app.zoom,
                                            false,
                                        );
                                    }
                                });
                        }
                        None => {
                            if title.is_some() {
                                render_spans(
                                    app,
                                    ui,
                                    &title_spans,
                                    app.font_size() * app.zoom,
                                    true,
                                );
                            } else {
                                ui.label(header);
                            }
                            for child in &block.children {
                                render_block(app, ui, child, idx, false);
                            }
                            if block.children.is_empty() {
                                render_spans(
                                    app,
                                    ui,
                                    &block.spans,
                                    app.font_size() * app.zoom,
                                    false,
                                );
                            }
                        }
                    }
                });
            // Accent bar on the left edge of the frame.
            let rect = resp.response.rect;
            ui.painter().rect_filled(
                egui::Rect::from_min_size(
                    egui::pos2(rect.min.x, rect.min.y),
                    egui::vec2(4.0, rect.height()),
                ),
                0.0,
                accent,
            );
        }
    }
}

/// Accent color for a callout kind (GitHub-alert inspired palette).
fn callout_accent(kind: CalloutKind, dark: bool) -> Color32 {
    let hex = kind.accent().trim_start_matches('#');
    let parse = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0);
    let (r, g, b) = (parse(0), parse(2), parse(4));
    if dark {
        // Lighten toward white for dark backgrounds.
        let mix = |c: u8| (c as u16 + (255 - c as u16) / 2) as u8;
        Color32::from_rgb(mix(r), mix(g), mix(b))
    } else {
        Color32::from_rgb(r, g, b)
    }
}

/// Render a diagram block as vector graphics; unparseable sources fall
/// back to the source code block (same as v1).
fn render_diagram(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    block: &Block,
    lang: &str,
    idx: usize,
    interactive: bool,
) {
    // Strip container prefixes (`> ` in quotes/callouts, list
    // indent) and the fences, like HTML/PDF export.
    let src = openmd_markdown::code_block_content(block);
    let dark = app.theme.dark;
    // Find highlight: a match inside the diagram source cannot
    // highlight label text, so frame the whole diagram (orange
    // for the current match, pale for other matches).
    let search = &app.search;
    let (match_bg, match_fg) = if search.open
        && search.has_match_in(block.source_start, block.source_end)
    {
        let current = search.current_match().is_some_and(|(s, e)| {
            s < block.source_end && block.source_start < e
        });
        match_colors(current)
    } else {
        (Color32::TRANSPARENT, Color32::TRANSPARENT)
    };
    let mut drawn = false;
    let mut links = Vec::new();
    egui::Frame::new()
        .stroke(egui::Stroke::new(2.0_f32, match_bg))
        .inner_margin(4.0)
        .show(ui, |ui| {
            let (d, l) = crate::diagram_draw::draw_diagram(ui, lang, &src, dark);
            drawn = d;
            links = l;
        });
    let _ = match_fg;
    app.diagram_links.retain(|(bidx, _, _)| *bidx != idx);
    if interactive {
        app.diagram_links
            .extend(links.into_iter().map(|(rect, url)| (idx, rect, url)));
    }
    if !drawn {
        render_code(app, ui, block, Some(lang), idx, interactive);
    }
}

fn render_list(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    block: &Block,
    ordered: bool,
    start: u64,
    depth: usize,
    interactive: bool,
    block_idx: usize,
) {
    for (i, item) in block.items.iter().enumerate() {
        let item_idx = i;
        // Borrow the item — never clone it. A clone copies the whole
        // nested subtree (every descendant Block with its own source
        // string, ancestors' sources containing all following text),
        // and the recursion holds one such clone per depth level, so
        // memory grew quadratically with nesting depth (500-level
        // list: ~1.2 GiB of clones, 1.33 GiB PSS). Everything used
        // below is Copy or a shared reference.
        ui.horizontal(|ui| {
            ui.add_space(depth as f32 * 18.0);
            match item.checked {
                Some(checked) => {
                    // Custom-drawn checkbox: the stock egui checkbox
                    // is nearly invisible unchecked, and its click
                    // never fires under the block row's topmost
                    // interact. Draw a clearly outlined box, record
                    // its rect, and let the row click route toggles
                    // by coordinate (see render_block_row).
                    let size = (app.font_size() * app.zoom).clamp(14.0, 22.0);
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(size + 4.0, size + 4.0),
                        egui::Sense::hover(),
                    );
                    let box_rect = egui::Rect::from_center_size(
                        rect.center(),
                        egui::vec2(size, size),
                    );
                    let painter = ui.painter();
                    if checked {
                        painter.rect_filled(box_rect, 3.0, app.theme.accent);
                        let c = box_rect.center();
                        let r = size * 0.28;
                        painter.line_segment(
                            [egui::pos2(c.x - r, c.y), egui::pos2(c.x - r * 0.3, c.y + r * 0.8)],
                            egui::Stroke::new(2.0_f32, Color32::WHITE),
                        );
                        painter.line_segment(
                            [egui::pos2(c.x - r * 0.3, c.y + r * 0.8), egui::pos2(c.x + r, c.y - r * 0.8)],
                            egui::Stroke::new(2.0_f32, Color32::WHITE),
                        );
                    } else {
                        painter.rect_filled(box_rect, 3.0, app.theme.panel_alt);
                        painter.rect_stroke(
                            box_rect,
                            3.0,
                            egui::Stroke::new(1.8_f32, app.theme.text),
                            egui::StrokeKind::Inside,
                        );
                    }
                    if interactive {
                        app.task_rects.push((
                            block_idx,
                            item.source_start..item.source_end,
                            rect,
                        ));
                    }
                }
                None => {
                    if ordered {
                        let marker = format!("{}.", start + i as u64);
                        ui.label(RichText::new(marker).color(app.theme.muted));
                    } else {
                        // Typora marker cycle by depth: filled
                        // circle, hollow circle, filled square.
                        // Drawn shapes (font glyphs for ◦/▪ are
                        // missing from some bundled subsets).
                        let size = app.font_size() * app.zoom;
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(14.0, size),
                            egui::Sense::hover(),
                        );
                        let c = egui::pos2(rect.center().x, rect.top() + size * 0.62);
                        let painter = ui.painter();
                        match depth % 3 {
                            0 => {
                                painter.circle_filled(c, 3.2, app.theme.text);
                            }
                            1 => {
                                painter.circle_stroke(
                                    c,
                                    3.2,
                                    egui::Stroke::new(1.3_f32, app.theme.text),
                                );
                            }
                            _ => {
                                painter.rect_filled(
                                    egui::Rect::from_center_size(c, egui::vec2(5.6, 5.6)),
                                    0.0,
                                    app.theme.text,
                                );
                            }
                        }
                    }
                }
            }
            render_spans_inline(app, ui, &item.spans, app.font_size() * app.zoom, false);
        });
        for child in &item.children {
            if let BlockKind::List { ordered: o, start: s } = &child.kind {
                render_list(app, ui, child, *o, *s, depth + 1, interactive, block_idx);
            } else {
                ui.indent(egui::Id::new(("list-child", block_idx, item_idx)), |ui| {
                    render_block(app, ui, child, block_idx, interactive);
                });
            }
        }
        // Item gap towards Typora's airier list rhythm (the
        // default 3px row spacing plus this).
        ui.add_space(2.0);
    }
}

/// Inline spans inside a horizontal (non-wrapped) row, e.g. list items.
fn render_spans_inline(app: &mut OpenMdApp, ui: &mut Ui, spans: &[InlineSpan], size: f32, strong: bool) {
    ui.horizontal_wrapped(|ui| {
        render_span_widgets(app, ui, spans, size, strong);
    });
}

/// Inline spans as a wrapped paragraph.
pub fn render_spans(app: &mut OpenMdApp, ui: &mut Ui, spans: &[InlineSpan], size: f32, strong: bool) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        // Wrapped-row gap so the effective line pitch matches the
        // line-height setting (labels already carry line_height).
        ui.spacing_mut().item_spacing.y =
            (size * (app.line_height_mult() - 1.0)).max(0.0) * 0.5;
        render_span_widgets(app, ui, spans, size, strong);
    });
}

/// One search-match segment of a span's rendered text:
/// `(text byte range, Some(is_current))` for a match, `None` for
/// plain text between matches.
type SearchSegment = (std::ops::Range<usize>, Option<bool>);

/// Split a span's rendered text into plain / match segments for
/// Preview find highlighting. When the span text is byte-identical
/// to its source slice (plain prose), match ranges map exactly.
/// Otherwise (bold/link/heading markers in the source but not in
/// the rendered text) occurrences of the query inside the rendered
/// text are highlighted, with the one nearest the current match's
/// source position shown as current.
fn search_segments(
    doc_text: &str,
    span: &InlineSpan,
    search: &crate::search::SearchState,
) -> Vec<SearchSegment> {
    let whole = vec![(0..span.text.len(), None)];
    if !search.open || search.query.is_empty() || search.matches.is_empty() {
        return whole;
    }
    let mut hits: Vec<(std::ops::Range<usize>, bool)> = Vec::new();
    let exact = doc_text
        .get(span.source_start..span.source_end)
        .is_some_and(|src| src == span.text);
    if exact {
        // Binary search to the matches overlapping this span —
        // never scan the whole match list per span per frame.
        for i in search.overlapping(span.source_start, span.source_end) {
            let (ms, me) = search.matches[i];
            let start = ms.saturating_sub(span.source_start).min(span.text.len());
            let end = me.saturating_sub(span.source_start).min(span.text.len());
            if start < end {
                hits.push((start..end, i == search.current));
            }
        }
    } else {
        // Rendered text differs from source (markers stripped):
        // only spans a match actually overlaps need their own
        // occurrence scan; all others are plain.
        if !search.has_match_in(span.source_start, span.source_end) {
            return whole;
        }
        let occurrences = crate::util::find_matches_case(
            &span.text,
            &search.query,
            search.case_sensitive,
        );
        if occurrences.is_empty() {
            return whole;
        }
        // Which occurrence is the current match? The one whose
        // estimated source position is closest to it, when the
        // current match overlaps this span at all.
        let current_occ = search.current_match().and_then(|(cs, ce)| {
            if ce <= span.source_start || cs >= span.source_end {
                return None;
            }
            occurrences
                .iter()
                .enumerate()
                .min_by_key(|(_, (os, _))| {
                    ((span.source_start + os) as i64 - cs as i64).abs()
                })
                .map(|(i, _)| i)
        });
        for (i, (os, oe)) in occurrences.into_iter().enumerate() {
            hits.push((os..oe, Some(i) == current_occ));
        }
    }
    if hits.is_empty() {
        return whole;
    }
    hits.sort_by_key(|(r, _)| r.start);
    let mut out: Vec<SearchSegment> = Vec::new();
    let mut cursor = 0usize;
    for (range, is_current) in hits {
        let start = range.start.max(cursor).min(span.text.len());
        let end = range.end.min(span.text.len());
        if end <= start {
            continue;
        }
        if start > cursor {
            out.push((cursor..start, None));
        }
        out.push((start..end, Some(is_current)));
        cursor = end;
    }
    if cursor < span.text.len() {
        out.push((cursor..span.text.len(), None));
    }
    if out.is_empty() {
        whole
    } else {
        out
    }
}

/// Background/text colours for a find match: other matches pale
/// yellow, the current match saturated orange with dark text, so
/// the current position stands out in a long document on either
/// theme.
fn match_colors(is_current: bool) -> (Color32, Color32) {
    if is_current {
        (
            Color32::from_rgb(0xff, 0x8c, 0x1a),
            Color32::from_rgb(0x1a, 0x1a, 0x1a),
        )
    } else {
        (
            Color32::from_rgb(0xff, 0xe5, 0x8a),
            Color32::from_rgb(0x33, 0x2b, 0x00),
        )
    }
}

fn render_span_widgets(app: &mut OpenMdApp, ui: &mut Ui, spans: &[InlineSpan], size: f32, strong: bool) {
    let theme = app.theme.clone();
    let mut span_i = 0usize;
    while span_i < spans.len() {
        let span = &spans[span_i];
        span_i += 1;
        if let Some(img) = &span.image {
            render_image(app, ui, img, span.source_start);
            continue;
        }
        if span.math {
            if crate::tex_draw::draw_math_inline(ui, &span.text, size, theme.text) {
                continue;
            }
            // Unparseable TeX: show the literal `$...$` in monospace.
            ui.label(
                RichText::new(format!("${}$", span.text))
                    .size(size)
                    .monospace()
                    .background_color(theme.code_bg)
                    .color(theme.text),
            );
            continue;
        }
        if span.sup {
            if let Some(label) = span
                .link
                .as_deref()
                .and_then(|l| l.strip_prefix("#fn-"))
                .map(str::to_string)
            {
                render_footnote_ref(app, ui, span, &label, size);
                continue;
            }
        }
        if span.sub || span.sup {
            render_subsup(app, ui, span, size);
            continue;
        }
        // Sub/superscript glued to the previous word: render
        // word+script as one LayoutJob label so wrapping cannot
        // split "H" and "2" across lines.
        if span.link.is_none()
            && !span.code
            && !span.text.is_empty()
            && !span.text.ends_with(char::is_whitespace)
            && !app.search.has_match_in(span.source_start, span.source_end)
        {
            if let Some(next) = spans.get(span_i) {
                let next_is_script = (next.sub || next.sup)
                    && next
                        .link
                        .as_deref()
                        .is_none_or(|l| !l.starts_with("#fn-"));
                if next_is_script {
                    let split = span
                        .text
                        .rfind(char::is_whitespace)
                        .map(|i| i + span.text[i..].chars().next().unwrap().len_utf8())
                        .unwrap_or(0);
                    let (head, word) = span.text.split_at(split);
                    if !head.is_empty() {
                        ui.label(span_richtext(app, span, head, size, strong, &theme));
                    }
                    let mut job = egui::text::LayoutJob::default();
                    let word_format = egui::text::TextFormat {
                        font_id: FontId::new(
                            size,
                            if span.bold || strong {
                                crate::cjk_fonts::bold_family_of(
                                    &app.body_font_family(),
                                )
                            } else {
                                app.body_font_family()
                            },
                        ),
                        color: span
                            .color
                            .as_deref()
                            .and_then(parse_css_color)
                            .unwrap_or(theme.text),
                        italics: span.italic,
                        line_height: Some(size * app.line_height_mult()),
                        ..Default::default()
                    };
                    job.append(
                        &crate::shaping::shape_for_display(
                            &strip_emoji_modifiers(word),
                        ),
                        0.0,
                        word_format,
                    );
                    let small = (size * 0.72).max(8.0);
                    let script_format = egui::text::TextFormat {
                        font_id: FontId::new(
                            small,
                            if next.bold {
                                crate::cjk_fonts::bold_family_of(
                                    &app.body_font_family(),
                                )
                            } else {
                                app.body_font_family()
                            },
                        ),
                        color: next
                            .color
                            .as_deref()
                            .and_then(parse_css_color)
                            .unwrap_or(theme.text),
                        valign: if next.sub {
                            egui::Align::Max
                        } else {
                            egui::Align::Min
                        },
                        line_height: Some(size * app.line_height_mult()),
                        ..Default::default()
                    };
                    job.append(
                        &crate::shaping::shape_for_display(
                            &strip_emoji_modifiers(&next.text),
                        ),
                        0.0,
                        script_format,
                    );
                    ui.label(job);
                    span_i += 1;
                    continue;
                }
            }
        }
        let segments = search_segments(&app.text, span, &app.search);
        let has_match = segments.iter().any(|(_, m)| m.is_some());
        if let Some(url) = &span.link {
            // Record each segment's rect: the block row's interact
            // is topmost in Preview, so clicks are routed by
            // coordinate (like task checkboxes). In the Split
            // preview pane the link's own click fires instead.
            let block_idx = app
                .parsed
                .source_map()
                .block_index_at_offset(span.source_start);
            for (range, is_match) in &segments {
                let mut text = span_richtext(app, span, &span.text[range.clone()], size, strong, &theme)
                    .color(theme.link)
                    .underline();
                if let Some(is_current) = is_match {
                    let (bg, fg) = match_colors(*is_current);
                    text = text.background_color(bg).color(fg);
                    if *is_current {
                        text = text.strong();
                    }
                }
                let resp = ui.link(text);
                record_span_segment(app, resp.rect, span, range.clone(), size, strong);
                if let Some(bi) = block_idx {
                    app.link_rects.push((bi, resp.rect, url.clone()));
                }
                let pointer = ui.input(|i| i.pointer.hover_pos());
                if resp.hovered() || pointer.is_some_and(|pos| resp.rect.contains(pos)) {
                    let accent = theme.link;
                    ui.painter().rect_filled(
                        resp.rect.expand2(egui::vec2(1.0, 0.5)),
                        2.0,
                        Color32::from_rgba_unmultiplied(
                            accent.r(),
                            accent.g(),
                            accent.b(),
                            36,
                        ),
                    );
                    ui.painter().line_segment(
                        [
                            egui::pos2(resp.rect.left(), resp.rect.bottom() - 1.0),
                            egui::pos2(resp.rect.right(), resp.rect.bottom() - 1.0),
                        ],
                        egui::Stroke::new(1.6_f32, accent),
                    );
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    egui::Tooltip::for_widget(&resp)
                        .at_pointer()
                        .show(|ui| {
                            if let Some(title) = &span.link_title {
                                ui.label(RichText::new(title.as_str()).small().strong());
                            }
                            ui.label(RichText::new(url.as_str()).small());
                        });
                }
                if resp.clicked() {
                    app.inner_click = true;
                    let ctx = ui.ctx().clone();
                    app.open_link(&ctx, url);
                }
            }
            continue;
        }
        // Spellcheck on: plain prose spans render word by word so
        // misspelled words get a wavy red underline and a right-click
        // menu with suggestions (Typora §3.4). Code spans and links
        // are never spellchecked. A span containing a find match
        // renders through the highlight path instead.
        if app.spell_enabled() && !span.code && span.link.is_none() && !has_match {
            render_spellchecked_span(app, ui, span, size, strong, &theme);
            continue;
        }
        for (range, is_match) in &segments {
            // Inline code as a padded, rounded chip (Typora):
            // RichText's background has neither padding nor
            // rounding, so paint it manually when the span fits
            // the remaining row width; long code spans fall back
            // to the wrapping label path.
            if span.code && is_match.is_none() {
                let content = &span.text[range.clone()];
                let font = FontId::monospace(size * 0.92);
                let text_w = ui
                    .fonts(|f| f.layout_no_wrap(content.to_string(), font.clone(), theme.code_text))
                    .size()
                    .x;
                let chip_w = text_w + 10.0;
                // The wrapped row layout moves an over-wide
                // widget to the next line, so the chip only has
                // to fit the full row width.
                if chip_w <= ui.max_rect().width() - 8.0 {
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(chip_w, size * 1.28),
                        egui::Sense::hover(),
                    );
                    ui.painter().rect_filled(rect, 4.0, theme.code_bg);
                    ui.painter().text(
                        egui::pos2(rect.left() + 5.0, rect.center().y),
                        Align2::LEFT_CENTER,
                        content,
                        font.clone(),
                        theme.code_text,
                    );
                    record_span_segment(
                        app,
                        egui::Rect::from_min_size(
                            egui::pos2(rect.left() + 5.0, rect.top()),
                            egui::vec2(text_w, rect.height()),
                        ),
                        span,
                        range.clone(),
                        // The chip paints at 0.92x monospace;
                        // record that size or the selection
                        // galley wraps wider than the chip.
                        size * 0.92,
                        strong,
                    );
                    continue;
                }
            }
            let mut text = span_richtext(app, span, &span.text[range.clone()], size, strong, &theme);
            if let Some(is_current) = is_match {
                let (bg, fg) = match_colors(*is_current);
                text = text.background_color(bg).color(fg);
                if *is_current {
                    text = text.strong();
                }
            }
            let resp = ui.label(text);
            record_span_segment(app, resp.rect, span, range.clone(), size, strong);
        }
    }
}

/// The RichText for a span's text (bold/italic/strike/highlight/code),
/// shared by the normal path and the spellchecked word-by-word path.
fn span_richtext(
    app: &OpenMdApp,
    span: &InlineSpan,
    content: &str,
    size: f32,
    strong: bool,
    theme: &crate::theme::ThemeTokens,
) -> RichText {
    let size = match span.size_pct {
        Some(pct) => size * pct as f32 / 100.0,
        None => size,
    };
    let content: std::borrow::Cow<'_, str> = if span.code {
        std::borrow::Cow::Borrowed(content)
    } else {
        match strip_emoji_modifiers(content) {
            std::borrow::Cow::Borrowed(s) => crate::shaping::shape_for_display(s),
            std::borrow::Cow::Owned(s) => {
                std::borrow::Cow::Owned(crate::shaping::shape_for_display(&s).into_owned())
            }
        }
    };
    let bold = span.bold || strong;
    // True bold: select the bold font family (real bold faces,
    // CJK included) — egui's `strong()` alone only recolours.
    let family = if span.code {
        if bold {
            egui::FontFamily::Name(crate::cjk_fonts::MONO_BOLD_FAMILY.into())
        } else {
            FontFamily::Monospace
        }
    } else if bold {
        crate::cjk_fonts::bold_family_of(&app.body_font_family())
    } else {
        app.body_font_family()
    };
    let mut text = RichText::new(content)
        .size(size)
        .family(family)
        .line_height(Some(size * app.line_height_mult()))
        .color(theme.text);
    if bold {
        text = text.strong();
    }
    if let Some(color) = span.color.as_deref().and_then(parse_css_color) {
        text = text.color(color);
    }
    if span.italic {
        text = text.italics();
    }
    if span.strike {
        text = text.strikethrough();
    }
    if span.underline {
        text = text.underline();
    }
    if span.hl {
        text = text.background_color(theme.highlight);
    }
    if let Some(bg) = span.bg.as_deref().and_then(parse_css_color) {
        text = text.background_color(bg);
    }
    if span.code {
        text = text.background_color(theme.code_bg);
    }
    text
}

/// Remove emoji sequence modifiers egui cannot shape: variation
/// selectors (U+FE0F/U+FE0E), ZWJ (U+200D, so family/profession
/// sequences show their component emoji side by side) and skin
/// tone modifiers (U+1F3FB–U+1F3FF, base emoji shows). Without
/// this they render as tofu boxes after the emoji.
fn strip_emoji_modifiers(text: &str) -> std::borrow::Cow<'_, str> {
    if !text
        .chars()
        .any(|c| matches!(c, '\u{fe0f}' | '\u{fe0e}' | '\u{200d}' | '\u{1f3fb}'..='\u{1f3ff}'))
    {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(
        text.chars()
            .filter(|c| {
                !matches!(c, '\u{fe0f}' | '\u{fe0e}' | '\u{200d}' | '\u{1f3fb}'..='\u{1f3ff}')
            })
            .collect(),
    )
}

/// Parse a validated CSS colour (from inline HTML style) into a
/// `Color32`: `#rgb`/`#rrggbb`(+alpha), `rgb()/rgba()`, and the
/// common colour keywords.
fn parse_css_color(value: &str) -> Option<Color32> {
    let v = value.trim().to_ascii_lowercase();
    if let Some(hex) = v.strip_prefix('#') {
        let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
        let bytes = hex.as_bytes();
        return match bytes.len() {
            3 | 4 => {
                let (r, g, b) = (digit(bytes[0])?, digit(bytes[1])?, digit(bytes[2])?);
                Some(Color32::from_rgb(r * 17, g * 17, b * 17))
            }
            6 | 8 => {
                let pair = |i: usize| {
                    u8::from_str_radix(std::str::from_utf8(&bytes[i..i + 2]).ok()?, 16).ok()
                };
                Some(Color32::from_rgb(pair(0)?, pair(2)?, pair(4)?))
            }
            _ => None,
        };
    }
    if v.starts_with("rgb") {
        let inner = v[v.find('(')? + 1..v.rfind(')')?].replace('/', ",");
        let parts: Vec<&str> = inner.split(',').map(|p| p.trim()).collect();
        if parts.len() >= 3 {
            let channel = |p: &str| -> Option<u8> {
                if let Some(pct) = p.strip_suffix('%') {
                    pct.parse::<f32>()
                        .ok()
                        .map(|f| (f * 255.0 / 100.0).round() as u8)
                } else {
                    p.parse::<f32>().ok().map(|f| f.round() as u8)
                }
            };
            return Some(Color32::from_rgb(
                channel(parts[0])?,
                channel(parts[1])?,
                channel(parts[2])?,
            ));
        }
        return None;
    }
    Some(match v.as_str() {
        "black" => Color32::BLACK,
        "white" => Color32::WHITE,
        "red" => Color32::from_rgb(255, 0, 0),
        "green" => Color32::from_rgb(0, 128, 0),
        "blue" => Color32::from_rgb(0, 0, 255),
        "yellow" => Color32::from_rgb(255, 255, 0),
        "orange" => Color32::from_rgb(255, 165, 0),
        "purple" => Color32::from_rgb(128, 0, 128),
        "pink" => Color32::from_rgb(255, 192, 203),
        "brown" => Color32::from_rgb(165, 42, 42),
        "gray" | "grey" => Color32::from_rgb(128, 128, 128),
        "silver" => Color32::from_rgb(192, 192, 192),
        "maroon" => Color32::from_rgb(128, 0, 0),
        "olive" => Color32::from_rgb(128, 128, 0),
        "lime" => Color32::from_rgb(0, 255, 0),
        "aqua" | "cyan" => Color32::from_rgb(0, 255, 255),
        "teal" => Color32::from_rgb(0, 128, 128),
        "navy" => Color32::from_rgb(0, 0, 128),
        "fuchsia" | "magenta" => Color32::from_rgb(255, 0, 255),
        "gold" => Color32::from_rgb(255, 215, 0),
        "coral" => Color32::from_rgb(255, 127, 80),
        "salmon" => Color32::from_rgb(250, 128, 114),
        "khaki" => Color32::from_rgb(240, 230, 140),
        "beige" => Color32::from_rgb(245, 245, 220),
        "ivory" => Color32::from_rgb(255, 255, 240),
        "turquoise" => Color32::from_rgb(64, 224, 208),
        "violet" => Color32::from_rgb(238, 130, 238),
        "indigo" => Color32::from_rgb(75, 0, 130),
        "crimson" => Color32::from_rgb(220, 20, 60),
        "tomato" => Color32::from_rgb(255, 99, 71),
        "skyblue" => Color32::from_rgb(135, 206, 235),
        "steelblue" => Color32::from_rgb(70, 130, 180),
        "seagreen" => Color32::from_rgb(46, 139, 87),
        "darkred" => Color32::from_rgb(139, 0, 0),
        "darkblue" => Color32::from_rgb(0, 0, 139),
        "darkgreen" => Color32::from_rgb(0, 100, 0),
        "darkgray" | "darkgrey" => Color32::from_rgb(169, 169, 169),
        "lightgray" | "lightgrey" => Color32::from_rgb(211, 211, 211),
        "lightblue" => Color32::from_rgb(173, 216, 230),
        "lightgreen" => Color32::from_rgb(144, 238, 144),
        "transparent" => return None,
        _ => return None,
    })
}

/// Spans of a paragraph/heading, honouring HTML block alignment
/// (`<div align="center">`, `text-align:…`).
fn render_aligned_spans(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    block: &Block,
    size: f32,
    strong: bool,
) {
    match block.align {
        Some(align @ (openmd_markdown::Align::Center | openmd_markdown::Align::Right)) => {
            // Measure the plain text to place a leading spacer
            // (the wrapped row itself always fills the width).
            // Exact for single-line blocks, approximate when the
            // text wraps.
            let text: String = block.spans.iter().map(|s| s.text.as_str()).collect();
            let family = if strong {
                crate::cjk_fonts::bold_family_of(&app.body_font_family())
            } else {
                app.body_font_family()
            };
            let text_w = ui.fonts(|f| {
                f.layout_no_wrap(text, FontId::new(size, family), Color32::WHITE)
                    .size()
                    .x
            });
            let avail = ui.available_width();
            let spacer = match align {
                openmd_markdown::Align::Center => ((avail - text_w) / 2.0).max(0.0),
                _ => (avail - text_w).max(0.0),
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(spacer);
                render_span_widgets(app, ui, &block.spans, size, strong);
            });
        }
        _ => render_spans(app, ui, &block.spans, size, strong),
    }
}

/// Footnote reference: superscript number, link-coloured, with
/// the definition as hover text; the click is routed by
/// coordinate in the block row (jump to the definition).
fn render_footnote_ref(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    span: &InlineSpan,
    label: &str,
    size: f32,
) {
    let small = (size * 0.72).max(8.0);
    let family = app.body_font_family();
    let w = ui.fonts(|f| {
        f.layout_no_wrap(
            span.text.clone(),
            FontId::new(small, family.clone()),
            Color32::WHITE,
        )
        .size()
        .x
    });
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(w.max(1.0) + 2.0, size), egui::Sense::hover());
    ui.painter().text(
        Pos2::new(rect.left() + 1.0, rect.top()),
        Align2::LEFT_TOP,
        &span.text,
        FontId::new(small, family.clone()),
        app.theme.link,
    );
    if app.sel_record {
        app.sel_segments.push(crate::docsel::TextSegment {
            rect,
            display: span.text.as_str().into(),
            logical: span.text.as_str().into(),
            font: FontId::new(small, family),
            italics: false,
            line_height: size,
            src: span.source_start..span.source_end,
        });
    }
    if let Some(fnote) = app.parsed.footnotes.iter().find(|f| f.label == label) {
        let tip: String = fnote.spans.iter().map(|s| s.text.as_str()).collect();
        if !tip.trim().is_empty() {
            resp.on_hover_text(tip);
        }
    }
    if let Some(bi) = app
        .parsed
        .blocks
        .iter()
        .position(|b| span.source_start >= b.source_start && span.source_start < b.source_end)
    {
        app.footnote_rects.push((bi, rect, label.to_string()));
    }
}

/// Wavy red underline colour for misspelled words (visible on both
/// light and dark themes).
const SPELL_UNDERLINE: Color32 = Color32::from_rgb(0xe5, 0x48, 0x4d);

/// A wavy underline from `x0` to `x1` at height `y`.
fn draw_wavy_underline(painter: &egui::Painter, y: f32, x0: f32, x1: f32, color: Color32) {
    if x1 <= x0 {
        return;
    }
    let mut points = vec![Pos2::new(x0, y)];
    let mut x = x0;
    let mut up = false;
    while x < x1 {
        let nx = (x + 2.5).min(x1);
        up = !up;
        points.push(Pos2::new(nx, y + if up { 1.5 } else { 0.0 }));
        x = nx;
    }
    painter.add(egui::Shape::line(points, egui::Stroke::new(1.0_f32, color)));
}

/// Render a plain-text span word by word so misspelled words can be
/// underlined (wavy red) and right-clicked for suggestions. Only used
/// when spellcheck is on; the normal path is untouched.
fn render_spellchecked_span(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    span: &InlineSpan,
    size: f32,
    strong: bool,
    theme: &crate::theme::ThemeTokens,
) {
    let tokens = crate::spell::word_tokens(&span.text);
    if tokens.is_empty() {
        let resp = ui.label(span_richtext(app, span, &span.text, size, strong, theme));
        record_span_segment(app, resp.rect, span, 0..span.text.len(), size, strong);
        return;
    }
    let mut cursor = 0;
    for (ws, we, word) in tokens {
        if ws > cursor {
            let resp = ui.label(span_richtext(
                app,
                span,
                &span.text[cursor..ws],
                size,
                strong,
                theme,
            ));
            record_span_segment(app, resp.rect, span, cursor..ws, size, strong);
        }
        let correct = app.spell_is_correct(word);
        let resp = ui.label(span_richtext(app, span, word, size, strong, theme));
        record_span_segment(app, resp.rect, span, ws..we, size, strong);
        if !correct {
            // Wavy underline under the word itself (not its trailing
            // space): measure the word's width in the label's font.
            let word_w = ui.fonts(|f| {
                f.layout_no_wrap(
                    word.to_string(),
                    FontId::new(size, app.body_font_family()),
                    Color32::WHITE,
                )
                .size()
                .x
            });
            let rect = resp.rect;
            draw_wavy_underline(
                ui.painter(),
                rect.bottom() - 1.0,
                rect.left(),
                (rect.left() + word_w).min(rect.right()),
                SPELL_UNDERLINE,
            );
            // Record the word's rect; the block row drives the
            // right-click menu (suggestions / Add to dictionary /
            // Ignore) from these, like the table menu.
            let word_rect = egui::Rect::from_min_max(
                rect.min,
                egui::pos2((rect.left() + word_w).min(rect.right()), rect.bottom()),
            );
            app.spell_word_rects.push((
                word_rect,
                word.to_string(),
                span.source_start + ws,
                span.source_start + we,
            ));
        }
        cursor = we;
    }
    if cursor < span.text.len() {
        let resp = ui.label(span_richtext(
            app,
            span,
            &span.text[cursor..],
            size,
            strong,
            theme,
        ));
        record_span_segment(app, resp.rect, span, cursor..span.text.len(), size, strong);
    }
}

/// Subscript / superscript span: small text painted low (sub) or high
/// (sup) inside a full line-height allocation, so it sits on the
/// surrounding text baseline.
fn render_subsup(app: &mut OpenMdApp, ui: &mut Ui, span: &InlineSpan, size: f32) {
    let small = (size * 0.72).max(8.0);
    let family = if span.bold {
        crate::cjk_fonts::bold_family_of(&app.body_font_family())
    } else {
        app.body_font_family()
    };
    let stripped = strip_emoji_modifiers(&span.text);
    let text = crate::shaping::shape_for_display(&stripped);
    let w = ui.fonts(|f| {
        f.layout_no_wrap(
            text.to_string(),
            FontId::new(small, family.clone()),
            Color32::WHITE,
        )
        .size()
        .x
    });
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w.max(1.0), size), egui::Sense::hover());
    let y = if span.sub {
        rect.bottom() - small * 1.15
    } else {
        rect.top()
    };
    let color = span
        .color
        .as_deref()
        .and_then(parse_css_color)
        .unwrap_or(app.theme.text);
    ui.painter().text(
        Pos2::new(rect.left(), y),
        Align2::LEFT_TOP,
        &text,
        FontId::new(small, family),
        color,
    );
    if app.sel_record {
        app.sel_segments.push(crate::docsel::TextSegment {
            rect,
            display: text.as_ref().into(),
            logical: span.text.as_str().into(),
            font: FontId::new(small, if span.bold {
                crate::cjk_fonts::bold_family_of(&app.body_font_family())
            } else {
                app.body_font_family()
            }),
            italics: span.italic,
            line_height: size,
            src: span.source_start..span.source_end,
        });
    }
}

/// Image block: local, remote (`http(s)` / `data:`) or failed.
///
/// Click once to select (corner resize handles appear); click the
/// selected image again to edit its source. Dragging a corner handle
/// resizes live and writes `{width=N}` back to the source on release;
/// a slider and `+`/`-` keys do the same while selected.
///
/// NOTE on clicks: the image widget's own click never fires — the block
/// row's interact (added after the image, same layer) is topmost for
/// clicks in egui's hit-testing, so the row gets every click on the
/// image. Clicks are therefore routed in `render_block_row`, which reads
/// the rects recorded here (`ImageCache::record_image_rect` and friends).
fn render_image(app: &mut OpenMdApp, ui: &mut Ui, img: &openmd_markdown::ImageRef, source_start: usize) {
    use crate::images::ImageState;
    let doc_dir = app.doc_dir();
    let root_url = app.parsed.front_matter.root_url.clone();
    // Selection + resize handles work in Preview and in the Split
    // preview pane (clicks there reach the image widget directly,
    // since the block row is not interactive in Split).
    let interactive = matches!(
        app.view,
        crate::app::ViewMode::Preview | crate::app::ViewMode::Split
    );
    let block_idx = app
        .parsed
        .source_map()
        .block_index_at_offset(source_start);
    let selected = interactive
        && block_idx
            .map(|bi| app.images.is_selected(bi, &img.url, source_start))
            .unwrap_or(false);

    match app
        .images
        .texture_for(ui.ctx(), doc_dir.as_deref(), root_url.as_deref(), &img.url)
    {
        ImageState::Ready { tex, natural } => {
            // Layout by natural size; texture may be 2x (SVG HiDPI).
            let mut size = natural;
            let max_w = (ui.available_width() - 16.0).max(80.0);
            let natural = size;
            let parsed_w = img
                .width
                .map(|w| w as f32)
                .or_else(|| img.width_pct.map(|p| max_w * p as f32 / 100.0))
                .or_else(|| img.zoom_pct.map(|z| size.x * z as f32 / 100.0))
                .unwrap_or(size.x);
            // Live width applies to the selected image only.
            let live_w = block_idx
                .and_then(|bi| app.images.live_width_for(bi, &img.url, source_start))
                .map(|w| w as f32);
            let target_w = live_w
                .unwrap_or(parsed_w)
                .clamp(16.0, max_w);
            size.y *= target_w / size.x;
            size.x = target_w;
            if let Some(h) = img.height {
                size.y = (h as f32).clamp(16.0, 480.0);
            } else if let Some(p) = img.height_pct {
                size.y = (natural.y * p as f32 / 100.0).clamp(16.0, 480.0);
            }
            if size.y > 480.0 {
                if img.height.is_none() && img.height_pct.is_none() {
                    size.x *= 480.0 / size.y;
                }
                size.y = 480.0;
            }
            let cur_w = size.x as u32;
            let resp = ui.add(egui::Image::new((tex.id(), size)).sense(egui::Sense::click()));
            let rect = resp.rect;
            // In Split there is no block-row overlay, so the image's own
            // click fires: select on first click, deselect on second.
            // (In Preview the row is topmost and routes clicks instead.)
            if interactive
                && app.view == crate::app::ViewMode::Split
                && resp.clicked()
            {
                if let Some(bi) = block_idx {
                    if app.images.is_selected(bi, &img.url, source_start) {
                        app.images.clear_selection();
                    } else {
                        app.images.select(bi, &img.url, source_start);
                    }
                }
            }
            // The commit landed: parsed width == live width, drop the
            // override so future external edits show through.
            if selected {
                app.images.clear_live_width_if(img.width);
            }
            if let Some(bi) = block_idx {
                app.images.record_image_rect(bi, &img.url, source_start, rect);
            }
            if selected {
                draw_image_selection(app, ui, rect, cur_w, block_idx, &img.url, source_start);
            } else if interactive
                && ui
                    .input(|i| i.pointer.hover_pos())
                    .is_some_and(|pos| rect.contains(pos))
            {
                // Hover affordance: accent outline + hand cursor
                // (the image's own hover never fires in Preview,
                // the block row is topmost).
                let accent = app.theme.accent;
                ui.painter().rect_stroke(
                    rect,
                    2.0,
                    egui::Stroke::new(
                        1.5_f32,
                        Color32::from_rgba_unmultiplied(
                            accent.r(),
                            accent.g(),
                            accent.b(),
                            170,
                        ),
                    ),
                    egui::StrokeKind::Inside,
                );
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            // (No hover width buttons here: hover never reaches the image
            // either — the row is topmost for that too. Width controls
            // live in the selection UI below.)
        }
        ImageState::Loading => {
            ui.label(
                RichText::new(app.tf("render.img_loading", &[&img.alt]))
                    .color(app.theme.muted)
                    .italics(),
            );
        }
        ImageState::Retrying { attempts } => {
            // Backoff between automatic retries: say the load failed
            // and a retry is coming, not "loading".
            ui.label(
                RichText::new(format!(
                    "{} ({}/{})",
                    app.tf("render.img_retrying", &[&img.alt]),
                    attempts,
                    crate::images::MAX_REMOTE_ATTEMPTS
                ))
                    .color(app.theme.muted)
                    .italics(),
            );
        }
        ImageState::Failed { reason } => {
            // Final failure: placeholder (with the reason when the
            // download produced one, e.g. the size cap) plus a manual
            // retry button. In Preview the block row is topmost for
            // clicks, so the button rect is recorded and the row
            // routes the click; in Split the button sees it directly.
            let label = match &reason {
                Some(reason) => format!(
                    "{} ({})",
                    app.tf("render.img_unavailable", &[&img.alt]),
                    reason
                ),
                None => app.tf("render.img_unavailable", &[&img.alt]),
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).color(app.theme.muted).italics());
                let btn = ui.small_button(app.t("render.img_retry"));
                if let Some(bi) = block_idx {
                    app.images.record_retry_rect(bi, &img.url, btn.rect);
                }
                if btn.clicked() {
                    let doc_dir = app.doc_dir();
                    let root_url = app.parsed.front_matter.root_url.clone();
                    app.images
                        .retry_image(doc_dir.as_deref(), root_url.as_deref(), &img.url);
                    ui.ctx().request_repaint();
                }
            });
        }
    }
}

/// Selection outline, four corner resize handles, live width readout,
/// slider and keyboard resizing for the selected image.
///
/// Handles are 10 px squares tucked inside the corners (so they stay
/// inside the scroll clip rect). A drag anchors on the pointer x and
/// the width at grab time, resizes live, and commits `{width=N}` to the
/// source only on release — no reparse storm while dragging.
fn draw_image_selection(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    rect: egui::Rect,
    cur_w: u32,
    block_idx: Option<usize>,
    url: &str,
    source_start: usize,
) {
    use crate::images::clamp_image_width;
    let accent = app.theme.accent;
    let painter = ui.painter();
    painter.rect_stroke(rect, 0.0_f32, egui::Stroke::new(1.5_f32, accent), egui::StrokeKind::Middle);
    // Corner handles: (dx, dy, is_left_handle).
    const HS: f32 = 10.0;
    let corners = [
        (rect.left(), rect.top(), true),
        (rect.right() - HS, rect.top(), false),
        (rect.left(), rect.bottom() - HS, true),
        (rect.right() - HS, rect.bottom() - HS, false),
    ];
    for (i, (x, y, left)) in corners.iter().enumerate() {
        let hrect = egui::Rect::from_min_size(egui::pos2(*x, *y), egui::vec2(HS, HS));
        painter.rect_filled(hrect, 1.0, accent);
        painter.rect_stroke(hrect, 1.0_f32, egui::Stroke::new(1.0_f32, egui::Color32::WHITE), egui::StrokeKind::Middle);
        if let Some(bi) = block_idx {
            app.images.record_handle_rect(bi, hrect);
        }
        let id = egui::Id::new(("img-resize", block_idx.unwrap_or(usize::MAX), i));
        let hresp = ui.interact(hrect, id, egui::Sense::drag());
        if hresp.drag_started() {
            if let Some(pos) = hresp.interact_pointer_pos() {
                app.images.begin_resize(pos.x, cur_w, *left);
            }
        }
        if hresp.dragged() {
            if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                app.images.resize_to_pointer(pos.x);
            }
        }
        if hresp.drag_stopped() {
            if let Some(w) = app.images.end_resize() {
                if let Some(bi) = block_idx {
                    if !app.set_image_width(bi, url, source_start, w) { app.images.clear_live_width(); }
                }
            }
        }
    }
    // Live width readout while dragging.
    if app.images.resizing() {
        if let Some(w) = app.images.live_width() {
            let text = format!("{} px", w);
            let font = egui::FontId::proportional(12.0);
            let galley = ui.fonts(|f| f.layout_no_wrap(text.clone(), font.clone(), egui::Color32::WHITE));
            let bg = egui::Rect::from_min_size(
                egui::pos2(rect.right() - galley.size().x - 12.0, rect.top() + 4.0),
                egui::vec2(galley.size().x + 12.0, galley.size().y + 6.0),
            );
            painter.rect_filled(bg, 3.0, egui::Color32::from_black_alpha(180));
            painter.text(
                egui::pos2(bg.center().x, bg.center().y),
                egui::Align2::CENTER_CENTER,
                text,
                font,
                egui::Color32::WHITE,
            );
        }
    }
    // Slider + keyboard resize while selected. Force a line break first:
    // the image lives in a horizontal_wrapped row, and the slider belongs
    // on its own line underneath, not squeezed beside the image.
    ui.end_row();
    let row_resp = ui.horizontal(|ui| {
        ui.label(RichText::new(app.t("render.width")).small().color(app.theme.muted));
        let mut w = app.images.live_width().unwrap_or(cur_w);
        let slider = ui.add(
            egui::Slider::new(&mut w, crate::images::MIN_IMAGE_WIDTH..=crate::images::MAX_IMAGE_WIDTH)
                .text("px"),
        );
        if slider.changed() {
            app.images.set_live_width(w);
        }
        if slider.drag_stopped() {
            if let Some(fw) = app.images.take_live_width() {
                if let Some(bi) = block_idx {
                    if !app.set_image_width(bi, url, source_start, fw) { app.images.clear_live_width(); }
                }
            }
        }
    });
    if let Some(bi) = block_idx {
        app.images.record_controls_rect(bi, row_resp.response.rect);
    }
    // Keyboard: +/- in 10 px steps, Escape deselects. Gated on no text
    // field wanting the keyboard, so typing elsewhere is unaffected.
    if !ui.ctx().wants_keyboard_input() {
        let step: i32 = if ui.input(|i| i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals)) {
            10
        } else if ui.input(|i| i.key_pressed(egui::Key::Minus)) {
            -10
        } else {
            0
        };
        if step != 0 {
            if let Some(bi) = block_idx {
                let next = clamp_image_width((cur_w as i32 + step).max(0) as u32);
                app.images.set_live_width(next);
                if !app.set_image_width(bi, url, source_start, next) { app.images.clear_live_width(); }
            }
        }
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            app.images.clear_selection();
        }
    }
}

/// Search segments for raw-text blocks (code runs, YAML, HTML):
/// occurrences of the query in `text`, current when the current
/// match overlaps `block` and this is the nearest occurrence.
fn raw_search_segments(
    text: &str,
    block: &Block,
    search: &crate::search::SearchState,
) -> Vec<SearchSegment> {
    let whole = vec![(0..text.len(), None)];
    if !search.open || search.query.is_empty() {
        return whole;
    }
    // No match inside this block: skip the per-frame rescan of
    // its (possibly huge) raw text entirely.
    if !search.matches.is_empty()
        && !search.has_match_in(block.source_start, block.source_end)
    {
        return whole;
    }
    let occurrences =
        crate::util::find_matches_case(text, &search.query, search.case_sensitive);
    if occurrences.is_empty() {
        return whole;
    }
    let current_occ = search.current_match().and_then(|(cs, ce)| {
        if ce <= block.source_start || cs >= block.source_end {
            return None;
        }
        // Estimate this text's source offset inside the block.
        let base = block.source.find(text).map(|i| block.source_start + i);
        occurrences
            .iter()
            .enumerate()
            .min_by_key(|(_, (os, _))| match base {
                Some(b) => ((b + os) as i64 - cs as i64).abs(),
                None => *os as i64,
            })
            .map(|(i, _)| i)
    });
    let mut out: Vec<SearchSegment> = Vec::new();
    let mut cursor = 0usize;
    for (i, (os, oe)) in occurrences.into_iter().enumerate() {
        if os > cursor {
            out.push((cursor..os, None));
        }
        out.push((os..oe, Some(Some(i) == current_occ)));
        cursor = oe;
    }
    if cursor < text.len() {
        out.push((cursor..text.len(), None));
    }
    out
}

/// In-progress code-block language edit (the floating label input
/// has focus). Kept in egui temp data so `render_code` needs no
/// extra app state; at most one block is edited at a time.
#[derive(Clone)]
struct CodeLangEdit {
    idx: usize,
    source_start: usize,
    buf: String,
    /// Keyboard-selected suggestion (arrow keys), if any.
    selected: Option<usize>,
}

/// Normalise a typed language label: trimmed, empty means plain
/// text (clears the fence info string). `None` for input that
/// cannot be a fence language (whitespace, backticks, …) — the
/// edit is then cancelled instead of writing garbage to the fence.
fn normalize_code_lang_input(input: &str) -> Option<String> {
    let lang = input.trim();
    if lang.is_empty() {
        return Some("text".to_string());
    }
    if lang
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '#' | '-' | '_' | '.'))
    {
        Some(lang.to_string())
    } else {
        None
    }
}

/// Language suggestions for the floating label input: prefix
/// matches first, then substring matches, case-insensitive.
/// An empty query offers the full list (browse like the old
/// combo box did).
fn code_lang_suggestions(query: &str) -> Vec<&'static str> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return CODE_LANGUAGES.to_vec();
    }
    let mut prefix: Vec<&str> = Vec::new();
    let mut substring: Vec<&str> = Vec::new();
    for lang in CODE_LANGUAGES {
        if lang.starts_with(&q) {
            prefix.push(lang);
        } else if lang.contains(&q) {
            substring.push(lang);
        }
    }
    prefix.extend(substring);
    prefix
}

fn render_code(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    block: &Block,
    lang: Option<&str>,
    idx: usize,
    interactive: bool,
) {
    let theme = app.theme.clone();
    let inner: String = if block.source.trim_start().starts_with("<pre")
        && block.source.trim_end().ends_with("</pre>")
    {
        // HTML <pre> block: display its text, not the markup.
        let src = block.source.trim();
        let after_open = src.find('>').map(|i| &src[i + 1..]).unwrap_or(src);
        let body = after_open
            .strip_suffix("</pre>")
            .unwrap_or(after_open)
            .trim_matches('\n');
        let body = body
            .strip_prefix("<code>")
            .and_then(|b| b.strip_suffix("</code>"))
            .unwrap_or(body);
        body.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&amp;", "&")
    } else {
        // Strip container prefixes (`> ` in quotes/callouts, list
        // indent) and the fences, like HTML/PDF export — rendering
        // the raw source leaked `>` garble for quoted code.
        openmd_markdown::code_block_content(block)
    };
    let lang_name = lang.unwrap_or("text");
    let fold_key = OpenMdApp::table_key(&block.source);
    let folded = app.code_folded.contains(&fold_key);

    // Typora shows no permanent code-block header: the language
    // label floats below the block's bottom-right corner only
    // while the block is active (cursor inside it there; here
    // the rendered block has no cursor, so hover / focus-block /
    // label-editing count as active) and vanishes when it is not.
    // Fold + copy live in the same floating bar — one entrance,
    // no layout space reserved, so blocks never jump.
    let ctx = ui.ctx().clone();
    let rect_id = egui::Id::new(("code-block-rect", idx));
    let edit_id = egui::Id::new("code-lang-edit");
    let mut lang_edit: Option<CodeLangEdit> =
        ctx.data_mut(|d| d.get_temp::<Option<CodeLangEdit>>(edit_id).flatten());
    if lang_edit
        .as_ref()
        .is_some_and(|e| e.idx == idx && e.source_start != block.source_start)
    {
        // Stale edit for a different block that reused this index.
        lang_edit = None;
        ctx.data_mut(|d| d.insert_temp(edit_id, None::<CodeLangEdit>));
    }
    let editing_this = lang_edit.as_ref().is_some_and(|e| e.idx == idx);
    let hovered = interactive
        && ctx
            .data_mut(|d| d.get_temp::<(usize, egui::Rect)>(rect_id))
            .is_some_and(|(start, rect)| {
                start == block.source_start
                    && ui.input(|i| i.pointer.hover_pos()).is_some_and(|pos| {
                        // Include the floating bar below the block so
                        // moving onto the label keeps it visible.
                        egui::Rect::from_min_max(
                            rect.min,
                            egui::pos2(rect.max.x, rect.max.y + 36.0),
                        )
                        .contains(pos)
                    })
            });
    let active = interactive
        && (hovered || editing_this || app.focus_block == Some(idx));
    // Short fade-in like Typora's label appearing; hiding is
    // immediate (measured: gone within a frame or two of blur),
    // which also avoids ghost clicks on a fading-out bar.
    let opacity = ctx.animate_bool_with_time(
        egui::Id::new(("code-controls-fade", idx)),
        active,
        0.12,
    );

    let frame_resp = egui::Frame::new()
        .fill(theme.code_bg)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            // Span the content column like Typora (the old header
            // row used to stretch the block; without it the frame
            // would shrink to the longest line).
            ui.set_min_width(ui.available_width());
            if folded {
                let n = inner.lines().count();
                ui.label(
                    RichText::new(app.tf("render.code_folded", &[&n.to_string()]))
                        .small()
                        .color(theme.muted),
                );
                return;
            }
            // Tabs render at the configured tab width (copy keeps
            // the original).
            let display_inner: std::borrow::Cow<'_, str> = if inner.contains('\t') {
                std::borrow::Cow::Owned(
                    inner.replace('\t', &" ".repeat(app.config.tab_width.max(1) as usize)),
                )
            } else {
                std::borrow::Cow::Borrowed(&inner)
            };
            let lines = highlight(app, lang_name, &display_inner);
            let font = FontId::monospace((app.font_size() - 1.0) * app.zoom);
            // Source offset of the first code line, for selection
            // geometry (exact for fenced blocks; approximate for
            // indented/quoted code whose content was dedented).
            let content_offset = if inner.trim().is_empty() {
                0
            } else {
                crate::docsel::code_content_offset(&block.source, &inner)
            };
            let mut line_src = block.source_start + content_offset;
            // Code lines use their own pitch (~1.45, Typora),
            // not the body line-height setting (default 1.6).
            ui.spacing_mut().item_spacing.y = 0.0;
            for (n, runs) in lines.iter().enumerate() {
                let line_len: usize = runs
                    .iter()
                    .map(|(_, t)| t.trim_end_matches('\n').len())
                    .sum();
                let this_line_src = line_src;
                // Advance by the actual terminator in the source
                // (CRLF is 2 bytes; assuming LF drifted the
                // selection offsets one byte per line, I7).
                line_src += line_len
                    + crate::docsel::line_terminator_len(
                        &app.text,
                        line_src + line_len,
                    )
                    .max(1);
                let font = font.clone();
                ui.horizontal(|ui| {
                    if app.config.code_line_numbers {
                        ui.label(
                            RichText::new(format!("{:>3} ", n + 1))
                                .font(font.clone())
                                .line_height(Some(font.size * 1.45))
                                .color(theme.muted),
                        );
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let mut run_offset = 0usize;
                        for (color, text) in runs {
                            // Highlight runs keep the line's
                            // trailing newline, which made every
                            // code line take two rows (double
                            // spacing); strip it for display.
                            let text = text.trim_end_matches('\n');
                            for (range, is_match) in
                                raw_search_segments(text, block, &app.search)
                            {
                                let mut rt = RichText::new(&text[range.clone()])
                                    .font(font.clone())
                                    .line_height(Some(font.size * 1.45))
                                    .color(*color);
                                if let Some(is_current) = is_match {
                                    let (bg, fg) = match_colors(is_current);
                                    rt = rt.background_color(bg).color(fg);
                                    if is_current {
                                        rt = rt.strong();
                                    }
                                }
                                let resp = ui.label(rt);
                                record_raw_segment(
                                    app,
                                    resp.rect,
                                    &text[range.clone()],
                                    (this_line_src + run_offset + range.start)
                                        ..(this_line_src + run_offset + range.end),
                                    font.clone(),
                                    font.size * 1.45,
                                );
                            }
                            run_offset += text.len();
                        }
                    });
                });
            }
            if lines.is_empty() {
                ui.label(RichText::new("").font(font));
            }
        });
    let block_rect = frame_resp.response.rect;
    // Reserve the floating bar's height below the block at all
    // times: the bar (fold/copy/language) then sits in this
    // margin instead of covering the next paragraph's text, and
    // showing/hiding it never shifts the document.
    ui.add_space(24.0);
    if interactive {
        ctx.data_mut(|d| {
            d.insert_temp(rect_id, (block.source_start, block_rect));
        });
    }
    if !active || opacity <= 0.01 {
        return;
    }
    // Do not float the bar over whatever is outside the document
    // viewport (status bar / toolbar) when the block's bottom is
    // scrolled out of view.
    let clip = ui.clip_rect();
    if block_rect.max.y + 2.0 > clip.max.y || block_rect.max.y < clip.min.y {
        return;
    }

    let rewritable = crate::util::rewrite_fence_lang_at(
        &app.text,
        block.source_start,
        block.source_end,
        lang_name,
    )
    .is_some();
    let overlay_id = egui::Id::new(("code-overlay-rect", idx));
    let suggest_id = egui::Id::new(("code-suggest-rect", idx));
    // A press on the bar must not also open the next block's
    // source editor (the bar floats over its row). The row's
    // `clicked()` fires on the release frame, a frame after the
    // press that focused the label input, so remember the press
    // in temp data until the release has been seen.
    let pressed_id = egui::Id::new(("code-bar-pressed", idx));
    let (primary_pressed, primary_down, primary_released, pointer_pos) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.pointer.primary_released(),
            i.pointer.interact_pos(),
        )
    });
    let mut bar_pressed = ctx
        .data_mut(|d| d.get_temp::<bool>(pressed_id))
        .unwrap_or(false);
    if primary_pressed {
        if let Some(pos) = pointer_pos {
            let on_bar = ctx
                .data_mut(|d| d.get_temp::<egui::Rect>(overlay_id))
                .is_some_and(|r| r.contains(pos));
            if on_bar {
                bar_pressed = true;
            }
        }
    }
    if bar_pressed {
        app.inner_click = true;
        if primary_released || (!primary_down && !primary_pressed) {
            bar_pressed = false;
        }
    }
    ctx.data_mut(|d| d.insert_temp(pressed_id, bar_pressed));

    let mut commit: Option<String> = None;
    let mut cancel_edit = false;
    // The Area's own response rect is pivot-anchored and does not
    // match the painted bar; capture the frame rect instead.
    let mut bar_rect = egui::Rect::NOTHING;
    egui::Area::new(egui::Id::new(("code-controls", idx)))
        // Middle, not Foreground: the bar must not cover modal
        // windows (settings) opened above the document.
        .order(egui::Order::Middle)
        .pivot(Align2::RIGHT_TOP)
        .fixed_pos(egui::pos2(block_rect.max.x, block_rect.max.y + 2.0))
        .show(&ctx, |ui| {
            ui.set_opacity(opacity);
            bar_rect = egui::Frame::new()
                .fill(theme.panel)
                .stroke(egui::Stroke::new(1.0_f32, theme.border))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(4, 3))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        // ASCII arrows: the triangle glyphs are
                        // missing from some bundled font subsets
                        // and rendered as tofu boxes.
                        let arrow = if folded { ">" } else { "v" };
                        if ui
                            .small_button(arrow)
                            .on_hover_text(app.t(if folded {
                                "render.code_unfold"
                            } else {
                                "render.code_fold"
                            }))
                            .clicked()
                        {
                            app.inner_click = true;
                            if folded {
                                app.code_folded.remove(&fold_key);
                            } else {
                                app.code_folded.insert(fold_key);
                            }
                        }
                        if ui.small_button(app.t("render.copy")).clicked() {
                            app.inner_click = true;
                            app.copy_text_to_clipboard(&inner);
                        }
                        if rewritable {
                            let mut buf = match &lang_edit {
                                Some(e) if e.idx == idx => e.buf.clone(),
                                _ if lang_name == "text" => String::new(),
                                _ => lang_name.to_string(),
                            };
                            let resp = egui::TextEdit::singleline(&mut buf)
                                .id(egui::Id::new(("code-lang-input", idx)))
                                .desired_width(140.0)
                                .horizontal_align(egui::Align::Center)
                                .font(FontId::monospace(12.0))
                                .hint_text(
                                    RichText::new("text").color(theme.muted),
                                )
                                .show(ui)
                                .response;
                            app.register_other_text_field(
                                resp.id,
                                crate::app::TextFieldOwner::CodeLang,
                            );
                            if resp.gained_focus() || resp.clicked() {
                                app.inner_click = true;
                            }
                            if resp.has_focus() {
                                // Typing in the label: keep the edit
                                // state (and the bar) alive.
                                let state = CodeLangEdit {
                                    idx,
                                    source_start: block.source_start,
                                    buf: buf.clone(),
                                    selected: lang_edit
                                        .as_ref()
                                        .filter(|e| e.buf == buf)
                                        .and_then(|e| e.selected),
                                };
                                ctx.data_mut(|d| {
                                    d.insert_temp(edit_id, Some(state));
                                });
                                lang_edit = Some(CodeLangEdit {
                                    idx,
                                    source_start: block.source_start,
                                    selected: lang_edit
                                        .as_ref()
                                        .filter(|e| e.buf == buf)
                                        .and_then(|e| e.selected),
                                    buf,
                                });
                            } else if resp.lost_focus() && editing_this {
                                let escape =
                                    ui.input(|i| i.key_pressed(egui::Key::Escape));
                                // Clicking a suggestion also drops
                                // focus; let the suggestion commit
                                // instead of the half-typed text.
                                let on_suggestions = ui
                                    .input(|i| i.pointer.interact_pos())
                                    .is_some_and(|pos| {
                                        ctx.data_mut(|d| {
                                            d.get_temp::<egui::Rect>(suggest_id)
                                        })
                                        .is_some_and(|r| r.contains(pos))
                                    });
                                if escape {
                                    cancel_edit = true;
                                } else if !on_suggestions {
                                    // Enter and blur both commit,
                                    // like Typora.
                                    if let Some(e) = &lang_edit {
                                        commit = Some(e.buf.clone());
                                    }
                                }
                            }
                        } else {
                            // Indented / HTML code: the language
                            // cannot be rewritten, show it read-only.
                            ui.label(
                                RichText::new(lang_name)
                                    .small()
                                    .color(theme.muted)
                                    .monospace(),
                            );
                        }
                    });
                    // Autocomplete under the input while editing,
                    // filtered by what was typed (Typora-style).
                    if editing_this && !cancel_edit {
                        if let Some(edit) = &lang_edit.clone() {
                            let suggestions = code_lang_suggestions(&edit.buf);
                            // Keyboard completion: arrows move the
                            // selection, Enter/Tab commit it.
                            let mut selected = edit.selected;
                            let (down, up, enter, tab) = ui.input(|i| {
                                (
                                    i.key_pressed(egui::Key::ArrowDown),
                                    i.key_pressed(egui::Key::ArrowUp),
                                    i.key_pressed(egui::Key::Enter),
                                    i.key_pressed(egui::Key::Tab),
                                )
                            });
                            if !suggestions.is_empty() && (down || up) {
                                selected = Some(match (selected, down) {
                                    (None, true) => 0,
                                    (None, false) => suggestions.len() - 1,
                                    (Some(i), true) => {
                                        (i + 1).min(suggestions.len() - 1)
                                    }
                                    (Some(0), false) => 0,
                                    (Some(i), false) => i - 1,
                                });
                                ui.ctx().input_mut(|i| {
                                    i.consume_key(
                                        egui::Modifiers::NONE,
                                        egui::Key::ArrowDown,
                                    );
                                    i.consume_key(
                                        egui::Modifiers::NONE,
                                        egui::Key::ArrowUp,
                                    );
                                });
                                let mut state = edit.clone();
                                state.selected = selected;
                                ctx.data_mut(|d| {
                                    d.insert_temp(edit_id, Some(state));
                                });
                            }
                            if (enter || tab) && selected.is_some() {
                                if let Some(lang) =
                                    selected.and_then(|i| suggestions.get(i))
                                {
                                    commit = Some(lang.to_string());
                                }
                            }
                            if !suggestions.is_empty() {
                                // Capture the buttons' union rect:
                                // the layout response rect does not
                                // match the painted list, and the
                                // lost-focus check above needs the
                                // real rect to defer to a click here.
                                let mut suggest_rect = egui::Rect::NOTHING;
                                ui.with_layout(
                                    egui::Layout::top_down(egui::Align::Max),
                                    |ui| {
                                        egui::ScrollArea::vertical()
                                            .id_salt(("code-lang-suggest", idx))
                                            .max_height(168.0)
                                            .show(ui, |ui| {
                                                for (si, lang) in
                                                    suggestions.iter().enumerate()
                                                {
                                                    let lang = *lang;
                                                    let btn = ui.add_sized(
                                                        [140.0, 20.0],
                                                        egui::Button::new(
                                                            RichText::new(lang)
                                                                .small()
                                                                .monospace(),
                                                        )
                                                        .frame(selected == Some(si))
                                                        .fill(
                                                            if selected == Some(si) {
                                                                theme.panel_alt
                                                            } else {
                                                                Color32::TRANSPARENT
                                                            },
                                                        ),
                                                    );
                                                    suggest_rect =
                                                        suggest_rect.union(btn.rect);
                                                    if btn.clicked() {
                                                        app.inner_click = true;
                                                        commit =
                                                            Some(lang.to_string());
                                                    }
                                                }
                                            });
                                    },
                                );
                                ctx.data_mut(|d| {
                                    d.insert_temp(suggest_id, suggest_rect);
                                });
                            }
                        }
                    }
                })
                .response
                .rect;
        });
    ctx.data_mut(|d| {
        d.insert_temp(overlay_id, bar_rect);
    });
    if cancel_edit {
        ctx.data_mut(|d| d.insert_temp(edit_id, None::<CodeLangEdit>));
    } else if let Some(typed) = commit {
        ctx.data_mut(|d| d.insert_temp(edit_id, None::<CodeLangEdit>));
        if let Some(new_lang) = normalize_code_lang_input(&typed) {
            if new_lang != lang_name {
                app.inner_click = true;
                // Rewrites the fence and re-parses; the highlight
                // cache is keyed by language, so the block
                // re-highlights in the new language.
                app.set_code_language_at(block.source_start, block.source_end, &new_lang);
            }
        }
    }
}

/// Per-instance table key: two tables with identical source must
/// not share layout/hover state (the source-only key made both
/// tables show handles and menus for each other). Column widths
/// stay keyed by source alone in `table_col_widths`, so the
/// edit-time width migration in app.rs keeps working.
fn table_inst_key(block: &Block) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    block.source.hash(&mut h);
    block.source_start.hash(&mut h);
    h.finish()
}

/// Column count of a table: the widest row, not the header.
/// Ragged HTML tables can have body rows wider than the first
/// row; those extra cells must still render (short rows are
/// padded with empty cells by the renderer).
fn table_ncols(block: &Block) -> usize {
    block.rows.iter().map(|r| r.len()).max().unwrap_or(0)
}

/// Preferred minimum column width when distributing natural
/// widths, and the hard minimum a column-border drag may shrink
/// a column to. When even the hard minimum cannot fit (very many
/// columns), columns compress below it so the table always fits
/// the content column instead of overflowing the window.
const TABLE_COL_PREFERRED_MIN: f32 = 48.0;
const TABLE_COL_HARD_MIN: f32 = 24.0;

/// Scale natural column widths to fill `target` exactly,
/// proportionally, respecting `preferred_min` per column where
/// it fits. The result always sums to `target` (within float
/// error): when `preferred_min * n > target` the floor drops to
/// `target / n`, so a 20-column table compresses into the
/// content column rather than spilling past the window edge.
/// (The old code clamped every column to 48px and absorbed the
/// residual into the single widest column, so the sum stayed
/// well above target for many-column tables.)
fn distribute_widths(natural: &[f32], target: f32) -> Vec<f32> {
    distribute_widths_with_floor(natural, target, TABLE_COL_PREFERRED_MIN)
}

fn distribute_widths_with_floor(natural: &[f32], target: f32, preferred_min: f32) -> Vec<f32> {
    let n = natural.len();
    if n == 0 || target <= 0.0 || !target.is_finite() {
        return natural.to_vec();
    }
    let floor = preferred_min.min(target / n as f32).max(0.0);
    // Sanitize: non-finite / negative natural widths count as 0.
    let natural: Vec<f32> = natural
        .iter()
        .map(|w| if w.is_finite() { w.max(0.0) } else { 0.0 })
        .collect();
    // Water-filling: hand out `target` proportionally; columns
    // that would fall below the floor are pinned to it and the
    // remainder is redistributed among the rest. Terminates
    // because each pass pins at least one more column, and
    // floor * n <= target guarantees the remainder stays >= 0.
    let mut widths = vec![0.0f32; n];
    let mut pinned = vec![false; n];
    let mut remaining = target;
    loop {
        let open: Vec<usize> = (0..n).filter(|&i| !pinned[i]).collect();
        if open.is_empty() {
            break;
        }
        let open_total: f32 = open.iter().map(|&i| natural[i]).sum();
        let share = |i: usize| -> f32 {
            if open_total > 0.0 {
                remaining * natural[i] / open_total
            } else {
                remaining / open.len() as f32
            }
        };
        let below: Vec<usize> = open.iter().copied().filter(|&i| share(i) < floor).collect();
        if below.is_empty() {
            for &i in &open {
                widths[i] = share(i);
            }
            break;
        }
        for i in below {
            widths[i] = floor;
            pinned[i] = true;
            remaining -= floor;
        }
    }
    // Absorb float dust into the widest column so the sum is
    // exact; the adjustment is sub-pixel and cannot push a
    // column below the floor in any visible way.
    let residual = target - widths.iter().sum::<f32>();
    if residual != 0.0 {
        if let Some((i, _)) = widths
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
        {
            widths[i] = (widths[i] + residual).max(0.0);
        }
    }
    widths
}

/// Clamp a column-border drag delta so neither neighbour drops
/// below the hard minimum. Columns already below it (compressed
/// many-column tables, or the old residual absorption leaving a
/// 40px column next to a 48px floor) must not invert the clamp
/// range — `f32::clamp` panics when min > max — so the upper
/// bound is raised to at least the lower bound.
fn col_drag_dx(widths: &[f32], ci: usize, drag_dx: f32) -> f32 {
    if ci + 1 >= widths.len() || !drag_dx.is_finite() {
        return 0.0;
    }
    let lo = TABLE_COL_HARD_MIN - widths[ci];
    let hi = (widths[ci + 1] - TABLE_COL_HARD_MIN).max(lo);
    drag_dx.clamp(lo, hi).clamp(-200.0, 200.0)
}

/// Column widths for a table, distributed to fill the available
/// content width (Typora tables span the column). A stored drag
/// override keeps its proportions and is rescaled to the current
/// width, so resizing the window keeps the table full-width.
/// Minimum column width before a table stops compressing and
/// scrolls horizontally instead (20 columns used to crush every
/// header to "C…").
const TABLE_COL_SCROLL_MIN: f32 = 72.0;

fn table_column_widths(app: &mut OpenMdApp, ui: &mut Ui, block: &Block) -> Vec<f32> {
    let key = OpenMdApp::table_width_key(block);
    let ncols = table_ncols(block);
    if ncols == 0 {
        return Vec::new();
    }
    let grip_w = 14.0f32;
    let sep_w = 6.0f32;
    let avail = (ui.available_width() - grip_w - sep_w * (ncols - 1) as f32).max(80.0);
    // Overflow: keep every column at least TABLE_COL_SCROLL_MIN
    // and let the horizontal scroll area reveal the rest.
    let target = avail.max(ncols as f32 * TABLE_COL_SCROLL_MIN);
    let overflow = target > avail + 0.5;
    if let Some(w) = app.table_col_widths.get(&key) {
        if w.len() == ncols {
            // Stored proportions (possibly from a drag below the
            // preferred floor) rescale with only the hard floor,
            // so a dragged-narrow column is not pushed back to
            // 48px on the next frame, and a window resize always
            // reclaims/grows the full target width.
            let floor = if overflow {
                TABLE_COL_SCROLL_MIN
            } else {
                TABLE_COL_HARD_MIN
            };
            let widths = distribute_widths_with_floor(w, target, floor);
            app.table_col_widths.insert(key, widths.clone());
            return widths;
        }
    }
    let size = (app.font_size() - 1.0) * app.zoom;
    let font = egui::FontId::proportional(size);
    // Natural width: widest cell text + cell padding (10px a side).
    let mut natural = vec![64.0f32; ncols];
    for row in &block.rows {
        for (ci, cell) in row.iter().enumerate() {
            debug_assert!(ci < ncols);
            let text: String = cell.iter().map(|s| s.text.as_str()).collect();
            let w = ui
                .fonts(|f| f.layout_no_wrap(text, font.clone(), app.theme.text))
                .size()
                .x
                * 1.08
                + 24.0;
            natural[ci] = natural[ci].max(w.min(420.0));
        }
    }
    let widths = if overflow {
        distribute_widths_with_floor(&natural, target, TABLE_COL_SCROLL_MIN)
    } else {
        distribute_widths(&natural, target)
    };
    if app.table_col_widths.len() > 50 {
        app.table_col_widths.clear();
    }
    app.table_col_widths.insert(key, widths.clone());
    widths
}

/// Drop target for a row/column drag: given the rects along one axis,
/// the pointer coordinate and the dragged index, return the final
/// index `to` (in the list without the dragged item) and the screen
/// position of the insertion line. `None` means "no move".
fn drop_target(rects: &[egui::Rect], pos: f32, from: usize, horizontal: bool) -> Option<(usize, f32)> {
    let n = rects.len();
    if n == 0 || from >= n {
        return None;
    }
    let range = |r: &egui::Rect| -> (f32, f32) {
        if horizontal {
            (r.min.x, r.max.x)
        } else {
            (r.min.y, r.max.y)
        }
    };
    // Index (in the current list) before which the dragged item goes.
    let mut insert_before: Option<usize> = None;
    for (i, r) in rects.iter().enumerate() {
        let (lo, hi) = range(r);
        if pos < lo {
            insert_before = Some(i);
            break;
        }
        if pos <= hi {
            let mid = (lo + hi) / 2.0;
            insert_before = Some(if pos <= mid { i } else { i + 1 });
            break;
        }
    }
    let insert_before = insert_before.unwrap_or(n);
    let line = if insert_before < n {
        range(&rects[insert_before]).0
    } else {
        range(&rects[n - 1]).1
    };
    // Convert to the final index in the list without the dragged item.
    let to = if insert_before <= from {
        insert_before
    } else {
        insert_before - 1
    };
    if to == from {
        return None;
    }
    Some((to, line))
}

/// Which cell a screen point is over in a rendered table, from the
/// recorded layout: (body row, column). Row is None over the header,
/// column is None over the grip column (x < the first column).
fn table_cell_at(layout: &TableLayout, pos: egui::Pos2) -> (Option<usize>, Option<usize>) {
    let col = layout
        .col_rects
        .iter()
        .position(|r| pos.x >= r.min.x && pos.x <= r.max.x);
    if layout.row_rects.is_empty() {
        return (None, col);
    }
    if pos.y >= layout.row_rects[0].min.y && pos.y <= layout.row_rects[0].max.y {
        return (None, col);
    }
    for (i, r) in layout.row_rects.iter().enumerate().skip(1) {
        if pos.y >= r.min.y && pos.y <= r.max.y {
            return (Some(i - 1), col);
        }
    }
    (None, col)
}

/// Source byte offset for a click at `pos` on a rendered table cell,
/// from the layout recorded this frame (row 0 = header). None when the
/// point is not over a cell (toolbar strip, grip column, separators,
/// gaps) or the block is not a table — those clicks keep the default
/// whole-block behaviour.
fn table_cell_click_offset(app: &OpenMdApp, block: &Block, pos: egui::Pos2) -> Option<usize> {
    if !matches!(block.kind, BlockKind::Table) {
        return None;
    }
    let layout = app.table_layouts.get(&table_inst_key(block))?;
    let row = layout.row_rects.iter().position(|r| {
        r.is_finite() && !r.is_negative() && pos.y >= r.min.y && pos.y <= r.max.y
    })?;
    let col = layout.col_rects.iter().position(|r| {
        r.is_finite() && !r.is_negative() && pos.x >= r.min.x && pos.x <= r.max.x
    })?;
    let col_rect = layout.col_rects[col];
    let x_frac = if col_rect.width() > 0.0 {
        (pos.x - col_rect.min.x) / col_rect.width()
    } else {
        0.5
    };
    crate::util::table_cell_source_offset(&block.source, row, col, x_frac)
}

/// (data row, column) under a screen point in a rendered table,
/// row 0 = header. None off the grid.
fn table_cell_row_col(app: &OpenMdApp, block: &Block, pos: egui::Pos2) -> Option<(usize, usize)> {
    if !matches!(block.kind, BlockKind::Table) {
        return None;
    }
    let layout = app.table_layouts.get(&table_inst_key(block))?;
    let row = layout.row_rects.iter().position(|r| {
        r.is_finite() && !r.is_negative() && pos.y >= r.min.y && pos.y <= r.max.y
    })?;
    let col = layout.col_rects.iter().position(|r| {
        r.is_finite() && !r.is_negative() && pos.x >= r.min.x && pos.x <= r.max.x
    })?;
    Some((row, col))
}

/// Render a centre/right-aligned cell as one LayoutJob so every
/// wrapped line aligns (the spacer path only aligns line one).
/// Plain styled text only: links/images/math/code/sub/sup and
/// find-highlighted cells keep the widget path. Returns false
/// when the cell is not eligible.
fn render_aligned_cell(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    cell: &[InlineSpan],
    size: f32,
    strong: bool,
    align: openmd_markdown::Align,
    inner_w: f32,
) -> bool {
    let eligible = cell.iter().all(|span| {
        span.image.is_none()
            && !span.math
            && !span.code
            && !span.sub
            && !span.sup
            && span.link.is_none()
            && !app
                .search
                .has_match_in(span.source_start, span.source_end)
    });
    if !eligible {
        return false;
    }
    let theme = app.theme.clone();
    let mut job = egui::text::LayoutJob::default();
    job.halign = match align {
        openmd_markdown::Align::Center => egui::Align::Center,
        _ => egui::Align::Max,
    };
    job.wrap.max_width = inner_w;
    for span in cell {
        let span_size = match span.size_pct {
            Some(pct) => size * pct as f32 / 100.0,
            None => size,
        };
        let bold = span.bold || strong;
        let family = if bold {
            crate::cjk_fonts::bold_family_of(&app.body_font_family())
        } else {
            app.body_font_family()
        };
        let mut format = egui::text::TextFormat {
            font_id: FontId::new(span_size, family),
            color: span
                .color
                .as_deref()
                .and_then(parse_css_color)
                .unwrap_or(theme.text),
            italics: span.italic,
            line_height: Some(span_size * app.line_height_mult()),
            ..Default::default()
        };
        if span.strike {
            format.strikethrough = egui::Stroke::new(1.0_f32, format.color);
        }
        if span.underline {
            format.underline = egui::Stroke::new(1.0_f32, format.color);
        }
        if span.hl {
            format.background = theme.highlight;
        }
        if let Some(bg) = span.bg.as_deref().and_then(parse_css_color) {
            format.background = bg;
        }
        let stripped = strip_emoji_modifiers(&span.text);
        let text = crate::shaping::shape_for_display(&stripped);
        job.append(&text, 0.0, format);
    }
    ui.label(job);
    true
}

fn render_table(app: &mut OpenMdApp, ui: &mut Ui, block: &Block, idx: usize, interactive: bool) {
    let key = table_inst_key(block);
    let width_key = OpenMdApp::table_width_key(block);
    let mut table_hovered = false;
    if interactive {
        // Typora shows the table toolbar on hover only, as a
        // floating overlay (no reserved layout strip, v19).
        // latest_pos, not hover_pos: egui reports hover_pos as None
        // while a button is down, which would hide the toolbar (and
        // drop its recorded rects) on the very frame a toolbar click
        // lands, sending the click to the block editor instead.
        let pointer = ui.input(|i| i.pointer.latest_pos());
        table_hovered = app.focus_block == Some(idx)
            || app.editing == Some(idx)
            || app.table_drag.is_some_and(|d| match d {
                TableDrag::Row { key: k, .. } | TableDrag::Col { key: k, .. } => k == key,
            })
            || pointer.is_some_and(|pos| {
                // Over the table (expanded up to cover the toolbar
                // strip), or over a toolbar button recorded last
                // frame: the toolbar is wider than a narrow table,
                // so +Col/−Col can sit outside the table rect and
                // must still keep the toolbar visible.
                app.table_layouts
                    .get(&key)
                    .is_some_and(|layout| {
                        layout
                            .table_rect
                            .expand2(egui::vec2(4.0, 34.0))
                            .contains(pos)
                    })
                    || app.table_toolbar_rects.iter().any(|(bidx, _, rect, f)| {
                        *bidx == idx
                            && crate::app::table_toolbar_rect_fresh(
                                *f,
                                ui.ctx().cumulative_frame_nr(),
                            )
                            && rect.contains(pos)
                    })
            });
        let hovered = table_hovered;
        // Refresh this table's recorded button rects below (only
        // re-recorded while the toolbar is actually shown, so a
        // hidden toolbar can never receive a routed click).
        app.table_toolbar_rects.retain(|(bidx, _, _, _)| *bidx != idx);
        if hovered {
            // Floating toolbar (v19): painted in the foreground
            // layer above the table instead of a permanently
            // reserved 22px strip, so tables take no extra
            // layout height when not hovered (Typora floats it
            // too). Button rects are recorded for the click
            // route in render_block_row, which now matches any
            // block's row (the overlay sits over the previous
            // block). Position from last frame's layout; the
            // first frame requests a repaint to get one.
            match app.table_layouts.get(&key).map(|l| l.table_rect) {
                Some(table_rect) if table_rect.is_finite() => {
                    let labels: Vec<(String, TableToolbarAction)> = [
                        ("render.add_row", TableToolbarAction::AddRow),
                        ("render.del_row", TableToolbarAction::DelRow),
                        ("render.add_col", TableToolbarAction::AddCol),
                        ("render.del_col", TableToolbarAction::DelCol),
                    ]
                    .iter()
                    .map(|(k, a)| (app.t(k), *a))
                    .collect();
                    let title = app.t("render.table");
                    let font = FontId::proportional(12.0);
                    let painter = ui.ctx().layer_painter(egui::LayerId::new(
                        egui::Order::Foreground,
                        egui::Id::new(("openmd-table-toolbar", idx)),
                    ));
                    let text_w = |t: &str| {
                        painter
                            .layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE)
                            .size()
                            .x
                    };
                    let btn_ws: Vec<f32> =
                        labels.iter().map(|(t, _)| text_w(t) + 14.0).collect();
                    let total_w = 8.0
                        + text_w(&title)
                        + 8.0
                        + btn_ws.iter().sum::<f32>()
                        + 4.0 * (labels.len() - 1) as f32
                        + 6.0;
                    let clip = ui.clip_rect();
                    let x = table_rect.min.x.min((clip.right() - total_w).max(clip.left()));
                    let y = (table_rect.min.y - 27.0).max(clip.top() + 2.0);
                    let bar = egui::Rect::from_min_size(
                        egui::pos2(x, y),
                        egui::vec2(total_w, 24.0),
                    );
                    painter.rect_filled(bar, 5.0, app.theme.panel_alt);
                    painter.rect_stroke(
                        bar,
                        5.0,
                        egui::Stroke::new(1.0_f32, app.theme.border),
                        egui::StrokeKind::Inside,
                    );
                    let mut cx = bar.min.x + 8.0;
                    painter.text(
                        egui::pos2(cx, bar.center().y),
                        egui::Align2::LEFT_CENTER,
                        &title,
                        font.clone(),
                        app.theme.muted,
                    );
                    cx += text_w(&title) + 8.0;
                    let hover_pos = ui.input(|i| i.pointer.latest_pos());
                    for ((label, action), bw) in labels.iter().zip(btn_ws.iter()) {
                        let rect = egui::Rect::from_min_size(
                            egui::pos2(cx, bar.min.y + 2.0),
                            egui::vec2(*bw, 20.0),
                        );
                        if hover_pos.is_some_and(|pos| rect.contains(pos)) {
                            let accent = app.theme.accent;
                            painter.rect_filled(
                                rect,
                                3.0,
                                Color32::from_rgba_unmultiplied(
                                    accent.r(),
                                    accent.g(),
                                    accent.b(),
                                    64,
                                ),
                            );
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        painter.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            label,
                            font.clone(),
                            app.theme.text,
                        );
                        app.table_toolbar_rects.push((idx, *action, rect, ui.ctx().cumulative_frame_nr()));
                        cx += bw + 4.0;
                    }
                }
                _ => ui.ctx().request_repaint(),
            }
        }
    }
    let ncols = table_ncols(block);
    if ncols == 0 {
        return;
    }
    let grip_w = 14.0f32;
    let sep_w = 6.0f32;
    // Widths first: the stripe guard below compares the previous
    // frame's layout against this frame's geometry.
    let widths = table_column_widths(app, ui, block);
    let total_w = grip_w + widths.iter().sum::<f32>() + sep_w * (ncols - 1) as f32;
    if total_w > ui.available_width() + 0.5 {
        // Over-wide table: columns keep a readable minimum and
        // the table scrolls horizontally instead of crushing
        // every header to an ellipsis.
        egui::ScrollArea::horizontal()
            .id_salt(("table-hscroll", key))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                render_table_body(
                    app, ui, block, idx, interactive, table_hovered, key, width_key,
                    &widths,
                );
            });
    } else {
        render_table_body(
            app, ui, block, idx, interactive, table_hovered, key, width_key, &widths,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn render_table_body(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    block: &Block,
    idx: usize,
    interactive: bool,
    table_hovered: bool,
    key: u64,
    width_key: u64,
    widths: &[f32],
) {
    let ncols = table_ncols(block);
    let grip_w = 14.0f32;
    let sep_w = 6.0f32;
    let widths = widths.to_vec();
    let table_x0_now = ui.cursor().min.x;
    let total_w_now = grip_w + widths.iter().sum::<f32>() + sep_w * (ncols - 1) as f32;
    // Header tint + zebra stripes, painted BEFORE the grid from
    // the previous frame's recorded layout (stable across
    // frames), spanning the full data width. Painting after the
    // grid would cover the text.
    if let Some(prev) = app.table_layouts.get(&key) {
        // Skip the stripes when the recorded layout no longer
        // matches this frame's x/width (window resize, column
        // drag, sidebar toggle): painting them at the old
        // geometry leaves a background ghost beside the table.
        // The layout recorded below is current, so one repaint
        // brings the stripes back aligned.
        let stale = prev.row_rects.len() != block.rows.len()
            || prev.col_rects.len() != ncols
            || (prev.table_rect.min.x - table_x0_now).abs() > 0.5
            || (prev.table_rect.width() - total_w_now).abs() > 0.5;
        if stale {
            ui.ctx().request_repaint();
        }
        let data_x0 = prev.table_rect.min.x + grip_w;
        let data_x1 = prev.table_rect.max.x;
        for (ri, r) in prev.row_rects.iter().enumerate() {
            if stale || !r.is_finite() || r.is_negative() {
                continue;
            }
            let color = if ri == 0 {
                Some(app.theme.panel_alt)
            } else if ri % 2 == 0 {
                // Zebra: every second body row, whole row.
                Some(ui.visuals().faint_bg_color)
            } else {
                None
            };
            if let Some(color) = color {
                let rect = egui::Rect::from_min_max(
                    egui::pos2(data_x0, r.min.y),
                    egui::pos2(data_x1, r.max.y),
                );
                ui.painter().rect_filled(rect, 0.0, color);
            }
        }
    } else {
        // First frame for this table: no layout yet, so no
        // stripes. Ask for another frame so they appear at once.
        ui.ctx().request_repaint();
    }
    let size = (app.font_size() - 1.0) * app.zoom;
    let table_x0 = ui.cursor().min.x;
    let table_y0 = ui.cursor().min.y;
    let mut layout = TableLayout::default();
    layout.row_rects = vec![egui::Rect::NOTHING; block.rows.len()];
    layout.col_rects = vec![egui::Rect::NOTHING; ncols];
    // Grid columns: [grip][c0][sep][c1][sep]...[cN]. The
    // separators are narrow spacer columns so the column border
    // can be dragged. Cell padding (10px sides, 8px top/bottom)
    // lives inside each cell frame, giving ~38px rows.
    egui::Grid::new(egui::Id::new(("table", idx)))
        .striped(false)
        .min_col_width(0.0)
        .min_row_height(0.0)
        .spacing([0.0, 0.0])
        .show(ui, |ui| {
            if interactive {
                // Grip row: one column drag handle per column,
                // drawn only while the table is hovered/focused
                // (height always reserved, so no layout jump).
                ui.allocate_response(egui::vec2(grip_w, 8.0), egui::Sense::hover());
                for ci in 0..ncols {
                    // Invisible handles must not be draggable:
                    // only sense drags while the table is
                    // hovered/focused (an active column drag
                    // keeps table_hovered true via table_drag).
                    let sense = if table_hovered {
                        egui::Sense::drag()
                    } else {
                        egui::Sense::hover()
                    };
                    let resp = ui.allocate_response(egui::vec2(widths[ci], 8.0), sense);
                    if table_hovered {
                        let bar = egui::Rect::from_center_size(
                            resp.rect.center(),
                            egui::vec2(16.0_f32.min((widths[ci] - 4.0).max(4.0)), 3.0),
                        );
                        ui.painter().rect_filled(
                            bar,
                            1.5,
                            if resp.hovered() {
                                app.theme.accent
                            } else {
                                app.theme.muted
                            },
                        );
                    }
                    let hovered = resp.hovered();
                    let drag_started = resp.drag_started();
                    let drag_stopped = resp.drag_stopped();
                    if hovered && table_hovered {
                        resp.on_hover_text(app.t("table.drag_col"));
                    }
                    if drag_started {
                        app.table_drag = Some(TableDrag::Col { key, from: ci });
                        app.inner_click = true;
                    }
                    if drag_stopped {
                        if let Some(TableDrag::Col { key: k, from }) = app.table_drag.take() {
                            if k == key {
                                if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                                    if let Some(layout) = app.table_layouts.get(&key) {
                                        let rects = layout.col_rects.clone();
                                        if let Some((to, _)) =
                                            drop_target(&rects, pos.x, from, true)
                                        {
                                            app.table_pending_move =
                                                Some((idx, TableDrag::Col { key, from }, to));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if ci + 1 < ncols {
                        ui.allocate_response(egui::vec2(sep_w, 8.0), egui::Sense::hover());
                    }
                }
                ui.end_row();
            }
            // Header + body rows (ragged rows padded with empty
            // cells so borders and row height stay complete).
            for (ri, row) in block.rows.iter().enumerate() {
                let strong = ri == 0;
                ui.allocate_response(egui::vec2(grip_w, 1.0), egui::Sense::hover());
                for ci in 0..ncols {
                    let cell: &[InlineSpan] = row.get(ci).map(|c| c.as_slice()).unwrap_or(&[]);
                    let align = block
                        .aligns
                        .get(ci)
                        .copied()
                        .unwrap_or(openmd_markdown::Align::Left);
                    // Compressed columns (many-column tables)
                    // get tighter side padding so some text
                    // width remains; normal columns keep the
                    // Typora-like 10px.
                    let pad_x: i8 = if widths[ci] >= 56.0 {
                        10
                    } else if widths[ci] >= 40.0 {
                        6
                    } else {
                        4
                    };
                    let inner_w = (widths[ci] - 2.0 * pad_x as f32).max(4.0);
                    let inner = ui.allocate_ui(egui::vec2(widths[ci], 0.0), |ui| {
                        ui.set_max_width(widths[ci]);
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(pad_x, 8))
                            .show(ui, |ui| {
                                ui.set_min_width(inner_w);
                                ui.set_max_width(inner_w);
                                if widths[ci] < 56.0 {
                                    // A long word cannot wrap
                                    // below its own width and
                                    // would re-expand the Grid
                                    // column past its allocated
                                    // width; truncate instead so
                                    // the column stays compressed
                                    // and every column remains
                                    // reachable on screen.
                                    ui.style_mut().wrap_mode =
                                        Some(egui::TextWrapMode::Truncate);
                                }
                                ui.set_min_height(size * 1.43);
                                // Column alignment (---: / :---:):
                                // leading spacer from the measured
                                // text width, exact for one line.
                                let spacer = match align {
                                    openmd_markdown::Align::Left => 0.0,
                                    _ => {
                                        let text: String =
                                            cell.iter().map(|s| s.text.as_str()).collect();
                                        // Bold header text is wider
                                        // than the regular face used
                                        // for measuring; pad the
                                        // estimate so the spacer
                                        // never pushes it to wrap.
                                        let text_w = ui
                                            .fonts(|f| {
                                                f.layout_no_wrap(
                                                    text,
                                                    FontId::proportional(size),
                                                    app.theme.text,
                                                )
                                            })
                                            .size()
                                            .x
                                            * if strong { 1.18 } else { 1.04 };
                                        match align {
                                            openmd_markdown::Align::Center => {
                                                ((inner_w - text_w) / 2.0).max(0.0)
                                            }
                                            _ => (inner_w - text_w).max(0.0),
                                        }
                                    }
                                };
                                if align != openmd_markdown::Align::Left
                                    && render_aligned_cell(
                                        app, ui, cell, size, strong, align, inner_w,
                                    )
                                {
                                    // Every wrapped line aligned.
                                } else if spacer > 0.5 {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 0.0;
                                        ui.add_space(spacer);
                                        render_span_widgets(app, ui, cell, size, strong);
                                    });
                                } else {
                                    render_spans(app, ui, cell, size, strong);
                                }
                            })
                            .response
                    });
                    let r = inner.inner.rect;
                    if r.is_finite() && !r.is_negative() {
                        layout.row_rects[ri] = layout.row_rects[ri].union(r);
                        layout.col_rects[ci] = layout.col_rects[ci].union(r);
                    }
                    if ci + 1 < ncols {
                        ui.allocate_response(egui::vec2(sep_w, 1.0), egui::Sense::hover());
                    }
                }
                ui.end_row();
            }
        });
    // Table rect: grip column + data columns + separators.
    let total_w = grip_w + widths.iter().sum::<f32>() + sep_w * (ncols - 1) as f32;
    let table_y1 = layout
        .row_rects
        .iter()
        .filter(|r| r.is_finite() && !r.is_negative())
        .map(|r| r.max.y)
        .fold(table_y0, f32::max);
    layout.table_rect = egui::Rect::from_min_max(
        egui::pos2(table_x0, table_y0),
        egui::pos2(table_x0 + total_w, table_y1),
    );
    // Complete grid: outer frame, a horizontal rule under every
    // row, vertical rules between columns — confined to the data
    // area (never sticking up into the grip row above the
    // header, never over the row-grip column).
    let data_top = layout
        .row_rects
        .first()
        .filter(|r| r.is_finite() && !r.is_negative())
        .map(|r| r.min.y)
        .unwrap_or(table_y0);
    let data_rect = egui::Rect::from_min_max(
        egui::pos2(table_x0 + grip_w, data_top),
        egui::pos2(table_x0 + total_w, table_y1),
    );
    {
        let painter = ui.painter();
        let stroke = egui::Stroke::new(1.0_f32, app.theme.border);
        painter.rect_stroke(data_rect, 0.0, stroke, egui::StrokeKind::Inside);
        for r in layout.row_rects.iter().take(layout.row_rects.len().saturating_sub(1)) {
            if r.is_finite() && !r.is_negative() {
                painter.line_segment(
                    [egui::pos2(data_rect.min.x, r.max.y), egui::pos2(data_rect.max.x, r.max.y)],
                    stroke,
                );
            }
        }
        for ci in 0..ncols.saturating_sub(1) {
            let col_r = layout.col_rects[ci];
            if col_r.is_finite() && !col_r.is_negative() {
                let x = col_r.max.x + sep_w / 2.0;
                painter.line_segment(
                    [egui::pos2(x, data_rect.min.y), egui::pos2(x, data_rect.max.y)],
                    stroke,
                );
            }
        }
    }
    app.table_layouts.insert(key, layout.clone());
    if !interactive {
        return;
    }
    // Column-border resize handles (6px wide, data height). The
    // border itself is always drawn above; the accent highlight
    // shows only while the table is hovered/focused.
    for ci in 0..ncols - 1 {
        let col_r = layout.col_rects[ci];
        if !col_r.is_finite() || col_r.is_negative() {
            continue;
        }
        let sep_rect = egui::Rect::from_min_max(
            egui::pos2(col_r.max.x, data_rect.min.y),
            egui::pos2(col_r.max.x + sep_w, data_rect.max.y),
        );
        // Invisible separator must not be draggable when the
        // table is not hovered/focused. A drag that started
        // while hovered keeps its sense (flag in temp data) even
        // if the pointer leaves the table rect mid-drag.
        let sep_id = egui::Id::new(("table-sep", idx, ci));
        let sep_active_id = egui::Id::new(("table-sep-active", idx, ci));
        let sep_active: bool = ui.ctx().data(|d| d.get_temp(sep_active_id)).unwrap_or(false);
        let sense = if table_hovered || sep_active {
            egui::Sense::drag()
        } else {
            egui::Sense::hover()
        };
        let resp = ui.interact(sep_rect, sep_id, sense);
        let hovered = resp.hovered() || resp.dragged();
        let dragged = resp.dragged();
        let drag_dx = resp.drag_delta().x;
        if resp.drag_started() && table_hovered {
            ui.ctx().data_mut(|d| d.insert_temp(sep_active_id, true));
        }
        if resp.drag_stopped() {
            ui.ctx().data_mut(|d| d.insert_temp(sep_active_id, false));
        }
        if table_hovered && hovered {
            ui.painter().line_segment(
                [
                    egui::pos2(col_r.max.x + sep_w / 2.0, data_rect.min.y),
                    egui::pos2(col_r.max.x + sep_w / 2.0, data_rect.max.y),
                ],
                egui::Stroke::new(2.0_f32, app.theme.accent),
            );
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
            resp.on_hover_text(app.t("table.drag_col_width"));
        }
        if dragged && drag_dx != 0.0 {
            // Grow this column, shrink the next by the same
            // amount: the table stays full-width while dragging.
            if let Some(mut w) = app.table_col_widths.get(&width_key).cloned() {
                if w.len() == ncols {
                    let dx = col_drag_dx(&w, ci, drag_dx);
                    w[ci] += dx;
                    w[ci + 1] -= dx;
                    app.table_col_widths.insert(width_key, w);
                }
            }
            app.inner_click = true;
        }
    }
    // Row grip handles (drag a body row to reorder it), drawn
    // only while the table is hovered/focused.
    for bi in 0..block.rows.len().saturating_sub(1) {
        let row_r = layout.row_rects[bi + 1];
        if !row_r.is_finite() || row_r.is_negative() {
            continue;
        }
        let grip_rect = egui::Rect::from_min_max(
            egui::pos2(layout.table_rect.min.x, row_r.min.y),
            egui::pos2(layout.table_rect.min.x + grip_w, row_r.max.y),
        );
        let sense = if table_hovered {
            egui::Sense::drag()
        } else {
            egui::Sense::hover()
        };
        let resp = ui.interact(grip_rect, egui::Id::new(("table-rowgrip", idx, bi)), sense);
        let hovered = resp.hovered() || resp.dragged();
        let drag_started = resp.drag_started();
        let drag_stopped = resp.drag_stopped();
        if table_hovered {
            // Three drawn dots (the ⋮ glyph is tofu in some
            // bundled font subsets).
            let color = if hovered {
                app.theme.accent
            } else {
                app.theme.muted
            };
            for dy in [-5.0, 0.0, 5.0] {
                ui.painter().circle_filled(
                    grip_rect.center() + egui::vec2(0.0, dy),
                    1.6,
                    color,
                );
            }
        }
        if hovered && table_hovered {
            resp.on_hover_text(app.t("table.drag_row"));
        }
        if drag_started {
            app.table_drag = Some(TableDrag::Row { key, from: bi });
            app.inner_click = true;
        }
        if drag_stopped {
            if let Some(TableDrag::Row { key: k, from }) = app.table_drag.take() {
                if k == key {
                    if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                        let rects: Vec<egui::Rect> = layout.row_rects[1..].to_vec();
                        if let Some((to, _)) = drop_target(&rects, pos.y, from, false) {
                            app.table_pending_move =
                                Some((idx, TableDrag::Row { key, from }, to));
                        }
                    }
                }
            }
        }
    }
    // Drop highlight while a row/column of this table is dragged.
    if let Some(drag) = app.table_drag {
        let (drag_key, from, horizontal) = match drag {
            TableDrag::Row { key, from } => (key, from, false),
            TableDrag::Col { key, from } => (key, from, true),
        };
        if drag_key == key {
            let pos = ui
                .input(|i| i.pointer.hover_pos().or_else(|| i.pointer.interact_pos()));
            if let Some(pos) = pos {
                let (rects, coord) = if horizontal {
                    (layout.col_rects.clone(), pos.x)
                } else {
                    (layout.row_rects[1..].to_vec(), pos.y)
                };
                if let Some((_, line)) = drop_target(&rects, coord, from, horizontal) {
                    let (a, b) = if horizontal {
                        (
                            egui::pos2(line, data_rect.min.y),
                            egui::pos2(line, data_rect.max.y),
                        )
                    } else {
                        (
                            egui::pos2(data_rect.min.x, line),
                            egui::pos2(data_rect.max.x, line),
                        )
                    };
                    ui.painter().line_segment(
                        [a, b],
                        egui::Stroke::new(2.0_f32, app.theme.accent),
                    );
                }
            }
        }
    }
    // The right-click menu lives in render_block_row (the block's own
    // response is the one that receives the click; a separate interact
    // here would never see it, because egui gives the click to the
    // topmost response).
    // Apply a reorder decided during this frame's rendering.
    if let Some((bidx, drag, to)) = app.table_pending_move.take() {
        match drag {
            TableDrag::Row { from, .. } => {
                app.table_edit(bidx, |src| crate::util::table_move_row(src, from, to))
            }
            TableDrag::Col { from, .. } => {
                app.table_edit(bidx, |src| crate::util::table_move_col(src, from, to))
            }
        }
    }
}

/// Re-exported so other modules share one highlight cache type.
/// Key: (theme name, language, code hash, code length) — see
/// `code_hash`; the block text itself is never copied into a key.
/// LRU list (most recent last), bounded in `highlight`: the old
/// HashMap deep-cloned the highlighted runs on every hit (every
/// frame, every visible code block) and cleared *everything*
/// past 64 entries, so scrolling a code-dense document past 64
/// blocks re-ran syntect for the whole viewport each frame.
pub type HlCache = Vec<((&'static str, Option<&'static str>, String, u64, usize), std::sync::Arc<HlLines>)>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::SearchState;

    fn search_for(doc: &str, query: &str, current: usize) -> SearchState {
        let mut search = SearchState::default();
        search.open = true;
        search.query = query.to_string();
        search.refresh(doc);
        search.current = current;
        search
    }

    #[test]
    fn distribute_widths_fills_target() {
        let w = distribute_widths(&[100.0, 100.0, 200.0], 800.0);
        assert!((w.iter().sum::<f32>() - 800.0).abs() < 0.6, "{w:?}");
        assert!(w[2] > w[0] * 1.9);
        // Narrow target: floor respected as far as possible.
        let w = distribute_widths(&[400.0, 60.0], 200.0);
        assert!((w.iter().sum::<f32>() - 200.0).abs() < 0.6, "{w:?}");
        assert!(w[1] >= 40.0);
        assert!(distribute_widths(&[], 100.0).is_empty());
    }

    #[test]
    fn distribute_widths_many_columns_fit_exactly() {
        // 20 columns in an 860px content column: target after
        // grip + separators is 732px, below 20 * 48px floor.
        // Columns must compress so the sum fits exactly instead
        // of overflowing the window.
        let natural = vec![92.0f32; 20];
        let w = distribute_widths(&natural, 732.0);
        assert_eq!(w.len(), 20);
        assert!((w.iter().sum::<f32>() - 732.0).abs() < 0.6, "{w:?}");
        assert!(w.iter().all(|&x| x > 24.0 && x < 48.0), "{w:?}");
        // 16 columns: target 756px, also below the 48px floor sum.
        let w = distribute_widths(&vec![92.0f32; 16], 756.0);
        assert!((w.iter().sum::<f32>() - 756.0).abs() < 0.6, "{w:?}");
        assert!(w.iter().all(|&x| x >= 24.0), "{w:?}");
        // Skewed naturals still fit and keep order.
        let mut natural = vec![64.0f32; 20];
        natural[0] = 420.0;
        let w = distribute_widths(&natural, 732.0);
        assert!((w.iter().sum::<f32>() - 732.0).abs() < 0.6, "{w:?}");
        assert!(w[0] > w[1], "{w:?}");
        // Even past the hard floor (40 columns) the sum fits:
        // every column stays on screen, truncated.
        let w = distribute_widths(&vec![92.0f32; 40], 612.0);
        assert!((w.iter().sum::<f32>() - 612.0).abs() < 0.6, "{w:?}");
        assert!(w.iter().all(|&x| x > 0.0), "{w:?}");
    }

    #[test]
    fn distribute_widths_resize_reclaims_width() {
        // Stored proportions rescaled to a narrower then wider
        // window must follow the target both ways (no ratchet).
        let stored = distribute_widths(&vec![92.0f32; 20], 732.0);
        let narrow =
            distribute_widths_with_floor(&stored, 500.0, TABLE_COL_HARD_MIN);
        assert!((narrow.iter().sum::<f32>() - 500.0).abs() < 0.6, "{narrow:?}");
        let wide = distribute_widths_with_floor(&narrow, 732.0, TABLE_COL_HARD_MIN);
        assert!((wide.iter().sum::<f32>() - 732.0).abs() < 0.6, "{wide:?}");
        // A column dragged below the preferred floor keeps its
        // narrow width across redistribution (hard floor only).
        let mut dragged = distribute_widths(&[200.0, 200.0, 200.0], 600.0);
        let dx = col_drag_dx(&dragged, 0, -500.0);
        dragged[0] += dx;
        dragged[1] -= dx;
        assert!((dragged[0] - TABLE_COL_HARD_MIN).abs() < 0.6, "{dragged:?}");
        let again =
            distribute_widths_with_floor(&dragged, 600.0, TABLE_COL_HARD_MIN);
        assert!((again[0] - TABLE_COL_HARD_MIN).abs() < 0.6, "{again:?}");
        assert!((again.iter().sum::<f32>() - 600.0).abs() < 0.6, "{again:?}");
    }

    #[test]
    fn col_drag_dx_never_panics_on_narrow_columns() {
        // 16-column table compressed to ~47px columns: dragging
        // either way is bounded by the hard floor, no panic.
        let w = distribute_widths(&vec![92.0f32; 16], 756.0);
        for ci in 0..15 {
            assert_eq!(col_drag_dx(&w, ci, 10.0), 10.0);
            assert_eq!(col_drag_dx(&w, ci, -10.0), -10.0);
            let hi = col_drag_dx(&w, ci, 1000.0);
            assert!(w[ci + 1] - hi >= TABLE_COL_HARD_MIN - 0.6, "{w:?} ci={ci}");
            let lo = col_drag_dx(&w, ci, -1000.0);
            assert!(w[ci] + lo >= TABLE_COL_HARD_MIN - 0.6, "{w:?} ci={ci}");
        }
        // Residual-absorbed 40px columns (the old panic: clamp
        // range 48-40=8 .. 40-48=-8 inverted).
        let w = vec![40.0f32, 40.0];
        assert_eq!(col_drag_dx(&w, 0, 100.0), 16.0);
        assert_eq!(col_drag_dx(&w, 0, -100.0), -16.0);
        // One side already below the hard floor: range must not
        // invert; the drag can only give width back.
        let w = vec![10.0f32, 10.0];
        let dx = col_drag_dx(&w, 0, -100.0);
        assert!(dx >= 0.0, "{dx}");
        assert_eq!(col_drag_dx(&w, 1, 10.0), 0.0);
        assert_eq!(col_drag_dx(&w, 0, f32::NAN), 0.0);
    }

    #[test]
    fn search_segments_marks_current_and_others() {
        let doc = "needle one needle two needle";
        let span = InlineSpan::plain(doc, 0, doc.len());
        let search = search_for(doc, "needle", 1);
        let segments = search_segments(doc, &span, &search);
        let marked: Vec<(&str, bool)> = segments
            .iter()
            .filter_map(|(r, m)| m.map(|cur| (&doc[r.clone()], cur)))
            .collect();
        assert_eq!(
            marked,
            vec![("needle", false), ("needle", true), ("needle", false)]
        );
        // Segments tile the whole span text.
        let joined: String = segments.iter().map(|(r, _)| &doc[r.clone()]).collect();
        assert_eq!(joined, doc);
    }

    #[test]
    fn search_segments_inside_bold_span() {
        // Rendered text differs from the source slice (markers), so
        // occurrences are located in the rendered text; the current
        // match is the one overlapping this span.
        let doc = "a **needle** b needle";
        let mut span = InlineSpan::plain("needle", 4, 10);
        span.bold = true;
        let search = search_for(doc, "needle", 0);
        let segments = search_segments(doc, &span, &search);
        assert_eq!(segments, vec![(0..6, Some(true))]);
        // Current match elsewhere: this span's match is "other".
        let search = search_for(doc, "needle", 1);
        let segments = search_segments(doc, &span, &search);
        assert_eq!(segments, vec![(0..6, Some(false))]);
    }

    #[test]
    fn syntax_aliases_resolve_to_real_syntaxes() {
        for alias in [
            "javascript", "typescript", "ts", "python3", "rust",
            "shell", "bash", "c++", "yml", "golang", "md", "docker",
            "c#", "objective-c", "powershell", "postgres", "erb",
        ] {
            assert_ne!(
                syntax_for_lang(alias).name,
                "Plain Text",
                "alias {alias} should highlight"
            );
        }
        assert_eq!(syntax_for_lang("javascript").name, "JavaScript");
        assert_eq!(syntax_for_lang("python3").name, "Python");
        // Case / attributes / unknown.
        assert_eq!(syntax_for_lang("Rust,ignore").name, "Rust");
        assert_eq!(syntax_for_lang("PYTHON").name, "Python");
        // v19 built-in syntaxes (syntect defaults lack these).
        assert_eq!(syntax_for_lang("typescript").name, "TypeScript");
        assert_eq!(syntax_for_lang("tsx").name, "TypeScript");
        assert_eq!(syntax_for_lang("dockerfile").name, "Dockerfile");
        assert_eq!(syntax_for_lang("docker").name, "Dockerfile");
        assert_eq!(syntax_for_lang("powershell").name, "PowerShell");
        assert_eq!(syntax_for_lang("pwsh").name, "PowerShell");
        assert_eq!(syntax_for_lang("no-such-lang-xyz").name, "Plain Text");
        assert_eq!(syntax_for_lang("").name, "Plain Text");
    }

    #[test]
    fn code_lang_input_normalisation() {
        assert_eq!(normalize_code_lang_input(" python ").as_deref(), Some("python"));
        assert_eq!(normalize_code_lang_input("").as_deref(), Some("text"));
        assert_eq!(normalize_code_lang_input("c++").as_deref(), Some("c++"));
        assert_eq!(normalize_code_lang_input("c#").as_deref(), Some("c#"));
        // Cannot be written to a fence: cancel instead.
        assert_eq!(normalize_code_lang_input("two words"), None);
        assert_eq!(normalize_code_lang_input("```"), None);
        assert_eq!(normalize_code_lang_input("rust,ignore"), None);
    }

    #[test]
    fn code_lang_suggestions_filter() {
        assert_eq!(code_lang_suggestions("py"), vec!["python"]);
        assert_eq!(code_lang_suggestions("PY"), vec!["python"]);
        // Prefix matches rank before substring matches.
        let r = code_lang_suggestions("r");
        assert_eq!(r.first(), Some(&"rust"));
        assert!(r.contains(&"erlang"));
        assert!(code_lang_suggestions("no-such-lang").is_empty());
        // Empty query browses the whole list.
        assert_eq!(code_lang_suggestions("").len(), CODE_LANGUAGES.len());
        assert_eq!(code_lang_suggestions("  ").len(), CODE_LANGUAGES.len());
    }

    #[test]
    fn search_segments_closed_or_no_match_is_plain() {
        let doc = "hello world";
        let span = InlineSpan::plain(doc, 0, doc.len());
        let mut search = search_for(doc, "hello", 0);
        search.open = false;
        assert_eq!(search_segments(doc, &span, &search), vec![(0..11, None)]);
        let search = search_for(doc, "absent", 0);
        assert_eq!(search_segments(doc, &span, &search), vec![(0..11, None)]);
    }
}
