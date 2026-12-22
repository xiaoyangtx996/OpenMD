//! Block and inline rendering for the WYSIWYG view.
//!
//! Rendered blocks are clickable: clicking a block swaps it for a source
//! `TextEdit`; losing focus (or Enter on single-line blocks) commits the
//! edit through `Document::replace_range` and re-parses.

use crate::app::{
    Ease, OpenMdApp, TableDrag, TableLayout, TableToolbarAction, Tween,
    placeholder_cursor_after_change,
};
use crate::util::char_range_to_byte_range;
use crate::virtual_list::{
    VIRTUALIZE_MIN_BLOCKS, overscan_pair, render_segments, visible_range,
};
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
/// Layout job for editing a fenced code block in place
/// (R3 D-43): Typora keeps the highlighted code and the
/// language box on click instead of expanding to plain
/// source with visible fences. The job partitions the edit
/// buffer exactly (caret offsets stay source offsets); the
/// fence lines render at ~zero height in transparent ink,
/// the content lines highlighted like the preview.
///
/// (see above) Layout job for editing a fenced code block.
fn code_editor_layout_job(
    text: &str,
    lang: &str,
    tokens: &crate::theme::ThemeTokens,
    size: f32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let fence_format = egui::text::TextFormat {
        font_id: FontId::monospace(1.0),
        color: Color32::TRANSPARENT,
        line_height: Some(1.0),
        ..Default::default()
    };
    // Line pitch is a per-theme token (R4 D-73: 21-26px);
    // `size` is body*0.875, so scale back to the body size.
    let pitch = tokens.typo.code_geom.5 * size / (0.875 * 16.0);
    let plain_format = egui::text::TextFormat {
        font_id: FontId::monospace(size),
        color: tokens.code_text,
        line_height: Some(pitch),
        ..Default::default()
    };
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let is_fence = |l: &str| {
        let t = l.trim();
        t.starts_with("```") || t.starts_with("~~~")
    };
    let first_fence = lines.first().is_some_and(|l| is_fence(l));
    let last_fence = lines.len() > 1 && lines.last().is_some_and(|l| is_fence(l));
    let content_start = if first_fence { 1 } else { 0 };
    let content_end = if last_fence {
        lines.len() - 1
    } else {
        lines.len()
    };
    if first_fence {
        job.append(lines[0], 0.0, fence_format.clone());
    }
    let syntax = syntax_for_lang(lang);
    let theme = code_theme_for(tokens);
    let mut hl = syntect::easy::HighlightLines::new(syntax, &theme);
    for line in &lines[content_start..content_end] {
        match hl.highlight_line(line, syntax_set()) {
            Ok(styles) => {
                for (style, run) in styles {
                    let mut format = plain_format.clone();
                    format.color = Color32::from_rgb(
                        style.foreground.r,
                        style.foreground.g,
                        style.foreground.b,
                    );
                    // R6 D-44: Typora colours the whole Rust
                    // string literal (incl. {value}) string-red;
                    // no placeholder recolour.
                    job.append(run, 0.0, format);
                }
            }
            Err(_) => job.append(line, 0.0, plain_format.clone()),
        }
    }
    if last_fence {
        job.append(lines[lines.len() - 1], 0.0, fence_format);
    }
    if job.text.is_empty() {
        job.append("", 0.0, plain_format);
    }
    job
}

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

/// Warm syntect's per-language regex compilation on a
/// background thread (F-27). The first rendered (non-editing)
/// code block otherwise pays it inside that frame: exiting a
/// freshly typed fence with Down committed and rendered the
/// block, the frame stalled for seconds in a debug build, and
/// keystrokes typed during the stall never reached the app —
/// the whole word (and a batched Ctrl+S) was lost. Called when
/// a code block's editor opens, so compilation overlaps typing
/// in the fence instead of blocking the exit frame. Once per
/// canonical language token per process.
pub(crate) fn warm_code_language(lang: &str) {
    use std::collections::HashSet;
    use std::sync::Mutex;
    static WARMED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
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
    if token.is_empty() || token == "text" {
        return;
    }
    {
        let mut warmed = WARMED.lock().unwrap();
        let set = warmed.get_or_insert_with(HashSet::new);
        if !set.insert(token.clone()) {
            return;
        }
    }
    let lang = lang.to_string();
    std::thread::spawn(move || {
        let syntax = syntax_for_lang(&lang);
        let theme = &theme_set().themes["base16-ocean.light"];
        let mut hl = syntect::easy::HighlightLines::new(syntax, theme);
        // A sample touching comments/strings/numbers/keywords
        // so the common contexts compile now, not on exit.
        for line in [
            "// comment \"string\" 123\n",
            "fn main() { let x = 1; }\n",
            "# comment 'string' 456\n",
            "class Foo extends Bar { }\n",
        ] {
            let _ = hl.highlight_line(line, syntax_set());
        }
    });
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

/// Build a syntect theme from the app theme's code-token colours.
pub(crate) fn code_theme_from_tokens(
    tokens: &crate::theme::ThemeTokens,
) -> syntect::highlighting::Theme {
    use std::str::FromStr;
    use syntect::highlighting::{Color, ScopeSelectors, StyleModifier, Theme, ThemeItem};
    let color = |c: Color32| Color {
        r: c.r(),
        g: c.g(),
        b: c.b(),
        a: 255,
    };
    let item = |scope: &str, c: Color32| ThemeItem {
        scope: ScopeSelectors::from_str(scope).unwrap_or_default(),
        style: StyleModifier {
            foreground: Some(color(c)),
            ..Default::default()
        },
    };
    Theme {
        name: Some(tokens.name.to_string()),
        author: None,
        settings: syntect::highlighting::ThemeSettings {
            foreground: Some(color(tokens.code_text)),
            background: Some(color(tokens.code_bg)),
            ..Default::default()
        },
        scopes: vec![
            item("comment", tokens.code_comment),
            // R4 D-44: docstring body is Typora's operator
            // orange #C1742E (the quotes stay string red via
            // the punctuation rule below), annotations/types
            // #3300AA, operators #C1742E, interpolated
            // variables #DD672D.
            item(
                "string.quoted.docstring, comment.block.documentation",
                tokens.code_operator,
            ),
            item(
                "keyword, storage, storage.type, keyword.control",
                tokens.code_keyword,
            ),
            item("keyword.operator", tokens.code_operator),
            item("string", tokens.code_string),
            item(
                "punctuation.definition.string",
                tokens.code_string,
            ),
            item(
                "meta.interpolation, string.interpolated, variable.other.interpolation",
                tokens.code_variable,
            ),
            // R6 D-44: Typora keeps Rust format placeholders
            // string-coloured (whole literal red in light
            // themes); Python f-string interpolation is the
            // orange variable colour above.
            item("constant.other.placeholder", tokens.code_string),
            item("constant.numeric", tokens.code_number),
            item(
                "constant.language, support.constant, support.macro, entity.name.macro",
                tokens.code_builtin,
            ),
            item(
                "entity.name.function, support.function, entity.name.class",
                tokens.code_function,
            ),
            item(
                "entity.name.type, support.type, support.class, entity.other.inherited-class",
                tokens.code_type,
            ),
            item("entity.name.tag", tokens.code_keyword),
            item("entity.other.attribute-name", tokens.code_builtin),
            item("markup.heading", tokens.code_keyword),
            item("markup.bold, markup.italic", tokens.code_text),
            item("markup.raw", tokens.code_string),
            item("invalid", tokens.code_string),
        ],
    }
}

/// The syntect theme preview and export share: a user theme's
/// `code_theme` token picks a stock syntect theme, otherwise
/// the theme's own code-token colours.
pub(crate) fn code_theme_for(
    tokens: &crate::theme::ThemeTokens,
) -> syntect::highlighting::Theme {
    match tokens
        .code_theme
        .filter(|name| theme_set().themes.contains_key(*name))
    {
        Some(name) => theme_set().themes[name].clone(),
        None => code_theme_from_tokens(tokens),
    }
}

pub(crate) fn highlight(
    app: &mut OpenMdApp,
    lang: &str,
    code: &str,
) -> std::sync::Arc<HlLines> {
    // The key includes the theme: light and dark syntect themes produce
    // different colors for the same code, and a theme switch must not
    // reuse stale highlights. It also includes the modal
    // pre-dim alpha (dyn6 D P2-3): under a modal the theme
    // tokens are a dimmed copy that keeps the theme name,
    // so code first highlighted there cached dimmed
    // glyph colours and stayed dark after the modal
    // closed. (theme, code theme, lang, code hash, code
    // len, dim alpha) — no per-frame copy of the block
    // text (v15).
    let key = (
        app.theme.name,
        app.theme.code_theme,
        lang.to_string(),
        code_hash(code),
        code.len(),
        app.theme_dim_alpha,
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
    // A user theme's `code_theme` token picks a stock syntect
    // theme; otherwise the theme's own code-token colours are
    // used (Typora's palette matches no stock syntect theme:
    // orange comments, purple keywords, red strings).
    let owned_theme;
    let theme = match app
        .theme
        .code_theme
        .filter(|name| theme_set().themes.contains_key(*name))
    {
        Some(name) => &theme_set().themes[name],
        None => {
            owned_theme = code_theme_from_tokens(&app.theme);
            &owned_theme
        }
    };
    let mut hl = syntect::easy::HighlightLines::new(syntax, theme);
    for line in syntect::util::LinesWithEndings::from(code) {
        let mut runs: Vec<(Color32, String)> = Vec::new();
        match hl.highlight_line(line, syntax_set()) {
            Ok(styles) => {
                for (style, text) in styles {
                    let color = Color32::from_rgb(
                        style.foreground.r,
                        style.foreground.g,
                        style.foreground.b,
                    );
                    // Docstring quotes stay string-red while
                    // the body is operator orange (R4 D-44);
                    // syntect gives the whole run one scope.
                    let mut pushed = false;
                    if color == app.theme.code_operator {
                        for q in ["\"\"\"", "'''"] {
                            if let Some(start) = text.find(q) {
                                let (pre, rest) = text.split_at(start);
                                if !pre.is_empty() {
                                    runs.push((color, pre.to_string()));
                                }
                                runs.push((
                                    app.theme.code_string,
                                    q.to_string(),
                                ));
                                let rest = &rest[q.len()..];
                                if let Some(end) = rest.find(q) {
                                    let (body, tail) = rest.split_at(end);
                                    if !body.is_empty() {
                                        runs.push((color, body.to_string()));
                                    }
                                    runs.push((
                                        app.theme.code_string,
                                        q.to_string(),
                                    ));
                                    let tail = &tail[q.len()..];
                                    if !tail.is_empty() {
                                        runs.push((color, tail.to_string()));
                                    }
                                } else if !rest.is_empty() {
                                    runs.push((color, rest.to_string()));
                                }
                                pushed = true;
                                break;
                            }
                        }
                    }
                    if !pushed {
                        runs.push((color, text.to_string()));
                    }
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

/// Hard cap on the drag-selection prediction lead (px
/// past the pointer), R19 D-216. The dyn7 adaptive
/// horizon (up to 42 ms, cap 56 px) cured the D-174 lag
/// (normal peak ~0, fast median 11 px vs Typora's 37)
/// but overshot: the painted edge led the pointer by
/// 22-39 px while moving (Typora 0-1, it does not
/// predict) and, on stopping without releasing, sat
/// +13~+35 px past the endpoint for 200-300 ms while
/// the still decay ran — 2-4 extra characters selected,
/// then shrinking back. A lead that large is itself
/// the visible defect, so the extension now only
/// covers the presentation latency of the frame that
/// sampled the pointer (~8 ms at low load): single
/// digits of px, under one character, gone ~120 ms
/// after the pointer stops. The lag the old lead was
/// masking is instead kept down by not letting decay
/// wake-ups compete with motion frames (see the
/// repaint scheduling at the call site).
///
/// R20 D-216 rebalance: the 8 px cap measured lead
/// 7 px at both probe speeds and a +5~+6 px hold
/// overshoot decaying over 70-190 ms (Typora lead
/// 1 px, no overshoot), while lag_peak stayed 30 px
/// normal / ~56 px fast (Typora 6 / ~21) — the cap
/// was buying almost no lag (lead+lag ~= one 37 px
/// harness step only when a frame presents a whole
/// step late) at a visible lead/overshoot price.
/// The cap was 3.5 px in R20 (lead/overshoot ~3 px);
/// R21 still read lead_max 3 vs Typora 1 and hold
/// overshoot up to +3 px, so the cap went to 2.0 px;
/// R23 then read lead_max exactly 2 x40/40 vs
/// Typora's <=1 and a +1 px hold overshoot on
/// 0-1/10 low-load trials (4-7/10 under parallel
/// load), so the cap is now 1.0 px: the painted
/// edge never passes the stopped pointer by more
/// than Typora's own 1 px, and the still decay
/// below starts early enough that any residual
/// lead is gone ~95 ms after the pointer stops.
/// The remaining lead_max 2 at a few probe steps
/// is the caret char boundary sitting ahead of the
/// pointer (edges 306/343/602 vs pointer
/// 304/341/600), not prediction — the cap no
/// longer binds there.
/// Lag is not bought back by painting further ahead
/// of the pointer: a frame that presents a whole
/// step late (software-GL present under load) reads
/// lag ~= step - lead whatever the cap, so the cap
/// is set for lead/overshoot (Typora 1 / none) and
/// the remaining lag_peak is that present latency,
/// reported as the residual. The still-decay wake
/// also no longer fires between motion steps (see
/// `drag_predict_still_cap`), removing one competing
/// full repaint per step.
const DRAG_PREDICT_MAX_LEAD_PX: f32 = 1.0;

/// Drag-selection prediction extension (D-174/D-216):
/// how far past the pointer to paint the highlight
/// edge, from the pointer's horizontal velocity
/// (px/s) and the presentation-latency horizon. The
/// 300-500 px/s ramp keeps slow drags (already
/// aligned, ~370 px/s in the R18 slow probe) from
/// gaining a visible lead. Display only.
fn drag_predict_extend(vel_x: f32, horizon_ms: f32) -> f32 {
    if !vel_x.is_finite() || !horizon_ms.is_finite() {
        return 0.0;
    }
    let ramp = ((vel_x.abs() - 300.0) / 200.0).clamp(0.0, 1.0);
    (vel_x.clamp(-1500.0, 1500.0) * horizon_ms / 1000.0 * ramp)
        .clamp(-DRAG_PREDICT_MAX_LEAD_PX, DRAG_PREDICT_MAX_LEAD_PX)
}

/// Prediction horizon from the drag's frame-interval
/// EMA (ms): roughly half a frame interval — the
/// sample-to-present latency of the current frame,
/// not the travel until the next step's frame (that
/// was the dyn7 1.9x model, whose lead D-216
/// measured). 5 ms floor for prompt frames, 11 ms
/// cap for throttled ones (R20 rebalance: 0.45x,
/// was 0.55x/6-14 ms — with the 3.5 px cap the
/// horizon only shapes sub-cap speeds, where a
/// shorter horizon keeps the lead nearer Typora's
/// ~1 px); the px cap above binds first at fast
/// speeds either way.
fn drag_predict_horizon_ms(interval_ema_ms: f32) -> f32 {
    if !interval_ema_ms.is_finite() {
        return 5.0;
    }
    (interval_ema_ms * 0.45).clamp(5.0, 11.0)
}

/// Cap on the prediction lead (px past the pointer)
/// once the pointer has been still for `still_ms`
/// (D-216): the lead holds 70 ms, then decays
/// linearly to zero over 25 ms, so a stopped
/// pointer's edge is back on the pointer by ~95 ms
/// with at most `DRAG_PREDICT_MAX_LEAD_PX` (1.0 px)
/// of lead in between. R20 rebalance: dyn8
/// held 100 ms then decayed over 40 ms from an 8 px
/// cap, which measured +5~+6 px of hold overshoot
/// for 70-190 ms against Typora's none. Holding
/// past one 60 ms harness step was protecting
/// against a between-steps edge retreat, but at a
/// 3.5 px cap that retreat is sub-character and
/// lasts at most ~25 ms before the next step,
/// while the hold overshoot was the measured
/// defect — so the decay now starts just past one
/// normal step interval: starting inside it (50 ms,
/// first rebalance attempt) put a decay wake frame
/// and a retreat change between every pair of
/// steps, and those retreats presented after the
/// next step as lag_peak 38-39 px. At 70 ms no
/// wake or retreat fires between steps at either
/// probe speed, and a true stop still clears the
/// overshoot by ~95 ms. (dyn7 held 90 ms then decayed
/// over 160 ms from up to 56 px — the 200-300 ms
/// shrink-back R19 measured.) Display only — the
/// real selection and the release frame never see
/// the cap.
fn drag_predict_still_cap(still_ms: f32) -> f32 {
    if !still_ms.is_finite() || still_ms <= 70.0 {
        return DRAG_PREDICT_MAX_LEAD_PX;
    }
    (DRAG_PREDICT_MAX_LEAD_PX * (1.0 - (still_ms - 70.0) / 25.0))
        .clamp(0.0, DRAG_PREDICT_MAX_LEAD_PX)
}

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
    clip: egui::Rect,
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
        clip,
    });
}

/// Record a raw-source text run (code lines, YAML/HTML source,
/// math fallback) whose logical text is a source slice.
fn record_raw_segment(
    app: &mut OpenMdApp,
    clip: egui::Rect,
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
        clip,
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
        })
        .or_else(|| {
            // Caret parked in an empty paragraph between
            // blocks (R29 Enter-Enter-Up): no text segment
            // covers the separator, so place the caret in
            // the gap at the empty paragraph's share of it,
            // at the content column's left edge.
            let prev = app
                .sel_block_rects
                .iter()
                .filter(|b| b.src.end <= range.start)
                .last();
            let next = app
                .sel_block_rects
                .iter()
                .find(|b| b.src.start >= range.start);
            let pitch =
                app.font_size() * app.zoom * app.line_height_mult();
            match (prev, next) {
                (Some(p), Some(n)) => {
                    let sep = &app.text[p.src.end.min(app.text.len())
                        ..n.src.start.min(app.text.len())];
                    let total = sep.matches('\n').count().max(1) as f32;
                    let before = app.text[p.src.end.min(range.start)
                        ..range.start.min(app.text.len())]
                        .matches('\n')
                        .count() as f32;
                    let frac = (before / total).clamp(0.0, 1.0);
                    let y = p.rect.bottom()
                        + (n.rect.top() - p.rect.bottom()) * frac
                        - pitch * 0.5;
                    Some(egui::pos2(n.rect.left() + 4.0, y.max(p.rect.bottom())))
                }
                (Some(p), None) => {
                    Some(egui::pos2(p.rect.left() + 4.0, p.rect.bottom()))
                }
                (None, Some(n)) => Some(egui::pos2(
                    n.rect.left() + 4.0,
                    (n.rect.top() - pitch).max(0.0),
                )),
                (None, None) => None,
            }
        });
        if let Some(pos) = pos {
            // Typora caret blink: 500/500 ms (R12 D-173).
            let phase = ui.input(|i| i.time) % 1.0;
            if phase < 0.5 {
                let h = app.font_size() * app.zoom * app.line_height_mult();
                painter.rect_filled(
                    egui::Rect::from_min_size(pos, egui::vec2(2.0, h)),
                    0.0,
                    app.theme.accent,
                );
            }
            let wake = if phase < 0.5 { 0.5 - phase } else { 1.0 - phase };
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(wake.max(0.01)));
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
    // R28/dyn17 C: egui labels are selectable by
    // default, so a drag over a paragraph also built an
    // egui label selection painting the opaque
    // visuals.selection fill under the document
    // overlay's alpha fill; a bare-track right-click
    // (press elsewhere) cleared the label selection and
    // the highlight lightened 182,215,255 ->
    // 212,231,255 (6182 px, Typora diff 0). The document
    // has its own selection model (doc_sel + overlay);
    // labels in it must not keep a second one.
    ui.style_mut().interaction.selectable_labels = false;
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
    // Typora #write top padding (36px incl. the central panel's
    // 8px inset): the first block never hugs the menu bar.
    // Per-theme: Pixyll's YAML hugs it, Whitey's starts higher.
    ui.add_space(app.theme.typo.top_padding);
    // Centre the document column and cap its width (Typora-style):
    // on a wide window the text stays at a readable measure
    // instead of stretching edge to edge.
    // A user theme's `content_width` token restyles the measure.
    //
    // Narrow windows (R12 D-168, measured): below a 1400px
    // window the measure drops by 164px (Github 964 -> 800,
    // text x95 at 1000px wide) and the column always keeps
    // ~30px side padding (22 here + the central panel's 8px
    // inset) instead of running edge to edge (x11 before).
    let base_max = app.theme.content_width.unwrap_or(964.0);
    let screen = ui.ctx().screen_rect().size();
    let max_content_width = if screen.x < 1400.0 {
        (base_max - 164.0).max(320.0)
    } else {
        base_max
    };
    let avail = ui.available_width();
    // Typora's column sits 6px left of true centre at
    // 1400px (x212 vs 218, D-11).
    let target_margin = ((avail - max_content_width) / 2.0 - 6.0).max(22.0);
    // Resize margin transition (R12 D-168): with the sidebar
    // open, Typora's content margin glides over ~300 ms
    // after a window resize instead of snapping. Sidebar
    // open/close already animates via the panel width, so
    // only a screen-size change arms this.
    let mut margin = target_margin;
    if interactive {
        let resized = app
            .last_screen_size
            .is_some_and(|s| (s - screen).length() > 1.0);
        if resized
            && app.sidebar_open
            && app.sidebar_anim.is_none()
            && app.content_margin_shown.is_some()
        {
            let from = app.content_margin_shown.unwrap();
            if (from - target_margin).abs() > 1.0 {
                app.content_margin_anim = Some(Tween::new(
                    from,
                    target_margin,
                    300.0,
                    Ease::InOutCubic,
                ));
            }
        }
        app.last_screen_size = Some(screen);
        if let Some(anim) = app.content_margin_anim {
            let (value, done) = anim.value();
            margin = value;
            if done {
                app.content_margin_anim = None;
            } else {
                crate::app::request_anim_repaint(ui.ctx());
            }
        }
        app.content_margin_shown = Some(margin);
    }
    let col_w = max_content_width
        .min(avail - margin - 22.0)
        .max(50.0);
    ui.horizontal(|ui| {
        ui.add_space(margin);
        ui.vertical(|ui| {
            ui.set_width(col_w);
            render_blocks_inner(app, ui, interactive, viewport);
        });
    });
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
    // The selected-image px box re-records its rect while
    // its block renders (before that row's click routing);
    // clearing here means a deselected or virtualised-away
    // image leaves no stale rect to steal clicks (R6).
    app.image_px_rect = None;
    app.image_slider_rect = None;
    app.code_block_rects.clear();
    app.code_lang_box_rects.clear();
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
        // never dirties the document. The top space matches
        // the first-paragraph top (D-116) so the caret sits
        // where the first line of text will (D-121: the old
        // fixed 24 put it 10px low on Github).
        ui.add_space(
            app.theme.typo.first_paragraph_top * app.font_size() / 16.0 * app.zoom + 1.0,
        );
        if !interactive {
            // Blank, like Typora's empty document (no text).
            ui.label(RichText::new(""));
            return;
        }
        if !app.editing_placeholder {
            app.editing_placeholder = true;
            app.edit_buf = app.text.clone();
            app.prev_edit_buf = app.edit_buf.clone();
        }
        let font = FontId::new(
            app.font_size() * app.zoom,
            app.body_font_family(),
        );
        // D-121: Typora's empty document shows a blinking
        // caret at the body start (R7 re-measure: x218,
        // y74-95 Github 16px; the R6 round read the blink
        // off-phase as no caret and hid ours — reverted).
        // The placeholder takes focus on open, so the
        // TextEdit caret blinks here as in Typora; typing
        // commits to a real block editor. The layouter pins
        // the row height so the caret (row + egui's 3px
        // expansion) is Typora's 22px at 16px; the font's
        // natural row height gave 26.
        let caret_row = app.font_size() * app.zoom * 1.1875;
        let text_color = app.theme.text;
        let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| {
            let mut job = egui::text::LayoutJob::simple(
                buf.as_str().to_string(),
                font.clone(),
                text_color,
                wrap_width,
            );
            for section in &mut job.sections {
                section.format.line_height = Some(caret_row);
            }
            ui.fonts(|f| f.layout_job(job))
        };
        // egui sizes the caret from the TextEdit font's row
        // height, not the layouter's line height.
        let caret_font = FontId::new(
            app.font_size() * app.zoom * 0.73,
            app.body_font_family(),
        );
        let out = egui::TextEdit::multiline(&mut app.edit_buf)
            .interactive(!crate::menus::menu_press_edge(ui.ctx()))
            .font(caret_font)
            .desired_width(f32::INFINITY)
            .desired_rows(3)
            .frame(false)
            .layouter(&mut layouter)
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
            app.note_typing();
            let prev_buf = app.prev_edit_buf.clone();
            let mut transform_cursor: Option<usize> = None;
            let (batched, shift_enter) = ui.input(|i| {
                (
                    !i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))),
                    i.events.iter().any(|e| {
                        matches!(e, egui::Event::Key {
                            key: egui::Key::Enter,
                            pressed: true,
                            modifiers,
                            ..
                        } if modifiers.shift)
                    }),
                )
            });
            let cursor_char = out.cursor_range.map(|r| r.primary.index);
            if !shift_enter {
                if let Some((text, cursor)) = app.typing_transform_ctx(
                    &prev_buf,
                    &app.edit_buf.clone(),
                    false,
                    true,
                    cursor_char,
                    batched,
                ) {
                app.edit_buf = text;
                transform_cursor = Some(cursor);
                let mut state = out.state.clone();
                state.cursor.set_char_range(Some(
                    egui::text::CCursorRange::one(egui::text::CCursor::new(cursor)),
                ));
                    state.store(ui.ctx(), out.response.id);
                }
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
    let avail_w = (ui.available_width() - 2.0 * app.theme.typo.content_inset).max(50.0);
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
    // Drag-selecting (R16 D-174): force the virtualized
    // path even for small documents. The non-virtualized
    // path lays out and paints every block on every frame
    // — including the table/code/image below the fold —
    // and a drag step pays that twice (event frame + egui
    // settle frame) before the next step can land, which
    // is what made the selection edge trail the pointer
    // in bimodal bursts. Culling to the viewport (zero
    // overscan below) cuts the per-frame shape count to
    // what is actually on screen; the prefix sums reserve
    // the culled height, and the measured heights recorded
    // by the non-virtualized path keep those sums exact,
    // so nothing visible shifts. The first frame after
    // release renders everything again.
    let drag_selecting = app.drag_selecting(ui.ctx());
    let virtualize = drag_selecting
        || (count > VIRTUALIZE_MIN_BLOCKS && total_est > viewport.height() * 1.5);
    if !virtualize {
        let mut heights_changed = false;
        for idx in 0..count {
            let h = render_block_row(app, ui, idx, interactive);
            // Record measured heights (mirroring the
            // virtualized path) so a drag that forces
            // culling on a small document reserves exact
            // heights instead of estimates. The editing
            // block is excluded: its editor height is not
            // the rendered height the prefix sums describe.
            if app.editing != Some(idx)
                && idx < app.virt_heights.len()
                && app.virt_heights[idx] != h
            {
                app.virt_heights[idx] = h;
                heights_changed = true;
            }
        }
        if heights_changed && app.virt_heights.len() == count {
            app.virt_rebuild_prefix();
        }
        render_footnotes(app, ui);
        return;
    }

    // -- virtualized path -------------------------------------------------
    app.scroll_offset_y = viewport.min.y;
    // Animation frame budget (R13 D-178, dyn2 F): the 600 px
    // overscan more than doubles the blocks laid out per
    // frame. A modal/word-count fade over a settled document
    // renders just the viewport, and short wheel glides keep
    // a frame's worth; but while the sidebar slides (every
    // block re-wraps at the new width) or the width estimate
    // is still throttled (`virt_width_pending`), overscan
    // must not drop to 0: the prefix sums describe the old
    // width, so an exactly-viewport range can render shorter
    // than the viewport at the new width and leave a blank
    // strip. A small overscan covers the drift.
    let word_count_fading = app
        .word_count_opened_at
        .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(300));
    // Directional overscan (R14 D-178/D-174): leading-edge
    // cover only while a scroll animation runs, none while
    // drag-selecting — the symmetric 600 px doubled the
    // per-frame layout and starved the animation steps.
    // Block-local TextEdit drags count too (R16 D-174):
    // they never set `moved`, so they used to keep the
    // full overscan for the whole drag.
    let (overscan_top, overscan_bottom) = overscan_pair(
        app.sidebar_anim.is_some(),
        app.virt_width_pending,
        app.confirm_modal_open() || app.about_open || word_count_fading,
        drag_selecting,
        app.preview_scroll_anim.map(|a| a.to - a.from),
    );
    let vis_top = (viewport.min.y - overscan_top).max(0.0);
    let vis_bottom = viewport.max.y + overscan_bottom;
    let (first, last) = visible_range(&app.virt_prefix, vis_top, vis_bottom);
    // The block being edited and any scroll-to target must be
    // rendered even when they are outside the viewport, so
    // editing and search/outline jumps keep working — as
    // their own segments, not by expanding the range over
    // every block in between (dyn2 F: a far-away editing
    // block used to lay out the whole span each frame).
    let segments = render_segments(first, last, count, &[app.editing, app.scroll_to]);
    // Segment offsets from the pre-frame prefix sums: a
    // mid-frame reparse can clear `virt_prefix`, so the loop
    // below must not index it for the gap reservations.
    let seg_offsets: Vec<(usize, usize, f32, f32)> = segments
        .iter()
        .map(|&(a, b)| {
            (
                a,
                b,
                app.virt_prefix.get(a).copied().unwrap_or(0.0),
                app.virt_prefix.get(b).copied().unwrap_or(0.0),
            )
        })
        .collect();
    let rendered_end = segments.last().map(|seg| seg.1).unwrap_or(0);
    // Tables outside the rendered segments will not refresh
    // their toolbar rects this frame; drop them now so a
    // click at their old screen coordinates cannot edit an
    // off-screen table (v19 review B-1).
    app.table_toolbar_rects
        .retain(|(bidx, _, _, _)| segments.iter().any(|seg| (seg.0..seg.1).contains(bidx)));
    let mut delta_above = 0.0f32;
    let mut heights_changed = false;
    let mut prev_end_offset = 0.0f32;
    for &(seg_first, seg_last, seg_top, seg_bottom) in &seg_offsets {
        if seg_top > prev_end_offset {
            ui.add_space(seg_top - prev_end_offset);
        }
        prev_end_offset = seg_bottom;
        for idx in seg_first..seg_last {
            let is_editing = app.editing == Some(idx);
            let est = app.virt_heights.get(idx).copied().unwrap_or(0.0);
            // Was this block fully above the visible top
            // (overscan region) under the old prefix sums? Its
            // height correction shifts everything below it, so
            // it feeds the scroll anchor compensation.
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
                // Measured height replaces the estimate; the
                // prefix sums are rebuilt below, so the layout
                // converges on the true geometry as blocks
                // scroll into view.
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
    }
    // Footnotes live at the very end of the document; render them only
    // when the last block is on screen.
    let mut footnote_h = 0.0;
    if rendered_end == count && !segments.is_empty() && !app.parsed.footnotes.is_empty() {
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
    let consumed = app.virt_prefix[rendered_end] + footnote_h;
    if total > consumed {
        ui.add_space(total - consumed);
    }
    if virt_debug_enabled() {
        virt_frame_log(
            viewport,
            segments.first().map(|seg| seg.0).unwrap_or(0),
            rendered_end,
            total,
        );
    }
}

/// Render one top-level block (or its source editor when it is being
/// edited) plus the click interaction and the 8 px gap after it.
/// Returns the block's measured height including the gap.
fn render_block_row(app: &mut OpenMdApp, ui: &mut Ui, idx: usize, interactive: bool) -> f32 {
    // Whitey/Pixyll body text is inset inside the column while
    // the YAML block spans it full-width (R3 D-71/D-72).
    let inset = app.theme.typo.content_inset;
    if inset > 0.0
        && !matches!(app.parsed.blocks[idx].kind, BlockKind::Yaml)
    {
        let top = ui.cursor().min.y;
        let avail = ui.available_width();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            ui.add_space(inset);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.set_width((avail - 2.0 * inset).max(50.0));
                render_block_row_inner(app, ui, idx, interactive);
            });
        });
        return ui.cursor().min.y - top;
    }
    render_block_row_inner(app, ui, idx, interactive)
}

fn render_block_row_inner(app: &mut OpenMdApp, ui: &mut Ui, idx: usize, interactive: bool) -> f32 {
    let top = ui.cursor().min.y;
    if interactive && app.editing == Some(idx) {
        let top_y = ui.cursor().min.y;
        if matches!(app.parsed.blocks[idx].kind, BlockKind::Table) {
            // Cell-in-place editing (F-22): the grid stays
            // rendered, only the active cell becomes a text
            // field — never the whole-table source.
            let block = app.parsed.blocks[idx].clone();
            render_table(app, ui, &block, idx, interactive);
        } else {
            // Match the rendered first-paragraph top space
            // (D-116) so clicking into it does not jump. A
            // pending heading/list (just typed `# ` / `- `,
            // R12 D-150/D-170) keeps the paragraph's top
            // space until blur, like Typora.
            if (matches!(app.parsed.blocks[idx].kind, BlockKind::Paragraph)
                || app.pending_block_style == Some(idx)
                || matches!(app.parsed.blocks[idx].kind, BlockKind::List { .. }))
                && first_paragraph_top_applies(
                    idx,
                    app.parsed.blocks[idx].source_start,
                    true,
                )
            {
                // A list opening the document sits ~13px
                // lower than a paragraph in Typora (its top
                // margin does not collapse, R12 D-170).
                let extra = if matches!(app.parsed.blocks[idx].kind, BlockKind::List { .. }) {
                    13.0
                } else {
                    0.0
                };
                ui.add_space(
                    (app.theme.typo.first_paragraph_top + extra) * app.font_size()
                        / 16.0
                        * app.zoom,
                );
            } else if app.pending_block_style != Some(idx) {
                if let BlockKind::Heading(level) = app.parsed.blocks[idx].kind {
                    // Mirror the rendered heading's top space
                    // (first-block `first_heading_top`, else the
                    // per-level margin top) so entering the
                    // heading does not pull everything below it
                    // up: the editor used to add none, so
                    // Ctrl+Home into a Github H1 opening the
                    // document shifted the content -9px and a
                    // following wheel notch measured 129px
                    // against the pre-click frame instead of
                    // Typora's 120 (R24 wheel candidate; the
                    // wheel step itself was already 120).
                    // Pending headings keep the paragraph
                    // geometry above (D-150).
                    ui.add_space(heading_edit_top_space(
                        &app.theme.typo,
                        level,
                        idx,
                        app.font_size() / 16.0 * app.zoom,
                    ));
                }
            }
            render_editor(app, ui, idx);
        }
        let next_block = app.parsed.blocks.get(idx + 1);
        // Pending heading keeps the paragraph gap until blur
        // (D-150: the line below must not move while typing).
        // Pending list keeps the pre-R15 12px gap: its editor
        // is 4px shorter than the rendered list, whose gap
        // dropped to 8, so the line below stays put on
        // click-away (D-196).
        let gap = if table_row_gap_is_para(
            matches!(app.parsed.blocks[idx].kind, BlockKind::Table),
            app.editing,
            idx,
            app.table_trailing_para(),
        ) {
            // R27: the empty paragraph below the table is
            // the last thing in the row, so the gap after
            // the row is a paragraph's, not the table's
            // (the table->paragraph gap is inside
            // render_table, before the paragraph editor).
            block_gap_after(app, &BlockKind::Paragraph, next_block)
        } else if app.is_literal_block(idx)
            || (app.pending_block_style == Some(idx)
                && matches!(app.parsed.blocks[idx].kind, BlockKind::Heading(_)))
        {
            block_gap_after(app, &BlockKind::Paragraph, next_block)
        } else if app.pending_block_style == Some(idx)
            && matches!(app.parsed.blocks[idx].kind, BlockKind::List { .. })
        {
            12.0
        } else {
            block_gap_after(app, &app.parsed.blocks[idx].kind, next_block)
        };
        ui.add_space(gap);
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
    render_block(app, ui, &block, idx, interactive, true);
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
        if resp.clicked() && !app.inner_click && !app.sel_suppress_click && !crate::menus::menu_press_swallowed(ui.ctx()) {
            // Route the click: the row interact is topmost for clicks,
            // so inner widgets never see them — the image widget and its
            // hover buttons are unreachable directly. Use the press
            // position against the rects recorded while rendering:
            // a handle or the slider row owns the click (do nothing),
            // an image selects its alt (double click its syntax),
            // anywhere else opens the source editor as before.
            let mut handled = false;
            if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                // A press that started on the code-language
                // box floating over this row is the language
                // input's, not this block's (dyn19 A): the
                // box rect was recorded while the code block
                // above rendered this frame. Routing by the
                // press origin (not the release pos) keeps a
                // press on the box that releases just off it
                // from opening the block underneath, while a
                // press that started in this block and merely
                // releases over the box still edits it.
                let press_pos = ui
                    .input(|i| i.pointer.press_origin())
                    .unwrap_or(pos);
                if code_lang_box_owns_press(&app.code_lang_box_rects, press_pos) {
                    handled = true;
                } else if let Some((tidx, action)) =
                    app.table_toolbar_hit(pos, ui.ctx().cumulative_frame_nr())
                {
                    let idx = tidx;
                    // Table hover toolbar (+Row/−Row/+Col/−Col): the
                    // buttons were rendered inside the block, under
                    // this row interact, so their clicked() never
                    // fires — dispatch by coordinate like the other
                    // inner widgets below.
                    app.table_toolbar_click_frame =
                        ui.ctx().cumulative_frame_nr();
                    match action {
                        TableToolbarAction::AlignLeft => {
                            app.table_toolbar_align(idx, ":---")
                        }
                        TableToolbarAction::AlignCenter => {
                            app.table_toolbar_align(idx, ":---:")
                        }
                        TableToolbarAction::AlignRight => {
                            app.table_toolbar_align(idx, "---:")
                        }
                        TableToolbarAction::Menu => {
                            if app.table_toolbar_menu == Some(idx) {
                                app.table_toolbar_menu = None;
                            } else {
                                app.open_table_toolbar_menu(idx);
                            }
                        }
                        TableToolbarAction::DeleteTable => {
                            app.delete_table_block(idx)
                        }
                    }
                    handled = true;
                } else if image_px_hit(
                    app.image_px_rect,
                    idx,
                    pos,
                    ui.ctx().cumulative_frame_nr(),
                ) {
                    // Selected-image px width box owns its
                    // clicks (F-42): forward focus explicitly,
                    // the row interact is topmost.
                    app.request_image_px_focus(ui.input(|i| i.time));
                    handled = true;
                } else if app
                    .image_src_rect
                    .is_some_and(|r| r.contains(pos))
                {
                    // Expanded image source line owns its clicks:
                    // the row interact is topmost, so forward
                    // focus to the field explicitly.
                    app.image_src_focus_requested = true;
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
                    app.request_scroll_to(target);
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
                    // Inline link (R13 D-161, Typora): a plain
                    // click expands the link source inline and
                    // raises the CTRL+click notice bar instead
                    // of following the link; Ctrl/Cmd+click
                    // follows it. Clicks anywhere else in the
                    // block still edit, as before.
                    let ctx = ui.ctx().clone();
                    let open_directly = ui.input(|i| {
                        i.modifiers.ctrl || i.modifiers.command
                    });
                    let offset = app.hit_test_offset(ui, pos);
                    app.click_link(&ctx, &url, idx, offset, open_directly);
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
                    // F-43: clicking the image controls must
                    // not retain a document selection — typing
                    // after clicking what looks like a width
                    // control would replace the selection.
                    // Clearing the selection was not enough
                    // (R7): focus stayed with the document,
                    // so Ctrl+A re-selected the whole
                    // document and typing replaced it. Any
                    // click in the width area (label, slider
                    // track/knob, handles) now forwards
                    // keyboard focus to the px width box,
                    // like clicking the box itself: Ctrl+A
                    // and typing are field-local there.
                    app.preview_select_all = false;
                    app.doc_sel = None;
                    app.request_image_px_focus(ui.input(|i| i.time));
                    // D-122: a click on the slider track
                    // jumps the width to the click position
                    // (the row interact steals the click
                    // from the egui slider, so it never
                    // jumped on its own). A click on/near
                    // the knob maps to ~the current width
                    // and must not nudge it.
                    if let Some((bidx, rect, frame, cur_w, url, source_start)) =
                        app.image_slider_rect.clone()
                    {
                        if bidx == idx
                            && crate::app::table_toolbar_rect_fresh(
                                frame,
                                ui.ctx().cumulative_frame_nr(),
                            )
                            && rect.contains(pos)
                        {
                            let next = slider_click_width(rect, pos.x);
                            if next.abs_diff(cur_w) > 12 {
                                // Delayed past the double-click
                                // window (see image_slider_jump).
                                let now = ui.input(|i| i.time);
                                app.schedule_image_slider_jump(
                                    now, idx, url, source_start, next,
                                );
                                ui.ctx().request_repaint_after(
                                    std::time::Duration::from_millis(360),
                                );
                            }
                        }
                    }
                    handled = true;
                } else if let Some((url, source_start)) = app.images.image_at(idx, pos) {
                    handled = true;
                    if app.sel_click.image_double_click_for(source_start) {
                        // Double click on this image
                        // selects the whole syntax
                        // (dyn22-b: Typora `2 / 69 词`,
                        // panel 2/34). Judged by the
                        // press tracker, not egui's
                        // `double_clicked()` (300 ms):
                        // Typora's pairing is time and
                        // position only — the previous
                        // press within 500 ms / 3 px,
                        // whatever it hit (another image
                        // across a 2 px boundary, a menu
                        // covering this one), and Escape
                        // in between does not break it.
                        app.select_image_syntax(idx, &url, source_start);
                    } else {
                        // Click selects the alt text too
                        // (dyn20 A, R31: Typora `1 / 69 词`).
                        // A slow re-click on the already
                        // selected image — after Esc,
                        // which keeps the alt selection
                        // and source line, or plain —
                        // re-selects the alt the same
                        // way (dyn22-b, R33); it does
                        // not open the source editor.
                        app.select_image_alt(idx, &url, source_start);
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
                // F-44: code blocks too — their lines record
                // raw segments at content offsets, so the hit
                // test lands inside the clicked line. Without
                // this the editor opened at the block end
                // (after the closing fence) and typing
                // corrupted the fence (```X).
                let click_byte = if crate::inline_edit::supports(&block.kind)
                    || matches!(block.kind, BlockKind::CodeBlock { .. })
                {
                    ui.input(|i| i.pointer.interact_pos())
                        .and_then(|pos| app.hit_test_offset(ui, pos))
                        .map(|hit| {
                            let byte = crate::inline_edit::click_cursor_byte(
                                block.source_start..block.source_end,
                                hit,
                                &block.source,
                            );
                            if matches!(block.kind, BlockKind::CodeBlock { .. }) {
                                code_click_byte_clamp(&block.source, byte)
                            } else {
                                byte
                            }
                        })
                } else {
                    None
                };
                // No hit (empty / folded code block): still
                // land inside the fences, never after the
                // closing fence (F-44).
                let click_byte = click_byte.or_else(|| {
                    matches!(block.kind, BlockKind::CodeBlock { .. })
                        .then(|| code_click_byte_clamp(&block.source, usize::MAX))
                });
                // A code child inside a list/quote: the
                // generic hit test lands on the nearest text
                // segment (the item text) because an empty /
                // folded child records none. The recorded
                // code rect wins (F-44).
                let click_byte = ui
                    .input(|i| i.pointer.interact_pos())
                    .and_then(|pos| {
                        app.code_block_rects
                            .iter()
                            .find(|(bidx, start, end, rect, frame)| {
                                *bidx == idx
                                    && crate::app::table_toolbar_rect_fresh(
                                        *frame,
                                        ui.ctx().cumulative_frame_nr(),
                                    )
                                    && rect.contains(pos)
                                    && *start >= block.source_start
                                    && *end <= block.source_end
                                    && *end > *start
                            })
                            .map(|(_, start, end, _, _)| (*start, *end))
                    })
                    .map(|(start, end)| {
                        let rel = start - block.source_start;
                        let child = &block.source[rel..end - block.source_start];
                        let inner = click_byte
                            .filter(|byte| {
                                *byte >= rel && *byte <= rel + child.len()
                            })
                            .map(|byte| byte - rel)
                            .unwrap_or(usize::MAX);
                        rel + code_click_byte_clamp(child, inner)
                    })
                    .or(click_byte);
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
            if crate::menus::secondary_pressed_on(&resp) {
                // Claimed: the blank-area menu must not also open.
                app.inner_click = true;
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
                    let mut committed_other = false;
                    if app.doc_sel_range().is_none() {
                        if let Some(new_idx) = app.retarget_block(idx) {
                            if new_idx != idx {
                                committed_other = true;
                                idx = new_idx;
                                block = app.parsed.blocks[idx].clone();
                            }
                        }
                    } else {
                        app.focus_block = Some(idx);
                    }
                    // Bind an image menu to the cell image
                    // actually clicked (R4-03); painted rects
                    // are stale after a commit shifted blocks.
                    if app.doc_sel_range().is_none() {
                        app.sync_ctx_image_target(
                            idx,
                            (!committed_other).then_some(pos),
                        );
                    } else {
                        // Selection menu: no stale image target.
                        app.ctx_image_target = None;
                        app.ctx_image_decision_block = None;
                    }
                    let key = table_inst_key(&block);
                    if let Some(layout) = app.table_layouts.get(&key) {
                        let (row, col) = table_cell_at(layout, pos);
                        app.table_menu_target = Some((idx, row, col));
                        app.inner_click = true;
                    }
                }
            }
            let (ctx_dy, ctx_est_h) = crate::menus::ctx_variant(app, idx, -15.0);
            crate::menus::with_instant_menus(ui.ctx(), || {
                crate::menus::context_popup(&resp, ctx_dy, ctx_est_h, |ui| {
                    if doc_sel_context_menu(app, ui, idx) {
                        return;
                    }
                    crate::menus::context_menu(app, ui, idx);
                });
            });
        } else {
            // Spell right-click menu, driven from the row response
            // via the misspelled-word rects recorded while
            // rendering (the word label never sees the click).
            if crate::menus::secondary_pressed_on(&resp) {
                // Claimed: the blank-area menu must not also open.
                app.inner_click = true;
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
                    // Capture the suggestion count now for
                    // the spell variant's height estimate.
                    let spell_word = app
                        .spell_menu_target
                        .as_ref()
                        .map(|(_, w, _, _)| w.clone());
                    app.spell_menu_suggestions = spell_word
                        .map_or(0, |w| app.spell_suggest(&w).len());
                    // Bind an image menu to the image actually
                    // clicked — inline, quote and list images
                    // included — syncing the selection to it
                    // so no item acts on a previously selected
                    // image elsewhere (R4-03). After a commit
                    // the painted rects are stale; the
                    // sole-image fallback reads fresh spans.
                    if app.doc_sel_range().is_none() {
                        app.sync_ctx_image_target(
                            idx,
                            (!committed_other).then_some(pos),
                        );
                    } else {
                        // Selection menu: no stale image target.
                        app.ctx_image_target = None;
                        app.ctx_image_decision_block = None;
                    }
                }
            }
            let (ctx_dy, ctx_est_h) = crate::menus::ctx_variant(app, idx, -15.0);
            crate::menus::with_instant_menus(ui.ctx(), || {
                crate::menus::context_popup(&resp, ctx_dy, ctx_est_h, |ui| {
                if doc_sel_context_menu(app, ui, idx) {
                    return;
                }
                let spell_target = app
                    .spell_menu_target
                    .clone()
                    .filter(|(bidx, _, _, _)| *bidx == idx);
                let Some((_, word, src_start, src_end)) = spell_target else {
                    crate::menus::context_menu(app, ui, idx);
                    return;
                };
                use crate::menus::{row, sep, Row};
                let st = crate::menus::ctx_style(app);
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                let suggestions = app.spell_suggest(&word);
                if suggestions.is_empty() {
                    row(ui, &st, "ctx-spell", 220.0, Row::new(&app.t("spell.no_suggestions")).enabled(false));
                }
                for sug in suggestions {
                    if row(ui, &st, "ctx-spell", 220.0, Row::new(&sug)).clicked() {
                        app.replace_source_range(src_start..src_end, &word, &sug);
                        app.spell_menu_target = None;
                        ui.close();
                    }
                }
                sep(ui, &st, "ctx-spell", 220.0);
                if row(ui, &st, "ctx-spell", 220.0, Row::new(&app.t("spell.add_to_dictionary"))).clicked() {
                    app.spell_add_to_dictionary(&word);
                    app.spell_menu_target = None;
                    ui.close();
                }
                if row(ui, &st, "ctx-spell", 220.0, Row::new(&app.t("spell.ignore"))).clicked() {
                    app.spell_ignore(&word);
                    app.spell_menu_target = None;
                    ui.close();
                }
                });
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
    let next_block = app.parsed.blocks.get(idx + 1);
    let paragraph_kind = BlockKind::Paragraph;
    let gap_kind = if app.is_literal_block(idx) {
        &paragraph_kind
    } else {
        &block.kind
    };
    ui.add_space(block_gap_after(app, gap_kind, next_block));
    ui.cursor().min.y - top
}

/// The gap after a table row is a paragraph's only when
/// *this* table is the one being edited and its buffer
/// carries the empty paragraph below it (R27). The
/// trailing-blank state belongs to the editing session,
/// so an unbound check changed every table's gap while
/// any block (a heading Enter, another table) held a
/// trailing blank paragraph (dyn16 review P2-2).
fn table_row_gap_is_para(
    is_table: bool,
    editing: Option<usize>,
    idx: usize,
    trailing_para: bool,
) -> bool {
    is_table && editing == Some(idx) && trailing_para
}

/// Consume the text events an editor already applied
/// this frame before a structural commit re-enters the
/// just-created block later in the same frame: its
/// editor would otherwise read the same events again
/// and double the first character (`V` -> `VV`, and an
/// IME commit -> the composed character twice, dyn16
/// review P2-1). Keys (Ctrl+S in the same batch) and
/// IME preedit stay.
fn consume_applied_text_events(ctx: &egui::Context) {
    ctx.input_mut(|i| {
        i.events.retain(|ev| {
            !matches!(
                ev,
                egui::Event::Text(_)
                    | egui::Event::Paste(_)
                    | egui::Event::Ime(egui::ImeEvent::Commit(_))
            )
        })
    });
}

/// Vertical gap after a top-level block (Typora Github margins,
/// measured at 16px body: paragraph pitch extra ~12px, headings
/// get their extra top space in `render_block`). Replaces the
/// old uniform 8px, which made every block pair equally tight.
fn block_gap_after(app: &OpenMdApp, kind: &BlockKind, next_block: Option<&Block>) -> f32 {
    let next = next_block.map(|b| &b.kind);
    match kind {
        // Heading bottom margin is a per-theme typography
        // token (px at a 16px body, scaled with body size).
        // The Github/Night token values fold in lane E's
        // measured gaps (7/10/10/10/10/18 at its 1.3 heading
        // line height) plus the 1.25-line-height compensation,
        // so the measured heading ink tops do not move.
        BlockKind::Heading(level) => {
            let m = app.theme.typo.heading_margins[(*level).clamp(1, 6) as usize - 1].1
                * app.font_size()
                / 16.0
                * app.zoom;
            // Heading -> table collapses in Typora: the table
            // frame sits 13px higher than the heading's normal
            // bottom margin puts it (R3 D-41, border y138 vs
            // our 151 under an H1 ink-identical at y83).
            if matches!(next, Some(BlockKind::Table)) {
                m - app.theme.typo.heading_table_collapse * app.zoom
            } else if next_block.is_some_and(|b| {
                matches!(b.kind, BlockKind::Paragraph)
                    && b.spans.iter().any(|sp| sp.image.is_some())
                    && b.spans
                        .iter()
                        .all(|sp| sp.image.is_some() || sp.text.trim().is_empty())
            }) {
                // R6 D-115: heading -> image top margin is
                // per-theme (see `heading_image_gap`).
                m + app.theme.typo.heading_image_gap * app.font_size() / 16.0 * app.zoom
            } else if matches!(next, Some(BlockKind::List { .. })) {
                // R4 D-21: first list item ink sat low.
                m - 2.0 * app.zoom
            } else {
                m
            }
        }
        // Paragraph -> quote is tighter (R3: quote ink 5px low;
        // the quote frame's own top margin gives back 2 more).
        BlockKind::Paragraph if matches!(next, Some(BlockKind::BlockQuote)) => {
            app.theme.typo.quote_gap_before
        }
        // Paragraph -> display math: Typora's formula ink sits
        // 15px higher than the normal paragraph gap puts it.
        BlockKind::Paragraph if matches!(next, Some(BlockKind::Math { .. })) => -6.0,
        // Paragraph margin is per-theme (R7 D-116附注: Night
        // second paragraph -9 and Github list +14 under the
        // old uniform 12; see `paragraph_gap_after`). A list
        // following a paragraph additionally takes the
        // theme's own paragraph -> list gap (Github 1).
        BlockKind::Paragraph if matches!(next, Some(BlockKind::List { .. })) => {
            app.theme.typo.paragraph_list_gap_after * app.font_size() / 16.0 * app.zoom
        }
        BlockKind::Paragraph => {
            app.theme.typo.paragraph_gap_after * app.font_size() / 16.0 * app.zoom
        }
        // List -> quote is much tighter in Typora (R4 probe:
        // quote ink +10 low after a list).
        BlockKind::List { .. } if matches!(next, Some(BlockKind::BlockQuote)) => 3.0,
        // List -> list gap is per-theme too (R7: Github
        // ordered list +13 after the unordered one, last
        // task item only +2).
        BlockKind::List { .. } if matches!(next, Some(BlockKind::List { .. })) => {
            app.theme.typo.list_list_gap_after * app.font_size() / 16.0 * app.zoom
        }
        // R15 D-185/D-196: the rendered list's bottom
        // spacing was 4px more than Typora's — converting a
        // paragraph with `- ` moved the line below +17
        // (aligned) while editing, then +4 more on
        // click-away. The pending editor keeps the old
        // 12px gap (see the editing branch); the rendered
        // list and the existing-list editor take 8.
        BlockKind::List { .. } => 8.0,
        BlockKind::DefinitionList => 12.0,
        // Quote -> hr: Typora's rule sits 17px under the quote
        // bar (R3), not 21.
        BlockKind::BlockQuote if matches!(next, Some(BlockKind::Hr)) => {
            app.theme.typo.quote_hr_gap
        }
        BlockKind::BlockQuote | BlockKind::Callout { .. } => 12.0,
        BlockKind::CodeBlock { .. } => app.theme.typo.code_gap_after,
        // Diagrams carry their own layout margin; Typora's
        // gap after one is just that margin (R4 D-46).
        BlockKind::Diagram { .. } => 0.0,
        // Table -> code gap is 21px in Typora (R3).
        BlockKind::Table => app.theme.typo.table_gap_after,
        BlockKind::Hr => 7.0,
        BlockKind::Math { .. } => 13.0,
        // YAML -> heading: Typora collapses the margins, so the
        // pair is much tighter than YAML -> paragraph (lane E
        // measured 7/14; the YAML block grew 5px in R3 to its
        // measured 71px, so the gap gives those 5 back and the
        // H1 ink top stays where E verified it, D-83).
        BlockKind::Yaml if matches!(next, Some(BlockKind::Heading(_))) => 2.0,
        // TOC -> heading: per-theme gap under the TOC list
        // (R4 D-112 Github; R5 D-115 the other themes).
        BlockKind::Toc => {
            app.theme.typo.toc_geom.2 * app.font_size() / 16.0 * app.zoom
        }
        BlockKind::Yaml => 14.0,
        BlockKind::FootnoteDef { .. } => 12.0,
        BlockKind::Html => 12.0,
    }
}


/// Context menu for a cross-block selection (Copy/Cut/Paste/
/// Select All on the selection, Typora-style). Returns true when
/// shown, replacing the block/spell/table menu.
fn doc_sel_context_menu(app: &mut OpenMdApp, ui: &mut Ui, idx: usize) -> bool {
    if app.doc_sel_range().is_none() {
        return false;
    }
    crate::menus::context_menu(app, ui, idx);
    true
}

fn render_footnotes(_app: &mut OpenMdApp, _ui: &mut Ui) {
    // Definitions render in place at their source position
    // (Typora, R3 D-49); there is no collected end section.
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

/// Whether the marker-visibility layout needs one more
/// frame: the widget cursor moved away from the cursor the
/// layout was built with, the press is not being held still
/// in the editor, and either the cursor actually changed
/// this frame or the button is up. During a held press the
/// layout cursor is frozen at press time, so the mismatch
/// persists by design: held still (dyn13-b B4) or held at
/// the end of a drag, repainting cannot settle it and must
/// not spin. While drag-selecting, though, each motion
/// step changes the cursor and needs its settle frame —
/// suppressing it for the whole held press (B4 as landed)
/// left frames driven by motion events alone, and the
/// present lag turned into a whole-step selection lag
/// (R25: lag_peak median 38 vs Typora 6 at normal speed,
/// 74 fast, ~110 ms paired update beat). The release
/// frame (button up, cursor unchanged) still repaints
/// once and unfreezes the layout.
fn marker_repaint_needed(
    now: Option<&std::ops::Range<usize>>,
    cursor_for_layout: &std::ops::Range<usize>,
    held_still_editor_press: bool,
    cursor_changed: bool,
    button_down: bool,
) -> bool {
    now != Some(cursor_for_layout)
        && !held_still_editor_press
        && (cursor_changed || !button_down)
}

fn render_editor(app: &mut OpenMdApp, ui: &mut Ui, idx: usize) {
    let block = app.parsed.blocks[idx].clone();
    // F-27: a fence typed live gains its language inside the
    // editor (no fresh start_editing), so warm from the buffer's
    // fence line too; the call de-duplicates per language.
    if matches!(block.kind, BlockKind::CodeBlock { .. }) {
        let first = app.edit_buf.lines().next().unwrap_or("");
        let lang = first
            .trim_start()
            .trim_start_matches('`')
            .trim_start_matches('~')
            .trim();
        if !lang.is_empty() {
            warm_code_language(lang);
        }
    }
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
    let code_lang = match &block.kind {
        BlockKind::CodeBlock { lang } => Some(lang.clone().unwrap_or_default()),
        _ => None,
    };
    let font = if code_lang.is_some() {
        // Same size as the rendered code block (R3 D-43).
        FontId::monospace(app.font_size() * 0.875 * app.zoom)
    } else if mono {
        FontId::monospace(app.font_size() * app.zoom)
    } else {
        // F-36: instant rendering on shows a heading as
        // body-size source, so the editor font (caret
        // metrics) follows suit.
        let size = match &block.kind {
            BlockKind::Heading(level)
                if !app.config.instant_render
                    && app.pending_block_style != Some(idx) =>
            {
                app.theme.heading_size(*level, app.font_size())
            }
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
        heading_sizes: [1, 2, 3, 4, 5, 6]
            .map(|level| app.theme.heading_size(level, app.font_size()) * app.zoom),
        line_height_mult: app.line_height_mult(),
        text: app.theme.text,
        muted: app.theme.muted,
        heading: app.theme.heading,
        link: app.theme.link,
        code_bg: app.theme.code_bg,
        code_text: app.theme.code_text,
        highlight: app.theme.highlight,
        marker: if app.theme.dark {
            Color32::from_rgb(0x6a, 0x73, 0x7d)
        } else {
            Color32::from_rgb(0xc4, 0xc9, 0xce)
        },
        pending_heading: app.pending_block_style == Some(idx),
        // One paragraph pitch (R13 D-181: +39 px at Github
        // 16 px): the rendered row height (font metrics
        // floor it at 27 px, above the 25.6 line height) +
        // paragraph gap + the column's 3 px row spacing.
        trailing_blank_pitch: app.font_size()
            * app.zoom
            * app.line_height_mult().max(1.6875)
            + app.theme.typo.paragraph_gap_after * app.font_size() / 16.0 * app.zoom
            + 3.0,
    };
    // A literal paragraph (dyn20-c) lays out as paragraph
    // text: its marker is visible regular text, not a
    // heading/list/quote prefix.
    let is_literal = app.is_literal_block(idx);
    let kind_for_layout = if is_literal {
        BlockKind::Paragraph
    } else {
        block.kind.clone()
    };
    let ext_for_layout = app.ext;
    // F-36: instant_render on = block source at body size +
    // all inline markers; off = construct under cursor only,
    // block prefix hidden (Typora measured in R5).
    let show_all_markers = app.config.instant_render;
    // dyn13-b: freeze marker visibility at the press-time
    // cursor during an in-editor drag, so expanding a
    // construct's markers mid-drag cannot shift the text
    // under the pointer and shorten a forward drag
    // against its reverse (see SelDrag::layout_cursor).
    let cursor_for_layout = match &app.sel_drag {
        Some(drag) if drag.from_editor => drag
            .layout_cursor
            .clone()
            .unwrap_or_else(|| app.edit_cursor.clone().unwrap_or(0..0)),
        _ => app.edit_cursor.clone().unwrap_or(0..0),
    };
    // D-10: code_wrap off must not wrap in the editor
    // either (see editor_wrap_max_width).
    let no_wrap_code = code_lang.is_some() && !app.config.code_wrap;
    let code_tokens = app.theme.clone();
    let code_size = app.font_size() * 0.875 * app.zoom;
    let search_highlights = editor_search_highlights(app);
    let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| {
        let text = buf.as_str();
        let mut job = if let Some(lang) = &code_lang {
            // Highlighted in-place code editing (R3 D-43).
            if text.len() <= crate::inline_edit::MAX_STYLED_BYTES {
                code_editor_layout_job(text, lang, &code_tokens, code_size)
            } else {
                egui::text::LayoutJob::simple(
                    text.to_string(),
                    FontId::monospace(code_size),
                    code_tokens.code_text,
                    wrap_width,
                )
            }
        } else if text.len() <= crate::inline_edit::MAX_STYLED_BYTES {
            crate::inline_edit::layout_job_ex(
                text,
                &kind_for_layout,
                &ext_for_layout,
                &edit_theme,
                cursor_for_layout.clone(),
                show_all_markers,
            )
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
        job.wrap.max_width = editor_wrap_max_width(no_wrap_code, wrap_width);
        apply_search_highlight(&mut job, &search_highlights);
        ui.fonts(|f| f.layout_job(job))
    };
    // A quote keeps its bar + indent while editing, and a
    // level-1/2 heading keeps its rule, so focus/blur does not
    // shift the block vertically or horizontally.
    // F-36: this holds with instant rendering on too —
    // Typora's active quote keeps the bar and never shows
    // `>` (the heading `#` is the one that shows).
    let is_quote = matches!(block.kind, BlockKind::BlockQuote);
    if !no_wrap_code
        && app
            .code_hscroll_bar
            .is_some_and(|(bidx, _, _, _)| bidx == idx)
    {
        // Wrap back on (or another block kind): the
        // recorded scrollbar rect must not keep stealing
        // presses from text selection (D-10).
        app.code_hscroll_bar = None;
        app.code_hscroll_drag = None;
    }
    let frame_margin = if is_quote {
        egui::Margin {
            left: app.theme.typo.quote_geom.0,
            right: 0,
            top: 0,
            bottom: 2,
        }
    } else if code_lang.is_some() {
        // Match the rendered code block's frame so clicking
        // into it does not shift the text or the next block
        // (R6 D-43: the editor is 4px taller than the
        // rendered block — egui TextEdit's default (4,2)
        // margin, now zeroed below for code — and the hidden
        // fence lines add 1px top and bottom, so the frame
        // margins give 1 back on each side).
        let cg = app.theme.typo.code_geom;
        egui::Margin {
            left: cg.2,
            right: cg.2,
            top: cg.3 - 1,
            bottom: cg.4 - 1,
        }
    } else {
        egui::Margin::ZERO
    };
    let mut frame = egui::Frame::new().inner_margin(frame_margin);
    if code_lang.is_some() {
        let cg = app.theme.typo.code_geom;
        frame = frame
            .fill(app.theme.code_bg)
            .stroke(egui::Stroke::new(
                1.0_f32,
                cg.6.unwrap_or(Color32::TRANSPARENT),
            ))
            .corner_radius(cg.7);
    }
    // Code blocks sit inset inside the column in some themes
    // (R4 D-73); the editor keeps the same inset.
    let code_inset = if code_lang.is_some() {
        app.theme.typo.code_geom
    } else {
        (0.0, 0.0, 0, 0, 0, 0.0, None, 0.0)
    };
    // Reserved slot under the glyphs for the drag
    // prediction highlight (D-174, filled below).
    let predict_slot = ui.painter().add(egui::Shape::Noop);
    let frame_out = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            ui.add_space(code_inset.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let w = (ui.available_width() - code_inset.1).max(50.0);
                ui.set_width(w);
                frame.show(ui, |ui| {
            // R5 D-10: code_wrap off must not wrap in the
            // editor either — give the TextEdit the longest
            // line's width inside a horizontal scroll area,
            // like the rendered block. (The layouter also
            // ignores egui's viewport-capped wrap width;
            // sizing alone still wrapped, R6.)
            let editor_width = if no_wrap_code {
                // Actual layout width of the longest line
                // (R6 review): chars * width('M') under-
                // measured CJK and Tab lines, which still
                // wrapped with code_wrap off.
                let longest = longest_line_layout_width(
                    ui,
                    &app.edit_buf,
                    FontId::monospace(code_size),
                    app.config.tab_width.max(1) as usize,
                    app.theme.text,
                );
                (longest + 24.0).max(ui.available_width())
            } else {
                f32::INFINITY
            };
            // Code blocks: desired_rows must not count the
            // fence lines — egui's minimum height is
            // rows*row_height, so counting fences made the
            // editor 4px taller than the rendered block
            // (one-line blocks a full pitch taller) and the
            // next block jumped on click (R5 D-43). The
            // galley (content pitch + 1px fence lines)
            // drives the height instead.
            let editor_rows = if code_lang.is_some() { 1 } else { rows };
            // Heading editor bottom margin: not a constant
            // (see heading_edit_bottom_margin). Instant
            // rendering keeps the old -7: the heading
            // shrinks to body-size source there, so the
            // sentinel movement is the mode's own, not a
            // margin residual.
            let heading_bottom = if matches!(block.kind, BlockKind::Heading(_))
                && app.pending_block_style != Some(idx)
                && !app.config.instant_render
            {
                heading_edit_bottom_margin(
                    font.size,
                    ui.fonts(|f| f.row_height(&font)),
                    ui.spacing().interact_size.y,
                )
            } else {
                -7
            };
            let editor = egui::TextEdit::multiline(&mut app.edit_buf)
                .interactive(!crate::menus::menu_press_edge(ui.ctx()))
                // Stable id (F-15): the auto id shifted when
                // the find bar closed, so the editor that
                // Esc-from-find landed in lost its focus and
                // committed before typing could land.
                .id_salt(("block-editor", idx))
                .font(font)
                .frame(false)
                // Code editor: no TextEdit margin (see frame
                // margin above); prose keeps the default.
                // List editor (F-36 R7): item rows carry the
                // rendered pitch (see inline_edit
                // list_row_overrides) with glyphs top-aligned,
                // so the top margin grows by 2 to put the
                // first ink where the rendered row puts it,
                // and the bottom margin goes negative — the
                // last row's pitch padding already covers the
                // space the rendered block leaves below its
                // last item, so the next block does not move.
                // Prose margin vertical is 0, not egui's
                // default 2: the 2+2 made every prose editor
                // 4 px taller than the rendered block (ink
                // +2, line below +4 on click-into-block and
                // on `# ` conversion, R13 D-150), where
                // Typora's active line sits exactly on the
                // rendered line. The list bottom margin
                // absorbs the same 4 px so a `- ` conversion
                // still moves the line below by Typora's
                // +17, not +21 (R13 D-170/D-185).
                // Per-kind click-into measurement (dyn2-G,
                // Github 16px, ink/sentinel-below deltas):
                // paragraph -1/0, quote 0/0 keep (4,0);
                // existing list -1/-4 (bottom -10 was tuned
                // for the pending conversion, not for
                // clicking an existing list) and footnote
                // +1/+4 get per-kind compensation below,
                // pending conversions keep the R13 margins;
                // heading -1/+10 is handled at the rule
                // below plus its margin; non-inline blocks
                // were never part of the R13 prose
                // calibration, so they keep egui's default
                // (4,2) instead of inheriting the prose -4
                // (html then compensates to 0/0 below;
                // math/yaml source expansion pushes the
                // sentinel +28/+26 regardless — inherent
                // to showing fences/front-matter rows, not
                // a margin effect).
                .margin(if code_lang.is_some() {
                    egui::Margin::ZERO
                } else if is_literal {
                    // Literal paragraph: paragraph margin.
                    egui::Margin::symmetric(4, 0)
                } else if matches!(block.kind, BlockKind::List { .. }) {
                    if app.pending_block_style == Some(idx) {
                        egui::Margin {
                            left: 4,
                            right: 4,
                            top: 4,
                            bottom: -10,
                        }
                    } else {
                        // Existing list: ink -1, sentinel -4
                        // measured; top +1 / bottom +3.
                        egui::Margin {
                            left: 4,
                            right: 4,
                            top: 5,
                            bottom: -7,
                        }
                    }
                } else if matches!(block.kind, BlockKind::FootnoteDef { .. }) {
                    // Ink +1, sentinel +4 measured.
                    egui::Margin {
                        left: 4,
                        right: 4,
                        top: -1,
                        bottom: -3,
                    }
                } else if matches!(block.kind, BlockKind::Heading(_))
                    && app.pending_block_style != Some(idx)
                {
                    // Bottom absorbs the editor-vs-rendered
                    // height residual (see
                    // heading_edit_bottom_margin): the old
                    // constant -7 (dyn13-c) was only right
                    // for a Github first-block H1 at 16px
                    // (sentinel 0; mid-document H2 -1, H6
                    // -4, Night H1 +6, Whitey H2 -17 in the
                    // dyn13-c review measurement).
                    egui::Margin {
                        left: 4,
                        right: 4,
                        top: 0,
                        bottom: heading_bottom,
                    }
                } else if matches!(block.kind, BlockKind::Html) {
                    // Ink -1 / sentinel -3 at (4,2) measured.
                    egui::Margin {
                        left: 4,
                        right: 4,
                        top: 3,
                        bottom: 4,
                    }
                } else if matches!(
                    block.kind,
                    BlockKind::Paragraph
                        | BlockKind::BlockQuote
                        | BlockKind::Heading(_)
                ) {
                    // Paragraph/quote, and the pending
                    // heading (R13 conversion geometry).
                    egui::Margin::symmetric(4, 0)
                } else {
                    egui::Margin::symmetric(4, 2)
                })
                .desired_width(editor_width)
                .desired_rows(editor_rows);
            if no_wrap_code {
                // D-10: drive the horizontal scrollbar from
                // raw pointer state (like image handles).
                // The egui scrollbar under the block row /
                // TextEdit never won the drag — it became a
                // text selection instead of scrolling.
                if app
                    .code_hscroll_bar
                    .is_some_and(|(bidx, _, _, _)| bidx != idx)
                {
                    app.code_hscroll_offset = 0.0;
                    app.code_hscroll_drag = None;
                }
                let (pressed, down, released, pointer_pos) = ui.input(|i| {
                    (
                        i.pointer.primary_pressed(),
                        i.pointer.primary_down(),
                        i.pointer.primary_released(),
                        i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                    )
                });
                if let (Some((bidx, bar, content_w, viewport_w)), Some(pos)) =
                    (app.code_hscroll_bar, pointer_pos)
                {
                    if bidx == idx && content_w > viewport_w {
                        let max_off = content_w - viewport_w;
                        let thumb_w = (viewport_w * viewport_w / content_w)
                            .clamp(24.0, bar.width());
                        let track = (bar.width() - thumb_w).max(1.0);
                        if pressed && bar.contains(pos) && !crate::menus::menu_press_swallowed(ui.ctx()) {
                            let thumb_left = bar.left()
                                + track * (app.code_hscroll_offset / max_off);
                            let grab = pos.x - thumb_left;
                            app.code_hscroll_drag = Some(
                                if (0.0..=thumb_w).contains(&grab) {
                                    grab
                                } else {
                                    thumb_w / 2.0
                                },
                            );
                        }
                        if let Some(grab) = app.code_hscroll_drag {
                            if down {
                                app.code_hscroll_offset =
                                    ((pos.x - grab - bar.left()) / track * max_off)
                                        .clamp(0.0, max_off);
                                app.inner_click = true;
                                ui.ctx().request_repaint();
                            }
                            if released || !down {
                                app.code_hscroll_drag = None;
                                app.inner_click = true;
                            }
                        }
                    }
                }
                let scroll_out = egui::ScrollArea::horizontal()
                    .id_salt(("code-editor-hscroll", idx))
                    .auto_shrink([false, true])
                    .horizontal_scroll_offset(app.code_hscroll_offset)
                    .show(ui, |ui| {
                        ui.set_min_width(editor_width);
                        editor.layouter(&mut layouter).show(ui)
                    });
                if app.code_hscroll_drag.is_none() {
                    // Wheel / scroll-to-caret readback.
                    app.code_hscroll_offset = scroll_out.state.offset.x;
                }
                let inner_rect = scroll_out.inner_rect;
                app.code_hscroll_bar = Some((
                    idx,
                    // inner_rect is the prepare-stage rect
                    // (its height is not the content height);
                    // the bar sits below the content.
                    egui::Rect::from_min_size(
                        egui::pos2(
                            inner_rect.left(),
                            inner_rect.top() + scroll_out.content_size.y,
                        ),
                        egui::vec2(inner_rect.width(), 14.0),
                    ),
                    scroll_out.content_size.x,
                    inner_rect.width(),
                ));
                scroll_out.inner
            } else if inline_expand || code_lang.is_some() {
                editor.layouter(&mut layouter).show(ui)
            } else {
                editor.show(ui)
            }
                })
            })
            .inner
        })
        .inner;
    let out = frame_out.inner;
    if is_quote {
        let rect = frame_out.response.rect;
        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(
                    rect.min.x + app.theme.typo.quote_geom.1,
                    rect.min.y,
                ),
                egui::vec2(app.theme.typo.quote_geom.2, rect.height()),
            ),
            0.0,
            app.theme.quote_bar,
        );
    }
    if inline_expand {
        // F-36: paint the rendered bullet / number /
        // checkbox / nested quote bar over the hidden
        // prefix slot (see inline_edit::prefix_overlays).
        draw_editor_prefix_overlays(app, ui, &out, &block.kind);
    }
    if let Some(lang) = &code_lang {
        // Language box below the block's bottom-right while
        // the cursor is inside it, like Typora (R3 D-43).
        if !lang.is_empty() {
            let rect = frame_out.response.rect;
            let font = FontId::monospace(12.0);
            // Typora's language box is a fixed 182x26 input
            // with the text centred, not a shrink-wrapped
            // pill at the right edge (R4 D-43).
            // R8 D-43: Typora's box top is 471, 4px below
            // ours on the frame bottom (467).
            let bar = egui::Rect::from_min_size(
                egui::pos2(rect.right() - 182.0, rect.bottom() + 4.0),
                egui::vec2(182.0, 26.0),
            );
            let painter = ui.ctx().layer_painter(egui::LayerId::new(
                egui::Order::Middle,
                egui::Id::new(("code-lang-box", idx)),
            ));
            // Boxed input look (R5 D-43): Typora's label is a
            // bordered box with centred text on the 248
            // `panel_alt` face (R20 btn20 hover/press;
            // the pre-R5 panel_alt fill had no border and
            // read as plain text against the next block).
            // Register for the press routing (selection
            // drag exclusion + commit scroll pin, D-199)
            // and paint Typora's blue focus border in the
            // press frame itself (D-169 first change).
            app.code_lang_box_rects.push((idx, bar));
            // Press must have started on the box (R4-09):
            // dragging over it with the button held from
            // elsewhere is not a press on the language bar.
            let pressed_on = ui.input(|i| {
                i.pointer.primary_down()
                    && i.pointer
                        .press_origin()
                        .is_some_and(|p| bar.contains(p))
            });
            let border = if pressed_on {
                ui.style().visuals.selection.stroke.color
            } else {
                app.theme.border
            };
            painter.rect(
                bar,
                2.0,
                code_lang_box_face(&app.theme),
                egui::Stroke::new(1.0_f32, border),
                egui::StrokeKind::Inside,
            );
            painter.text(
                bar.center() - egui::vec2(0.0, 1.0),
                Align2::CENTER_CENTER,
                lang,
                font,
                app.theme.text,
            );
        }
    }
    if let BlockKind::Heading(level) = block.kind {
        if !app.config.instant_render && app.pending_block_style != Some(idx) {
            // Mirror the rendered heading's rule for this
            // theme/level (dyn13-c review): the editor used
            // to draw the Github Full rule under every
            // H1/H2, so Night/Pixyll/Whitey H1 and
            // Newsprint H2 gained a rule (and 5px) on
            // click-in that the rendered heading does not
            // have, and Whitey H2 lost its 14px Text rule
            // for a 5px Full one (sentinel -17).
            draw_heading_rule(app, ui, level);
        }
    }
    // F-39: the active block gets spell wavy underlines too
    // (previously only non-active rendered blocks did, so
    // clicking into a misspelled paragraph hid every wave).
    if inline_expand && app.spell_enabled() {
        draw_editor_spell_waves(app, ui, &out.galley, out.galley_pos, &block.kind);
    }
    // Typing transforms (auto-pair / smart punctuation / tab
    // width / Enter continuation + Preview block generation);
    // disabled inside code/diagram blocks. Shift+Enter is a
    // soft break: no transform at all that frame.
    if out.response.changed() {
        app.note_typing();
        // A lone fence opener line (` ```rust ` / `$$`) parses as
        // a code/math block already, but Enter must still run
        // the Preview transform that generates the closing
        // fence (F-02).
        let fence_opener_only = {
            let prev = app.prev_edit_buf.trim();
            !prev.contains('\n')
                && (prev.starts_with("```")
                    || prev.starts_with("~~~")
                    || prev == "$$")
        };
        let in_code = !fence_opener_only
            && matches!(
                block.kind,
                openmd_markdown::BlockKind::CodeBlock { .. }
                    | openmd_markdown::BlockKind::Diagram { .. }
            );
        let preview_breaks = fence_opener_only
            || !matches!(
            block.kind,
            openmd_markdown::BlockKind::CodeBlock { .. }
                | openmd_markdown::BlockKind::Diagram { .. }
                | openmd_markdown::BlockKind::Math { .. }
                | openmd_markdown::BlockKind::Table
                | openmd_markdown::BlockKind::Html
                | openmd_markdown::BlockKind::Yaml
                | openmd_markdown::BlockKind::FootnoteDef { .. }
            );
        let (batched, shift_enter) = ui.input(|i| {
            (
                !i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))),
                i.events.iter().any(|e| {
                    matches!(e, egui::Event::Key {
                        key: egui::Key::Enter,
                        pressed: true,
                        modifiers,
                        ..
                    } if modifiers.shift)
                }),
            )
        });
        let mut cursor_byte = out.cursor_range.map(|r| {
            let range = r.as_sorted_char_range();
            crate::util::char_range_to_byte_range(
                &app.edit_buf,
                range.start,
                range.end,
            )
            .0
        });
        if !shift_enter {
            // F-44: typing at the closing fence's line
            // start (empty/folded code landing) becomes a
            // content line, never merges into the fence.
            let fence_fix = {
                let primary_byte = out.cursor_range.map(|r| {
                    app.edit_buf
                        .char_indices()
                        .nth(r.primary.index)
                        .map(|(b, _)| b)
                        .unwrap_or(app.edit_buf.len())
                });
                code_fence_end_insert_fix(
                    &app.prev_edit_buf.clone(),
                    &app.edit_buf.clone(),
                    primary_byte,
                    app.code_dragout_scope
                        || app.code_empty_content_scope.as_deref()
                            == Some(app.prev_edit_buf.as_str()),
                )
            };
            if let Some((text, cursor)) = fence_fix.or_else(|| {
                app.typing_transform_ctx(
                    &app.prev_edit_buf.clone(),
                    &app.edit_buf.clone(),
                    in_code,
                    preview_breaks,
                    out.cursor_range.map(|r| r.primary.index),
                    batched,
                )
            }) {
                app.edit_buf = text;
                cursor_byte = Some(
                    app.edit_buf
                        .char_indices()
                        .nth(cursor)
                        .map(|(b, _)| b)
                        .unwrap_or(app.edit_buf.len()),
                );
                if let Some(byte) = cursor_byte {
                    app.edit_cursor = Some(byte..byte);
                }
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
        // The buffer became a different block (or several):
        // commit and re-enter at the cursor so the rest of
        // the session edits the block the cursor is actually
        // in, with that block's rendering and Enter rules.
        if let Some(byte) = cursor_byte {
            if app.maybe_commit_structural_edit(byte) {
                // R14 D-192: the block loop keeps going this
                // frame and reaches the just-created block
                // (when content follows it, the frame-start
                // block count still covers its index), so
                // its editor renders a second time in the
                // same frame with `edit_just_started` set.
                // The buffered-typing path below would then
                // re-insert this frame's text events — which
                // this editor already applied — into the new
                // block: Enter mid-document then typing X
                // landed as "XX" (only the first character,
                // only with following content; at the
                // document end the loop never reaches the
                // new block that frame). Consume the applied
                // text events so the re-entered editor sees
                // a clean frame; keys (Ctrl+S in the same
                // batch) stay.
                consume_applied_text_events(ui.ctx());
                return;
            }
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
            let prev_buf = app.edit_buf.clone();
            app.edit_buf.insert_str(byte, &typed);
            // F-44: same fence-end protection on this
            // buffered-typing path as on changed() above.
            let (fixed, fixed_char) = {
                match code_fence_end_insert_fix(
                    &prev_buf,
                    &app.edit_buf.clone(),
                    Some(byte + typed.len()),
                    app.code_dragout_scope
                        || app.code_empty_content_scope.as_deref()
                            == Some(prev_buf.as_str()),
                ) {
                    Some((text, cursor)) => (Some(text), Some(cursor)),
                    None => (None, None),
                }
            };
            if let Some(text) = fixed {
                app.edit_buf = text;
            }
            app.prev_edit_buf = app.edit_buf.clone();
            let new_char =
                fixed_char.unwrap_or_else(|| cursor_char + typed.chars().count());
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
                // Tab is editor input (table cells, list indent,
                // literal tab), never focus traversal (F-22).
                tab: true,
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
    if !show_all_markers {
        // Marker visibility follows the cursor (F-36); the
        // layouter captured the cursor from frame start, so a
        // move inside the widget needs one more frame.
        let now = out.cursor_range.map(|r| {
            let range = r.as_sorted_char_range();
            let (s, e) =
                char_range_to_byte_range(&app.edit_buf, range.start, range.end);
            s..e
        });
        // The suppression covers only a press held still
        // in the editor (dyn13-b B4): with the layout
        // cursor frozen at press time, a click held still
        // keeps `now != cursor_for_layout` on every frame,
        // and the old distance-gated check requested a
        // repaint each one — a self-sustaining spin for as
        // long as the button stayed down. B4 as landed
        // suppressed the whole held press, drag included,
        // so no settle frame was ever requested while
        // drag-selecting and the selection edge fell a
        // whole motion step behind (R25 regression:
        // lag_peak median 38/74 px, ~110 ms paired beat).
        // Now a drag step that actually moved the cursor
        // requests its settle frame again; holding the
        // finished selection still (cursor unchanged,
        // button down) does not spin, and the release
        // frame (button up) repaints once and unfreezes.
        // `app.edit_cursor` still holds last frame's
        // cursor here — it is updated below.
        let (button_down, held_still_editor_press) = ui.input(|i| {
            let down = i.pointer.button_down(egui::PointerButton::Primary);
            let still = down
                && app.sel_drag.as_ref().is_some_and(|drag| {
                    drag.from_editor
                        && !drag.moved
                        && i.pointer.latest_pos().is_some_and(|pos| {
                            pos.distance(drag.press_pos) <= 4.0
                        })
                });
            (down, still)
        });
        let cursor_changed = now.as_ref() != app.edit_cursor.as_ref();
        if marker_repaint_needed(
            now.as_ref(),
            &cursor_for_layout,
            held_still_editor_press,
            cursor_changed,
            button_down,
        ) {
            ui.ctx().request_repaint();
        }
    }
    if app.pending_edit_cursor.is_none()
        && !crate::menus::menu_press_swallowed(ui.ctx())
    {
        app.edit_cursor = out.cursor_range.map(|r| {
        let range = r.as_sorted_char_range();
            let (s, e) = char_range_to_byte_range(&app.edit_buf, range.start, range.end);
            s..e
        });
    }
    // Record the selection's screen rect for the floating toolbar.
    if !crate::menus::menu_press_swallowed(ui.ctx()) {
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
    }
    // Drag-selection prediction (R17 D-174): a motion
    // step's selection only becomes visible after the
    // event frame paints, and egui then paints a settle
    // frame before the next step can land, so at a fast
    // drag the highlight edge trails the pointer by up
    // to two steps. Paint the highlight extended to
    // where the pointer is heading (velocity x an
    // adaptive horizon, capped; see
    // `drag_predict_extend`), in the reserved slot
    // under the glyphs.
    // Display only: the real selection, copy content
    // and the release frame are untouched, and the
    // extension is capped at the row's text end.
    if app.drag_selecting(ui.ctx()) {
        if let Some(range) = out.cursor_range {
            let sorted = range.as_sorted_char_range();
            if sorted.start < sorted.end {
                let (pos, vel, now) = ui.input(|i| {
                    (i.pointer.latest_pos(), i.pointer.velocity(), i.time)
                });
                if let Some(pos) = pos {
                    let primary = out
                        .galley
                        .pos_from_cursor(range.primary)
                        .translate(out.galley_pos.to_vec2());
                    // The primary cursor's row, with its
                    // text bounds (glyph extents, not the
                    // wrap width).
                    let row = out.galley.rows.iter().find_map(|r| {
                        let rect = r.rect().translate(out.galley_pos.to_vec2());
                        if pos.y < rect.top() - 4.0
                            || pos.y > rect.bottom() + 4.0
                            || (primary.center().y - rect.center().y).abs()
                                >= rect.height()
                        {
                            return None;
                        }
                        let text_left = r
                            .glyphs
                            .iter()
                            .find(|g| !g.chr.is_whitespace())
                            .map(|g| g.pos.x + out.galley_pos.x)
                            .unwrap_or(rect.left());
                        let text_right = r
                            .glyphs
                            .iter()
                            .filter(|g| !g.chr.is_whitespace())
                            .map(|g| g.max_x() + out.galley_pos.x)
                            .fold(rect.left(), f32::max);
                        Some((rect, text_left, text_right))
                    });
                    if let Some((row, text_left, text_right)) = row {
                        let rightward = range.primary.index >= range.secondary.index;
                        // Frame-interval EMA for the
                        // adaptive horizon: intervals are
                        // capped so the idle gap before a
                        // slow step does not inflate it,
                        // and the EMA starts at a prompt
                        // frame's cadence so a fresh drag
                        // does not lead until throttling
                        // is actually measured.
                        let mut interval_ema = 12.0_f32;
                        // Last time the pointer actually
                        // moved (row/direction changes count
                        // as movement): drives the still
                        // decay below.
                        let mut last_move = now;
                        if let Some((
                            prev_right,
                            _,
                            prev_pos,
                            prev_top,
                            prev_time,
                            prev_ema,
                            prev_move,
                        )) = app.drag_predict
                        {
                            interval_ema = prev_ema;
                            let interval_ms =
                                ((now - prev_time) * 1000.0) as f32;
                            if (1.0..=100.0).contains(&interval_ms) {
                                interval_ema = prev_ema * 0.65
                                    + interval_ms.min(25.0) * 0.35;
                            }
                            if (pos.x - prev_pos).abs() < 0.5
                                && prev_right == rightward
                                && (prev_top - row.top()).abs() < 1.0
                            {
                                last_move = prev_move;
                            }
                        }
                        let still_ms = ((now - last_move) * 1000.0) as f32;
                        let extend = drag_predict_extend(
                            vel.x,
                            drag_predict_horizon_ms(interval_ema),
                        );
                        let mut pred_x = pos.x + extend;
                        // Monotonic edge while the pointer
                        // keeps moving the same way: egui's
                        // settle frame recomputes velocity
                        // from a decaying history and would
                        // otherwise pull the edge back. The
                        // pin releases once the pointer has
                        // been still 70 ms (R20 D-216, with
                        // the still cap below): past one
                        // normal step interval the velocity
                        // decay is real stopping, and
                        // pinning the peak edge beyond that
                        // was the hold overshoot Typora does
                        // not have. Releasing inside the
                        // step interval (35 ms, first
                        // attempt) made the edge retreat
                        // between steps and those retreat
                        // changes presented after the next
                        // step as lag_peak 38-39 px.
                        if still_ms <= 70.0 {
                            if let Some((
                                prev_right,
                                prev_edge,
                                prev_pos,
                                prev_top,
                                _,
                                _,
                                _,
                            )) = app.drag_predict
                            {
                                if prev_right == rightward
                                    && (prev_top - row.top()).abs() < 1.0
                                    && ((rightward && pos.x >= prev_pos - 2.0)
                                        || (!rightward
                                            && pos.x <= prev_pos + 2.0))
                                {
                                    pred_x = if rightward {
                                        pred_x.max(prev_edge)
                                    } else {
                                        pred_x.min(prev_edge)
                                    };
                                }
                            }
                        }
                        // Still decay (dyn7 review P2):
                        // once the pointer stops, the held
                        // lead falls back onto it instead
                        // of painting past a stationary
                        // pointer until release.
                        let cap = drag_predict_still_cap(still_ms);
                        pred_x = if rightward {
                            pred_x.min(pos.x + cap)
                        } else {
                            pred_x.max(pos.x - cap)
                        };
                        let rect = if rightward {
                            let x0 = primary.left();
                            let x1 = pred_x.min(text_right);
                            (x1 > x0 + 1.0).then(|| {
                                egui::Rect::from_min_max(
                                    egui::pos2(x0, primary.top()),
                                    egui::pos2(x1, primary.bottom()),
                                )
                            })
                        } else {
                            let x1 = primary.right();
                            let x0 = pred_x.max(text_left);
                            (x0 < x1 - 1.0).then(|| {
                                egui::Rect::from_min_max(
                                    egui::pos2(x0, primary.top()),
                                    egui::pos2(x1, primary.bottom()),
                                )
                            })
                        };
                        // Record state even when the
                        // extension paints nothing (real
                        // edge already past it), so the
                        // interval EMA stays continuous.
                        app.drag_predict = Some((
                            rightward,
                            if rightward {
                                pred_x.min(text_right)
                            } else {
                                pred_x.max(text_left)
                            },
                            pos.x,
                            row.top(),
                            now,
                            interval_ema,
                            last_move,
                        ));
                        // Keep frames coming while a held
                        // lead still has to decay: a stopped
                        // pointer produces no motion frames
                        // of its own, and gating the wake on
                        // a settle frame arriving after 45 ms
                        // still left the lead hanging ~500 ms
                        // when no such frame came (measured).
                        // The wake is timed to the decay
                        // start (70 ms still, D-216 R20
                        // rebalance), not a flat 16 ms
                        // cadence painting extra full
                        // frames between motion steps;
                        // eframe drops repaint requests more
                        // than a pass old, so it only lands
                        // if no motion frame supersedes it.
                        // Once decaying it repeats every
                        // 8 ms until the lead is gone.
                        if (pred_x - pos.x).abs() > 0.5 {
                            let delay_ms = (74.0 - still_ms).clamp(8.0, 74.0);
                            ui.ctx().request_repaint_after(
                                std::time::Duration::from_millis(delay_ms as u64),
                            );
                        }
                        if let Some(rect) = rect {
                            ui.painter().set(
                                predict_slot,
                                egui::Shape::rect_filled(
                                    rect,
                                    0.0,
                                    app.theme.selection,
                                ),
                            );
                        }
                    }
                }
            }
        }
    } else {
        app.drag_predict = None;
    }
    // Typing that already landed in this first editor frame
    // (placeholder -> block switch: focus carries over and the
    // next characters arrive before this code runs) makes the
    // pending cursor stale: applying it would move the cursor
    // back into the middle of the batched text and the following
    // characters would insert there, reordering the input
    // ("au" + pending 2, then "tof" already in, then "oc"
    // inserted at 2). Keep the cursor where the typing left it.
    let was_just_started = app.edit_just_started;
    let just_started_typed = app.edit_just_started && out.response.changed();
    if app.edit_just_started {
        out.response.request_focus();
        // Focus only takes effect next frame; make sure that
        // frame happens even when nothing else repaints (F-15:
        // Esc from find landed in the editor but no frame
        // followed, so typing went nowhere).
        ui.ctx().request_repaint();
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
        // A press that dismissed a menu surrendered the
        // editor's focus (press-elsewhere); the session
        // and caret stay, focus comes back.
        if crate::menus::menu_press_swallowed(ui.ctx()) {
            out.response.request_focus();
            return;
        }
        // A press on the scrollbar strip (either button:
        // track page, handle drag, bare-track right-click)
        // likewise leaves the session untouched in Typora
        // (R27/dyn16 B); committing here exited the editor
        // and reflowed the text on a track right-click.
        if crate::menus::sbar_strip_pressed(ui.ctx()) {
            out.response.request_focus();
            return;
        }
        // R14 D-194 (editor-selection form): pressing the
        // status-bar word-count cluster (or its card)
        // surrendered the editor's focus and the commit
        // below dropped the selection before the panel
        // could show it. Typora keeps the selection; keep
        // the session and take focus back — the cluster's
        // click still fires on release.
        {
            // Require a held press that started on the
            // cluster/card: a parked mouse over the cluster
            // must not steal focus back from a newly opened
            // input (Ctrl+P / Ctrl+F / Settings).
            let screen = ui.ctx().screen_rect();
            let (primary_down, press_origin, pressed_pos) = ui.input(|i| {
                (
                    i.pointer.primary_down(),
                    i.pointer.press_origin(),
                    i.events.iter().find_map(|e| match e {
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: true,
                            ..
                        } => Some(*pos),
                        _ => None,
                    }),
                )
            });
            if crate::app::status_cluster_press(
                screen,
                primary_down,
                press_origin,
                pressed_pos,
                app.word_count_open,
            ) {
                out.response.request_focus();
                return;
            }
        }
        // F-28: this editor session started this very frame
        // (blank-area click above/below while another edit was
        // open: the click surrendered the old editor's focus,
        // the pointer handler committed it and re-entered at
        // the click offset, and this widget — same id — reports
        // that surrender as lost_focus). Committing here closed
        // the brand-new session before any typing, so the next
        // word went nowhere. Keep the session and take focus.
        if was_just_started {
            out.response.request_focus();
            return;
        }
        // D-10: pressing the no-wrap code editor's
        // horizontal scrollbar surrenders the TextEdit's
        // focus; committing here exited the editor before
        // the drag could scroll. Keep the session (the
        // drag state was set above, before the widget
        // showed) and take focus back.
        if app.code_hscroll_drag.is_some() {
            out.response.request_focus();
            return;
        }
        // Defence in depth (B1): Escape is normally consumed in
        // handle_shortcuts before rendering, so focus is never
        // lost to it. If an Escape still lands here (a path
        // that skipped handle_shortcuts), it must open/close
        // completion or leave the editor committing the buffer
        // (escape_edit) — never roll the edit back — and focus
        // goes back to the editor when the popup opens.
        if !app.ime_composing && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            if app.completion.is_some() {
                // Just opened this frame (handle_shortcuts) or
                // focus was stolen: keep the popup, take focus
                // back. Esc-to-close is handled pre-render.
                out.response.request_focus();
                return;
            }
            if app.word_count_open {
                app.close_word_count_panel();
                out.response.request_focus();
                return;
            }
            if app.try_open_completion() {
                out.response.request_focus();
                return;
            }
            app.escape_edit();
            return;
        }
        app.completion = None;
        // Pressing the code-language box commits the code
        // editor and focuses the label input; egui then
        // scrolled to that input and the document jumped
        // (R14 D-199, title out of view). Pin the scroll
        // offset across the transition frames.
        let press_on_lang_box = ui.input(|i| {
            i.pointer.primary_down()
                && i.pointer.press_origin().is_some_and(|pos| {
                    app.code_lang_box_rects
                        .iter()
                        .any(|(_, r)| r.contains(pos))
                })
        });
        if press_on_lang_box {
            app.preview_scroll_pin = Some((app.doc_scroll_y, 3));
            app.inner_click = true;
        }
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
                    .fade_in(false)
                    .order(egui::Order::Foreground)
                    .fixed_pos(egui::pos2(
                        out.response.rect.min.x,
                        out.response.rect.max.y + 2.0,
                    ))
                    .show(ui.ctx(), |ui| {
                        // Typora completion card: white, soft
                        // shadow, ~172px wide, left-aligned
                        // 32px rows (emoji + :name:).
                        egui::Frame::new()
                            .fill(app.theme.bg)
                            .stroke(egui::Stroke::new(1.0_f32, app.theme.border))
                            .corner_radius(6.0)
                            .inner_margin(egui::Margin::symmetric(4, 4))
                            .shadow(egui::Shadow {
                                offset: [0, 4],
                                blur: 16,
                                spread: 0,
                                color: Color32::from_black_alpha(50),
                            })
                            .show(ui, |ui| {
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    for (i, (label, _)) in comp.items.iter().enumerate() {
                                        let (rect, resp) = ui.allocate_exact_size(
                                            egui::vec2(172.0, 32.0),
                                            egui::Sense::click(),
                                        );
                                        if i == comp.selected || resp.hovered() {
                                            ui.painter().rect_filled(rect, 4.0, app.theme.panel_alt);
                                        }
                                        ui.painter().text(
                                            egui::Pos2::new(rect.left() + 10.0, rect.center().y),
                                            egui::Align2::LEFT_CENTER,
                                            label,
                                            egui::FontId::new(13.0, egui::FontFamily::Proportional),
                                            app.theme.text,
                                        );
                                        if resp.clicked() && !crate::menus::menu_press_swallowed(ui.ctx()) {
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
    // leave/commit the block edit. Otherwise Escape first tries
    // to open emoji/math completion (Typora), and only leaves
    // the editor (committing, escape_edit) when there is
    // nothing to complete.
    if !app.ime_composing && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        if app.try_open_completion() {
            return;
        }
        app.escape_edit();
        return;
    }
    // Enter semantics (heading -> new paragraph, list/quote
    // continuation, table/fence generation, paragraph break)
    // live in the typing transform above, keyed on the cursor
    // line — not on the block kind the session started in.
    // The old heading-only branch here fired on every Enter
    // of a session that began in a heading and shredded list
    // continuation markers.
}

/// Mark every span in a block tree italic (quote typography
/// for themes whose blockquotes are italic throughout).
fn force_italic_block(block: &mut Block) {
    for span in &mut block.spans {
        span.italic = true;
    }
    for item in &mut block.items {
        for span in &mut item.spans {
            span.italic = true;
        }
        for child in &mut item.children {
            force_italic_block(child);
        }
    }
    for row in &mut block.rows {
        for cell in row {
            for span in cell {
                span.italic = true;
            }
        }
    }
    for child in &mut block.children {
        force_italic_block(child);
    }
}

/// True when a display formula carries its own number
/// (`\tag`, `\notag`, or a numbered environment), so
/// auto-numbering neither renumbers it nor counts it —
/// the same rule the HTML exporter applies on the parsed
/// tree (here a source scan, since Preview must not
/// re-parse TeX per frame; a `\tag` inside `\text{}` is
/// the accepted false positive).
fn tex_has_own_number(tex: &str) -> bool {
    tex.contains("\\tag")
        || tex.contains("\\notag")
        || tex.contains("\\nonumber")
        || tex.contains("\\begin{align}")
        || tex.contains("\\begin{gather}")
        || tex.contains("\\begin{multline}")
        || tex.contains("\\begin{equation}")
}

/// Auto-number for a display math block (R7 review P1-2):
/// its 1-based ordinal among display equations without
/// their own number, in document order (quote/list/callout
/// children included), or `None` when the setting is off
/// or the equation numbers itself.
fn equation_number(app: &OpenMdApp, block: &Block) -> Option<usize> {
    if app.config.math_auto_number != "auto" {
        return None;
    }
    let BlockKind::Math { tex } = &block.kind else {
        return None;
    };
    if tex_has_own_number(tex) {
        return None;
    }
    fn count_before(blocks: &[Block], start: usize) -> usize {
        let mut n = 0;
        for b in blocks {
            if b.source_start >= start {
                continue;
            }
            if let BlockKind::Math { tex } = &b.kind {
                if !tex_has_own_number(tex) {
                    n += 1;
                }
            }
            n += count_before(&b.children, start);
            for item in &b.items {
                n += count_before(&item.children, start);
            }
        }
        n
    }
    Some(count_before(&app.parsed.blocks, block.source_start) + 1)
}

/// `top_level` distinguishes a document block from a
/// quote/list/callout child (which renders with its
/// parent's `idx`): only the former can be the document-
/// opening paragraph for D-116 top space.
fn render_block(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    block: &Block,
    idx: usize,
    interactive: bool,
    top_level: bool,
) {
    let theme = app.theme.clone();
    // Literal paragraph (dyn20-c): the block source parses
    // as heading/list/quote, but Typora's conversion-undo
    // left it as paragraph text (`# Alpha` at body size).
    // Render a paragraph clone whose spans come from the
    // marker-escaped source, offsets shifted back.
    let literal_owned;
    let block = if top_level && app.is_literal_block(idx) {
        let mut clone = block.clone();
        clone.kind = BlockKind::Paragraph;
        clone.children.clear();
        clone.items.clear();
        let escaped = {
            let src = &block.source;
            let digits = src.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0 && matches!(src.as_bytes().get(digits), Some(b'.') | Some(b')')) {
                format!("{}\\{}", &src[..digits], &src[digits..])
            } else {
                format!("\\{src}")
            }
        };
        clone.spans = openmd_markdown::parse_inline_fragment(&escaped, &app.ext)
            .into_iter()
            .map(|mut sp| {
                sp.source_start =
                    (sp.source_start + block.source_start).saturating_sub(1);
                sp.source_end = (sp.source_end + block.source_start).saturating_sub(1);
                sp
            })
            .collect();
        literal_owned = clone;
        &literal_owned
    } else {
        block
    };
    match &block.kind {
        BlockKind::Heading(level) => {
            let level = *level;
            let li = level.clamp(1, 6) as usize - 1;
            let typo = theme.typo.clone();
            let size = app.theme.heading_size(level, app.font_size()) * app.zoom;
            // Per-theme heading top margin (px at 16px body).
            // First block: no extra, the column top padding
            // already sets it off from the menu bar.
            if idx > 0 {
                // Github/Night token tops are lane E's measured
                // 4/0/0/5/5/5; other themes carry their own.
                ui.add_space(typo.heading_margins[li].0 * app.font_size() / 16.0 * app.zoom);
            } else {
                // A heading opening the document keeps the
                // theme's first-block top space (R4 D-110:
                // Github 11px, the display themes 65-120px;
                // after YAML the margins collapse instead).
                ui.add_space(
                    typo.first_heading_top * app.font_size() / 16.0 * app.zoom,
                );
            }
            // Headings always take the heading colour (regular
            // Night H1/H4/H6 rendered in body grey before,
            // R4 D-61), with per-level overrides; H6 grey is
            // a per-theme property (Github).
            let color = if level >= 6 && theme.h6_muted {
                Some(theme.muted)
            } else {
                Some(
                    typo.heading_color_overrides[li]
                        .unwrap_or(theme.heading),
                )
            };
            // Clone the block to apply theme typography that
            // lives on spans/alignment: centred display
            // headings (Whitey H1-H3) and italic H3.
            let mut hblock = block.clone();
            if typo.heading_center[li] {
                hblock.align = Some(openmd_markdown::Align::Center);
            }
            if typo.heading_italic[li] {
                for span in &mut hblock.spans {
                    span.italic = true;
                }
            }
            // Heading font class may differ from the body
            // (Pixyll: sans headings, serif body). Swap the
            // theme family for this block only; span rendering
            // reads it through `body_font_family`.
            let saved_family = app.theme.font_family;
            if let Some(serif) = typo.heading_serif {
                app.theme.font_family = Some(if serif { "serif" } else { "sansSerif" });
            }
            let bold = typo.heading_bold[li];
            render_aligned_spans_styled(app, ui, &hblock, size, bold, 1.25, color);
            app.theme.font_family = saved_family;
            draw_heading_rule(app, ui, level);
        }
        BlockKind::Paragraph => {
            // R5 D-116: a paragraph opening the document keeps
            // its top margin (Github ink 65 vs Typora 78); the
            // H1 case is first_heading_top (D-110). Only a
            // top-level block qualifies: a quote child of the
            // first block carries the parent idx and a
            // source_start of 2, which the old guard let
            // through (R6 review).
            if first_paragraph_top_applies(idx, block.source_start, top_level) {
                ui.add_space(
                    theme.typo.first_paragraph_top * app.font_size() / 16.0
                        * app.zoom,
                );
            }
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
                        render_image(app, ui, &img, start, top_level);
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
            if theme.typo.quote_muted {
                app.theme.text = theme.muted;
            }
            // Pixyll/Newsprint quotes are italic throughout.
            let mut qblock;
            let block = if theme.typo.quote_italic {
                qblock = block.clone();
                force_italic_block(&mut qblock);
                &qblock
            } else {
                block
            };
            let resp = egui::Frame::new()
                .inner_margin(egui::Margin {
                    // Per-theme indent/bar (R3): Night and
                    // Newsprint sit well inside the column,
                    // Github's bar is at the edge. No top
                    // margin: the quote ink sat 5px low (R3).
                    left: theme.typo.quote_geom.0,
                    right: 0,
                    top: 0,
                    bottom: 2,
                })
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    for (ci, child) in block.children.iter().enumerate() {
                        if ci > 0 {
                            // Typora quote line pitch 38/34: the
                            // gap after a nested quote is tighter
                            // than after a paragraph (D-20).
                            let prev = &block.children[ci - 1].kind;
                            // Continuation after a nested quote
                            // sits 5px lower in Typora (R4).
                            ui.add_space(if matches!(prev, BlockKind::BlockQuote) {
                                theme.typo.quote_child_gaps.1
                            } else {
                                theme.typo.quote_child_gaps.0
                            });
                        }
                        render_block(app, ui, child, idx, false, false);
                    }
                    if block.children.is_empty() {
                        render_spans(app, ui, &block.spans, app.font_size() * app.zoom, false);
                    }
                });
            app.theme.text = saved_text;
            let rect = resp.response.rect;
            let (bar_x, bar_w) = (
                rect.left() + theme.typo.quote_geom.1,
                theme.typo.quote_geom.2,
            );
            ui.painter().rect_filled(
                egui::Rect::from_min_size(
                    egui::pos2(bar_x, rect.top()),
                    egui::vec2(bar_w, rect.height()),
                ),
                0.0,
                theme.quote_bar,
            );
        }
        BlockKind::List { ordered, start } => {
            // First-block list top margin (R12 D-170):
            // Typora's list opening a document sits 17px
            // below where a paragraph would start; ours
            // collapsed to the column padding.
            if first_paragraph_top_applies(idx, block.source_start, top_level) {
                ui.add_space(
                    (theme.typo.first_paragraph_top + 13.0) * app.font_size()
                        / 16.0
                        * app.zoom,
                );
            }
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
                            render_block(app, ui, child, idx, false, false);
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
        BlockKind::FootnoteDef { label } => {
            // Typora shows the definition in place, small and
            // grey: `[^ label ]: text` with the label bold
            // (R3 D-49), not collected at the document end.
            let size = app.font_size() * app.zoom * 0.875;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.spacing_mut().item_spacing.y = 0.0;
                let grey = theme.muted;
                ui.label(RichText::new("[^ ").size(size).color(grey));
                ui.label(
                    RichText::new(label.clone())
                        .size(size)
                        .strong()
                        .family(crate::cjk_fonts::bold_family_of(
                            &app.body_font_family(),
                        ))
                        .color(theme.text),
                );
                ui.label(RichText::new(" ]: ").size(size).color(grey));
                render_span_widgets_styled(
                    app,
                    ui,
                    &block.spans,
                    size,
                    false,
                    app.line_height_mult(),
                    Some(grey),
                );
            });
        }
        BlockKind::Yaml => {
            let night = app.config.theme == "Night";
            // Fill is a per-theme token (lane D: Newsprint/Night
            // plain on the page); Github's exact #F7F7F7 and the
            // Night transparent/dashed treatment are lane E's
            // measured values.
            let yaml_fill = if night {
                Color32::TRANSPARENT
            } else if !theme.typo.yaml_fill {
                theme.bg
            } else if let Some(bg) = theme.typo.yaml_bg {
                bg
            } else if app.config.theme == "Github" {
                Color32::from_rgb(0xf7, 0xf7, 0xf7)
            } else {
                theme.panel_alt
            };
            // Per-theme YAML geometry (R3): Github two lines
            // 71px at pitch ~20, Whitey 87 at pitch 27, etc.
            let (pad_x, pad_top, pad_bottom, pitch) = theme.typo.yaml_geom;
            let scale = app.font_size() / 16.0 * app.zoom;
            let yaml_resp = egui::Frame::new()
                .fill(yaml_fill)
                .corner_radius(3.0)
                .inner_margin(egui::Margin {
                    left: (pad_x * scale) as i8,
                    right: (pad_x * scale) as i8,
                    top: (pad_top * scale) as i8,
                    bottom: (pad_bottom * scale) as i8,
                })
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        // Typora hides the --- fences. Track how
                        // much was trimmed from the front so the
                        // recorded selection offsets still map to
                        // the real source positions.
                        let mut shown = block.source.as_str();
                        let mut shown_offset = 0usize;
                        while let Some(rest) = shown.strip_prefix("---") {
                            shown_offset += 3;
                            shown = rest;
                        }
                        let lead = shown.len() - shown.trim_start_matches('\n').len();
                        shown_offset += lead;
                        shown = shown[lead..]
                            .trim_end()
                            .trim_end_matches("---")
                            .trim_matches('\n');
                        for (range, is_match) in
                            raw_search_segments(shown, block, &app.search)
                        {
                            let mut rt = RichText::new(&shown[range.clone()])
                                .monospace()
                                .size(app.font_size() * 0.875)
                                .line_height(Some(pitch * scale))
                                .color(theme.typo.yaml_text.unwrap_or(theme.muted));
                            if let Some(is_current) = is_match {
                                let (bg, fg) = match_colors(is_current);
                                rt = rt.background_color(bg).color(fg);
                            }
                            let resp = ui.label(rt);
                            record_raw_segment(
                                app,
                                ui.clip_rect(),
                                resp.rect,
                                &shown[range.clone()],
                                (block.source_start + shown_offset + range.start)
                                    ..(block.source_start + shown_offset + range.end),
                                FontId::monospace(app.font_size() * 0.875),
                                app.font_size() * 0.875 * 1.45,
                            );
                        }
                    });
                });
            if theme.name == "Pixyll" {
                // #F8F8F8 frame bands around the #FAFAFA YAML
                // fill, 30px each side (R3).
                let rect = yaml_resp.response.rect;
                for x in [rect.left(), rect.right() - 30.0] {
                    ui.painter().rect_filled(
                        egui::Rect::from_min_size(
                            egui::pos2(x, rect.top()),
                            egui::vec2(30.0, rect.height()),
                        ),
                        0.0,
                        theme.panel_alt,
                    );
                }
            }
            if night {
                let rect = yaml_resp.response.rect;
                // Dashed rule at y114 in Typora, 3px above
                // where bottom+2 put it (R4 D-61).
                let y = rect.bottom() - 1.0;
                let mut x = rect.left();
                while x < rect.right() {
                    let x2 = (x + 6.0).min(rect.right());
                    ui.painter().line_segment(
                        [egui::pos2(x, y), egui::pos2(x2, y)],
                        egui::Stroke::new(
                            1.0_f32,
                            theme.typo.yaml_text.unwrap_or(theme.muted),
                        ),
                    );
                    x += 10.0;
                }
                ui.add_space(4.0);
            }
        }
        BlockKind::Toc => {
            // Typora [toc]: bare link list, no "Contents" heading,
            // ~30px indent per level, top level bold. Geometry is
            // per-theme (R4 D-112 Github 8/23; R5 D-115 Night,
            // Newsprint, Pixyll and Whitey rows/gaps differed by
            // up to 50px under the global constants).
            let scale = app.font_size() / 16.0 * app.zoom;
            ui.add_space(theme.typo.toc_geom.0 * scale);
            let pitch = theme.typo.toc_geom.1 * scale;
            let saved_spacing = ui.spacing().item_spacing.y;
            ui.spacing_mut().item_spacing.y = 0.0;
            for h in app.parsed.headings.clone() {
                let indent = (h.level.saturating_sub(1)) as f32 * 30.0;
                ui.with_layout(
                    egui::Layout::left_to_right(egui::Align::Min),
                    |ui| {
                    ui.set_min_height(pitch);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add_space(indent);
                    let mut rt = RichText::new(&h.text).color(theme.link);
                    if h.level <= 1 {
                        rt = rt
                            .strong()
                            .family(crate::cjk_fonts::bold_family_of(&app.body_font_family()));
                    }
                    if ui.link(rt).clicked() && !crate::menus::menu_press_swallowed(ui.ctx()) {
                        app.inner_click = true;
                        let map = app.parsed.source_map();
                        if let Some(bi) = map.block_index_at_offset(h.source_start) {
                            app.request_scroll_to(bi);
                        }
                    }
                    },
                );
            }
            ui.spacing_mut().item_spacing.y = saved_spacing;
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
                                ui.clip_rect(),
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
                    render_block(app, ui, child, idx, false, false);
                }
            }
        }
        BlockKind::Math { tex } => {
            // R6 D-45: formula ink 261x47 vs Typora 260x47,
            // top 182 vs 185; +2 here, -2 in the gap after
            // (block_gap_after, +3 net for the shorter formula
            // box) so following blocks stay put.
            ui.add_space(12.0);
            let size = app.font_size() * app.zoom;
            let number = equation_number(app, block).map(|n| format!("({n})"));
            if !crate::tex_draw::draw_math_block(ui, tex, size, theme.text, number.as_deref()) {
                // Unparseable TeX: show the literal source.
                let resp = ui.label(
                    RichText::new(&block.source)
                        .monospace()
                        .size(size)
                        .color(theme.muted),
                );
                record_raw_segment(
                    app,
                    ui.clip_rect(),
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
            // Typora Github alerts: no background fill, just the
            // accent bar and icon+title (like a quote).
            let resp = egui::Frame::new()
                .inner_margin(egui::Margin {
                    left: 20,
                    right: 0,
                    top: 2,
                    bottom: 2,
                })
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
                    let header = RichText::new(format!("{} {}", callout_icon(*kind), plain_title))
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
                                        render_block(app, ui, child, idx, false, false);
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
                                render_block(app, ui, child, idx, false, false);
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
/// Octicon-style glyph per callout kind (Typora/Github alerts
/// show an icon before the title).
fn callout_icon(kind: CalloutKind) -> &'static str {
    match kind {
        CalloutKind::Note | CalloutKind::Info | CalloutKind::Abstract => "\u{24d8}",
        CalloutKind::Tip | CalloutKind::Success => "\u{2713}",
        CalloutKind::Important => "\u{2757}",
        CalloutKind::Warning | CalloutKind::Caution | CalloutKind::Danger => "\u{26a0}",
        CalloutKind::Todo => "\u{2610}",
        CalloutKind::Question => "?",
        CalloutKind::Failure | CalloutKind::Bug => "\u{2717}",
        CalloutKind::Example => "\u{2630}",
        CalloutKind::Quote => "\u{275d}",
    }
}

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
        let current = !search.show_replace
            && search.current_match().is_some_and(|(s, e)| {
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
        // No vertical frame margin: the layout margin is
        // Typora's whole diagram gap (R4 D-46).
        .inner_margin(egui::Margin {
            left: 4,
            right: 4,
            top: 0,
            bottom: 0,
        })
        .show(ui, |ui| {
            let dark = match app.config.diagram_theme.as_str() {
                "light" => false,
                "dark" => true,
                _ => dark,
            };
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
            // Nested items measured a 29px pitch vs Typora's
            // 33-34; pin the row to the full line height.
            ui.set_min_height(app.font_size() * app.zoom * 1.625);
            ui.add_space(depth as f32 * 30.0);
            match item.checked {
                Some(checked) => {
                    // Custom-drawn checkbox: the stock egui checkbox
                    // is nearly invisible unchecked, and its click
                    // never fires under the block row's topmost
                    // interact. Draw a clearly outlined box, record
                    // its rect, and let the row click route toggles
                    // by coordinate (see render_block_row).
                    // Typora: ~14px box, text starts 31px from the
                    // content edge (alloc 23 + item spacing 8).
                    let size = (app.font_size() * app.zoom * 0.8125).clamp(12.0, 20.0);
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(23.0, size + 4.0),
                        egui::Sense::hover(),
                    );
                    // R4 D-21: Typora box x221-233, ours sat
                    // 4px left of the text column.
                    let box_rect = egui::Rect::from_center_size(
                        rect.center() + egui::vec2(3.5, 0.0),
                        egui::vec2(size, size),
                    );
                    let painter = ui.painter();
                    if checked {
                        painter.rect_filled(box_rect, 2.0, crate::theme::CHECK_BLUE);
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
                        painter.rect_filled(box_rect, 2.0, app.theme.bg);
                        painter.rect_stroke(
                            box_rect,
                            2.0,
                            egui::Stroke::new(1.2_f32, app.theme.muted),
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
                        // Typora ordered markers are body-coloured
                        // and the text column starts at +31px.
                        let marker = format!("{}.", start + i as u64);
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(23.0, app.font_size() * app.zoom),
                            egui::Sense::hover(),
                        );
                        ui.painter().text(
                            egui::pos2(rect.left() + 12.0, rect.top()),
                            Align2::LEFT_TOP,
                            marker,
                            FontId::new(app.font_size() * app.zoom, app.body_font_family()),
                            app.theme.text,
                        );
                    } else {
                        // Typora marker cycle by depth: filled
                        // circle, hollow circle, filled square.
                        // Drawn shapes (font glyphs for ◦/▪ are
                        // missing from some bundled subsets).
                        let size = app.font_size() * app.zoom;
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(23.0, size),
                            egui::Sense::hover(),
                        );
                        let c = egui::pos2(rect.left() + 15.0, rect.top() + size * 0.62);
                        let painter = ui.painter();
                        match depth % 3 {
                            0 => {
                                painter.circle_filled(c, 2.8, app.theme.text);
                            }
                            1 => {
                                painter.circle_stroke(
                                    c,
                                    2.8,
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
                    render_block(app, ui, child, block_idx, interactive, false);
                });
            }
        }
        // Item gap: Typora pitch 34/34/33/34/33 down the
        // fixture list (R4 D-21); depth-1 rows were 2px
        // tight and the return from depth 2 to a task item
        // 6px loose.
        ui.add_space(match depth {
            0 => 1.0,
            1 => 7.0,
            _ => 0.0,
        });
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
    render_spans_styled(app, ui, spans, size, strong, None, None);
}

/// `render_spans` with an explicit line-height multiplier and
/// base colour (headings: tighter leading than body text, H6
/// muted — Typora Github).
fn render_spans_styled(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    spans: &[InlineSpan],
    size: f32,
    strong: bool,
    lh: Option<f32>,
    color: Option<Color32>,
) {
    let lh = lh.unwrap_or_else(|| app.line_height_mult());
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        // No extra wrapped-row gap: labels already carry the
        // line_height, and the old half-leading spacing
        // accumulated into block heights (table rows 51px vs
        // Typora's 39px, body text drifting ~38px low).
        ui.spacing_mut().item_spacing.y = 0.0;
        render_span_widgets_styled(app, ui, spans, size, strong, lh, color);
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
                hits.push((start..end, i == search.current && !search.show_replace));
            }
        }
    } else {
        // Rendered text differs from source (markers stripped):
        // only spans a match actually overlaps need their own
        // occurrence scan; all others are plain.
        if !search.has_match_in(span.source_start, span.source_end) {
            return whole;
        }
        let occurrences = search.occurrences_in(&span.text);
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
            hits.push((os..oe, Some(i) == current_occ && !search.show_replace));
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
pub(crate) fn match_colors(is_current: bool) -> (Color32, Color32) {
    // Typora's find highlight: other matches pale peach
    // (#FDECD5), the current match black with white text
    // (its selection look, D-36).
    if is_current {
        (Color32::BLACK, Color32::WHITE)
    } else {
        (
            Color32::from_rgb(0xfd, 0xec, 0xd5),
            Color32::from_rgb(0x33, 0x33, 0x33),
        )
    }
}


/// Paint find-match backgrounds into an editor LayoutJob
/// (pure-find highlight inside the block/source editor,
/// F-15: matches must show without opening Replace).
/// `highlights` are byte ranges in the job text with an
/// is-current flag; sections are split at match boundaries.
pub(crate) fn apply_search_highlight(
    job: &mut egui::text::LayoutJob,
    highlights: &[(usize, usize, bool)],
) {
    if highlights.is_empty() {
        return;
    }
    let mut sections = Vec::with_capacity(job.sections.len() + highlights.len() * 2);
    for section in job.sections.drain(..) {
        let mut cursor = section.byte_range.start;
        for &(ms, me, is_current) in highlights {
            let start = ms.max(section.byte_range.start);
            let end = me.min(section.byte_range.end);
            if start >= end || end <= cursor {
                continue;
            }
            if start > cursor {
                let mut plain = section.clone();
                plain.byte_range = cursor..start;
                sections.push(plain);
            }
            let mut hit = section.clone();
            hit.byte_range = start.max(cursor)..end;
            let (bg, fg) = match_colors(is_current);
            hit.format.background = bg;
            hit.format.color = fg;
            sections.push(hit);
            cursor = end;
        }
        if cursor < section.byte_range.end {
            let mut plain = section.clone();
            plain.byte_range = cursor..section.byte_range.end;
            sections.push(plain);
        } else if cursor == section.byte_range.start {
            sections.push(section);
        }
    }
    job.sections = sections;
}

/// Find highlights for the block editor buffer: occurrences
/// in the buffer, current when it overlaps the document
/// current match (mapped through the editing range).
fn editor_search_highlights(app: &OpenMdApp) -> Vec<(usize, usize, bool)> {
    if !app.search.open || app.search.query.is_empty() {
        return Vec::new();
    }
    let current = app.search.current_match();
    app.search
        .occurrences_in(&app.edit_buf)
        .into_iter()
        .map(|(s, e)| {
            let doc_s = app.editing_range.start + s;
            let doc_e = app.editing_range.start + e;
            let is_current = !app.search.show_replace
                && current.is_some_and(|(cs, ce)| doc_s < ce && cs < doc_e);
            (s, e, is_current)
        })
        .collect()
}

fn render_span_widgets(app: &mut OpenMdApp, ui: &mut Ui, spans: &[InlineSpan], size: f32, strong: bool) {
    let lh = app.line_height_mult();
    render_span_widgets_styled(app, ui, spans, size, strong, lh, None);
}

#[allow(clippy::too_many_arguments)]
fn render_span_widgets_styled(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    spans: &[InlineSpan],
    size: f32,
    strong: bool,
    lh: f32,
    base_color: Option<Color32>,
) {
    let theme = app.theme.clone();
    let mut span_i = 0usize;
    while span_i < spans.len() {
        let span = &spans[span_i];
        span_i += 1;
        if let Some(img) = &span.image {
            render_image(app, ui, img, span.source_start, false);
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
                        ui.label(span_richtext_styled(app, span, head, size, strong, &theme, lh, base_color));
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
                    let small = (size * 0.75).max(8.0);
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
                let mut text = span_richtext_styled(app, span, &span.text[range.clone()], size, strong, &theme, lh, base_color)
                    .color(theme.link);
                // Per-theme token: Github/Whitey underline on
                // hover only; Pixyll/Newsprint/Night always
                // (Night per lane E's D-61 measurement).
                if theme.typo.link_underline {
                    text = text.underline();
                }
                if let Some(is_current) = is_match {
                    let (bg, fg) = match_colors(*is_current);
                    text = text.background_color(bg).color(fg);
                    if *is_current {
                        text = text.strong();
                    }
                }
                let resp = ui.add(egui::Label::new(text).sense(egui::Sense::click()));
                record_span_segment(app, ui.clip_rect(), resp.rect, span, range.clone(), size, strong);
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
                if resp.clicked() && !crate::menus::menu_press_swallowed(ui.ctx()) {
                    app.inner_click = true;
                    let ctx = ui.ctx().clone();
                    // Same plain-click semantics as the row
                    // route (R13 D-161) in Preview; in Split
                    // click_link follows the link instead of
                    // expanding source into an editor the
                    // non-interactive pane never paints.
                    // Without a block index, follow it too.
                    let open_directly = ui.input(|i| {
                        i.modifiers.ctrl || i.modifiers.command
                    });
                    match block_idx {
                        Some(bi) if !open_directly => {
                            app.click_link(
                                &ctx,
                                url,
                                bi,
                                Some(span.source_start + 1),
                                false,
                            );
                        }
                        _ => app.open_link(&ctx, url),
                    }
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
                let font = FontId::monospace(size * 0.875);
                let text_w = ui
                    .fonts(|f| f.layout_no_wrap(content.to_string(), font.clone(), theme.code_text))
                    .size()
                    .x;
                let chip_w = text_w + 8.0;
                // The wrapped row layout moves an over-wide
                // widget to the next line, so the chip only has
                // to fit the full row width.
                if chip_w <= ui.max_rect().width() - 8.0 {
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(chip_w, size * 1.18),
                        egui::Sense::hover(),
                    );
                    let chip_bg = if app.config.theme == "Github" {
                        Color32::from_rgb(0xf3, 0xf4, 0xf4)
                    } else {
                        theme.code_bg
                    };
                    ui.painter().rect_filled(rect, 3.0, chip_bg);
                    ui.painter().text(
                        egui::pos2(rect.left() + 4.0, rect.center().y),
                        Align2::LEFT_CENTER,
                        content,
                        font.clone(),
                        theme.code_text,
                    );
                    record_span_segment(
                        app,
                        ui.clip_rect(),
                        egui::Rect::from_min_size(
                            egui::pos2(rect.left() + 4.0, rect.top()),
                            egui::vec2(text_w, rect.height()),
                        ),
                        span,
                        range.clone(),
                        // The chip paints at 0.92x monospace;
                        // record that size or the selection
                        // galley wraps wider than the chip.
                        size * 0.875,
                        strong,
                    );
                    continue;
                }
            }
            // Colour emoji: draw pictographs as images from
            // the system colour emoji font (egui text shaping
            // can only do monochrome outlines). Falls back to
            // the text glyph when no colour font has the char.
            if is_match.is_none() && !span.code && !app.config.monocolor_emoji {
                let seg = &span.text[range.clone()];
                let has_colour = seg.chars().any(|c| {
                    crate::emoji::is_emoji_char(c)
                        && crate::emoji::emoji_texture(ui.ctx(), c).is_some()
                });
                if has_colour {
                    let mut part_start = 0usize;
                    let mut chars = seg.char_indices().peekable();
                    while let Some((i, c)) = chars.next() {
                        if crate::emoji::is_emoji_char(c) {
                            if let Some(tex) =
                                crate::emoji::emoji_texture(ui.ctx(), c)
                            {
                                if i > part_start {
                                    let part = &seg[part_start..i];
                                    let resp = ui.label(span_richtext_styled(
                                        app, span, part, size, strong, &theme, lh,
                                        base_color,
                                    ));
                                    record_span_segment(
                                        app,
                                        ui.clip_rect(),
                                        resp.rect,
                                        span,
                                        (range.start + part_start)
                                            ..(range.start + i),
                                        size,
                                        strong,
                                    );
                                }
                                let side = size * 1.15;
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(side, size * lh),
                                    egui::Sense::hover(),
                                );
                                let img_rect = egui::Rect::from_center_size(
                                    rect.center(),
                                    egui::vec2(side, side),
                                );
                                ui.painter().image(
                                    tex.id(),
                                    img_rect,
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    Color32::WHITE,
                                );
                                record_span_segment(
                                    app,
                                    ui.clip_rect(),
                                    rect,
                                    span,
                                    (range.start + i)
                                        ..(range.start + i + c.len_utf8()),
                                    size,
                                    strong,
                                );
                                part_start = i + c.len_utf8();
                            }
                        }
                    }
                    if part_start < seg.len() {
                        let part = &seg[part_start..];
                        let resp = ui.label(span_richtext_styled(
                            app, span, part, size, strong, &theme, lh, base_color,
                        ));
                        record_span_segment(
                            app,
                            ui.clip_rect(),
                            resp.rect,
                            span,
                            (range.start + part_start)..range.end,
                            size,
                            strong,
                        );
                    }
                    continue;
                }
            }
            let mut text = span_richtext_styled(app, span, &span.text[range.clone()], size, strong, &theme, lh, base_color);
            if let Some(is_current) = is_match {
                let (bg, fg) = match_colors(*is_current);
                text = text.background_color(bg).color(fg);
                if *is_current {
                    text = text.strong();
                }
            }
            let resp = ui.label(text);
            record_span_segment(app, ui.clip_rect(), resp.rect, span, range.clone(), size, strong);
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
    span_richtext_styled(app, span, content, size, strong, theme, app.line_height_mult(), None)
}

#[allow(clippy::too_many_arguments)]
fn span_richtext_styled(
    app: &OpenMdApp,
    span: &InlineSpan,
    content: &str,
    size: f32,
    strong: bool,
    theme: &crate::theme::ThemeTokens,
    lh: f32,
    base_color: Option<Color32>,
) -> RichText {
    let size = match span.size_pct {
        Some(pct) => size * pct as f32 / 100.0,
        None => size,
    };
    let content: std::borrow::Cow<'_, str> = if span.code {
        std::borrow::Cow::Borrowed(content)
    } else if app.config.monocolor_emoji {
        // Monochrome Emoji (conf.user.json): force text
        // presentation (U+FE0E) so emoji render as outline
        // glyphs in the text colour instead of colour emoji.
        std::borrow::Cow::Owned(crate::shaping::shape_for_display(
            &monocolor_emoji_text(content),
        ).into_owned())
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
        .line_height(Some(size * lh))
        .color(base_color.unwrap_or(theme.text));
    if bold {
        text = text.strong();
    }
    // `strong` marks headings/table headers: they take the
    // theme's heading colour (brighter than body in Night),
    // set after `strong()` so egui's strong recolour cannot
    // override it.
    text = text.color(base_color.unwrap_or(if strong { theme.heading } else { theme.text }));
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

/// Force text presentation on emoji: U+FE0F -> U+FE0E, and
/// append U+FE0E after emoji codepoints that lack a variation
/// selector (monochrome emoji setting).
fn monocolor_emoji_text(text: &str) -> String {
    fn is_emoji(c: char) -> bool {
        matches!(c,
            '\u{1f000}'..='\u{1faff}'
            | '\u{2600}'..='\u{27bf}'
            | '\u{2300}'..='\u{23ff}'
            | '\u{2b00}'..='\u{2bff}'
            | '\u{203c}' | '\u{2049}' | '\u{3030}' | '\u{303d}'
            | '\u{3297}' | '\u{3299}')
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (i, c) in chars.iter().enumerate() {
        if *c == '\u{fe0f}' {
            out.push('\u{fe0e}');
            continue;
        }
        out.push(*c);
        if is_emoji(*c) {
            let next = chars.get(i + 1);
            if !matches!(next, Some('\u{fe0e}') | Some('\u{fe0f}') | Some('\u{200d}')) {
                out.push('\u{fe0e}');
            }
        }
    }
    out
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
    render_aligned_spans_styled(app, ui, block, size, strong, app.line_height_mult(), None);
}

#[allow(clippy::too_many_arguments)]
fn render_aligned_spans_styled(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    block: &Block,
    size: f32,
    strong: bool,
    lh: f32,
    color: Option<Color32>,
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
                render_span_widgets_styled(app, ui, &block.spans, size, strong, lh, color);
            });
        }
        _ => render_spans_styled(app, ui, &block.spans, size, strong, Some(lh), color),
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
    // Typora shows the label itself as a small grey chip in
    // superscript position (R3 D-49), not a blue number.
    let small = (size * 0.75).max(8.0);
    let family = app.body_font_family();
    let w = ui.fonts(|f| {
        f.layout_no_wrap(
            label.to_string(),
            FontId::new(small, family.clone()),
            Color32::WHITE,
        )
        .size()
        .x
    });
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(w.max(1.0) + 6.0, size), egui::Sense::hover());
    let chip = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 1.0, rect.top() + 1.0),
        egui::vec2(w + 4.0, small + 3.0),
    );
    ui.painter().rect_filled(chip, 2.0, app.theme.panel_alt);
    ui.painter().text(
        Pos2::new(chip.left() + 2.0, chip.top() + 1.0),
        Align2::LEFT_TOP,
        label,
        FontId::new(small, family.clone()),
        app.theme.muted,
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
            clip: ui.clip_rect(),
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

/// Misspelled-word byte ranges in the focused block's edit
/// buffer (F-39). Only checkable segments count: markers,
/// inline code and math are skipped, and a link's URL is a
/// marker segment, so it is never flagged; link text is.
fn editor_misspelling_ranges(
    src: &str,
    kind: &BlockKind,
    ext: &openmd_markdown::Extensions,
    checker: &mut crate::spell::SpellChecker,
) -> Vec<std::ops::Range<usize>> {
    if src.len() > crate::inline_edit::MAX_STYLED_BYTES {
        return Vec::new();
    }
    let mut out = Vec::new();
    for seg in crate::inline_edit::segments(src, kind, ext) {
        if seg.style.marker || seg.style.code || seg.style.math {
            continue;
        }
        let text = &src[seg.range.clone()];
        for (ws, we, word) in crate::spell::word_tokens(text) {
            if !checker.check_word(word) {
                out.push(seg.range.start + ws..seg.range.start + we);
            }
        }
    }
    out
}

/// Paint the rendered-form prefix glyphs (bullet / ordered
/// number / task checkbox / quote bar) over the hidden
/// marker slot in the active block (F-36), mirroring
/// `render_list`'s geometry: marker slot 30px wide, bullet
/// or checkbox centre at +11, number at +7. A quote
/// block's outermost bar is already painted full-height
/// by the editor frame, so only nested bars paint here.
fn draw_editor_prefix_overlays(
    app: &OpenMdApp,
    ui: &Ui,
    out: &egui::widgets::text_edit::TextEditOutput,
    kind: &BlockKind,
) {
    use crate::inline_edit::PrefixOverlayKind;
    let cursor = app.edit_cursor.clone().unwrap_or(0..0);
    let overlays = crate::inline_edit::prefix_overlays(&app.edit_buf, kind, &cursor);
    if overlays.is_empty() {
        return;
    }
    let size = app.font_size() * app.zoom;
    let painter = ui.painter();
    for overlay in overlays {
        if matches!(kind, BlockKind::BlockQuote)
            && matches!(overlay.kind, PrefixOverlayKind::QuoteBar { first: true })
        {
            continue;
        }
        let char_idx = app.edit_buf[..overlay.byte].chars().count();
        let rect = out
            .galley
            .pos_from_cursor(egui::text::CCursor::new(char_idx))
            .translate(out.galley_pos.to_vec2());
        // Cursor rect spans the row's line height; the
        // glyphs sit centred in it, so the text middle is
        // the rect middle. List item rows are taller than
        // the glyphs (rendered pitch, F-36 R7) and the
        // glyphs top-align, so the marker centre sits at a
        // fixed offset from the row top there instead.
        let mid_y = if rect.height() > size * 1.625 {
            rect.top() + size * 0.675
        } else {
            rect.center().y
        };
        match overlay.kind {
            PrefixOverlayKind::QuoteBar { .. } => {
                let (bar_x, bar_w) = if matches!(kind, BlockKind::BlockQuote) {
                    (rect.left(), app.theme.typo.quote_geom.2)
                } else {
                    (
                        rect.left() + app.theme.typo.quote_geom.1,
                        app.theme.typo.quote_geom.2,
                    )
                };
                painter.rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(bar_x, rect.top()),
                        egui::vec2(bar_w, rect.height()),
                    ),
                    0.0,
                    app.theme.quote_bar,
                );
            }
            PrefixOverlayKind::Bullet { depth } => {
                let c = egui::pos2(rect.left() + 11.0, mid_y);
                match depth % 3 {
                    0 => {
                        painter.circle_filled(c, 2.8, app.theme.text);
                    }
                    1 => {
                        painter.circle_stroke(
                            c,
                            2.8,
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
            PrefixOverlayKind::Ordered { number, .. } => {
                painter.text(
                    egui::pos2(rect.left() + 7.0, mid_y),
                    Align2::LEFT_CENTER,
                    format!("{number}."),
                    FontId::new(size, app.body_font_family()),
                    app.theme.text,
                );
            }
            PrefixOverlayKind::Task { checked, .. } => {
                let box_size = (size * 0.8125).clamp(12.0, 20.0);
                let box_rect = egui::Rect::from_center_size(
                    egui::pos2(rect.left() + 11.0, mid_y),
                    egui::vec2(box_size, box_size),
                );
                if checked {
                    painter.rect_filled(box_rect, 2.0, crate::theme::CHECK_BLUE);
                    let c = box_rect.center();
                    let r = box_size * 0.28;
                    painter.line_segment(
                        [egui::pos2(c.x - r, c.y), egui::pos2(c.x - r * 0.3, c.y + r * 0.8)],
                        egui::Stroke::new(2.0_f32, Color32::WHITE),
                    );
                    painter.line_segment(
                        [egui::pos2(c.x - r * 0.3, c.y + r * 0.8), egui::pos2(c.x + r, c.y - r * 0.8)],
                        egui::Stroke::new(2.0_f32, Color32::WHITE),
                    );
                } else {
                    painter.rect_filled(box_rect, 2.0, app.theme.bg);
                    painter.rect_stroke(
                        box_rect,
                        2.0,
                        egui::Stroke::new(1.2_f32, app.theme.muted),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        }
    }
}

/// Draw wavy red underlines under misspelled words in the
/// block editor, positioned from the editor galley's glyphs
/// (baseline + 2px), so wrapped lines and heading sizes
/// line up with the text actually shown. Cost is bounded:
/// one active block, per-word checker cache.
fn draw_editor_spell_waves(
    app: &mut OpenMdApp,
    ui: &Ui,
    galley: &egui::Galley,
    galley_pos: Pos2,
    kind: &BlockKind,
) {
    let src = app.edit_buf.clone();
    let ext = app.ext;
    let ranges = editor_misspelling_ranges(&src, kind, &ext, &mut app.spell);
    if ranges.is_empty() {
        return;
    }
    // Byte offset -> char index for glyph lookup.
    let mut char_of_byte = vec![0usize; src.len() + 1];
    let mut ci = 0usize;
    for (b, ch) in src.char_indices() {
        for slot in &mut char_of_byte[b..b + ch.len_utf8()] {
            *slot = ci;
        }
        ci += 1;
    }
    char_of_byte[src.len()] = ci;
    let painter = ui.painter();
    for range in ranges {
        let (cs, ce) = (char_of_byte[range.start], char_of_byte[range.end]);
        // Walk glyphs row by row; a word wrapping across
        // rows gets one wave per row segment.
        let mut row_start_char = 0usize;
        for placed in &galley.rows {
            let row = &placed.row;
            let row_chars = row.glyphs.len() + usize::from(row.ends_with_newline);
            let (rs, re) = (row_start_char, row_start_char + row.glyphs.len());
            if ce > rs && cs < re {
                let lo = cs.max(rs) - rs;
                let hi = ce.min(re) - rs;
                if lo < hi && hi <= row.glyphs.len() {
                    let first = &row.glyphs[lo];
                    let last = &row.glyphs[hi - 1];
                    let x0 = galley_pos.x + placed.pos.x + first.pos.x;
                    let x1 = galley_pos.x + placed.pos.x + last.max_x();
                    let y = galley_pos.y + placed.pos.y + first.pos.y + 2.0;
                    draw_wavy_underline(painter, y, x0, x1, SPELL_UNDERLINE);
                }
            }
            row_start_char += row_chars;
            if row_start_char >= ce {
                break;
            }
        }
    }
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
        record_span_segment(app, ui.clip_rect(), resp.rect, span, 0..span.text.len(), size, strong);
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
            record_span_segment(app, ui.clip_rect(), resp.rect, span, cursor..ws, size, strong);
        }
        let correct = app.spell_is_correct(word);
        let resp = ui.label(span_richtext(app, span, word, size, strong, theme));
        record_span_segment(app, ui.clip_rect(), resp.rect, span, ws..we, size, strong);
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
        record_span_segment(app, ui.clip_rect(), resp.rect, span, cursor..span.text.len(), size, strong);
    }
}

/// Subscript / superscript span: small text painted low (sub) or high
/// (sup) inside a full line-height allocation, so it sits on the
/// surrounding text baseline.
fn render_subsup(app: &mut OpenMdApp, ui: &mut Ui, span: &InlineSpan, size: f32) {
    let small = (size * 0.75).max(8.0);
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
            clip: ui.clip_rect(),
        });
    }
}

/// Full-width image cap (D-115): the theme inset is a px
/// value at a 16px body, so it scales with font/zoom like
/// the paragraph-gap tokens — a fixed inset over-narrowed
/// zoomed images and under-narrowed small-font ones. At
/// the measured 16px/100% the cap is unchanged. Only a
/// top-level single-image paragraph pays the inset;
/// container/inline images use their full available width.
fn image_max_width(
    available: f32,
    inset: f32,
    font_size: f32,
    zoom: f32,
    top_level_single: bool,
) -> f32 {
    let inset = if top_level_single {
        inset * font_size / 16.0 * zoom
    } else {
        0.0
    };
    (available - inset).max(80.0)
}

/// Image block: local, remote (`http(s)` / `data:`) or failed.
///
/// Click once to select (corner resize handles appear); click the
/// selected image again to edit its source. Dragging a corner handle
/// resizes live and writes `<img width="N">` back to the source on release;
/// a slider and `+`/`-` keys do the same while selected.
///
/// NOTE on clicks: the image widget's own click never fires — the block
/// row's interact (added after the image, same layer) is topmost for
/// clicks in egui's hit-testing, so the row gets every click on the
/// image. Clicks are therefore routed in `render_block_row`, which reads
/// the rects recorded here (`ImageCache::record_image_rect` and friends).
/// `top_level_single` is a document-level paragraph holding
/// only this image — the one case the D-115 width inset was
/// measured on. Quote/list children and inline images among
/// text keep their container's full width (R7 review).
fn render_image(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    img: &openmd_markdown::ImageRef,
    source_start: usize,
    top_level_single: bool,
) {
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
    if selected {
        // Typora expands the image source line above the
        // selected image (F-23): path/alt visible and
        // editable in place. Enter/blur commits, Esc cancels.
        let stale = app
            .image_src_edit
            .as_ref()
            .is_none_or(|(start, _, _)| *start != source_start);
        if stale {
            app.image_src_edit = None;
            if let Some(range) = app.image_source_range(source_start) {
                let buf = app.text[range.clone()].to_string();
                app.image_src_edit = Some((source_start, range, buf));
                // No auto-focus: +/- resize keys and Esc keep
                // working on the selection; click the line to
                // edit the path.
                app.image_src_focus_requested = false;
            }
        }
        if let Some((_, _, buf)) = &mut app.image_src_edit {
            let resp = egui::TextEdit::singleline(buf)
                .interactive(!crate::menus::menu_press_edge(ui.ctx()))
                .id(egui::Id::new(("openmd-image-src", source_start)))
                .font(FontId::monospace(13.0))
                .desired_width((ui.available_width() - 16.0).clamp(160.0, 720.0))
                .show(ui)
                .response;
            app.image_src_rect = Some(resp.rect);
            app.register_other_text_field(
                resp.id,
                crate::app::TextFieldOwner::ImageSrc,
            );
            if app.image_src_focus_requested {
                resp.request_focus();
                app.image_src_focus_requested = false;
            }
            if resp.has_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Escape))
            {
                app.image_src_edit = None;
                app.clear_image_selection();
            } else if resp.lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter))
            {
                app.commit_image_src_edit();
            } else if resp.lost_focus()
                && !crate::menus::menu_press_swallowed(ui.ctx())
                && !ui.input(|i| i.key_pressed(egui::Key::Escape))
            {
                app.commit_image_src_edit();
            }
            ui.end_row();
        }
    } else if app
        .image_src_edit
        .as_ref()
        .is_some_and(|(start, _, _)| *start == source_start)
    {
        app.image_src_edit = None;
        app.image_src_rect = None;
        app.image_px_rect = None;
    }

    // Drag-time quarter-res image twin on software
    // GL (D-216, see `CachedImage::low_frames`).
    let drag_low = crate::app::software_gl() && app.drag_selecting(ui.ctx());
    match app.images.texture_for(
        ui.ctx(),
        doc_dir.as_deref(),
        root_url.as_deref(),
        &img.url,
        drag_low,
    ) {
        ImageState::Ready { tex, natural } => {
            // Layout by natural size; texture may be 2x (SVG HiDPI).
            let mut size = natural;
            // Full content-column width, like Typora's
            // max-width: 100% — of the theme's image
            // content box, which is narrower than the
            // text/table column (R7 D-115, see
            // `image_width_inset`).
            let max_w = image_max_width(
                ui.available_width(),
                app.theme.typo.image_width_inset,
                app.font_size(),
                app.zoom,
                top_level_single,
            );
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
                size.y = (h as f32).max(16.0);
            } else if let Some(p) = img.height_pct {
                size.y = (natural.y * p as f32 / 100.0).max(16.0);
            }
            // No height cap: Typora scales to column width and
            // lets the height follow the aspect ratio. The old
            // 480px cap shrank wide images well inside the
            // column (1200x675 shown at 854px instead of full
            // width).
            let cur_w = size.x as u32;
            let resp = ui.add(egui::Image::new((tex.id(), size)).sense(egui::Sense::click()));
            let rect = resp.rect;
            // In Split there is no block-row overlay, so the image's own
            // click fires: select on first click, deselect on second.
            // (In Preview the row is topmost and routes clicks instead.)
            if interactive
                && app.view == crate::app::ViewMode::Split
                && resp.clicked()
                && !crate::menus::menu_press_swallowed(ui.ctx())
            {
                if let Some(bi) = block_idx {
                    if app.images.is_selected(bi, &img.url, source_start) {
                        app.clear_image_selection();
                    } else {
                        app.clear_pending_image_controls();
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
                if btn.clicked() && !crate::menus::menu_press_swallowed(ui.ctx()) {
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

/// Does a block-row click land on the selected image's px
/// width box? Only the recording block's own row, and only
/// while the rect is fresh (R6 review; same freshness rule
/// as the table toolbar rects).
fn image_px_hit(
    recorded: Option<(usize, egui::Rect, u64)>,
    idx: usize,
    pos: egui::Pos2,
    now_frame: u64,
) -> bool {
    recorded.is_some_and(|(bidx, rect, frame)| {
        bidx == idx
            && crate::app::table_toolbar_rect_fresh(frame, now_frame)
            && rect.contains(pos)
    })
}

/// Width for a click at `x` on the image-width slider
/// track (D-122): linear over the slider rect between the
/// width bounds. The knob centre travel is inset by the
/// handle radius, so this is approximate by a few px —
/// the caller ignores near-current results (knob clicks).
fn slider_click_width(rect: egui::Rect, x: f32) -> u32 {
    // Knob centre travel is inset by the handle radius
    // (~9px measured: knob at x340 for width 964 on a
    // 266-366 slider rect; un-inset mapping read it as
    // 901 and a knob click nudged the width).
    const INSET: f32 = 9.0;
    let travel = rect.width() - 2.0 * INSET;
    let frac = if travel > 0.0 {
        ((x - rect.left() - INSET) / travel).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let span = (crate::images::MAX_IMAGE_WIDTH - crate::images::MIN_IMAGE_WIDTH) as f32;
    crate::images::clamp_image_width(
        (crate::images::MIN_IMAGE_WIDTH as f32 + frac * span).round() as u32,
    )
}

/// Clamp a code-block click cursor into the code content
/// (F-44): never before the opening fence or after the
/// closing fence, where typing would corrupt the fence.
/// Fenced source (``` / ~~~, optionally container-prefixed
/// with `> ` / indent) clamps between the fence lines;
/// indented code has no fences and clamps to the source.
fn code_click_byte_clamp(source: &str, byte: usize) -> usize {
    let fence = |line: &str| {
        let t = line.trim_start_matches(['>', ' ', '\t']);
        t.starts_with("```") || t.starts_with("~~~")
    };
    let mut lines = source.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return 0;
    };
    if !fence(first) {
        return byte.min(source.len());
    }
    let content_start = first.len().min(source.len());
    // Closing fence = last non-empty line when it is a fence.
    let trimmed = source.trim_end_matches(['\n', '\r']);
    let last_line_start = trimmed.rfind('\n').map_or(0, |i| i + 1);
    let content_end = if last_line_start >= content_start
        && fence(&trimmed[last_line_start..])
    {
        last_line_start
    } else {
        source.len()
    };
    byte.clamp(content_start, content_end.max(content_start))
}

/// Typing at the closing fence's line start (F-44): an
/// empty or folded code block lands the click cursor
/// exactly there (`code_click_byte_clamp`), and a plain
/// insertion merged into the fence line — `X``` ` left
/// the block unclosed. Rewrite a pure insertion at that
/// spot into its own content line(s): container prefix
/// (`> ` / indent) on each inserted line plus a newline
/// before the untouched closing fence, cursor after the
/// inserted text. Returns (new buffer, cursor char).
/// Anything else (other positions, deletions, unclosed
/// fence, indented code) is left to the normal path.
/// Works inside a container block's buffer too (list /
/// quote child), where the fences are indented/prefixed.
/// The math closing delimiter (`$$` on its own line) gets
/// the same protection (B1: empty `$$\n$$` typed into
/// `$$\nZ$$`). `verbatim_scope` (Ctrl+A / drag-out selected
/// the empty content) additionally covers a lone fence
/// line (` ```python ` / `$$` with no content or closing
/// fence yet): typing there gains a content line and the
/// closing fence instead of splicing into the language
/// tag. Without the scope that spot is where a language
/// tag is typed while creating a fence, so it is left
/// alone.
fn code_fence_end_insert_fix(
    prev: &str,
    new: &str,
    cursor_byte: Option<usize>,
    verbatim_scope: bool,
) -> Option<(String, usize)> {
    if new.len() <= prev.len() {
        return None;
    }
    let ins_len = new.len() - prev.len();
    // Insertion point: from the cursor when known (exact
    // even when the typed char matches the fence), else
    // from the common suffix, which anchors on the fence.
    let at = match cursor_byte {
        Some(cursor) if cursor >= ins_len && cursor <= new.len() => {
            cursor - ins_len
        }
        _ => {
            let (pb, nb) = (prev.as_bytes(), new.as_bytes());
            let mut suffix = 0;
            while suffix < pb.len()
                && suffix < nb.len()
                && pb[pb.len() - 1 - suffix] == nb[nb.len() - 1 - suffix]
            {
                suffix += 1;
            }
            prev.len().checked_sub(suffix)?
        }
    };
    if at > prev.len()
        || !prev.is_char_boundary(at)
        || !new.is_char_boundary(at)
        || !new.is_char_boundary(at + ins_len)
        || new[..at] != prev[..at]
        || new[at + ins_len..] != prev[at..]
    {
        return None;
    }
    // Lone fence line in verbatim scope (B1): the empty
    // content range sits at the buffer end, right after
    // the language tag / `$$`.
    if verbatim_scope && at == prev.len() && !prev.contains('\n') {
        let prefix_len = prev
            .char_indices()
            .find(|(_, c)| !matches!(c, '>' | ' ' | '\t'))
            .map_or(prev.len(), |(i, _)| i);
        let prefix = &prev[..prefix_len];
        let rest = &prev[prefix_len..];
        let closing = if rest.starts_with("```") {
            "```"
        } else if rest.starts_with("~~~") {
            "~~~"
        } else if rest.trim_end() == "$$" {
            "$$"
        } else {
            return None;
        };
        let inserted = &new[at..at + ins_len];
        // Content lines carry a container prefix (`> `)
        // but not a plain indent.
        let content_prefix = if prefix.contains('>') { prefix } else { "" };
        let mut segment = String::from("\n");
        let mut cursor_in_segment = segment.len();
        if inserted == "\n" || inserted == "\r\n" {
            // Enter: park on the new empty content line.
            segment.push_str(content_prefix);
            cursor_in_segment = segment.len();
            segment.push('\n');
        } else {
            for part in inserted.split_inclusive('\n') {
                let (body, had_eol) = match part.strip_suffix('\n') {
                    Some(b) => (b.strip_suffix('\r').unwrap_or(b), true),
                    None => (part, false),
                };
                if !content_prefix.is_empty() && !body.starts_with(content_prefix) {
                    segment.push_str(content_prefix);
                }
                segment.push_str(body);
                cursor_in_segment = segment.len();
                if had_eol {
                    segment.push('\n');
                }
            }
            if !inserted.ends_with('\n') {
                segment.push('\n');
            }
        }
        segment.push_str(prefix);
        segment.push_str(closing);
        let mut fixed = String::with_capacity(prev.len() + segment.len());
        fixed.push_str(prev);
        fixed.push_str(&segment);
        let cursor_char = fixed[..at + cursor_in_segment].chars().count();
        return Some((fixed, cursor_char));
    }
    // The insertion must sit at a fence line's start,
    // with a matching opening fence above it in the same
    // buffer — the buffer may be a whole list/quote block
    // holding the code child, not just the code block.
    if at > 0 && !prev[..at].ends_with('\n') {
        return None;
    }
    let closing_line = prev[at..].split('\n').next().unwrap_or("");
    let prefix_len = closing_line
        .char_indices()
        .find(|(_, c)| !matches!(c, '>' | ' ' | '\t'))
        .map_or(closing_line.len(), |(i, _)| i);
    // Container prefix of the closing line (`> `, indent,
    // nested mixes); the inserted lines carry it too so
    // they stay inside the quote/list.
    let prefix = &closing_line[..prefix_len];
    let fence_run = &closing_line[prefix_len..];
    let fence_char = if fence_run.starts_with("```") {
        '`'
    } else if fence_run.starts_with("~~~") {
        '~'
    } else if fence_run.trim_end() == "$$" {
        '$'
    } else {
        return None;
    };
    // A closing fence carries no info string.
    if fence_char == '$' {
        if fence_run.trim_end() != "$$" {
            return None;
        }
    } else if !fence_run.trim_end().chars().all(|c| c == fence_char) {
        return None;
    }
    let has_opening = prev[..at].lines().rev().any(|line| {
        let Some(rest) = line.strip_prefix(prefix) else {
            return false;
        };
        if fence_char == '$' {
            rest.starts_with("$$")
        } else {
            let run_len = rest.chars().take_while(|c| *c == fence_char).count();
            run_len >= 3
        }
    });
    if !has_opening {
        return None;
    }
    let inserted = &new[at..at + ins_len];
    let eol = if prev.contains("\r\n") { "\r\n" } else { "\n" };
    let mut segment = String::new();
    let mut cursor_in_segment = 0usize;
    for part in inserted.split_inclusive('\n') {
        let (body, had_eol) = match part.strip_suffix('\n') {
            Some(b) => (b.strip_suffix('\r').unwrap_or(b), true),
            None => (part, false),
        };
        if !prefix.is_empty() && !body.starts_with(prefix) {
            segment.push_str(prefix);
        }
        segment.push_str(body);
        cursor_in_segment = segment.len();
        if had_eol {
            segment.push_str(eol);
        }
    }
    if !inserted.ends_with('\n') {
        segment.push_str(eol);
    }
    // Already a clean content line (e.g. pasted `x\n` at
    // the fence): leave text and cursor alone. A lone
    // Enter still returns, to park the cursor on the new
    // empty content line instead of the fence line.
    if segment == inserted && inserted != "\n" && inserted != "\r\n" {
        return None;
    }
    let mut fixed = String::with_capacity(prev.len() + segment.len());
    fixed.push_str(&prev[..at]);
    fixed.push_str(&segment);
    fixed.push_str(&prev[at..]);
    let cursor_char = fixed[..at + cursor_in_segment].chars().count();
    Some((fixed, cursor_char))
}

/// Px-box commit write-back is needed only when the value
/// actually changed (R6 review): Enter / focus loss with
/// the shown width untouched used to rewrite `![](url)`
/// into `<img width="N">` for no reason.
fn px_commit_needed(next: u32, current: u32) -> bool {
    next != current
}

/// Corner-resize drag end condition (R6 review): release,
/// press lost (`primary_down` gone without a release
/// event), pointer leaving the window, or window focus
/// loss all end the drag — otherwise `resizing` stuck on
/// and the next pointer move resized without a press.
fn resize_drag_should_end(
    primary_down: bool,
    primary_released: bool,
    pointer_present: bool,
    window_focused: bool,
) -> bool {
    primary_released || !primary_down || !pointer_present || !window_focused
}

/// D-10: wrap width for the block editor's layout job.
/// egui's TextEdit passes `min(desired, available)` as the
/// wrap width, so inside the horizontal scroll area a
/// code block with wrap off still wrapped at the viewport
/// width despite the editor being sized to the longest
/// line. No-wrap code ignores the passed width entirely;
/// the galley then takes the longest line's width and the
/// scroll area scrolls it, like the rendered block.
fn editor_wrap_max_width(no_wrap_code: bool, wrap_width: f32) -> f32 {
    if no_wrap_code {
        f32::INFINITY
    } else {
        wrap_width
    }
}

/// D-116 first-paragraph top space applies only to a
/// top-level paragraph opening the document. Quote / list /
/// callout children render with their parent's idx, and a
/// child paragraph's source_start can be <= 3 (`> text`
/// child starts at 2), so idx + source_start alone let
/// children inherit the 13px (R6 review).
fn first_paragraph_top_applies(idx: usize, source_start: usize, top_level: bool) -> bool {
    top_level && idx == 0 && source_start <= 3
}

/// Top space the heading editor adds above itself: the
/// same space the rendered heading adds (see the
/// `BlockKind::Heading` arm of `render_block`), scaled
/// by `font_size / 16 * zoom`. Without it the content
/// below jumped up by `first_heading_top - 2` px (9px
/// on Github) when the caret entered a heading opening
/// the document (dyn13-c, R24 wheel 129px candidate).
fn heading_edit_top_space(
    typo: &crate::theme::ThemeTypography,
    level: u8,
    idx: usize,
    scale: f32,
) -> f32 {
    let top = if idx == 0 {
        typo.first_heading_top
    } else {
        typo.heading_margins[level.clamp(1, 6) as usize - 1].0
    };
    top * scale
}

/// Rule under a heading, shared by the rendered heading
/// and its editor so click-in/out cannot gain or lose
/// rule height (dyn13-c review: the editor previously
/// hardcoded the Github Full rule for H1/H2 in every
/// theme). Full: lane E's measured geometry (4px above
/// the line, 1px below) and Github colour #EEEEEE; dark
/// themes use the quote bar, other light themes their
/// border token. Text: Whitey H2's short centred rule
/// (100px at a 16px body, heading colour; R3: x644-743,
/// #2F2F2F) in a 14px allocation. None: no space at all.
fn draw_heading_rule(app: &OpenMdApp, ui: &mut Ui, level: u8) {
    let li = level.clamp(1, 6) as usize - 1;
    match app.theme.typo.heading_rule[li] {
        crate::theme::HeadingRule::Full => {
            ui.add_space(4.0);
            let rect = ui.available_rect_before_wrap();
            let y = rect.top();
            let rule_color = if app.theme.dark {
                app.theme.quote_bar
            } else if app.theme.name == "Github" {
                Color32::from_rgb(0xee, 0xee, 0xee)
            } else {
                app.theme.border
            };
            ui.painter().line_segment(
                [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                egui::Stroke::new(1.0_f32, rule_color),
            );
            ui.add_space(1.0);
        }
        crate::theme::HeadingRule::Text => {
            let avail = ui.available_width();
            let (rect, _) =
                ui.allocate_exact_size(egui::vec2(avail, 14.0), egui::Sense::hover());
            let cx = rect.center().x;
            let half = 50.0 * app.font_size() / 16.0 * app.zoom;
            ui.painter().line_segment(
                [
                    egui::pos2(cx - half, rect.top() + 10.0),
                    egui::pos2(cx + half, rect.top() + 10.0),
                ],
                egui::Stroke::new(1.0_f32, app.theme.heading),
            );
        }
        crate::theme::HeadingRule::None => {}
    }
}

/// Bottom margin for the heading editor, absorbing how
/// much taller the editor's single row is than the
/// rendered heading's row so the block below does not
/// move on click-in/out.
///
/// The rendered row is `1.25 * heading_size` (the
/// heading line height in `render_block`), floored at
/// `rendered_row_floor`: the label sits in a
/// `horizontal_wrapped`, whose initial height is
/// egui's `interact_size.y` (18px), so a heading row
/// shorter than that (zoom 0.5, or an H6 at font 14)
/// still occupies 18px rendered while the editor row
/// does not — without the floor the sentinel jumped
/// -9px at zoom 0.5. The editor row is the taller of
/// its galley row
/// (`1.3 * heading_size`, inline_edit's heading line
/// height) and egui TextEdit's minimum row height for
/// the editor font (`editor_row_height`, the font's
/// ascent - descent + line gap): the sans body font's
/// row height is ~1.44x the size, so it dominates,
/// while the serif themes' is under 1.3x and the galley
/// dominates. That is why no constant works: the old
/// -7 was exact only for a Github H1 at 16px
/// (extra ~6.8px) and left sentinel residuals of -1
/// (Github H2), -4 (Github/Night H6), +6 (Night H1,
/// with the old editor rule) and -17 (Whitey H2) in
/// the dyn13-c review measurement, growing with zoom
/// (extra is proportional to the heading size, which
/// already carries font size and zoom). Reading the
/// row height from the live font keeps the formula
/// right per theme family, level, font size and zoom
/// instead of baking in one font's metrics. The
/// integer margin leaves at most ~0.5px residual.
fn heading_edit_bottom_margin(
    heading_size: f32,
    editor_row_height: f32,
    rendered_row_floor: f32,
) -> i8 {
    let rendered = (1.25 * heading_size).max(rendered_row_floor);
    let editor = editor_row_height.max(1.3 * heading_size);
    (rendered - editor).round().clamp(-127.0, 127.0) as i8
}

/// Widest line's actual layout width (R5 D-10 / R6 review):
/// `chars * width('M')` under-measured CJK (full-width in
/// the monospace fallback) and Tab lines, so they still
/// wrapped with code_wrap off. Tabs are measured expanded
/// to the configured tab width as well as raw, taking the
/// wider, so the editor never wraps whichever way egui
/// lays a tab out. Lines that cannot beat the current
/// best (chars * font size is a hard upper bound) are
/// skipped without layout.
fn longest_line_layout_width(
    ui: &Ui,
    text: &str,
    font: FontId,
    tab_width: usize,
    color: Color32,
) -> f32 {
    let measure = |line: &str| -> f32 {
        let raw = ui
            .fonts(|f| f.layout_no_wrap(line.to_string(), font.clone(), color))
            .size()
            .x;
        if line.contains('\t') {
            let expanded = line.replace('\t', &" ".repeat(tab_width.max(1)));
            let w = ui
                .fonts(|f| f.layout_no_wrap(expanded, font.clone(), color))
                .size()
                .x;
            raw.max(w)
        } else {
            raw
        }
    };
    let mut best = 0.0f32;
    // Measure the most-chars line first so the bound below
    // prunes most of the rest.
    if let Some(longest) = text.lines().max_by_key(|l| l.chars().count()) {
        best = measure(longest);
    }
    for line in text.lines() {
        // Upper bound on layout width: every char at most
        // 1em, a tab at most tab_width chars once expanded.
        let tabs = line.matches('\t').count();
        let cells = line.chars().count() + tabs * tab_width.max(1).saturating_sub(1);
        if cells as f32 * font.size <= best {
            continue;
        }
        best = best.max(measure(line));
    }
    best
}

/// Selection outline, four corner resize handles, live width readout,
/// slider and keyboard resizing for the selected image.
///
/// Handles are 10 px squares tucked inside the corners (so they stay
/// inside the scroll clip rect). A drag anchors on the pointer x and
/// the width at grab time, resizes live, and commits `<img width="N">` to the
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
    // D-122 delayed track-click jump (see
    // `image_slider_jump`): commit once the double-click
    // window has passed, only for this still-selected
    // image.
    if let Some(jump) = app.image_slider_jump.clone() {
        let now = ui.input(|i| i.time);
        let mine = block_idx
            .is_some_and(|bi| jump.matches(app.doc_identity, bi, url, source_start));
        if mine && jump.due(now) {
            app.image_slider_jump = None;
            app.images.set_live_width(jump.width);
            if !app.set_image_width(jump.block_idx, url, source_start, jump.width) {
                app.images.clear_live_width();
            }
        } else if mine && !jump.expired(now) {
            ui.ctx().request_repaint_after(
                std::time::Duration::from_secs_f64(jump.deadline - now),
            );
        } else {
            // Another image/document, or stale (scrolled
            // away / deselected / view switched and this
            // image re-selected after the TTL): drop it,
            // never fire the old width (R7).
            app.image_slider_jump = None;
        }
    }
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
    // Corner drag is driven from raw pointer state, not
    // `ui.interact` (F-42): in Preview the block-row interact
    // is topmost and the handle's own drag response never
    // started, so dragging a corner did nothing. The hit
    // rect is the 10px handle expanded by 4px each side.
    let (pointer_pos, primary_pressed, primary_down, primary_released) = ui.input(|i| {
        (
            i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.pointer.primary_released(),
        )
    });
    for (i, (x, y, left)) in corners.iter().enumerate() {
        let hrect = egui::Rect::from_min_size(egui::pos2(*x, *y), egui::vec2(HS, HS));
        painter.rect_filled(hrect, 1.0, accent);
        painter.rect_stroke(hrect, 1.0_f32, egui::Stroke::new(1.0_f32, egui::Color32::WHITE), egui::StrokeKind::Middle);
        let hit_rect = hrect.expand(4.0);
        if let Some(bi) = block_idx {
            app.images.record_handle_rect(bi, hit_rect);
        }
        if let Some(pos) = pointer_pos {
            if hit_rect.contains(pos) {
                ui.ctx().set_cursor_icon(if i == 0 || i == 3 {
                    egui::CursorIcon::ResizeNwSe
                } else {
                    egui::CursorIcon::ResizeNeSw
                });
                if primary_pressed && !app.images.resizing() && !crate::menus::menu_press_swallowed(ui.ctx()) {
                    app.images.begin_resize(pos.x, cur_w, *left);
                    app.inner_click = true;
                }
            }
        }
    }
    if app.images.resizing() {
        let window_focused = ui.input(|i| i.focused);
        if primary_down && pointer_pos.is_some() && window_focused {
            if let Some(pos) = pointer_pos {
                app.images.resize_to_pointer(pos.x);
            }
            ui.ctx().request_repaint();
        }
        if resize_drag_should_end(
            primary_down,
            primary_released,
            pointer_pos.is_some(),
            window_focused,
        ) {
            // Release — or press lost / pointer left the
            // window / focus lost mid-drag (R6 review):
            // commit at the last live width instead of
            // leaving `resizing` stuck on. Suppress the
            // block-row click this release would otherwise
            // fire (it may land outside the image).
            app.inner_click = true;
            if let Some(w) = app.images.end_resize() {
                if let Some(bi) = block_idx {
                    if !app.set_image_width(bi, url, source_start, w) { app.images.clear_live_width(); }
                }
            }
            // F-43: same as the slider — keyboard focus
            // goes to the px width box after a handle drag.
            // After the commit, which re-selects at a moved
            // offset, so the request binds the new identity.
            app.request_image_px_focus(ui.input(|i| i.time));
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
        // F-43: no slider value box. It sat beside the real
        // px text field looking identical to it but was not
        // editable — double-click + Ctrl+A + typing there
        // selected and replaced the whole document. The px
        // field below is the only width box now.
        let slider = ui.add(
            egui::Slider::new(
                &mut w,
                crate::images::MIN_IMAGE_WIDTH..=crate::images::MAX_IMAGE_WIDTH,
            )
            .show_value(false),
        );
        app.image_slider_rect = block_idx.map(|bi| {
            (
                bi,
                slider.rect,
                ui.ctx().cumulative_frame_nr(),
                w,
                url.to_string(),
                source_start,
            )
        });
        if slider.changed() && !crate::menus::menu_press_swallowed(ui.ctx()) {
            app.image_slider_jump = None;
            app.images.set_live_width(w);
        }
        if slider.drag_stopped() && !crate::menus::menu_press_swallowed(ui.ctx()) {
            if let Some(fw) = app.images.take_live_width() {
                if let Some(bi) = block_idx {
                    if !app.set_image_width(bi, url, source_start, fw) { app.images.clear_live_width(); }
                }
            }
            // F-43: after a slider drag the keyboard belongs
            // to the width controls, not the document —
            // Ctrl+A + typing must not replace the document.
            // After the commit (moved offset, see above).
            app.request_image_px_focus(ui.input(|i| i.time));
        }
        // Editable px width box (F-42). The slider's own
        // value text could not be clicked into (the block
        // row steals the click), so this is a real text
        // field: the row forwards clicks via `image_px_rect`,
        // Enter / focus loss commits through the same
        // `set_image_width` write-back as slider and drag,
        // Esc or invalid input reverts.
        let editing_px = app
            .image_px_edit
            .as_ref()
            .is_some_and(|(start, _)| *start == source_start);
        if !editing_px {
            app.image_px_edit = Some((source_start, w.to_string()));
        }
        let mut px_buf = app
            .image_px_edit
            .as_ref()
            .map(|(_, buf)| buf.clone())
            .unwrap_or_else(|| w.to_string());
        // Stable id (not keyed on source_start): a width
        // commit re-selects the image at a moved offset,
        // and the box must keep keyboard focus across it
        // or Ctrl+A falls back to the document (F-43).
        // Only one selected image's controls draw at a
        // time, so a constant id cannot collide.
        let px_id = egui::Id::new("openmd-image-px");
        // +/- while the px box holds focus still resizes
        // (R7): F-43 keeps focus in the box after any
        // controls click, so the wants_keyboard_input
        // gate below made +/- dead keys that only typed
        // into the buffer. Intercept before the field
        // sees them; they never land in the text.
        let px_step: i32 =
            if ui.ctx().memory(|m| m.focused()) == Some(px_id) {
                ui.input(|i| {
                    if i.modifiers.command || i.modifiers.alt {
                        0
                    } else if i.key_pressed(egui::Key::Plus)
                        || i.key_pressed(egui::Key::Equals)
                    {
                        10
                    } else if i.key_pressed(egui::Key::Minus) {
                        -10
                    } else {
                        0
                    }
                })
            } else {
                0
            };
        if px_step != 0 {
            ui.ctx().input_mut(|i| {
                i.events.retain(|e| {
                    !matches!(e, egui::Event::Text(t)
                        if !t.is_empty()
                            && t.chars().all(|c| "+-=".contains(c)))
                        && !matches!(e, egui::Event::Key {
                            key: egui::Key::Plus
                                | egui::Key::Equals
                                | egui::Key::Minus,
                            ..
                        })
                })
            });
        }
        let px_resp = egui::TextEdit::singleline(&mut px_buf)
            .interactive(!crate::menus::menu_press_edge(ui.ctx()))
            .id(px_id)
            .desired_width(56.0)
            .font(egui::FontId::proportional(12.0))
            .show(ui)
            .response;
        app.image_px_rect = block_idx.map(|bi| {
            (bi, px_resp.rect, ui.ctx().cumulative_frame_nr())
        });
        app.register_other_text_field(px_resp.id, crate::app::TextFieldOwner::ImagePx);
        if let Some(req) = app.image_px_focus_requested.clone() {
            // Consumed or stale either way: only this exact
            // image in this document inside the TTL may
            // take focus (R7). Judged against the live
            // selection, whose offset a width commit may
            // have just moved past this draw's parameters.
            app.image_px_focus_requested = None;
            let now = ui.input(|i| i.time);
            let mine = app.images.selected_image().is_some_and(
                |(bi, ref sel_url, sel_start)| {
                    Some(bi) == block_idx
                        && sel_url == url
                        && req.applies(now, app.doc_identity, bi, sel_url, sel_start)
                },
            );
            if mine {
                px_resp.request_focus();
                // Select the current width so typing replaces it
                // (the row steals the click, so the field never
                // sees a cursor-placement click of its own).
                let mut state =
                    egui::text_edit::TextEditState::load(ui.ctx(), px_resp.id)
                        .unwrap_or_default();
                state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(px_buf.chars().count()),
                )));
                state.store(ui.ctx(), px_resp.id);
            }
        }
        if px_step != 0 && px_resp.has_focus() {
            let next = clamp_image_width((w as i32 + px_step).max(0) as u32);
            if next != w {
                app.images.set_live_width(next);
                if let Some(bi) = block_idx {
                    if !app.set_image_width(bi, url, source_start, next) {
                        app.images.clear_live_width();
                    }
                }
            }
            px_buf = next.to_string();
            let sel_start = app
                .images
                .selected_image()
                .map(|(_, _, start)| start)
                .unwrap_or(source_start);
            app.image_px_edit = Some((sel_start, px_buf.clone()));
            px_resp.request_focus();
            let mut state =
                egui::text_edit::TextEditState::load(ui.ctx(), px_resp.id)
                    .unwrap_or_default();
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(px_buf.chars().count()),
            )));
            state.store(ui.ctx(), px_resp.id);
        }
        if px_resp.has_focus() {
            if let Some((_, buf)) = &mut app.image_px_edit {
                *buf = px_buf.clone();
            }
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                px_buf = w.to_string();
                app.image_px_edit = Some((source_start, w.to_string()));
                px_resp.surrender_focus();
            }
        }
        if px_resp.lost_focus() && !crate::menus::menu_press_swallowed(ui.ctx()) {
            let committed = if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                None
            } else {
                crate::images::parse_image_px_input(&px_buf)
            };
            match committed {
                Some(next) if px_commit_needed(next, w) => {
                    app.images.set_live_width(next);
                    if let Some(bi) = block_idx {
                        if !app.set_image_width(bi, url, source_start, next) {
                            app.images.clear_live_width();
                        }
                    }
                    app.image_px_edit = Some((source_start, next.to_string()));
                }
                Some(next) => {
                    // Unchanged value: Enter / focus loss must
                    // not rewrite `![](url)` as `<img width>`
                    // (R6 review).
                    app.image_px_edit = Some((source_start, next.to_string()));
                }
                None => {
                    app.image_px_edit = Some((source_start, w.to_string()));
                }
            }
        } else if !px_resp.has_focus() {
            // Follow slider / drag / reparse while not editing.
            let shown = app.images.live_width().unwrap_or(cur_w);
            app.image_px_edit = Some((source_start, shown.to_string()));
        }
        ui.label(RichText::new("px").small().color(app.theme.muted));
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
            app.clear_image_selection();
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
    let occurrences = search.occurrences_in(text);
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
        out.push((os..oe, Some(Some(i) == current_occ && !search.show_replace)));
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
pub(crate) struct CodeLangEdit {
    pub(crate) idx: usize,
    pub(crate) source_start: usize,
    /// End of the block's source range, so the edit can
    /// be committed from another block's bar (the press
    /// that focuses that bar overwrites this state —
    /// see `commit_other_code_lang_edit`).
    pub(crate) source_end: usize,
    pub(crate) buf: String,
    /// Keyboard-selected suggestion (arrow keys), if any.
    pub(crate) selected: Option<usize>,
    /// Suggestions dismissed by an Esc/Enter commit that
    /// kept focus in the box (dyn18 C, Typora 1.14.9:
    /// Esc commits the typed label — `rustx`/`py` land
    /// on disk — closes the suggestion list and keeps
    /// the caret in the box, so typing continues into
    /// the label). Cleared as soon as the buffer changes.
    pub(crate) suggestions_hidden: bool,
}

/// What a language-input lost-focus frame settles
/// (dyn18 C). Esc used to cancel the edit outright,
/// rolling the label back to the old language where
/// Typora commits it exactly like Enter (R29 A
/// esc29c: OpenMD 489B ```python vs Typora 488B
/// ```rustx, Enter 487B both) and keeps focus in the
/// box with the suggestion list closed — even with a
/// suggestion keyboard-selected, the typed text is
/// what commits (`py` + Down + Esc lands ```py, not
/// ```python). A plain blur commits and releases
/// focus; a blur onto the suggestion list defers to
/// the clicked suggestion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodeLangLostFocus {
    CommitKeepFocus,
    Commit,
    DeferToSuggestion,
}

/// Live-commit decision for the language input
/// (dyn18 C): Typora writes the label through as it
/// is typed — type `rustx`, Ctrl+S with no Esc/Enter/
/// blur, and the fence on disk is already ```rustx
/// (ours kept ```python until a blur that a click on
/// the image never delivered). Returns the language
/// to write when the buffer normalises to something
/// different from the fence's current language;
/// invalid input (whitespace, backticks) writes
/// nothing and stays pending in the box.
pub(crate) fn code_lang_live_commit(
    buf: &str,
    lang_name: &str,
) -> Option<String> {
    normalize_code_lang_input(buf).filter(|lang| lang != lang_name)
}

pub(crate) fn code_lang_lost_focus(
    escape: bool,
    enter: bool,
    on_suggestions: bool,
) -> CodeLangLostFocus {
    if escape || enter {
        CodeLangLostFocus::CommitKeepFocus
    } else if on_suggestions {
        CodeLangLostFocus::DeferToSuggestion
    } else {
        CodeLangLostFocus::Commit
    }
}

/// Commit a pending language edit that belongs to a
/// *different* code block before this block's bar seeds
/// its own edit state over it (dyn5 review P2). The
/// press-frame focus seed (dyn5 C D-169/D-199) and the
/// focus-gain seed both overwrite the single temp-data
/// slot; when the other block renders after this one,
/// its lost-focus commit never sees its edit again and
/// the typed language was silently lost. Committing
/// here matches the blur behaviour (Enter/blur commit,
/// invalid input cancels). Returns this block's source
/// range adjusted for the text-length change when the
/// committed block sits before it, so the seeded edit
/// and any same-frame commit address the shifted
/// fence, not the stale offsets.
pub(crate) fn commit_other_code_lang_edit(
    app: &mut OpenMdApp,
    lang_edit: &Option<CodeLangEdit>,
    cur_start: usize,
    cur_end: usize,
) -> (usize, usize) {
    let Some(old) = lang_edit else {
        return (cur_start, cur_end);
    };
    if old.source_start == cur_start {
        return (cur_start, cur_end);
    }
    let Some(new_lang) = normalize_code_lang_input(&old.buf) else {
        return (cur_start, cur_end);
    };
    let before = app.text.len() as isize;
    // Same undo session as the typing that produced
    // this label (C-7), then the session ends: the
    // box being seeded is a different block's.
    app.set_code_language_live_at(old.source_start, old.source_end, &new_lang);
    app.end_code_language_live_session();
    let delta = app.text.len() as isize - before;
    if delta != 0 && old.source_start < cur_start {
        (
            (cur_start as isize + delta).max(0) as usize,
            (cur_end as isize + delta).max(0) as usize,
        )
    } else {
        (cur_start, cur_end)
    }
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

/// Face colour of the code-language box (editor-path
/// painted box, floating input, unknown-language rest
/// box): Typora's hover/press face measures 248 on the
/// Github theme (R20 btn20), i.e. `panel_alt` (#f8f8f8),
/// not the white document bg (255) ours painted.
pub(crate) fn code_lang_box_face(theme: &crate::theme::ThemeTokens) -> Color32 {
    theme.panel_alt
}

/// Is this the press frame that seeded the language
/// edit from the editor-path painted box? That frame
/// paints only the button state; the fold/copy tools
/// and the suggestion row join on the next frame (R20:
/// Typora's press surface is almost unchanged, diff
/// 0.0018, while ours added the python suggestion row
/// + V/copy in the press frame, diff 0.0369, and its
/// first change read median 30-67 ms against Typora's
/// 17-24). The stamp is written by
/// `press_code_lang_box_early` in `app.rs`.
pub(crate) fn code_lang_press_defer(
    stamp: Option<(usize, u64)>,
    idx: usize,
    frame: u64,
) -> bool {
    stamp == Some((idx, frame))
}

/// A press that started on a painted code-language box
/// (editor-path box or the floating bar, both recorded in
/// `code_lang_box_rects` while rendering) is owned by the
/// language input, even though the box floats over the
/// following block's row and that row's `clicked()` fires
/// on the release frame (dyn19 A, R30: a fresh session's
/// first press on the box fell through to the table below
/// and typing replaced its header — the bar's own
/// press latch keyed off the previous frame's overlay
/// rect, which a fresh editor-path press has never had).
pub(crate) fn code_lang_box_owns_press(
    rects: &[(usize, egui::Rect)],
    pos: egui::Pos2,
) -> bool {
    rects.iter().any(|(_, r)| r.contains(pos))
}

/// Code language-bar opacity (R4-09): full while editing
/// the label or while a press that *started* on the bar /
/// block is held, latched full after such a press until
/// the fade catches up so a quick tap does not dip
/// (press frame 1.0, release frame back to the young
/// fade, then up again). A press anywhere else — the old
/// unbounded `primary_down` — must not force the bar up.
/// Returns (opacity, latch for the next frame).
pub(crate) fn code_bar_opacity(
    active: bool,
    editing: bool,
    fade: f32,
    press_in: bool,
    latched: bool,
) -> (f32, bool) {
    if !active {
        return (fade, false);
    }
    if editing || press_in {
        return (1.0, true);
    }
    if latched && fade < 0.999 {
        return (1.0, true);
    }
    (fade, false)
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

    // Typora shows no permanent code-block header for a known
    // language: the label floats below the block's
    // bottom-right corner only while the block is active
    // (cursor inside it). An unrecognised language keeps its
    // label box up at rest (R6 D-43 baseline/hover screenshots
    // show the box; R5's contrary reading was wrong). Hover
    // alone does NOT show the known-language label. Fold +
    // copy live in the same floating bar.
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
    let active = interactive
        && (editing_this || app.focus_block == Some(idx));
    // Short fade-in like Typora's label appearing; hiding is
    // immediate (measured: gone within a frame or two of blur),
    // which also avoids ghost clicks on a fading-out bar.
    let fade = ctx.animate_bool_with_time(
        egui::Id::new(("code-controls-fade", idx)),
        active,
        0.12,
    );
    // Pressing the language box commits the block editor,
    // whose own box was already fully visible; restarting
    // this fade from 0 made the press read as 69-77 ms of
    // nothing (R15 D-169, Typora 28-35 ms one step). While
    // a press that started on the bar/block is down or the
    // label input holds focus the bar is simply up — the
    // tween keeps running underneath. The press must have
    // started on the bar/block (R4-09): the old unbounded
    // `primary_down` forced every active block's bar up on
    // any press anywhere, and a quick tap dipped back to
    // the young fade on release; the latch holds full
    // opacity until the fade catches up.
    let latch_id = egui::Id::new(("code-controls-latch", idx));
    let latched = ctx
        .data_mut(|d| d.get_temp::<Option<usize>>(latch_id).flatten())
        == Some(block.source_start);
    // Press-seed frame (see `code_lang_press_defer`):
    // button state only, tools + suggestions next frame.
    // The bar is right-anchored, so they join to the
    // left/below without moving the input or document.
    // The stamp also proves this press started on the
    // editor-path painted box (dyn19 A): on a fresh
    // session's first press there is no previous overlay
    // rect for `press_in` / `bar_pressed` below to key
    // off, so the bar restarted its fade from 0 and the
    // release fell through to the block underneath.
    let press_defer = code_lang_press_defer(
        ctx.data(|d| {
            d.get_temp::<(usize, u64)>(egui::Id::new(
                "openmd-code-lang-press-seed",
            ))
        }),
        idx,
        ctx.cumulative_frame_nr(),
    );
    if press_defer {
        ctx.request_repaint();
    }
    let press_in = active && (press_defer || {
        let (down, pressed, released, origin, pos) = ctx.input(|i| {
            (
                i.pointer.primary_down(),
                i.pointer.primary_pressed(),
                i.pointer.primary_released(),
                i.pointer.press_origin(),
                i.pointer.interact_pos(),
            )
        });
        let at = origin.or(pos);
        (down || pressed || released)
            && at.is_some_and(|p| {
                let in_block = ctx
                    .data_mut(|d| {
                        d.get_temp::<(usize, egui::Rect)>(rect_id)
                    })
                    .is_some_and(|(start, r)| {
                        start == block.source_start && r.contains(p)
                    });
                let in_bar = ctx
                    .data_mut(|d| {
                        d.get_temp::<egui::Rect>(egui::Id::new((
                            "code-overlay-rect",
                            idx,
                        )))
                    })
                    .is_some_and(|r| r.contains(p))
                    || app
                        .code_lang_box_rects
                        .iter()
                        .any(|(bidx, r)| *bidx == idx && r.contains(p));
                in_block || in_bar
            })
    });
    let (opacity, latch) =
        code_bar_opacity(active, editing_this, fade, press_in, latched);
    ctx.data_mut(|d| {
        d.insert_temp(
            latch_id,
            latch.then_some(block.source_start),
        )
    });

    let cg = theme.typo.code_geom;
    let code_pitch = cg.5 * app.font_size() / 16.0 * app.zoom;
    let frame_resp = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            ui.add_space(cg.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let w = (ui.available_width() - cg.1).max(50.0);
                ui.set_width(w);
                egui::Frame::new()
                    .fill(theme.code_bg)
                    .stroke(egui::Stroke::new(
                        1.0_f32,
                        cg.6.unwrap_or(Color32::TRANSPARENT),
                    ))
                    .corner_radius(cg.7)
                    .inner_margin(egui::Margin {
                        left: cg.2,
                        right: cg.2,
                        top: cg.3,
                        bottom: cg.4,
                    })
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
            let font = FontId::monospace(app.font_size() * 0.875 * app.zoom);
            // Source offset of the first code line, for selection
            // geometry (exact for fenced blocks; approximate for
            // indented/quoted code whose content was dedented).
            let content_offset = if inner.trim().is_empty() {
                // Empty/blank content: the verbatim range
                // start (closing-fence line start), so the
                // empty segment recorded below anchors a
                // drag inside this block (B1 drag-out).
                crate::app::OpenMdApp::verbatim_content_range(&block.source).start
            } else {
                crate::docsel::code_content_offset(&block.source, &inner)
            };
            let mut line_src = block.source_start + content_offset;
            // D-10: with code wrap off, long lines scroll
            // horizontally inside the block instead of
            // overflowing the window with no way to reach
            // their end.
            let code_wrap = app.config.code_wrap;
            let mut render_lines = |ui: &mut Ui| {
            // Code lines use their own pitch (23px at a 16px
            // body, R3 D-43), not the body line-height.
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
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if app.config.code_line_numbers {
                        // Painted into a code_pitch-tall slot:
                        // a label here stretched the row to
                        // 26px against the 23px code pitch
                        // (R5 D-10).
                        let label = format!("{:>3} ", n + 1);
                        let galley = ui.fonts(|f| {
                            f.layout_no_wrap(label, font.clone(), theme.muted)
                        });
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(galley.size().x, code_pitch),
                            egui::Sense::hover(),
                        );
                        ui.painter().galley(rect.min, galley, theme.muted);
                    }
                    // Code wrap setting: off = lines extend
                    // (clipped at the frame) instead of wrapping.
                    let wrap = app.config.code_wrap;
                    let mut draw_runs = |ui: &mut Ui| {
                        if !wrap {
                            ui.style_mut().wrap_mode =
                                Some(egui::TextWrapMode::Extend);
                        }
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
                                    .line_height(Some(code_pitch))
                                    .color(*color);
                                if let Some(is_current) = is_match {
                                    let (bg, fg) = match_colors(is_current);
                                    rt = rt.background_color(bg).color(fg);
                                    if is_current {
                                        rt = rt.strong();
                                    }
                                }
                                let resp = ui.label(rt);
                                if text[range.clone()].is_empty() && app.sel_record {
                                    // Blank code line: record an
                                    // empty segment spanning the
                                    // row, or a press/drag in an
                                    // empty code block anchors on
                                    // the nearest paragraph and
                                    // drag-out selects across
                                    // blocks instead of the code
                                    // content (B1).
                                    let at = this_line_src + run_offset + range.start;
                                    app.sel_segments.push(
                                        crate::docsel::TextSegment {
                                            rect: egui::Rect::from_min_size(
                                                resp.rect.min,
                                                egui::vec2(
                                                    ui.available_width().max(1.0),
                                                    code_pitch,
                                                ),
                                            ),
                                            display: "".into(),
                                            logical: "".into(),
                                            font: font.clone(),
                                            italics: false,
                                            line_height: code_pitch,
                                            src: at..at,
                                            clip: ui.clip_rect(),
                                        },
                                    );
                                }
                                record_raw_segment(
                                    app,
                                    ui.clip_rect(),
                                    resp.rect,
                                    &text[range.clone()],
                                    (this_line_src + run_offset + range.start)
                                        ..(this_line_src + run_offset + range.end),
                                    font.clone(),
                                    code_pitch,
                                );
                            }
                            run_offset += text.len();
                        }
                    };
                    if wrap {
                        ui.horizontal_wrapped(|ui| draw_runs(ui));
                    } else {
                        ui.horizontal(|ui| draw_runs(ui));
                    }
                });
            }
            if lines.is_empty() {
                let resp = ui.label(RichText::new("").font(font.clone()));
                if app.sel_record {
                    // Empty code block: same empty segment
                    // as a blank line above (B1 drag-out
                    // anchor).
                    let at = block.source_start + content_offset;
                    app.sel_segments.push(crate::docsel::TextSegment {
                        rect: egui::Rect::from_min_size(
                            resp.rect.min,
                            egui::vec2(ui.available_width().max(1.0), code_pitch),
                        ),
                        display: "".into(),
                        logical: "".into(),
                        font: font.clone(),
                        italics: false,
                        line_height: code_pitch,
                        src: at..at,
                        clip: ui.clip_rect(),
                    });
                }
            }
            };
            if code_wrap {
                render_lines(ui);
            } else {
                egui::ScrollArea::horizontal()
                    .id_salt(("code-hscroll", idx, block.source_start))
                    .show(ui, |ui| render_lines(ui));
            }
                    })
            })
            .inner
        })
        .inner;
    let block_rect = frame_resp.response.rect;
    app.code_block_rects
        .retain(|(bidx, start, _, _, _)| !(*bidx == idx && *start == block.source_start));
    app.code_block_rects.push((
        idx,
        block.source_start,
        block.source_end,
        block_rect,
        ui.ctx().cumulative_frame_nr(),
    ));
    // No reserved space below the block (Typora reserves
    // none): the floating bar overlays the block gap when it
    // is shown, and showing/hiding never shifts the document.
    if interactive {
        ctx.data_mut(|d| {
            d.insert_temp(rect_id, (block.source_start, block_rect));
        });
    }
    if !active || opacity <= 0.01 {
        // R6 D-43: unknown-language blocks keep the label box
        // visible at rest, same geometry as the active box.
        let unknown = lang.is_some_and(|l| {
            !l.trim().is_empty()
                && syntax_for_lang(l).name == "Plain Text"
                && canonical_syntax_token(
                    &l.trim()
                        .trim_start_matches('.')
                        .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase(),
                ) != "txt"
        });
        if interactive && unknown {
            let clip = ui.clip_rect();
            // R8 D-43: Typora's box top sits below the block's
            // bottom border (679 vs border 676); ours sat on
            // the border (676). +2 lands the border rows on
            // 679/704 (frame rect bottom is 677).
            if block_rect.max.y + 2.0 <= clip.max.y && block_rect.max.y >= clip.min.y {
                let bar = egui::Rect::from_min_size(
                    egui::pos2(block_rect.right() - 182.0, block_rect.bottom() + 2.0),
                    egui::vec2(182.0, 26.0),
                );
                let painter = ui.ctx().layer_painter(egui::LayerId::new(
                    egui::Order::Middle,
                    egui::Id::new(("code-lang-box-rest", idx)),
                ));
                painter.rect(
                    bar,
                    2.0,
                    code_lang_box_face(&theme),
                    egui::Stroke::new(1.0_f32, theme.border),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    bar.center() - egui::vec2(0.0, 1.0),
                    Align2::CENTER_CENTER,
                    lang_name,
                    FontId::monospace(12.0),
                    theme.text,
                );
            }
        }
        return;
    }
    // Do not float the bar over whatever is outside the document
    // viewport (status bar / toolbar) when the block's bottom is
    // scrolled out of view.
    let clip = ui.clip_rect();
    if block_rect.max.y + 6.0 > clip.max.y || block_rect.max.y < clip.min.y {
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
    // The press-seed stamp is this press starting on the
    // editor-path painted box (dyn19 A): latch it even
    // though no overlay rect exists yet for the check
    // below (fresh session), so the release frame sets
    // `inner_click` and the row underneath stays closed.
    if press_defer {
        bar_pressed = true;
    }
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
    // Esc/Enter commit keeps focus in the box (dyn18 C).
    let mut commit_keep_focus = false;
    // Enter/Tab with a keyboard-selected suggestion:
    // the suggestion block below still runs this frame
    // to override the typed-text commit with the
    // selected language (Esc does not override).
    let mut commit_suggestion_override = false;
    // This block's source range for seeding/committing
    // the language edit; adjusted in place when seeding
    // first commits another block's pending edit and
    // the fence rewrite shifts this block (P2, see
    // `commit_other_code_lang_edit`).
    let mut block_start = block.source_start;
    let mut block_end = block.source_end;
    // The Area's own response rect is pivot-anchored and does not
    // match the painted bar; capture the frame rect instead.
    let mut bar_rect = egui::Rect::NOTHING;
    egui::Area::new(egui::Id::new(("code-controls", idx)))
        // The bar runs its own opacity tween; egui's Area
        // fade on top doubled the transition (R13 D-169).
        .fade_in(false)
        // Middle, not Foreground: the bar must not cover modal
        // windows (settings) opened above the document.
        .order(egui::Order::Middle)
        .pivot(Align2::RIGHT_TOP)
        // R8 D-43: Typora's box top is 471 against a block
        // bottom border at 466/467; the editor-path box
        // (below) sat at 467, this focus-path bar at +2.
        .fixed_pos(egui::pos2(block_rect.max.x, block_rect.max.y + 4.0))
        .show(&ctx, |ui| {
            // No egui fade transitions inside the bar
            // (tooltips/suggestions): Typora's code controls
            // change in the press frame (R13 D-169).
            ui.style_mut().animation_time = 0.0;
            ui.set_opacity(opacity);
            bar_rect = egui::Frame::new()
                // No strip fill (R5 D-43): only the boxed
                // language input (and the small tools) paint.
                .fill(Color32::TRANSPARENT)
                .corner_radius(2.0)
                .inner_margin(egui::Margin::symmetric(0, 0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        // Typora's floating bar is just the
                        // language box (R3 D-43); fold/copy only
                        // join it while the block is focused.
                        // Panel-pinned selection (dyn22 A):
                        // focus has left the box, and
                        // Typora shows just the language
                        // box with its label highlighted —
                        // no fold/copy tools.
                        let show_tools = !press_defer
                            && app.code_lang_panel_pin != Some(idx)
                            && (app.focus_block == Some(idx) || editing_this);
                        // ASCII arrows: the triangle glyphs are
                        // missing from some bundled font subsets
                        // and rendered as tofu boxes.
                        let arrow = if folded { ">" } else { "v" };
                        if show_tools
                            && ui
                            .small_button(arrow)
                            .on_hover_text(app.t(if folded {
                                "render.code_unfold"
                            } else {
                                "render.code_fold"
                            }))
                            .clicked()
                            && !crate::menus::menu_press_swallowed(ui.ctx())
                        {
                            app.inner_click = true;
                            if folded {
                                app.code_folded.remove(&fold_key);
                            } else {
                                app.code_folded.insert(fold_key);
                            }
                        }
                        if show_tools
                            && ui.small_button(app.t("render.copy")).clicked()
                            && !crate::menus::menu_press_swallowed(ui.ctx())
                        {
                            app.inner_click = true;
                            app.copy_text_to_clipboard(&inner);
                        }
                        if rewritable {
                            let mut buf = match &lang_edit {
                                // Only this block's own edit
                                // seeds the input; another
                                // block's pending edit (same
                                // container idx when nested)
                                // must not leak its text here.
                                Some(e)
                                    if e.idx == idx
                                        && e.source_start == block.source_start =>
                                {
                                    e.buf.clone()
                                }
                                _ if lang_name == "text" => String::new(),
                                _ => lang_name.to_string(),
                            };
                            // Typora's pressed/focused language
                            // box: 248 face (`panel_alt`, R20
                            // btn20; ours painted white 255),
                            // blue focus border, in the press
                            // frame. Ours once washed grey
                            // (#f2f2f2 extreme-bg) with a grey
                            // border, a 13-step change that
                            // read as ~120 ms of nothing
                            // (R13 D-169).
                            // Down from the code's last line
                            // (dyn21 A, R32): seed the edit
                            // with suggestions hidden and
                            // the language selected, as
                            // Typora lands in the box
                            // (`1 / 68 词`, no list shown);
                            // focus is requested below.
                            if app.code_lang_focus_request == Some(idx) {
                                let state = CodeLangEdit {
                                    idx,
                                    source_start: block_start,
                                    source_end: block_end,
                                    buf: buf.clone(),
                                    selected: None,
                                    suggestions_hidden: true,
                                };
                                ctx.data_mut(|d| {
                                    d.insert_temp(edit_id, Some(state.clone()));
                                });
                                lang_edit = Some(state);
                                let input_id =
                                    egui::Id::new(("code-lang-input", idx));
                                let mut text_state =
                                    egui::text_edit::TextEditState::load(
                                        &ctx, input_id,
                                    )
                                    .unwrap_or_default();
                                text_state.cursor.set_char_range(Some(
                                    egui::text::CCursorRange::two(
                                        egui::text::CCursor::new(0),
                                        egui::text::CCursor::new(
                                            buf.chars().count(),
                                        ),
                                    ),
                                ));
                                text_state.store(&ctx, input_id);
                            }
                            let face = code_lang_box_face(&theme);
                            let (resp, cursor_range) = ui
                                .scope(|ui| {
                                    let v = &mut ui.style_mut().visuals;
                                    v.extreme_bg_color = face;
                                    for w in [
                                        &mut v.widgets.inactive,
                                        &mut v.widgets.hovered,
                                        &mut v.widgets.active,
                                    ] {
                                        w.weak_bg_fill = face;
                                        w.bg_fill = face;
                                    }
                                    v.widgets.active.bg_stroke = egui::Stroke::new(
                                        1.0_f32,
                                        v.selection.stroke.color,
                                    );
                                    let output =
                                        egui::TextEdit::singleline(&mut buf)
                                        .interactive(!crate::menus::menu_press_edge(ui.ctx()))
                                        .id(egui::Id::new(("code-lang-input", idx)))
                                        .desired_width(182.0)
                                        .margin(egui::vec2(6.0, 5.0))
                                        .horizontal_align(egui::Align::Center)
                                        .font(FontId::monospace(12.0))
                                        .hint_text(
                                            RichText::new("text").color(theme.muted),
                                        )
                                        .show(ui);
                                    (output.response, output.cursor_range)
                                })
                                .inner;
                            // Pressed/focused blue border in the
                            // press frame itself (Typora): egui
                            // focus may land a frame later (or
                            // be reclaimed by the document click
                            // under the floating bar), which left
                            // the press visually silent.
                            let pointer_down_on = ui.input(|i| {
                                i.pointer.primary_down()
                                    && i.pointer
                                        .press_origin()
                                        .is_some_and(|p| resp.rect.contains(p))
                            });
                            // Track box focus for the panel
                            // latch (dyn22 A adjacency): a
                            // mouse press in the box ends
                            // the Down-entry / panel-pin
                            // selection semantics — Typora
                            // drops `1 / 68 词` to `68 词`
                            // on the click and keeps the
                            // latched total while the box
                            // is focused and typed in.
                            // A quick click can press and
                            // release inside one frame batch,
                            // so `pointer_down_on` never
                            // reads true; the click event
                            // itself is the mouse entry.
                            let mouse_press_on = pointer_down_on
                                || resp.clicked()
                                || ui.input(|i| {
                                    i.pointer.primary_pressed()
                                        && i.pointer
                                            .interact_pos()
                                            .is_some_and(|p| {
                                                resp.rect.contains(p)
                                            })
                                });
                            if mouse_press_on {
                                // Another block's pinned /
                                // Down-entry state ends
                                // when this box takes the
                                // press (dyn22-a-fix
                                // P1-1c); a press in the
                                // pinned box itself ends
                                // its pin semantics.
                                app.note_code_lang_box_focus(idx, true);
                            } else if resp.has_focus() {
                                // Tab traversal into this
                                // box is the same exit for
                                // another block's pin.
                                app.note_code_lang_box_focus(idx, false);
                            }
                            if pointer_down_on || resp.has_focus() {
                                ui.painter().rect_stroke(
                                    resp.rect,
                                    2.0,
                                    egui::Stroke::new(
                                        1.0_f32,
                                        ui.style().visuals.selection.stroke.color,
                                    ),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            // Panel-pinned selection (dyn22
                            // A, R33): the input is blurred,
                            // so egui paints no selection,
                            // but Typora keeps the language
                            // highlighted after the panel
                            // closes. Paint it by hand:
                            // selection wash + label, centred
                            // like the input's own text.
                            if app.code_lang_panel_pin == Some(idx)
                                && app
                                    .code_lang_selection
                                    .is_some_and(|(owner, _, _)| {
                                        owner == idx
                                    })
                                && !resp.has_focus()
                                && !buf.is_empty()
                            {
                                let galley = ui.fonts(|fonts| {
                                    fonts.layout_no_wrap(
                                        buf.clone(),
                                        FontId::monospace(12.0),
                                        theme.text,
                                    )
                                });
                                let text_rect = egui::Rect::from_center_size(
                                    resp.rect.center(),
                                    galley.size(),
                                );
                                // Only the selected range
                                // washes (dyn22-a-fix
                                // P2-1, Typora measured: a
                                // pinned mouse partial
                                // selection keeps `pyt`
                                // highlighted, not the
                                // whole `python` the panel
                                // counts as 1 word / 3
                                // chars).
                                let (sel_lo, sel_hi) = app
                                    .code_lang_selection_range
                                    .filter(|(owner, _, _)| *owner == idx)
                                    .map(|(_, lo, hi)| (lo, hi))
                                    .unwrap_or((0, buf.chars().count()));
                                let char_w = if buf.is_empty() {
                                    0.0
                                } else {
                                    galley.size().x / buf.chars().count() as f32
                                };
                                let wash = egui::Rect::from_min_max(
                                    egui::pos2(
                                        text_rect.min.x + char_w * sel_lo as f32,
                                        text_rect.min.y,
                                    ),
                                    egui::pos2(
                                        text_rect.min.x + char_w * sel_hi as f32,
                                        text_rect.max.y,
                                    ),
                                );
                                ui.painter().rect_filled(
                                    wash.expand2(egui::vec2(1.0, 0.0)),
                                    0.0,
                                    ui.style().visuals.selection.bg_fill,
                                );
                                ui.painter().galley(
                                    text_rect.min,
                                    galley,
                                    theme.text,
                                );
                            }
                            app.register_other_text_field(
                                resp.id,
                                crate::app::TextFieldOwner::CodeLang,
                            );
                            // The entry frame itself reads
                            // as blurred (focus lands next
                            // frame); the blur cleanup
                            // below must not eat the state
                            // it just seeded.
                            let lang_focus_requested =
                                app.code_lang_focus_request == Some(idx);
                            if lang_focus_requested {
                                app.code_lang_focus_request = None;
                                resp.request_focus();
                                app.inner_click = true;
                            }
                            // Typing in the box ends the
                            // Down-entry state: Down then
                            // walks suggestions again.
                            if app.code_lang_down_entry == Some(idx)
                                && buf != lang_name
                                && !(lang_name == "text" && buf.is_empty())
                            {
                                app.code_lang_down_entry = None;
                            }
                            // Second Down (label unedited)
                            // exits below the block (dyn21
                            // A, R32: `1 / 68 词` -> `69
                            // 词`), instead of walking the
                            // suggestion list.
                            let lang_down_exit =
                                app.code_lang_down_entry == Some(idx)
                                    && resp.has_focus()
                                    && ui.input(|i| {
                                        i.key_pressed(egui::Key::ArrowDown)
                                    });
                            if lang_down_exit {
                                ui.ctx().input_mut(|i| {
                                    i.consume_key(
                                        egui::Modifiers::NONE,
                                        egui::Key::ArrowDown,
                                    );
                                });
                                ctx.data_mut(|d| {
                                    d.insert_temp(
                                        edit_id,
                                        None::<CodeLangEdit>,
                                    );
                                });
                                lang_edit = None;
                                resp.surrender_focus();
                                app.exit_code_lang_box_down(idx);
                            }
                            // Record the language selection
                            // for the status bar / panel
                            // (dyn21 A, R32). Entered by
                            // Down, the whole label counts
                            // even after Right/End collapse
                            // the input cursor (Typora
                            // keeps `1 / 68 词`); a mouse
                            // focus counts its actual
                            // cursor range.
                            // The footer word-count toggle
                            // blurs the box on its press,
                            // a frame or more before the
                            // panel opens on release
                            // (measured: the panel then
                            // showed no selection). That
                            // opening gesture — press held
                            // or released on the footer
                            // toggle zone — is part of
                            // "panel open" for the blur
                            // exemption below; a gesture
                            // that ends elsewhere, or a
                            // panel that never opens,
                            // clears on the next blurred
                            // frame.
                            let panel_toggle_gesture = {
                                let screen = ui.ctx().screen_rect();
                                let footer = egui::Rect::from_min_max(
                                    egui::pos2(
                                        screen.right() - 260.0,
                                        screen.bottom() - 28.0,
                                    ),
                                    screen.max,
                                );
                                ui.input(|i| {
                                    (i.pointer.primary_down()
                                        && i.pointer
                                            .press_origin()
                                            .is_some_and(|p| {
                                                footer.contains(p)
                                            }))
                                        || (i.pointer.any_released()
                                            && i.pointer
                                                .interact_pos()
                                                .is_some_and(|p| {
                                                    footer.contains(p)
                                                }))
                                })
                            };
                            // Focus left the box for good
                            // (not the panel opening/closing
                            // around it): drop the focus
                            // marker so the latch recounts
                            // on the next status read. A
                            // panel pin, if any, keeps the
                            // latched total on its own.
                            if !resp.has_focus()
                                && !mouse_press_on
                                && !lang_focus_requested
                                && !ui.input(|i| {
                                    i.key_pressed(egui::Key::Enter)
                                        || i.key_pressed(egui::Key::Escape)
                                })
                                && app.code_lang_focus == Some(idx)
                                && !app.word_count_open
                                && !panel_toggle_gesture
                            {
                                app.code_lang_focus = None;
                            }
                            if !lang_down_exit && resp.has_focus() {
                                let (sel_lo, sel_hi) =
                                    if app.code_lang_down_entry == Some(idx)
                                    {
                                        (0, buf.chars().count())
                                    } else if let Some(range) = cursor_range {
                                        (
                                            range.primary.index
                                                .min(range.secondary.index),
                                            range.primary.index
                                                .max(range.secondary.index),
                                        )
                                    } else {
                                        (0, 0)
                                    };
                                let selected_text: String = buf
                                    .chars()
                                    .skip(sel_lo)
                                    .take(sel_hi.saturating_sub(sel_lo))
                                    .collect();
                                app.code_lang_selection =
                                    if selected_text.is_empty() {
                                        None
                                    } else {
                                        Some((
                                            idx,
                                            crate::app::compute_doc_stats(
                                                &selected_text,
                                            )
                                            .words,
                                            selected_text
                                                .encode_utf16()
                                                .count(),
                                        ))
                                    };
                                app.code_lang_selection_range =
                                    if selected_text.is_empty() {
                                        None
                                    } else {
                                        Some((idx, sel_lo, sel_hi))
                                    };
                            } else if !lang_focus_requested
                                && !mouse_press_on
                                && (app.code_lang_down_entry == Some(idx)
                                    || app
                                        .code_lang_selection
                                        .is_some_and(|(owner, _, _)| {
                                            owner == idx
                                        }))
                                && !(app.word_count_open
                                    || panel_toggle_gesture
                                    || app.code_lang_panel_pin
                                        == Some(idx))
                                && !ui.input(|i| {
                                    i.key_pressed(egui::Key::Enter)
                                        || i.key_pressed(egui::Key::Escape)
                                })
                            {
                                // The box blurred and focus
                                // is leaving it (dyn21 review
                                // P1-1): clear the whole
                                // Down-entry state, not just
                                // the recorded selection, so
                                // Tabbing away cannot leave a
                                // phantom panel selection or
                                // a latched status total. The
                                // exemption is the word-count
                                // panel being open (or its
                                // footer toggle gesture
                                // opening it; Typora's panel
                                // shows the selection there)
                                // and — dyn22 A, R33 — after
                                // the panel closes again:
                                // opening it pinned the
                                // selection
                                // (`code_lang_panel_pin`), so
                                // Typora keeps `1 / 68 词`
                                // and the highlighted
                                // language focus-less until a
                                // document press / another
                                // block's edit ends it. That
                                // covers a mouse partial
                                // selection too (dyn22-a-fix
                                // P2-1: `pyt` pinned by the
                                // panel used to self-clear
                                // on the first blurred frame
                                // after it closed, because
                                // the exemption only
                                // recognised Down-entry).
                                // Enter/Esc are
                                // not a leave: they commit and
                                // keep focus in the box (the
                                // lost-focus path below
                                // re-requests it), and if that
                                // focus does not return the
                                // next blurred frame clears.
                                app.clear_code_lang_state();
                            }
                            if resp.gained_focus() || resp.clicked() {
                                app.inner_click = true;
                            }
                            // A quick click whose press and
                            // release land in the same frame
                            // batch (dyn19 A): the input is
                            // created after the press event, so
                            // egui grants it neither focus nor
                            // a click, and `pointer_down_on`
                            // is already false. The press-seed
                            // stamp proves the press started on
                            // the painted box this frame; seed
                            // focus from it when the pointer is
                            // still down or released on the box.
                            // The input's first-frame rect is
                            // not yet at its settled position
                            // (the pivot-anchored Area sizes
                            // itself a frame late, measured
                            // x576-770 on the press frame vs
                            // x1046-1176 settled), so judge
                            // the release against where the
                            // box paints: right edge on the
                            // block's right edge, top 4px
                            // below its bottom.
                            let settled_rect = egui::Rect::from_min_size(
                                egui::pos2(
                                    block_rect.max.x - resp.rect.width(),
                                    block_rect.max.y + 4.0,
                                ),
                                resp.rect.size(),
                            );
                            let press_seed_click = press_defer
                                && ui.input(|i| {
                                    i.pointer.primary_down()
                                        || i.pointer
                                            .interact_pos()
                                            .is_some_and(|p| {
                                                settled_rect.contains(p)
                                            })
                                });
                            if lang_down_exit {
                                // Exited below the block
                                // above; do not reseed the
                                // edit from this frame's
                                // stale focus snapshot.
                            } else if resp.has_focus() {
                                // Typing in the label: keep the edit
                                // state (and the bar) alive. On
                                // the focus-gain frame the slot
                                // may still hold another block's
                                // unsubmitted edit: commit it
                                // before overwriting (P2), and
                                // only carry the suggestion
                                // selection over from this
                                // block's own edit.
                                let own = lang_edit.as_ref().is_some_and(|e| {
                                    e.source_start == block.source_start
                                });
                                let selected = if own {
                                    lang_edit
                                        .as_ref()
                                        .filter(|e| e.buf == buf)
                                        .and_then(|e| e.selected)
                                } else {
                                    (block_start, block_end) =
                                        commit_other_code_lang_edit(
                                            app,
                                            &lang_edit,
                                            block_start,
                                            block_end,
                                        );
                                    None
                                };
                                // Write the label through as
                                // it is typed, like Typora
                                // (dyn18 C); Esc/Enter then
                                // only close the suggestion
                                // list and keep focus. The
                                // per-key writes coalesce into
                                // one undo step (C-7).
                                if let Some(new_lang) =
                                    code_lang_live_commit(&buf, lang_name)
                                {
                                    let before = app.text.len() as isize;
                                    app.set_code_language_live_at(
                                        block_start,
                                        block_end,
                                        &new_lang,
                                    );
                                    block_end = (block_end as isize
                                        + (app.text.len() as isize
                                            - before))
                                        .max(block_start as isize)
                                        as usize;
                                }
                                let suggestions_hidden = own
                                    && lang_edit.as_ref().is_some_and(|e| {
                                        e.buf == buf && e.suggestions_hidden
                                    });
                                let state = CodeLangEdit {
                                    idx,
                                    source_start: block_start,
                                    source_end: block_end,
                                    buf,
                                    selected,
                                    suggestions_hidden,
                                };
                                ctx.data_mut(|d| {
                                    d.insert_temp(edit_id, Some(state.clone()));
                                });
                                lang_edit = Some(state);
                            } else if (pointer_down_on || press_seed_click)
                                && !lang_edit.as_ref().is_some_and(|e| {
                                    e.source_start == block.source_start
                                })
                                && !crate::menus::menu_press_swallowed(ui.ctx())
                            {
                                // The press started on the
                                // editor-path painted box, which
                                // committed the block editor; this
                                // input only exists from the next
                                // frame, when the pointer is
                                // already down and egui grants it
                                // no focus (no fresh press event),
                                // so the suggestion list waited
                                // for release+click and the press
                                // read 51-59 ms to first change
                                // vs Typora's 19-25 ms (R16
                                // D-169/D-199). Focus it and seed
                                // the edit state now so the list
                                // shows under the held press, as
                                // Typora's does. Another block's
                                // unsubmitted edit in the slot
                                // commits first instead of being
                                // overwritten and lost (P2).
                                resp.request_focus();
                                app.inner_click = true;
                                app.note_code_lang_box_focus(idx, true);
                                // Latch the press through its
                                // release frame (dyn19 A): if
                                // this seed frame is not the
                                // press frame itself (the bar
                                // only appeared mid-hold), the
                                // `bar_pressed` latch above
                                // never saw the press start and
                                // the release would open the
                                // block under the bar.
                                ctx.data_mut(|d| {
                                    d.insert_temp(pressed_id, true)
                                });
                                (block_start, block_end) =
                                    commit_other_code_lang_edit(
                                        app,
                                        &lang_edit,
                                        block_start,
                                        block_end,
                                    );
                                let state = CodeLangEdit {
                                    idx,
                                    source_start: block_start,
                                    source_end: block_end,
                                    buf: buf.clone(),
                                    selected: None,
                                    suggestions_hidden: false,
                                };
                                ctx.data_mut(|d| {
                                    d.insert_temp(edit_id, Some(state.clone()));
                                });
                                lang_edit = Some(state);
                                // Stamp the seed (dyn19 A): a
                                // quick click's release can
                                // surrender this just-seeded
                                // focus before it settles (the
                                // row under the bar owns that
                                // press in egui's snapshot), and
                                // the lost-focus path below must
                                // not read that as a blur commit.
                                let seed_time = ui.input(|i| i.time);
                                ctx.data_mut(|d| {
                                    d.insert_temp(
                                        egui::Id::new((
                                            "code-lang-seed-time",
                                            idx,
                                        )),
                                        (block.source_start, seed_time),
                                    )
                                });
                            } else if resp.lost_focus()
                                && editing_this
                                // Only this block's own edit
                                // commits/cancels here; another
                                // block's edit in the slot (this
                                // bar seeded over it, or a nested
                                // sibling sharing the idx) is
                                // not this input's to settle.
                                && lang_edit.as_ref().is_some_and(|e| {
                                    e.source_start == block.source_start
                                })
                                && !crate::menus::menu_press_swallowed(ui.ctx())
                            {
                                let (escape, enter, tab) = ui.input(|i| {
                                    (
                                        i.key_pressed(egui::Key::Escape),
                                        i.key_pressed(egui::Key::Enter),
                                        i.key_pressed(egui::Key::Tab),
                                    )
                                });
                                commit_suggestion_override = enter || tab;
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
                                // Release of the very press that
                                // seeded this edit (dyn19 A,
                                // quick fresh click): focus was
                                // surrendered to the row under
                                // the bar, not blurred by the
                                // user — keep it in the box and
                                // keep the suggestion list up,
                                // as a held press does. A real
                                // blur (pointer elsewhere, Tab,
                                // or long after the seed) still
                                // commits below.
                                let seed_release_keep = !escape
                                    && !enter
                                    && !tab
                                    && ui
                                        .input(|i| {
                                            i.pointer.interact_pos()
                                        })
                                        .is_some_and(|pos| {
                                            resp.rect.contains(pos)
                                        })
                                    && ctx
                                        .data_mut(|d| {
                                            d.get_temp::<(usize, f64)>(
                                                egui::Id::new((
                                                    "code-lang-seed-time",
                                                    idx,
                                                )),
                                            )
                                        })
                                        .is_some_and(|(start, at)| {
                                            start == block.source_start
                                                && ui.input(|i| i.time)
                                                    - at
                                                    <= 0.6
                                        });
                                if seed_release_keep {
                                    app.inner_click = true;
                                    resp.request_focus();
                                } else {
                                    match code_lang_lost_focus(
                                    escape,
                                    enter,
                                    on_suggestions,
                                ) {
                                    CodeLangLostFocus::CommitKeepFocus => {
                                        // Esc commits like Enter
                                        // and the caret stays in
                                        // the box (Typora, dyn18
                                        // C); the suggestion list
                                        // closes until the buffer
                                        // changes again. A
                                        // keyboard-selected
                                        // suggestion still wins
                                        // on Enter below; on Esc
                                        // the typed text commits.
                                        if let Some(e) = &lang_edit {
                                            commit = Some(e.buf.clone());
                                        }
                                        commit_keep_focus = true;
                                        resp.request_focus();
                                    }
                                    CodeLangLostFocus::Commit => {
                                        if let Some(e) = &lang_edit {
                                            commit = Some(e.buf.clone());
                                        }
                                    }
                                    CodeLangLostFocus::DeferToSuggestion => {}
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
                    // `lang_edit` already reflects this frame's
                    // focus gain (R16 D-169/D-199), except on
                    // the editor-path press-seed frame, where
                    // the list is deferred one frame behind
                    // the button state (R20, see
                    // `code_lang_press_defer`): Typora's press
                    // surface barely changes, and laying the
                    // list out in that frame made the first
                    // change slow and high-variance.
                    let editing_now =
                        lang_edit.as_ref().is_some_and(|e| e.idx == idx);
                    if editing_now && (commit.is_none() || commit_suggestion_override) && !press_defer {
                        if let Some(edit) = &lang_edit
                            .clone()
                            .filter(|e| !e.suggestions_hidden)
                        {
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
                                // Window-render the list (dyn7 C):
                                // all 43 language buttons used to
                                // lay out on every frame the list
                                // was up — including the press
                                // frame whose first-change latency
                                // is measured against Typora
                                // (R18 median aligned 21 vs 20 ms
                                // but with 61/127 ms spikes) —
                                // while only ~7 rows fit the
                                // 168 px viewport. `show_rows`
                                // keeps the content height (and
                                // scrollbar) identical; a hand-
                                // rolled spacer version collapsed
                                // to 3 rows and would not scroll
                                // (add_space clamps to the
                                // viewport-sized content rect).
                                // `suggest_rect` is rebuilt as the
                                // full union the lost-focus check
                                // has always seen.
                                let spacing_y = ui.spacing().item_spacing.y;
                                let pitch = 20.0 + spacing_y;
                                let total = suggestions.len();
                                ui.with_layout(
                                    egui::Layout::top_down(egui::Align::Max),
                                    |ui| {
                                        egui::ScrollArea::vertical()
                                            .id_salt(("code-lang-suggest", idx))
                                            .max_height(168.0)
                                            // The bar's horizontal row
                                            // offers almost no height,
                                            // so without this the area
                                            // collapses to egui's 64 px
                                            // minimum-scrolled floor
                                            // (3 rows, no wheel travel)
                                            // instead of the intended
                                            // ~7-row viewport.
                                            .min_scrolled_height(
                                                (total as f32 * pitch
                                                    - spacing_y)
                                                    .min(168.0),
                                            )
                                            .show_rows(
                                                ui,
                                                20.0,
                                                total,
                                                |ui, range| {
                                                    for si in range {
                                                        let lang =
                                                            suggestions[si];
                                                    let btn = ui.add_sized(
                                                        [182.0, 20.0],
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
                                                    if suggest_rect
                                                        == egui::Rect::NOTHING
                                                    {
                                                        let top = btn.rect.top()
                                                            - si as f32 * pitch;
                                                        suggest_rect =
                                                            egui::Rect::from_min_max(
                                                                egui::pos2(
                                                                    btn.rect.left(),
                                                                    top,
                                                                ),
                                                                egui::pos2(
                                                                    btn.rect.right(),
                                                                    top + total as f32
                                                                        * pitch
                                                                        - spacing_y,
                                                                ),
                                                            );
                                                    }
                                                        if btn.clicked() && !crate::menus::menu_press_swallowed(ui.ctx()) {
                                                            app.inner_click = true;
                                                            commit = Some(
                                                                lang.to_string(),
                                                            );
                                                        }
                                                    }
                                                },
                                            );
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
    if bar_rect.is_positive() {
        app.code_lang_box_rects.push((idx, bar_rect));
    }
    if let Some(typed) = commit {
        ctx.data_mut(|d| d.insert_temp(edit_id, None::<CodeLangEdit>));
        let normalized = normalize_code_lang_input(&typed);
        let mut new_end = block_end;
        if let Some(new_lang) = &normalized {
            if new_lang != lang_name {
                app.inner_click = true;
                // Rewrites the fence and re-parses; the highlight
                // cache is keyed by language, so the block
                // re-highlights in the new language. A
                // suggestion pick lands in the same undo
                // step as the typing before it (C-7).
                let before = app.text.len() as isize;
                app.set_code_language_live_at(block_start, block_end, new_lang);
                new_end = (block_end as isize
                    + (app.text.len() as isize - before))
                    .max(block_start as isize) as usize;
            }
        }
        // Esc/Enter/blur/suggestion commit ends the
        // undo session; typing on in the kept-focus box
        // is a new step (C-7).
        app.end_code_language_live_session();
        if commit_keep_focus {
            // Reseed the edit so the bar and the refocused
            // input survive the commit (dyn18 C); the
            // buffer shows the committed label (empty for
            // the plain-text fence, whose hint reads
            // "text"), or the typed text when it was not
            // a writable language and nothing committed.
            let buf = match &normalized {
                Some(lang) if lang == "text" => String::new(),
                Some(lang) => lang.clone(),
                None => typed.clone(),
            };
            ctx.data_mut(|d| {
                d.insert_temp(
                    edit_id,
                    Some(CodeLangEdit {
                        idx,
                        source_start: block_start,
                        source_end: new_end,
                        buf,
                        selected: None,
                        suggestions_hidden: true,
                    }),
                );
            });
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
    let grip_w = 0.0f32;
    let sep_w = 6.0f32;
    let inset = app.theme.typo.table_inset;
    let avail = (ui.available_width()
        - grip_w
        - sep_w * (ncols - 1) as f32
        - inset.0
        - inset.1)
        .max(80.0);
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
    // R4 D-41: measure with the actual cell font (body size,
    // bold header, monospace code spans) + 13px cell padding
    // a side; the old 15px/1.08x estimate put the column
    // separators 5-8px right of Typora's.
    let size = app.font_size() * app.zoom;
    let mut natural = vec![64.0f32; ncols];
    for (ri, row) in block.rows.iter().enumerate() {
        for (ci, cell) in row.iter().enumerate() {
            debug_assert!(ci < ncols);
            let text: String = cell.iter().map(|s| s.text.as_str()).collect();
            let font = if cell.iter().any(|sp| sp.code) {
                egui::FontId::monospace(size * 0.9)
            } else if ri == 0 || cell.iter().any(|sp| sp.bold) {
                egui::FontId::new(
                    size,
                    crate::cjk_fonts::bold_family_of(&app.body_font_family()),
                )
            } else {
                egui::FontId::new(size, app.body_font_family())
            };
            let w = ui
                .fonts(|f| f.layout_no_wrap(text, font, app.theme.text))
                .size()
                .x
                + 26.0;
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

/// Intent of a press on an invisible table grip (the column
/// strip above the grid, the row strip left of it), judged
/// from the pointer's travel since the press (dyn24-b, R35).
/// The grips sense drags only while the table is hovered, and
/// egui picks the drag target from the *previous* frame's
/// widgets: whether a press just above the table (rich.md
/// (235,366), inside the column strip) became a column drag
/// or a document drag depended on whether a frame ran
/// between the pointer arriving and the press — the column
/// drag aborted the selection drag and typing after release
/// in the last row was lost (489B) in about half the trials,
/// where Typora always leaves a caret in the release cell
/// (490B). So a grip press no longer starts a reorder at
/// once: travelling along the strip (24px with at most 6px
/// of drift toward the grid) is a reorder; entering the
/// grid, or drifting more than 10px toward it first, is a
/// document drag and the grip stays out of its way for the
/// rest of the press. `horizontal` is the column grip
/// (travel along x, grid below `grid_edge`); the row grip
/// mirrors it (travel along y, grid right of `grid_edge`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GripDragIntent {
    Pending,
    Reorder,
    Document,
}

fn grip_drag_intent(
    horizontal: bool,
    press: egui::Pos2,
    pos: egui::Pos2,
    grid_edge: f32,
) -> GripDragIntent {
    let (along, toward_grid, entered_grid) = if horizontal {
        (pos.x - press.x, pos.y - press.y, pos.y >= grid_edge)
    } else {
        (pos.y - press.y, pos.x - press.x, pos.x >= grid_edge)
    };
    if entered_grid || toward_grid > 10.0 {
        GripDragIntent::Document
    } else if along.abs() >= 24.0 && toward_grid.abs() <= 6.0 {
        GripDragIntent::Reorder
    } else {
        GripDragIntent::Pending
    }
}

/// Drop target for a column drag (dyn25-c, R36): the
/// dragged column inserts *before* the column under
/// the pointer — releasing A over B (760) is no move,
/// releasing B over A (470) or C over A (300) moves
/// it in front, releasing A over C (900) lands it
/// between B and C. Midpoint semantics moved A past
/// B at 760, which Typora does not. Returns the final
/// index (list without the dragged item) and the
/// insertion line x; `None` is "no move".
fn col_drop_target(rects: &[egui::Rect], pos: f32, from: usize) -> Option<(usize, f32)> {
    let n = rects.len();
    if n == 0 || from >= n {
        return None;
    }
    let insert_before = rects
        .iter()
        .position(|r| pos < r.max.x)
        .unwrap_or(n);
    let line = if insert_before < n {
        rects[insert_before].min.x
    } else {
        rects[n - 1].max.x
    };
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

/// Drop target for a row drag (dyn25-c, R36): midpoint
/// semantics over *all* rows, header included, with
/// the pointer read 10px up — row2 released at the
/// header centre (390) or at 400 becomes the header,
/// at 410/433 swaps with row1, at 452 stays; row1 at
/// 452 stays, at 520 swaps. `from` is the all-rows
/// index (body row + 1); returns the final all-rows
/// index and the insertion line y.
fn row_drop_target(rects: &[egui::Rect], pos: f32, from: usize) -> Option<(usize, f32)> {
    let n = rects.len();
    if n == 0 || from >= n {
        return None;
    }
    let eff = pos - 10.0;
    let insert_before = rects
        .iter()
        .position(|r| eff < (r.min.y + r.max.y) / 2.0)
        .unwrap_or(n);
    let line = if insert_before < n {
        rects[insert_before].min.y
    } else {
        rects[n - 1].max.y
    };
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
/// Table cell line-height multiplier (row height target
/// ~39px at 16px body: 6+6 padding + ~24px line + borders).
const TABLE_LINE_HEIGHT: f32 = 1.5;

/// Paint origin x for an aligned cell galley: egui lays
/// centre rows out around x=0 and right rows ending at x=0,
/// so the origin is the cell centre / right edge (D-95).
fn aligned_galley_x(align: openmd_markdown::Align, left: f32, inner_w: f32) -> f32 {
    match align {
        openmd_markdown::Align::Center => left + inner_w / 2.0,
        _ => left + inner_w,
    }
}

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
    // egui only honours halign inside the galley's own width;
    // a shrink-wrapped label left-aligns every column (the
    // centre/right columns rendered flush left).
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
            // Table cells use a tighter leading than body text
            // (Typora row ~39px at 16px body).
            line_height: Some(span_size * TABLE_LINE_HEIGHT),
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
    // Paint the galley ourselves at the column alignment:
    // egui's halign centres/right-aligns rows around x=0, and
    // a Label allocates only the text width, which cancels
    // the offset and flush-lefts every column (D-95).
    ui.spacing_mut().item_spacing.y = 0.0;
    let galley = ui.fonts(|f| f.layout_job(job));
    let h = galley.size().y.max(size * TABLE_LINE_HEIGHT);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(inner_w, h), egui::Sense::hover());
    let x = aligned_galley_x(align, rect.left(), inner_w);
    ui.painter()
        .galley(egui::pos2(x, rect.top()), galley, theme.text);
    true
}


/// The active table cell as an in-place single-line editor
/// (F-22). `edit_buf` still holds the whole table source;
/// the field edits only this cell's slice and splices back.
fn render_table_cell_editor(
    app: &mut OpenMdApp,
    ui: &mut Ui,
    idx: usize,
    ri: usize,
    ci: usize,
    inner_w: f32,
    size: f32,
    strong: bool,
) {
    let rows = OpenMdApp::table_cell_ranges(&app.edit_buf);
    let Some(range) = rows.get(ri).and_then(|r| r.get(ci)).cloned() else {
        return;
    };
    let mut text = app.edit_buf[range.clone()].to_string();
    let font = if strong {
        FontId::new(
            size,
            crate::cjk_fonts::bold_family_of(&app.body_font_family()),
        )
    } else {
        FontId::new(size, app.body_font_family())
    };
    let out = egui::TextEdit::singleline(&mut text)
        .interactive(!crate::menus::menu_press_edge(ui.ctx()))
        .id(egui::Id::new(("openmd-table-cell", idx, ri, ci)))
        .frame(false)
        .font(font)
        .desired_width(inner_w)
        .show(ui);
    app.inner_click = true;
    if out.response.changed() {
        app.note_typing();
        // A raw pipe/newline would break the table source;
        // escape pipes, drop newlines (Enter navigates).
        let mut clean = String::with_capacity(text.len());
        let mut prev = '\0';
        for ch in text.chars() {
            if ch == '\n' || ch == '\r' {
                continue;
            }
            if ch == '|' && prev != '\\' {
                clean.push('\\');
            }
            clean.push(ch);
            prev = ch;
        }
        let local_char = out
            .cursor_range
            .map(|r| r.primary.index)
            .unwrap_or_else(|| clean.chars().count());
        app.edit_buf.replace_range(range.clone(), &clean);
        app.prev_edit_buf = app.edit_buf.clone();
        let local_byte = clean
            .char_indices()
            .nth(local_char)
            .map(|(b, _)| b)
            .unwrap_or(clean.len());
        let at = range.start + local_byte.min(clean.len());
        app.edit_cursor = Some(at..at);
    } else if app.pending_edit_cursor.is_none() && out.response.has_focus() {
        if let Some(r) = out.cursor_range {
            let sorted = r.as_sorted_char_range();
            let (ls, le) =
                char_range_to_byte_range(&text, sorted.start, sorted.end);
            app.edit_cursor = Some(range.start + ls..range.start + le);
        }
    }
    app.edit_focused = out.response.has_focus();
    app.edit_widget_id = Some(out.response.id);
    ui.ctx().memory_mut(|m| {
        m.set_focus_lock_filter(
            out.response.id,
            egui::EventFilter {
                tab: true,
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
    // Pending cursor is in whole-buffer char coordinates
    // (Tab navigation / click placement); convert to
    // cell-local and apply.
    let was_just_started = app.edit_just_started;
    if app.edit_just_started || app.pending_edit_cursor.is_some() {
        out.response.request_focus();
        if let Some(pending) = app.pending_edit_cursor.take() {
            let sorted = pending.as_sorted_char_range();
            let (bs, be) = char_range_to_byte_range(
                &app.edit_buf,
                sorted.start,
                sorted.end,
            );
            let local = |byte: usize| {
                let clamped = byte.clamp(range.start, range.end);
                app.edit_buf[range.start..clamped].chars().count()
            };
            let mut state = out.state.clone();
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(local(bs)),
                egui::text::CCursor::new(local(be)),
            )));
            state.store(ui.ctx(), out.response.id);
            app.edit_cursor = Some(bs..be);
        }
        app.edit_just_started = false;
    }
    if out.response.lost_focus() {
        if crate::menus::menu_press_swallowed(ui.ctx()) {
            out.response.request_focus();
            return;
        }
        // Scrollbar-strip press: keep the cell session,
        // as in render_editor (R27/dyn16 B).
        if crate::menus::sbar_strip_pressed(ui.ctx()) {
            out.response.request_focus();
            return;
        }
        // F-28/F-33: a cell session started this frame reports
        // the click's focus surrender as lost_focus; committing
        // here would close it before typing (see render_editor).
        if was_just_started {
            out.response.request_focus();
            return;
        }
        // Clicking another cell switches cells (handled by
        // the cell click interacts after the grid); clicking
        // outside the table commits. Escape is handled by
        // the shortcut layer (escape_edit commits), never here.
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let in_table = pointer.is_some_and(|pos| {
            app.table_layouts
                .values()
                .any(|l| l.table_rect.expand(4.0).contains(pos))
                || app
                    .table_trailing_rect
                    .is_some_and(|(bidx, r)| bidx == idx && r.expand(4.0).contains(pos))
        });
        if !in_table && !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            app.completion = None;
            // Clicking the blank area below the document
            // drops a single untyped empty paragraph
            // instead of materializing it (R28,
            // Typora-measured); clicking another block
            // materializes it like Ctrl+S/Esc. The
            // click-below handler (begin_trailing_
            // paragraph) applies the same rule if it
            // runs first.
            let below_last = pointer.is_some_and(|pos| {
                app.sel_block_rects
                    .last()
                    .is_some_and(|b| {
                        b.idx + 1 == app.parsed.blocks.len()
                            && pos.y > b.rect.bottom() + 4.0
                            && pos.x >= b.rect.left()
                            && pos.x <= b.rect.right()
                    })
                    && !app
                        .sel_block_rects
                        .iter()
                        .any(|b| b.rect.contains(pos))
            });
            if below_last {
                app.commit_edit_discarding_table_trailing();
            } else {
                app.commit_edit();
            }
        }
    }
}

/// The empty paragraph below the table being edited (R27:
/// Enter on the last row exits the table into it). The
/// edit buffer carries it as a trailing blank paragraph
/// (`table source + "\n\n"`); this field edits only that
/// slice. Typing makes the buffer structural (table +
/// paragraph), so the commit splits it and editing
/// continues in the real paragraph block — the same
/// landing heading Enter produces. Blurring without
/// typing normalizes the blank paragraph away.
fn render_table_trailing_para(app: &mut OpenMdApp, ui: &mut Ui, idx: usize) {
    if app.editing != Some(idx) || !app.table_trailing_para() {
        if app.table_trailing_rect.is_some_and(|(bidx, _)| bidx == idx) {
            app.table_trailing_rect = None;
        }
        return;
    }
    let core_len = app.edit_buf.trim_end_matches(['\n', '\r']).len();
    let suffix = &app.edit_buf[core_len..];
    let para_start = core_len
        + suffix.rfind("\n\n").map(|p| p + 2).unwrap_or(suffix.len());
    let mut text = app.edit_buf[para_start..].to_string();
    let next_block = app.parsed.blocks.get(idx + 1);
    // Table -> paragraph gap, minus the column's 3px row
    // spacing the caller-side gap calibration already
    // folds in; the row's trailing gap is the paragraph's
    // (see render_block_row_inner).
    let gap = block_gap_after(app, &BlockKind::Table, next_block) - 3.0;
    ui.add_space(gap.max(0.0));
    let pitch = app.font_size()
        * app.zoom
        * app.line_height_mult().max(1.6875);
    let width = ui.available_width();
    let out = egui::TextEdit::multiline(&mut text)
        .interactive(!crate::menus::menu_press_edge(ui.ctx()))
        .id(egui::Id::new(("openmd-table-trailing-para", idx)))
        .frame(false)
        .font(FontId::new(
            app.font_size() * app.zoom,
            app.body_font_family(),
        ))
        .margin(egui::Margin {
            left: 4,
            right: 4,
            top: 4,
            bottom: 4,
        })
        .desired_width(width)
        .desired_rows(1)
        .min_size(egui::vec2(width, pitch))
        .show(ui);
    app.table_trailing_rect = Some((idx, out.response.rect));
    app.inner_click = true;
    let cursor_below = app.table_cursor_in_trailing_para();
    if out.response.changed() {
        app.note_typing();
        app.edit_buf.replace_range(para_start.., &text);
        app.prev_edit_buf = app.edit_buf.clone();
        let local_char = out
            .cursor_range
            .map(|r| r.primary.index)
            .unwrap_or_else(|| text.chars().count());
        let local_byte = text
            .char_indices()
            .nth(local_char)
            .map(|(b, _)| b)
            .unwrap_or(text.len());
        let at = para_start + local_byte.min(text.len());
        app.edit_cursor = Some(at..at);
        // First real character: split table + paragraph
        // and continue editing in the paragraph. The
        // paragraph editor renders later this same frame
        // and would read the same Text event again
        // (typing V landed as VV), so consume the text
        // events this field already applied.
        if app.maybe_commit_structural_edit(at) {
            // Same consumption as render_editor, IME
            // commit included: a Chinese IME's first
            // composed character otherwise lands twice
            // (dyn16 review P2-1).
            consume_applied_text_events(ui.ctx());
        }
        return;
    }
    if out.response.has_focus() {
        app.edit_focused = true;
        app.edit_widget_id = Some(out.response.id);
        app.edit_surface = crate::app::EditSurface::Preview;
        if app.pending_edit_cursor.is_none() {
            if let Some(r) = out.cursor_range {
                let sorted = r.as_sorted_char_range();
                let (ls, le) =
                    char_range_to_byte_range(&text, sorted.start, sorted.end);
                app.edit_cursor = Some(para_start + ls..para_start + le);
            }
        }
    }
    ui.ctx().memory_mut(|m| {
        m.set_focus_lock_filter(
            out.response.id,
            egui::EventFilter {
                tab: true,
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: true,
            },
        );
    });
    if !app.doc_editor_ids.contains(&out.response.id) {
        app.doc_editor_ids.push(out.response.id);
    }
    // Landing here (last-row Enter, save-restore, click):
    // pending cursor is in whole-buffer coordinates.
    if cursor_below && (app.edit_just_started || app.pending_edit_cursor.is_some()) {
        out.response.request_focus();
        if let Some(pending) = app.pending_edit_cursor.take() {
            let sorted = pending.as_sorted_char_range();
            let (bs, be) =
                char_range_to_byte_range(&app.edit_buf, sorted.start, sorted.end);
            let local = |byte: usize| {
                let clamped = byte.clamp(para_start, app.edit_buf.len());
                app.edit_buf[para_start..clamped].chars().count()
            };
            let mut state = out.state.clone();
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(local(bs)),
                egui::text::CCursor::new(local(be)),
            )));
            state.store(ui.ctx(), out.response.id);
            app.edit_cursor = Some(bs..be);
        }
        app.edit_just_started = false;
    }
    if out.response.lost_focus() {
        if crate::menus::menu_press_swallowed(ui.ctx()) {
            out.response.request_focus();
            return;
        }
        // Scrollbar-strip press (either button): keep
        // the empty-paragraph session, as in
        // render_editor / the cell editor (R27/dyn16 B).
        // Committing here materialized the empty
        // paragraph on a bare-track click/right-click
        // (dyn16 review P2-4).
        if crate::menus::sbar_strip_pressed(ui.ctx()) {
            out.response.request_focus();
            return;
        }
        // Clicking a cell switches back into the table
        // (cell-switch interacts); clicking elsewhere
        // commits. Clicking the blank area below the
        // document drops a single untyped empty
        // paragraph instead of materializing it (R28,
        // Typora-measured); clicking another block
        // materializes it like Ctrl+S/Esc.
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let in_table = pointer.is_some_and(|pos| {
            app.table_layouts
                .values()
                .any(|l| l.table_rect.expand(4.0).contains(pos))
        });
        if !in_table && !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            app.completion = None;
            let below_last = pointer.is_some_and(|pos| {
                app.sel_block_rects
                    .last()
                    .is_some_and(|b| {
                        b.idx + 1 == app.parsed.blocks.len()
                            && pos.y > b.rect.bottom() + 4.0
                            && pos.x >= b.rect.left()
                            && pos.x <= b.rect.right()
                    })
                    && !app
                        .sel_block_rects
                        .iter()
                        .any(|b| b.rect.contains(pos))
            });
            if below_last {
                app.commit_edit_discarding_table_trailing();
            } else {
                app.commit_edit();
            }
        }
    }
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
        // Typora shows the toolbar only once the cursor is in
        // the table (click), never on hover, and it sits in
        // the gap directly above the table (R3 D-42) instead
        // of over the heading above.
        // R27: cursor in the empty paragraph below the
        // table (last-row Enter exit) is no longer in the
        // table — Typora hides the toolbar there.
        let cursor_below_table = app.editing == Some(idx)
            && app.table_cursor_in_trailing_para();
        let table_active = !cursor_below_table
            && (app.focus_block == Some(idx)
                || app.editing == Some(idx)
                || app.table_drag.is_some());
        // Arm the grip/toolbar press zone on hover
        // (dyn25-c, R36): hovering the table (or its
        // toolbar strip) with no button down latches
        // the armed state Typora's handles need; a
        // teleport press with no prior hover stays a
        // document drag. An active table (cursor in it)
        // is armed at once. The left margin fringe is
        // outside the hover rect, so dwelling there
        // alone never arms.
        {
            let (time, button_down) = ui.input(|i| {
                (
                    i.time,
                    i.pointer.button_down(egui::PointerButton::Primary),
                )
            });
            if table_active && !button_down {
                // Not while a drag is in flight: a document
                // drag into the table sets focus_block, and
                // arming mid-drag would let the row grip
                // claim an unarmed left-margin drag.
                let entry = app.table_grip_armed.entry(key).or_insert(time - 10.0);
                *entry = entry.min(time - 10.0);
            } else if !button_down {
                if let Some(pos) = pointer {
                    let over = app.table_layouts.get(&key).is_some_and(|layout| {
                        layout
                            .table_rect
                            .expand2(egui::vec2(4.0, 34.0))
                            .contains(pos)
                    });
                    let moved = app
                        .table_hover_last_pos
                        .get(&key)
                        .is_some_and(|prev| *prev != pos);
                    if over && moved {
                        app.table_grip_armed.entry(key).or_insert(time);
                    }
                    app.table_hover_last_pos.insert(key, pos);
                }
            }
        }
        // Refresh this table's recorded button rects below (only
        // re-recorded while the toolbar is actually shown, so a
        // hidden toolbar can never receive a routed click).
        app.table_toolbar_rects.retain(|(bidx, _, _, _)| *bidx != idx);
        if table_active {
            // Floating toolbar (v19): painted in the foreground
            // layer above the table instead of a permanently
            // reserved 22px strip, so tables take no extra
            // layout height when not hovered (Typora floats it
            // too). Button rects are recorded for the click
            // route in render_block_row, which now matches any
            // block's row (the overlay sits over the previous
            // block). Position from last frame's layout; the
            // first frame requests a repaint to get one.
            // Typora's icon toolbar (D-42, R4-measured): grid +
            // align-left/center/right icons at the table's left
            // edge, ⋮ + trash at its right edge, in the ~20px
            // gap directly above the header row (icons y120-131
            // over a header at y138) — never over the heading
            // above. The header row's own top anchors it: the
            // recorded table_rect starts at the block cursor,
            // above the grid, which put the old text toolbar
            // over the H1.
            let layout = app.table_layouts.get(&key).cloned();
            match layout {
                Some(layout) if layout.table_rect.is_finite() => {
                    let table_rect = layout.table_rect;
                    let data_top = layout
                        .row_rects
                        .first()
                        .filter(|r| r.is_finite() && !r.is_negative())
                        .map(|r| r.min.y)
                        .unwrap_or(table_rect.min.y);
                    let clip = ui.clip_rect();
                    let bar_h = 18.0;
                    let y = (data_top - bar_h - 2.0).max(clip.top() + 2.0);
                    let painter = ui.ctx().layer_painter(egui::LayerId::new(
                        egui::Order::Middle,
                        egui::Id::new(("openmd-table-toolbar", idx)),
                    ));
                    let fg = app.theme.text;
                    let muted = app.theme.muted;
                    let hover_pos = ui.input(|i| i.pointer.latest_pos());
                    let frame_nr = ui.ctx().cumulative_frame_nr();
                    let col = app.table_current_col(idx);
                    let cur_align = block
                        .aligns
                        .get(col)
                        .copied()
                        .unwrap_or(openmd_markdown::Align::Left);
                    // (action, x, is_current_align)
                    let left_x = table_rect.min.x;
                    let right_x = table_rect.max.x;
                    let buttons: [(TableToolbarAction, f32, bool); 6] = [
                        (TableToolbarAction::Menu, left_x, false),
                        (
                            TableToolbarAction::AlignLeft,
                            left_x + 23.0,
                            cur_align == openmd_markdown::Align::Left,
                        ),
                        (
                            TableToolbarAction::AlignCenter,
                            left_x + 44.0,
                            cur_align == openmd_markdown::Align::Center,
                        ),
                        (
                            TableToolbarAction::AlignRight,
                            left_x + 65.0,
                            cur_align == openmd_markdown::Align::Right,
                        ),
                        (TableToolbarAction::Menu, right_x - 31.0, false),
                        (TableToolbarAction::DeleteTable, right_x - 14.0, false),
                    ];
                    for (bi, (action, bx, current)) in buttons.iter().enumerate() {
                        let rect = egui::Rect::from_min_size(
                            egui::pos2(*bx, y),
                            egui::vec2(18.0, bar_h),
                        );
                        let hovered = hover_pos.is_some_and(|pos| rect.contains(pos));
                        // Hover/pressed face on every button,
                        // including the current-alignment one
                        // (R12 D-154: it only drew its outline, so
                        // hovering/pressing it changed nothing).
                        // Pressed is one step darker than hovered,
                        // matching Typora's two-step change.
                        let pressed = hovered
                            && ui.input(|i| i.pointer.primary_down());
                        if pressed || hovered {
                            painter.rect_filled(
                                rect,
                                2.0,
                                crate::theme::blend(
                                    app.theme.bg,
                                    app.theme.text,
                                    if pressed { 0.16 } else { 0.08 },
                                ),
                            );
                        }
                        if *current {
                            painter.rect_stroke(
                                rect.shrink(0.5),
                                2.0,
                                egui::Stroke::new(1.0_f32, muted),
                                egui::StrokeKind::Inside,
                            );
                        }
                        if hovered {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        let c = rect.center();
                        let stroke = egui::Stroke::new(1.3_f32, fg);
                        match bi {
                            // Grid icon.
                            0 => {
                                let r = egui::Rect::from_center_size(c, egui::vec2(12.0, 12.0));
                                painter.rect_stroke(r, 0.0, stroke, egui::StrokeKind::Inside);
                                painter.line_segment(
                                    [egui::pos2(r.center().x, r.top()), egui::pos2(r.center().x, r.bottom())],
                                    stroke,
                                );
                                painter.line_segment(
                                    [egui::pos2(r.left(), r.center().y), egui::pos2(r.right(), r.center().y)],
                                    stroke,
                                );
                            }
                            // Alignment icons: three lines, the
                            // middle one shorter on the aligned side.
                            1..=3 => {
                                for (row, dy) in [-4.5, 0.0, 4.5].iter().enumerate() {
                                    let (mut x0, mut x1) = (c.x - 6.0, c.x + 6.0);
                                    if row == 1 {
                                        match bi {
                                            1 => x1 = c.x + 1.0,
                                            2 => {
                                                x0 = c.x - 3.5;
                                                x1 = c.x + 3.5;
                                            }
                                            _ => x0 = c.x - 1.0,
                                        }
                                    }
                                    painter.line_segment(
                                        [egui::pos2(x0, c.y + dy), egui::pos2(x1, c.y + dy)],
                                        stroke,
                                    );
                                }
                            }
                            // ⋮
                            4 => {
                                for dy in [-4.5, 0.0, 4.5] {
                                    painter.circle_filled(c + egui::vec2(0.0, dy), 1.4, fg);
                                }
                            }
                            // Trash.
                            _ => {
                                painter.line_segment(
                                    [c + egui::vec2(-5.0, -4.0), c + egui::vec2(5.0, -4.0)],
                                    stroke,
                                );
                                painter.line_segment(
                                    [c + egui::vec2(-2.0, -6.5), c + egui::vec2(2.0, -6.5)],
                                    stroke,
                                );
                                painter.line_segment(
                                    [c + egui::vec2(-3.8, -4.0), c + egui::vec2(-3.0, 6.0)],
                                    stroke,
                                );
                                painter.line_segment(
                                    [c + egui::vec2(3.8, -4.0), c + egui::vec2(3.0, 6.0)],
                                    stroke,
                                );
                                painter.line_segment(
                                    [c + egui::vec2(-3.0, 6.0), c + egui::vec2(3.0, 6.0)],
                                    stroke,
                                );
                                painter.line_segment(
                                    [c + egui::vec2(0.0, -1.5), c + egui::vec2(0.0, 3.5)],
                                    stroke,
                                );
                            }
                        }
                        app.table_toolbar_rects
                            .push((idx, *action, rect, frame_nr));
                        // The bar sits in the gap above the
                        // table, owned by no block row, so the
                        // row click route never sees these
                        // clicks (D-42): dispatch here too,
                        // deduped by frame against the row
                        // route when the bar overlaps a row.
                        if app.table_toolbar_click_frame != frame_nr
                            && !crate::menus::menu_press_swallowed(ui.ctx())
                            && ui.input(|i| i.pointer.any_click())
                            && ui
                                .input(|i| i.pointer.interact_pos())
                                .is_some_and(|pos| rect.contains(pos))
                        {
                            app.table_toolbar_click_frame = frame_nr;
                            app.inner_click = true;
                            match action {
                                TableToolbarAction::AlignLeft => {
                                    app.table_toolbar_align(idx, ":---")
                                }
                                TableToolbarAction::AlignCenter => {
                                    app.table_toolbar_align(idx, ":---:")
                                }
                                TableToolbarAction::AlignRight => {
                                    app.table_toolbar_align(idx, "---:")
                                }
                                TableToolbarAction::Menu => {
                                    if app.table_toolbar_menu == Some(idx) {
                                        app.table_toolbar_menu = None;
                                    } else {
                                        app.open_table_toolbar_menu(idx);
                                    }
                                }
                                TableToolbarAction::DeleteTable => {
                                    app.delete_table_block(idx)
                                }
                            }
                        }
                    }
                    // ⋮ menu popup (D-42).
                    if app.table_toolbar_menu == Some(idx) {
                        let menu_pos = egui::pos2(
                            (right_x - 258.0).max(clip.left()),
                            y + bar_h + 2.0,
                        );
                        let area = egui::Area::new(egui::Id::new(("openmd-table-toolbar-menu", idx)))
                            .order(egui::Order::Foreground)
                            .fade_in(false)
                            .fixed_pos(menu_pos)
                            .show(ui.ctx(), |ui| {
                                egui::Frame::new()
                                    .fill(app.theme.bg)
                                    .stroke(egui::Stroke::new(1.0_f32, app.theme.border))
                                    .corner_radius(6.0)
                                    .inner_margin(egui::Margin::symmetric(0, 4))
                                    .shadow(egui::Shadow {
                                        offset: [0, 4],
                                        blur: 14,
                                        spread: 0,
                                        color: Color32::from_black_alpha(44),
                                    })
                                    .show(ui, |ui| {
                                        crate::menus::table_toolbar_menu(app, ui, idx);
                                    });
                            });
                        let clicked_outside = ui.input(|i| i.pointer.any_pressed())
                            && ui
                                .input(|i| i.pointer.interact_pos())
                                .is_some_and(|pos| {
                                    !area.response.rect.contains(pos)
                                        && !app
                                            .table_toolbar_rects
                                            .iter()
                                            .any(|(_, _, r, _)| r.contains(pos))
                                });
                        if area.response.should_close()
                            || clicked_outside
                            || ui.input(|i| i.key_pressed(egui::Key::Escape))
                        {
                            app.table_toolbar_menu = None;
                        }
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
    let grip_w = 0.0f32;
    let sep_w = 6.0f32;
    // Widths first: the stripe guard below compares the previous
    // frame's layout against this frame's geometry.
    let widths = table_column_widths(app, ui, block);
    let total_w = grip_w + widths.iter().sum::<f32>() + sep_w * (ncols - 1) as f32;
    // Typora's table sits 6px right of the text column edge
    // and spans the full column width (x218-1181 at a 964px
    // column, R3 D-41); the cursor is already 4px in.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        ui.add_space(2.0 + app.theme.typo.table_inset.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            if total_w > ui.available_width() + 2.5 {
                // Over-wide table: columns keep a readable
                // minimum and the table scrolls horizontally
                // instead of crushing every header to an
                // ellipsis.
                egui::ScrollArea::horizontal()
                    .id_salt(("table-hscroll", key))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        render_table_body(
                            app, ui, block, idx, interactive, table_hovered, key,
                            width_key, &widths,
                        );
                    });
            } else {
                render_table_body(
                    app, ui, block, idx, interactive, table_hovered, key, width_key,
                    &widths,
                );
            }
        });
    });
    if interactive {
        render_table_trailing_para(app, ui, idx);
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
    let grip_w = 0.0f32;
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
            let color = if app.theme.typo.table_plain
                || app.theme.typo.table_style
                    == crate::theme::TableStyle::Horizontal
            {
                // Night / Whitey / Pixyll: no header/zebra
                // fill (R3/R4 D-111).
                None
            } else if ri == 0 {
                // Newsprint header #DADADA (R3 D-73).
                Some(app.theme.typo.table_header_bg.unwrap_or(app.theme.panel_alt))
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
    let size = app.font_size() * app.zoom;
    let table_x0 = ui.cursor().min.x;
    let table_y0 = ui.cursor().min.y;
    let mut layout = TableLayout::default();
    layout.row_rects = vec![egui::Rect::NOTHING; block.rows.len()];
    layout.col_rects = vec![egui::Rect::NOTHING; ncols];
    // Active cell while this table is being edited (F-22):
    // the cell containing the edit cursor, else nearest
    // preceding (same rule as Tab navigation).
    let active_cell: Option<(usize, usize)> =
        if interactive
            && app.editing == Some(idx)
            && !app.table_cursor_in_trailing_para()
        {
            let cursor = app
                .edit_cursor
                .clone()
                .map(|r| r.start)
                .unwrap_or(0)
                .min(app.edit_buf.len());
            let rows = OpenMdApp::table_cell_ranges(&app.edit_buf);
            let mut cur = (0usize, 0usize);
            for (ri, row) in rows.iter().enumerate() {
                for (ci, cell) in row.iter().enumerate() {
                    if cursor >= cell.start.saturating_sub(2) {
                        cur = (ri, ci);
                    }
                }
            }
            Some(cur)
        } else {
            None
        };
    // Grid columns: [c0][sep][c1][sep]...[cN], spanning the
    // full column width (R3 D-41: the old 14px grip column
    // pushed the table 12px right and narrowed it 14px; grips
    // are overlays outside the data area now). The separators
    // are narrow spacer columns so the column border can be
    // dragged.
    egui::Grid::new(egui::Id::new(("table", idx)))
        .striped(false)
        .min_col_width(0.0)
        .min_row_height(0.0)
        .spacing([0.0, 0.0])
        .show(ui, |ui| {
            // Header + body rows (ragged rows padded with empty
            // cells so borders and row height stay complete).
            for (ri, row) in block.rows.iter().enumerate() {
                let strong = ri == 0;
                for ci in 0..ncols {
                    // Newsprint table headers are uppercase
                    // (display only; ASCII guard keeps source
                    // offsets byte-identical for selection).
                    let upper_cell: Vec<InlineSpan>;
                    let cell: &[InlineSpan] =
                        if strong && app.theme.typo.table_header_uppercase {
                            upper_cell = row
                                .get(ci)
                                .map(|c| {
                                    c.iter()
                                        .map(|sp| {
                                            let mut sp = sp.clone();
                                            if sp.text.is_ascii() {
                                                sp.text = sp.text.to_ascii_uppercase();
                                            }
                                            sp
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            &upper_cell
                        } else {
                            row.get(ci).map(|c| c.as_slice()).unwrap_or(&[])
                        };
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
                        13
                    } else if widths[ci] >= 40.0 {
                        8
                    } else {
                        4
                    };
                    let inner_w = (widths[ci] - 2.0 * pad_x as f32).max(4.0);
                    let inner = ui.allocate_ui(egui::vec2(widths[ci], 0.0), |ui| {
                        ui.set_max_width(widths[ci]);
                        // No layout spacing inside the cell: the
                        // default item_spacing.y accumulated into
                        // every row (51px rows vs Typora's 39px).
                        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(
                                    pad_x,
                                    app.theme.typo.table_row_pad_y,
                                ))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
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
                                ui.set_min_height(size * TABLE_LINE_HEIGHT);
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
                                if active_cell == Some((ri, ci)) {
                                    render_table_cell_editor(
                                        app, ui, idx, ri, ci, inner_w, size, strong,
                                    );
                                } else if align != openmd_markdown::Align::Left
                                    && render_aligned_cell(
                                        app, ui, cell, size, strong, align, inner_w,
                                    )
                                {
                                    // Every wrapped line aligned.
                                } else if spacer > 0.5 {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                                        ui.add_space(spacer);
                                        render_span_widgets_styled(
                                            app,
                                            ui,
                                            cell,
                                            size,
                                            strong,
                                            TABLE_LINE_HEIGHT,
                                            None,
                                        );
                                    });
                                } else {
                                    render_spans_styled(
                                        app,
                                        ui,
                                        cell,
                                        size,
                                        strong,
                                        Some(TABLE_LINE_HEIGHT),
                                        None,
                                    );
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
        // Border style per theme (R4 D-111): Github/Night
        // full grid; Whitey/Pixyll horizontal rules only
        // (no outer frame, Pixyll's header rule is 2px #333);
        // Newsprint colour bands with no rules at all.
        let painter = ui.painter();
        let style = app.theme.typo.table_style;
        if style == crate::theme::TableStyle::Grid {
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
        } else if style == crate::theme::TableStyle::Horizontal {
            let color = if app.theme.name == "Pixyll" {
                app.theme.text
            } else {
                app.theme.border
            };
            for (ri, r) in layout
                .row_rects
                .iter()
                .take(layout.row_rects.len().saturating_sub(1))
                .enumerate()
            {
                if r.is_finite() && !r.is_negative() {
                    let w = if ri == 0 && app.theme.name == "Pixyll" {
                        2.0
                    } else {
                        1.0
                    };
                    painter.line_segment(
                        [
                            egui::pos2(data_rect.min.x, r.max.y),
                            egui::pos2(data_rect.max.x, r.max.y),
                        ],
                        egui::Stroke::new(w, color),
                    );
                }
            }
        }
    }
    app.table_layouts.insert(key, layout.clone());
    if !interactive {
        return;
    }
    // While editing, clicking another cell switches to it
    // (commit + re-enter so the previous cell re-renders
    // parsed). The active cell keeps its own TextEdit clicks.
    if app.editing == Some(idx) {
        if let Some(active) = active_cell.or(Some((usize::MAX, usize::MAX))) {
            let mut switch: Option<(usize, usize, f32)> = None;
            for (ri, row_r) in layout.row_rects.iter().enumerate() {
                for (ci, col_r) in layout.col_rects.iter().enumerate() {
                    if (ri, ci) == active
                        || !row_r.is_finite()
                        || !col_r.is_finite()
                    {
                        continue;
                    }
                    let cell_rect = egui::Rect::from_min_max(
                        egui::pos2(col_r.min.x, row_r.min.y),
                        egui::pos2(col_r.max.x, row_r.max.y),
                    );
                    let resp = ui.interact(
                        cell_rect,
                        egui::Id::new(("openmd-table-cell-click", idx, ri, ci)),
                        egui::Sense::click(),
                    );
                    if resp.clicked() && !crate::menus::menu_press_swallowed(ui.ctx()) {
                        let frac = ui
                            .input(|i| i.pointer.interact_pos())
                            .map(|pos| {
                                ((pos.x - col_r.min.x) / col_r.width().max(1.0))
                                    .clamp(0.0, 1.0)
                            })
                            .unwrap_or(0.5);
                        switch = Some((ri, ci, frac));
                    }
                }
            }
            if let Some((ri, ci, frac)) = switch {
                let offset =
                    crate::util::table_cell_source_offset(&app.edit_buf, ri, ci, frac);
                app.commit_edit();
                app.start_editing(idx);
                if app.editing.is_some() {
                    let byte = offset
                        .unwrap_or(0)
                        .min(app.edit_buf.len());
                    let byte = (0..=byte)
                        .rev()
                        .find(|b| app.edit_buf.is_char_boundary(*b))
                        .unwrap_or(0);
                    app.edit_cursor = Some(byte..byte);
                    app.pending_edit_cursor = Some(egui::text::CCursorRange::one(
                        egui::text::CCursor::new(
                            app.edit_buf[..byte].chars().count(),
                        ),
                    ));
                }
                app.inner_click = true;
            }
        }
    }
    // Column-border resize handles (6px wide, data height). The
    // border itself is always drawn above; the accent highlight
    // shows only while the table is hovered/focused.
    for ci in 0..ncols - 1 {
        let col_r = layout.col_rects[ci];
        if !col_r.is_finite() || col_r.is_negative() {
            continue;
        }
        // Hit area wider than the 2px visual line / 6px
        // separator column: at least 10px so the border can
        // actually be grabbed.
        let sep_rect = egui::Rect::from_min_max(
            egui::pos2(col_r.max.x - 2.0, data_rect.min.y),
            egui::pos2(col_r.max.x + sep_w + 2.0, data_rect.max.y),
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
        if resp.drag_started() && table_hovered && !crate::menus::menu_press_swallowed(ui.ctx()) {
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
    // Column drag handles: invisible hit strips just above
    // the table. Typora shows no grips on hover or click
    // (R5 D-42), so nothing is painted and no tooltip is
    // offered; the drag-to-reorder hit area stays.
    if interactive {
        for ci in 0..ncols {
            let col_r = layout.col_rects[ci];
            if !col_r.is_finite() || col_r.is_negative() {
                continue;
            }
            let sense = if table_hovered {
                egui::Sense::drag()
            } else {
                egui::Sense::hover()
            };
            // The grip band is 11..6px above the grid
            // (dyn25-c): y366 grips at grid top 373,
            // y361 is document, y367 is header.
            let hit_rect = egui::Rect::from_min_max(
                egui::pos2(col_r.min.x, data_rect.min.y - 11.0),
                egui::pos2(col_r.max.x, data_rect.min.y - 6.0),
            );
            let grip_id = ui.id().with(("table-col-grip", idx, ci));
            // Latched once this press reads as a document
            // drag (see `grip_drag_intent`): the grip must
            // not claim it later when the pointer happens
            // to travel horizontally inside the grid.
            let doc_intent_id = grip_id.with("doc-intent");
            let mut doc_intent: bool =
                ui.ctx().data(|d| d.get_temp(doc_intent_id)).unwrap_or(false);
            let resp = ui.interact(hit_rect, grip_id, sense);
            if resp.dragged()
                && app.table_drag.is_none()
                && !doc_intent
                && !crate::menus::menu_press_swallowed(ui.ctx())
            {
                let (press, pos) = ui.input(|i| {
                    (i.pointer.press_origin(), i.pointer.latest_pos())
                });
                if let (Some(press), Some(pos)) = (press, pos) {
                    // The strip's left fringe (toolbar
                    // icon gap, press x < left+22) never
                    // reorders, armed or not (dyn25-c).
                    if press.x < layout.table_rect.min.x + 22.0 {
                        doc_intent = true;
                    }
                    match grip_drag_intent(true, press, pos, data_rect.min.y) {
                        GripDragIntent::Reorder if !doc_intent => {
                            app.table_drag =
                                Some(TableDrag::Col { key, from: ci });
                            app.inner_click = true;
                        }
                        GripDragIntent::Reorder => {}
                        GripDragIntent::Document => doc_intent = true,
                        GripDragIntent::Pending => {}
                    }
                }
            }
            if resp.drag_stopped() {
                doc_intent = false;
                if let Some(TableDrag::Col { key: k, from }) = app.table_drag.take() {
                    if k == key {
                        if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                            if let Some((to, _)) =
                                col_drop_target(&layout.col_rects, pos.x, from)
                            {
                                app.table_pending_move =
                                    Some((idx, TableDrag::Col { key, from }, to));
                            }
                        }
                    }
                }
            }
            ui.ctx()
                .data_mut(|d| d.insert_temp(doc_intent_id, doc_intent));
        }
    }
    // Row drag handles (drag a body row to reorder it),
    // likewise invisible (R5 D-42).
    for bi in 0..block.rows.len().saturating_sub(1) {
        let row_r = layout.row_rects[bi + 1];
        if !row_r.is_finite() || row_r.is_negative() {
            continue;
        }
        // Overlay in the margin left of the data area, so the
        // table itself spans the full column (R3 D-41/D-42).
        let grip_rect = egui::Rect::from_min_max(
            egui::pos2(layout.table_rect.min.x - 14.0, row_r.min.y),
            egui::pos2(layout.table_rect.min.x, row_r.max.y),
        );
        let sense = if table_hovered {
            egui::Sense::drag()
        } else {
            egui::Sense::hover()
        };
        let grip_id = egui::Id::new(("table-rowgrip", idx, bi));
        // Same intent gate as the column grip: a press in
        // the left margin that travels into the grid is a
        // document drag (collapse caret), not a row drag.
        let doc_intent_id = grip_id.with("doc-intent");
        let mut doc_intent: bool =
            ui.ctx().data(|d| d.get_temp(doc_intent_id)).unwrap_or(false);
        let resp = ui.interact(grip_rect, grip_id, sense);
        if resp.dragged()
            && app.table_drag.is_none()
            && !doc_intent
            && !crate::menus::menu_press_swallowed(ui.ctx())
        {
            let (press, pos) =
                ui.input(|i| (i.pointer.press_origin(), i.pointer.latest_pos()));
            if let (Some(press), Some(pos)) = (press, pos) {
                // The left-margin fringe reorders only
                // once the table has been hovered
                // (dyn25-c: unarmed vertical drag at
                // x210 does nothing, armed swaps); a
                // press at the grid edge (x>=left)
                // grips unhovered.
                let armed = app
                    .table_grip_armed
                    .get(&key)
                    .is_some_and(|t| ui.input(|i| i.time) - t >= 0.025);
                if !armed && press.x < layout.table_rect.min.x {
                    doc_intent = true;
                }
                match grip_drag_intent(false, press, pos, layout.table_rect.min.x) {
                    GripDragIntent::Reorder if !doc_intent => {
                        app.table_drag = Some(TableDrag::Row { key, from: bi });
                        app.inner_click = true;
                    }
                    GripDragIntent::Reorder => {}
                    GripDragIntent::Document => doc_intent = true,
                    GripDragIntent::Pending => {}
                }
            }
        }
        if resp.drag_stopped() {
            doc_intent = false;
            if let Some(TableDrag::Row { key: k, from }) = app.table_drag.take() {
                if k == key {
                    if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                        if let Some((to, _)) =
                            row_drop_target(&layout.row_rects, pos.y, from + 1)
                        {
                            app.table_pending_move =
                                Some((idx, TableDrag::Row { key, from }, to));
                        }
                    }
                }
            }
        }
        ui.ctx()
            .data_mut(|d| d.insert_temp(doc_intent_id, doc_intent));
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
                let target = if horizontal {
                    col_drop_target(&layout.col_rects, pos.x, from)
                } else {
                    row_drop_target(&layout.row_rects, pos.y, from + 1)
                };
                if let Some((_, line)) = target {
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
                app.table_edit(bidx, |src| crate::util::table_move_row_to(src, from, to))
            }
            TableDrag::Col { from, .. } => {
                app.table_edit(bidx, |src| crate::util::table_move_col(src, from, to))
            }
        }
    }
}

/// Re-exported so other modules share one highlight cache type.
/// Key: (theme name, code theme, language, code hash, code
/// length, modal dim alpha) — see `code_hash`; the block
/// text itself is never copied into a key.
/// LRU list (most recent last), bounded in `highlight`: the old
/// HashMap deep-cloned the highlighted runs on every hit (every
/// frame, every visible code block) and cleared *everything*
/// past 64 entries, so scrolling a code-dense document past 64
/// blocks re-ran syntect for the whole viewport each frame.
pub type HlCache = Vec<(
    (
        &'static str,
        Option<&'static str>,
        String,
        u64,
        usize,
        Option<u8>,
    ),
    std::sync::Arc<HlLines>,
)>;

#[cfg(test)]
mod tests {
    #[test]
    fn dyn24b_grip_drag_intent_table_above() {
        // R35 rich.md geometry: press (235,366) in the
        // column strip, grid top ~375, drag steps to
        // (630,472). The first step is still pending, the
        // second has entered the grid: a document drag,
        // never a column reorder, whichever frame the
        // press landed in.
        use super::GripDragIntent::*;
        let press = egui::pos2(235.0, 366.0);
        assert_eq!(
            super::grip_drag_intent(true, press, press, 375.0),
            Pending
        );
        assert_eq!(
            super::grip_drag_intent(true, press, egui::pos2(263.0, 374.0), 375.0),
            Pending
        );
        assert_eq!(
            super::grip_drag_intent(true, press, egui::pos2(291.0, 381.0), 375.0),
            Document
        );
        // Coalesced steps read as document at once.
        assert_eq!(
            super::grip_drag_intent(true, press, egui::pos2(630.0, 472.0), 375.0),
            Document
        );
        // Travelling along the strip is a reorder, either
        // direction, with a few px of drift.
        assert_eq!(
            super::grip_drag_intent(true, press, egui::pos2(300.0, 368.0), 375.0),
            Reorder
        );
        assert_eq!(
            super::grip_drag_intent(true, press, egui::pos2(180.0, 363.0), 375.0),
            Reorder
        );
        // A slow diagonal into the grid never reads as a
        // reorder on the way (drift grows past 6px before
        // the along-strip travel can claim it).
        assert_eq!(
            super::grip_drag_intent(true, press, egui::pos2(259.0, 372.5), 375.0),
            Pending
        );
        // Row grip mirrors it: press in the left margin,
        // grid right of x218.
        let press = egui::pos2(210.0, 433.0);
        assert_eq!(
            super::grip_drag_intent(false, press, egui::pos2(218.0, 461.0), 218.0),
            Document
        );
        assert_eq!(
            super::grip_drag_intent(false, press, egui::pos2(212.0, 500.0), 218.0),
            Reorder
        );
        assert_eq!(
            super::grip_drag_intent(false, press, egui::pos2(214.0, 450.0), 218.0),
            Pending
        );
    }

    #[test]
    fn dyn25c_drop_targets_match_typora() {
        // rich.md geometry in OpenMD: columns
        // 214-533/533-857/857-1177, rows header
        // 373-411, body 411-450, 450-489 (dyn25-c).
        let cols = vec![
            egui::Rect::from_min_max(egui::pos2(214.0, 373.0), egui::pos2(533.0, 489.0)),
            egui::Rect::from_min_max(egui::pos2(533.0, 373.0), egui::pos2(857.0, 489.0)),
            egui::Rect::from_min_max(egui::pos2(857.0, 373.0), egui::pos2(1177.0, 489.0)),
        ];
        // Column: insert before the column under the
        // pointer. A over B is no move, B/C over A move
        // in front, A over C lands between B and C.
        assert_eq!(super::col_drop_target(&cols, 760.0, 0), None);
        assert_eq!(super::col_drop_target(&cols, 470.0, 0), None);
        assert_eq!(super::col_drop_target(&cols, 470.0, 1).map(|t| t.0), Some(0));
        assert_eq!(super::col_drop_target(&cols, 300.0, 2).map(|t| t.0), Some(0));
        assert_eq!(super::col_drop_target(&cols, 900.0, 0).map(|t| t.0), Some(1));
        assert_eq!(super::col_drop_target(&cols, 1055.0, 1), None);
        assert_eq!(super::col_drop_target(&cols, 560.0, 1), None);
        assert_eq!(super::col_drop_target(&cols, 180.0, 1).map(|t| t.0), Some(0));
        let rows = vec![
            egui::Rect::from_min_max(egui::pos2(214.0, 373.0), egui::pos2(1177.0, 411.0)),
            egui::Rect::from_min_max(egui::pos2(214.0, 411.0), egui::pos2(1177.0, 450.0)),
            egui::Rect::from_min_max(egui::pos2(214.0, 450.0), egui::pos2(1177.0, 489.0)),
        ];
        // Row: midpoint over all rows, pointer read
        // 10px up. Row2 (all-rows 2) over the header
        // becomes the header; at 410/433 swaps; at 452
        // stays. Row1 at 452 stays, at 520 swaps.
        assert_eq!(super::row_drop_target(&rows, 390.0, 2).map(|t| t.0), Some(0));
        assert_eq!(super::row_drop_target(&rows, 400.0, 2).map(|t| t.0), Some(0));
        assert_eq!(super::row_drop_target(&rows, 410.0, 2).map(|t| t.0), Some(1));
        assert_eq!(super::row_drop_target(&rows, 433.0, 2).map(|t| t.0), Some(1));
        assert_eq!(super::row_drop_target(&rows, 452.0, 2), None);
        assert_eq!(super::row_drop_target(&rows, 495.0, 2), None);
        assert_eq!(super::row_drop_target(&rows, 410.0, 1), None);
        assert_eq!(super::row_drop_target(&rows, 452.0, 1), None);
        assert_eq!(super::row_drop_target(&rows, 520.0, 1).map(|t| t.0), Some(2));
    }

    #[test]
    fn dyn16_review_table_gap_bound_to_editing_table() {
        // P2-2: only the table being edited, with the
        // trailing empty paragraph, takes the paragraph
        // gap; another table (or another block's
        // trailing blank) must not move every table.
        assert!(super::table_row_gap_is_para(true, Some(2), 2, true));
        assert!(!super::table_row_gap_is_para(true, Some(0), 2, true));
        assert!(!super::table_row_gap_is_para(true, None, 2, true));
        assert!(!super::table_row_gap_is_para(true, Some(2), 2, false));
        assert!(!super::table_row_gap_is_para(false, Some(2), 2, true));
    }

    #[test]
    fn dyn16_review_consume_applied_text_includes_ime_commit() {
        // P2-1: Text/Paste/IME-commit already applied by
        // the empty-paragraph editor are consumed before
        // the structural re-entry; preedit and keys stay.
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events: vec![
                egui::Event::Text("v".into()),
                egui::Event::Paste("p".into()),
                egui::Event::Ime(egui::ImeEvent::Commit("\u{4f60}".into())),
                egui::Event::Ime(egui::ImeEvent::Preedit("ni".into())),
                egui::Event::Key {
                    key: egui::Key::S,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::CTRL,
                },
            ],
            ..Default::default()
        };
        let remaining = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let remaining2 = remaining.clone();
        let _ = ctx.run(input, |ctx| {
            super::consume_applied_text_events(ctx);
            *remaining2.borrow_mut() = ctx.input(|i| i.events.clone());
        });
        let remaining = remaining.borrow();
        assert_eq!(remaining.len(), 2, "{remaining:?}");
        assert!(matches!(
            remaining[0],
            egui::Event::Ime(egui::ImeEvent::Preedit(_))
        ));
        assert!(matches!(remaining[1], egui::Event::Key { .. }));
    }

    #[test]
    fn dyn13c_heading_edit_top_space_mirrors_rendered() {
        // Github: first-block heading keeps its 11px top
        // space in the editor (the missing space shifted
        // content -9px on Ctrl+Home and made a wheel
        // notch read 129px, R24); mid-document levels
        // keep their margin tops (H1 4, H2/H3 0, H4-6 5).
        let typo = &crate::theme::github_theme().typo;
        assert_eq!(super::heading_edit_top_space(typo, 1, 0, 1.0), 11.0);
        assert_eq!(super::heading_edit_top_space(typo, 2, 0, 1.0), 11.0);
        assert_eq!(super::heading_edit_top_space(typo, 1, 3, 1.0), 4.0);
        assert_eq!(super::heading_edit_top_space(typo, 2, 3, 1.0), 0.0);
        assert_eq!(super::heading_edit_top_space(typo, 3, 3, 1.0), 0.0);
        assert_eq!(super::heading_edit_top_space(typo, 4, 3, 1.0), 5.0);
        assert_eq!(super::heading_edit_top_space(typo, 6, 3, 1.0), 5.0);
        // Scale is font_size / 16 * zoom.
        assert_eq!(super::heading_edit_top_space(typo, 1, 0, 1.5), 16.5);
        // Display themes: the first-block space is large
        // and must not vanish in the editor either.
        let night = &crate::theme::night_theme().typo;
        assert_eq!(super::heading_edit_top_space(night, 1, 0, 1.0), 78.0);
        assert_eq!(super::heading_edit_top_space(night, 2, 3, 1.0), 10.0);
        assert_eq!(super::heading_edit_top_space(night, 6, 3, 1.0), 14.0);
        let newsprint = &crate::theme::newsprint_theme().typo;
        assert_eq!(super::heading_edit_top_space(newsprint, 1, 0, 1.0), 68.0);
        assert_eq!(super::heading_edit_top_space(newsprint, 2, 3, 1.0), 22.0);
        let pixyll = &crate::theme::pixyll_theme().typo;
        assert_eq!(super::heading_edit_top_space(pixyll, 1, 0, 1.0), 84.0);
        assert_eq!(super::heading_edit_top_space(pixyll, 6, 3, 1.0), 6.0);
        let whitey = &crate::theme::whitey_theme().typo;
        assert_eq!(super::heading_edit_top_space(whitey, 1, 0, 1.0), 128.0);
        assert_eq!(super::heading_edit_top_space(whitey, 2, 3, 1.0), 9.0);
        // Font 14 (D-03) at zoom 1: scale 14/16.
        assert_eq!(super::heading_edit_top_space(whitey, 1, 0, 0.875), 112.0);
    }

    #[test]
    fn dyn13c_heading_edit_bottom_margin_scales() {
        // Sans body font: TextEdit's minimum row height
        // (~1.44x size) dominates the 1.3x galley row, so
        // the extra over the rendered 1.25x row is
        // ~0.19x the heading size. Github 16px: H1/H2/H6
        // sizes 36/29.12/16.48 -> -7/-6/-3 (the old
        // constant -7 left sentinel 0/-1/-4).
        let sans = |size: f32| super::heading_edit_bottom_margin(size, 1.44 * size, 18.0);
        assert_eq!(sans(36.0), -7);
        assert_eq!(sans(29.12), -6);
        assert_eq!(sans(16.48), -3);
        // Night 16px H1/H6 sizes 40/16.
        assert_eq!(sans(40.0), -8);
        assert_eq!(sans(16.0), -3);
        // Font 14 (D-03) Github H1/H2 sizes 31.5/25.48.
        assert_eq!(sans(31.5), -6);
        assert_eq!(sans(25.48), -5);
        // Zoom 2 Github H1: font_size() clamps the
        // doubled 16 to 32 and the heading size doubles
        // again to 144, so the margin must grow with it
        // (a constant -7 would leave ~+20 sentinel).
        assert_eq!(sans(144.0), -27);
        // Serif themes: the font row height is under the
        // 1.3x galley row, so the extra is exactly
        // 0.05x size. Whitey 16px H1/H2/H6 sizes
        // 61/36/21 -> -3/-2/-1 (old -7 plus the old
        // editor rule left sentinel +1/-17/-6).
        let serif = |size: f32| super::heading_edit_bottom_margin(size, 1.2 * size, 18.0);
        assert_eq!(serif(61.0), -3);
        assert_eq!(serif(36.0), -2);
        assert_eq!(serif(21.0), -1);
        // Newsprint/Pixyll 16px H1 sizes 31/60.
        assert_eq!(serif(31.0), -2);
        assert_eq!(serif(60.0), -3);
        // Tiny headings: the rendered row is floored at
        // interact_size.y (18), so the margin goes
        // positive to stretch the editor row to match.
        // Zoom 0.5 Github H1/H6 sizes 9/4.12 and Whitey
        // H2 size 9 (old constant left sentinel -9/-9/
        // -20); Night H6 at font 14, size 14, is just
        // under the floor too.
        assert_eq!(sans(9.0), 5);
        assert_eq!(sans(4.12), 12);
        assert_eq!(serif(9.0), 6);
        assert_eq!(sans(14.0), -2);
        // Degenerate sizes stay in i8 range.
        assert_eq!(super::heading_edit_bottom_margin(0.0, 0.0, 18.0), 18);
        assert_eq!(super::heading_edit_bottom_margin(2000.0, 2880.0, 18.0), -127);
    }

    #[test]
    fn dyn7d_drag_predict_extend_horizon_and_ramp() {
        // D-216 horizon: under half a frame interval
        // (the sample-to-present latency), 5 ms floor
        // for prompt frames, 11 ms cap for throttled
        // ones — not the dyn7 1.9x model whose 22-39 px
        // lead R19 measured against Typora's 0-1, and
        // shorter than dyn8's 0.55x/6-14 ms (R20: lead
        // 7 px / overshoot +5~+6 px vs Typora 1 / none).
        assert_eq!(super::drag_predict_horizon_ms(0.0), 5.0);
        assert_eq!(super::drag_predict_horizon_ms(8.0), 5.0);
        assert!((super::drag_predict_horizon_ms(16.0) - 7.2).abs() < 0.01);
        assert_eq!(super::drag_predict_horizon_ms(25.0), 11.0);
        assert_eq!(super::drag_predict_horizon_ms(80.0), 11.0);
        assert_eq!(super::drag_predict_horizon_ms(f32::NAN), 5.0);
        // Still / slow: no or negligible lead (R18 slow
        // probe ~370 px/s already aligned at 3 px lag).
        assert_eq!(super::drag_predict_extend(0.0, 14.0), 0.0);
        assert_eq!(super::drag_predict_extend(300.0, 14.0), 0.0);
        assert_eq!(super::drag_predict_extend(-300.0, 14.0), 0.0);
        let slow = super::drag_predict_extend(370.0, 7.2);
        assert!((0.5..2.0).contains(&slow), "slow {slow}");
        // Probe speeds: normal 37px/60ms and fast
        // 37px/30ms both sit at the 1.0 px cap (R21:
        // the R20 3.5 px cap read lead_max 3 vs
        // Typora's 1 and overshoot up to +3; R23: the
        // 2.0 px cap read lead_max 2 x40/40 and +1 px
        // hold overshoot) — never the 22-39 px of
        // R19, at any horizon.
        let norm = super::drag_predict_extend(617.0, 7.2);
        assert_eq!(norm, super::DRAG_PREDICT_MAX_LEAD_PX);
        let fast = super::drag_predict_extend(1233.0, 7.2);
        assert_eq!(fast, super::DRAG_PREDICT_MAX_LEAD_PX);
        assert!(super::DRAG_PREDICT_MAX_LEAD_PX <= 1.0);
        for horizon in [5.0, 7.2, 11.0, 42.0] {
            for vel in [617.0, 1233.0, 4000.0] {
                assert!(
                    super::drag_predict_extend(vel, horizon).abs()
                        <= super::DRAG_PREDICT_MAX_LEAD_PX
                );
            }
        }
        // Symmetric, capped, continuous across the ramp.
        assert_eq!(super::drag_predict_extend(-1233.0, 14.0), -fast);
        let mut prev = 0.0;
        for v in (0..=2000).step_by(10) {
            let e = super::drag_predict_extend(v as f32, 14.0);
            assert!(e >= prev && e - prev < 1.6, "v {v} e {e} prev {prev}");
            prev = e;
        }
        assert_eq!(super::drag_predict_extend(f32::NAN, 14.0), 0.0);
        assert_eq!(super::drag_predict_extend(1233.0, f32::NAN), 0.0);
        // Still decay (D-216 R20 rebalance): full
        // (capped) lead through 70 ms still (past one
        // normal step, so no retreat fires between
        // steps), then linear fallback to the pointer
        // by 95 ms — dyn8's
        // 100+40 ms from an 8 px cap measured +5~+6 px
        // overshoot for 70-190 ms vs Typora's none.
        let cap = super::DRAG_PREDICT_MAX_LEAD_PX;
        assert_eq!(super::drag_predict_still_cap(0.0), cap);
        assert_eq!(super::drag_predict_still_cap(70.0), cap);
        assert_eq!(super::drag_predict_still_cap(82.5), cap / 2.0);
        assert_eq!(super::drag_predict_still_cap(95.0), 0.0);
        assert_eq!(super::drag_predict_still_cap(10_000.0), 0.0);
        assert_eq!(super::drag_predict_still_cap(f32::NAN), cap);
        let mut prev_cap = cap;
        for still in (0..=400).step_by(10) {
            let c = super::drag_predict_still_cap(still as f32);
            assert!(c <= prev_cap && c >= 0.0, "still {still} cap {c}");
            prev_cap = c;
        }
    }

    #[test]
    fn dyn4g_code_bar_opacity_press_scope_and_latch() {
        // R4-09: a press outside the bar/block does not
        // force the bar up; it follows the fade.
        assert_eq!(
            super::code_bar_opacity(true, false, 0.3, false, false),
            (0.3, false)
        );
        // Press inside: full, latched.
        assert_eq!(
            super::code_bar_opacity(true, false, 0.3, true, false),
            (1.0, true)
        );
        // Quick tap released before the fade caught up:
        // no dip back to the young fade.
        assert_eq!(
            super::code_bar_opacity(true, false, 0.45, false, true),
            (1.0, true)
        );
        // Fade caught up: latch clears, opacity is the fade.
        assert_eq!(
            super::code_bar_opacity(true, false, 1.0, false, true),
            (1.0, false)
        );
        // Editing the label: full. Inactive: fade, no latch.
        assert_eq!(
            super::code_bar_opacity(true, true, 0.2, false, false),
            (1.0, true)
        );
        assert_eq!(
            super::code_bar_opacity(false, false, 0.2, true, true),
            (0.2, false)
        );
    }

    #[test]
    fn r6_image_px_and_resize_guards() {
        // Px box: unchanged value must not write back.
        assert!(!super::px_commit_needed(300, 300));
        assert!(super::px_commit_needed(301, 300));
        // Px rect routing: own block + fresh frame only.
        let rect = egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(56.0, 20.0));
        let pos = egui::pos2(20.0, 15.0);
        assert!(super::image_px_hit(Some((2, rect, 10)), 2, pos, 11));
        assert!(!super::image_px_hit(Some((2, rect, 10)), 3, pos, 10), "other row");
        assert!(!super::image_px_hit(Some((2, rect, 10)), 2, pos, 12), "stale frame");
        assert!(!super::image_px_hit(None, 2, pos, 10), "deselected");
        assert!(!super::image_px_hit(
            Some((2, rect, 10)),
            2,
            egui::pos2(500.0, 15.0),
            10
        ));
        // Corner drag: only a held press inside a focused
        // window keeps it alive.
        assert!(!super::resize_drag_should_end(true, false, true, true));
        assert!(super::resize_drag_should_end(true, true, true, true), "release");
        assert!(super::resize_drag_should_end(false, false, true, true), "press lost");
        assert!(super::resize_drag_should_end(true, false, false, true), "left window");
        assert!(super::resize_drag_should_end(true, false, true, false), "focus lost");
    }

    #[test]
    fn r7_code_click_clamp_and_slider_jump() {
        // F-44: click cursor stays inside the fences.
        let src = "```rust\nlet x = 1;\nshort();\n```\n";
        assert_eq!(super::code_click_byte_clamp(src, 0), 8);
        assert_eq!(super::code_click_byte_clamp(src, 12), 12);
        assert_eq!(
            super::code_click_byte_clamp(src, usize::MAX),
            src.rfind("```").unwrap()
        );
        // Empty fenced block: the one safe spot.
        assert_eq!(super::code_click_byte_clamp("```\n```\n", 0), 4);
        assert_eq!(super::code_click_byte_clamp("```\n```\n", 99), 4);
        // Unclosed fence: clamp to content end.
        assert_eq!(super::code_click_byte_clamp("```rust\nlet x;\n", 99), 15);
        // Indented code has no fences to protect.
        assert_eq!(super::code_click_byte_clamp("    let x;\n", 0), 0);
        assert_eq!(super::code_click_byte_clamp("    let x;\n", 99), 11);
        // D-122: track click maps linearly over the bounds.
        let rect = egui::Rect::from_min_size(egui::pos2(100.0, 0.0), egui::vec2(200.0, 20.0));
        assert_eq!(super::slider_click_width(rect, 100.0), 40);
        assert_eq!(super::slider_click_width(rect, 200.0), 620);
        assert_eq!(super::slider_click_width(rect, 300.0), 1200);
        assert_eq!(super::slider_click_width(rect, 999.0), 1200);
    }


    #[test]
    fn r7fix_code_fence_end_insert() {
        let fix = |prev: &str, new: &str, cursor: Option<usize>| {
            super::code_fence_end_insert_fix(prev, new, cursor, false)
        };
        // Empty block: typing at the closing fence start
        // becomes a content line, fence intact, cursor
        // after the typed text.
        assert_eq!(
            fix("```\n```\n", "```\nX```\n", Some(5)),
            Some(("```\nX\n```\n".to_string(), 5))
        );
        // Folded non-empty block: same landing, same fix.
        assert_eq!(
            fix("```rust\nlet x;\n```\n", "```rust\nlet x;\nY```\n", Some(16)),
            Some(("```rust\nlet x;\nY\n```\n".to_string(), 16))
        );
        // Typed char matching the fence still anchors by
        // cursor; suffix anchoring agrees without one.
        assert_eq!(
            fix("```\n```\n", "```\n````\n", Some(5)),
            Some(("```\n`\n```\n".to_string(), 5))
        );
        assert_eq!(
            fix("```\n```\n", "```\nX```\n", None),
            Some(("```\nX\n```\n".to_string(), 5))
        );
        // Indented fence: content line carries the indent.
        assert_eq!(
            fix("  ```\n  ```\n", "  ```\nX  ```\n", Some(7)),
            Some(("  ```\n  X\n  ```\n".to_string(), 9))
        );
        // Quote fence: content line carries `> `.
        assert_eq!(
            fix("> ```\n> ```\n", "> ```\nX> ```\n", Some(7)),
            Some(("> ```\n> X\n> ```\n".to_string(), 9))
        );
        // Enter at the fence: cursor parks on the new
        // empty content line.
        assert_eq!(
            fix("```\n```\n", "```\n\n```\n", Some(5)),
            Some(("```\n\n```\n".to_string(), 4))
        );
        assert_eq!(
            fix("> ```\n> ```\n", "> ```\n\n> ```\n", Some(7)),
            Some(("> ```\n> \n> ```\n".to_string(), 8))
        );
        // Multi-line paste gets a final newline + prefixes.
        assert_eq!(
            fix("> ```\n> ```\n", "> ```\na\nb> ```\n", Some(9)),
            Some(("> ```\n> a\n> b\n> ```\n".to_string(), 13))
        );
        // Container buffers (list / quote child): the
        // fences are not the buffer's first/last lines.
        assert_eq!(
            fix(
                "- item\n\n  ```rust\n  ```\n",
                "- item\n\n  ```rust\nX  ```\n",
                Some(19),
            ),
            Some(("- item\n\n  ```rust\n  X\n  ```\n".to_string(), 21))
        );
        assert_eq!(
            fix("> text\n> ```\n> ```\n", "> text\n> ```\nX> ```\n", Some(14)),
            Some(("> text\n> ```\n> X\n> ```\n".to_string(), 16))
        );
        // Typing at an opening fence (info string) or with
        // no opening above is left alone.
        assert_eq!(fix("- item\n\n  ```rust\n", "- item\n\nX  ```rust\n", Some(9)), None);
        // Not our case: mid-content typing, deletion,
        // unclosed fence, already-clean pasted line.
        assert_eq!(fix("```\nlet x;\n```\n", "```\nlet xy;\n```\n", Some(10)), None);
        assert_eq!(fix("```\nX\n```\n", "```\n\n```\n", Some(4)), None);
        assert_eq!(fix("```\nlet x;\n", "```\nlet x;\nY", Some(12)), None);
        assert_eq!(fix("```\n```\n", "```\nX\n```\n", Some(6)), None);
        assert_eq!(fix("    let x;\n", "    let x;\nY", Some(12)), None);
    }

    #[test]
    fn dyn13b_review_empty_verbatim_typing_and_marker_repaint() {
        let fix = |prev: &str, new: &str, cursor: Option<usize>| {
            super::code_fence_end_insert_fix(prev, new, cursor, false)
        };
        let scoped = |prev: &str, new: &str, cursor: Option<usize>| {
            super::code_fence_end_insert_fix(prev, new, cursor, true)
        };
        // B1: empty math block — typing at the closing
        // delimiter's line start becomes a content line,
        // never `$$\nZ$$`.
        assert_eq!(
            fix("$$\n$$", "$$\nZ$$", Some(4)),
            Some(("$$\nZ\n$$".to_string(), 4))
        );
        assert_eq!(
            fix("$$x\n$$", "$$x\nZ$$", Some(5)),
            Some(("$$x\nZ\n$$".to_string(), 5))
        );
        // Typing at an opening `$$` with nothing above is
        // source editing, left alone.
        assert_eq!(fix("$$\nx\n$$", "Z$$\nx\n$$", Some(1)), None);
        // B1: lone fence line in verbatim scope (Ctrl+A /
        // drag-out selected the empty content) — typing
        // gains a content line + closing fence instead of
        // splicing into the language tag / `$$`.
        assert_eq!(
            scoped("```python", "```pythonZ", Some(10)),
            Some(("```python\nZ\n```".to_string(), 11))
        );
        assert_eq!(
            scoped("~~~rust", "~~~rustZ", Some(8)),
            Some(("~~~rust\nZ\n~~~".to_string(), 9))
        );
        assert_eq!(
            scoped("$$", "$$Z", Some(3)),
            Some(("$$\nZ\n$$".to_string(), 4))
        );
        assert_eq!(
            scoped("```", "```Z", Some(4)),
            Some(("```\nZ\n```".to_string(), 5))
        );
        // Enter in scope parks on the empty content line.
        assert_eq!(
            scoped("```python", "```python\n", Some(10)),
            Some(("```python\n\n```".to_string(), 10))
        );
        // Without the scope the same spot is language-tag
        // typing while creating a fence: untouched.
        assert_eq!(fix("```python", "```pythonZ", Some(10)), None);
        assert_eq!(fix("$$", "$$Z", Some(3)), None);
        // B4: a press held still in the editor freezes
        // the layout cursor, so the mismatch must not
        // request a repaint every frame — even on the
        // press frame where the cursor changed.
        assert!(!super::marker_repaint_needed(
            Some(&(9..9)),
            &(4..4),
            true,
            true,
            true
        ));
        // dyn14-a: a drag step that moved the cursor
        // requests its settle frame again (the whole-held
        // -press suppression was the R25 drag lag).
        assert!(super::marker_repaint_needed(
            Some(&(9..9)),
            &(4..4),
            false,
            true,
            true
        ));
        // Holding the finished selection still: cursor
        // unchanged, button down — no spin.
        assert!(!super::marker_repaint_needed(
            Some(&(9..9)),
            &(4..4),
            false,
            false,
            true
        ));
        // Release frame: button up repaints once and
        // unfreezes, cursor unchanged or not.
        assert!(super::marker_repaint_needed(
            Some(&(9..9)),
            &(4..4),
            false,
            false,
            false
        ));
        // No mismatch, no repaint; a vanished cursor
        // still settles when the button is up.
        assert!(!super::marker_repaint_needed(
            Some(&(4..4)),
            &(4..4),
            false,
            true,
            false
        ));
        assert!(super::marker_repaint_needed(None, &(4..4), false, true, false));
        assert!(!super::marker_repaint_needed(None, &(4..4), true, true, true));
    }

    #[test]
    fn r7fix_image_max_width_inset() {
        let cap = super::image_max_width;
        // Measured condition (16px, 100%): unchanged.
        assert_eq!(cap(964.0, 5.0, 16.0, 1.0, true), 959.0);
        assert_eq!(cap(1052.0, 18.0, 16.0, 1.0, true), 1034.0);
        // Inset scales with font/zoom like paragraph gaps.
        assert_eq!(cap(964.0, 5.0, 16.0, 2.0, true), 954.0);
        assert_eq!(cap(964.0, 5.0, 32.0, 1.0, true), 954.0);
        assert_eq!(cap(964.0, 5.0, 8.0, 1.0, true), 961.5);
        // Quote/list/inline images pay no inset.
        assert_eq!(cap(600.0, 18.0, 16.0, 2.0, false), 600.0);
        // Floor still applies.
        assert_eq!(cap(50.0, 18.0, 16.0, 1.0, true), 80.0);
    }

    #[test]
    fn r6_code_wrap_editor() {
        // D-121 (R7): the empty-document caret is shown
        // again — Typora blinks one at the body start; the
        // R6 hide was reverted, so there is no helper left
        // to assert on here (screenshot-verified).
        // D-10: no-wrap code ignores egui's viewport-capped
        // wrap width in the editor; everything else keeps it.
        assert_eq!(super::editor_wrap_max_width(true, 800.0), f32::INFINITY);
        assert_eq!(super::editor_wrap_max_width(false, 800.0), 800.0);
        // A long code line laid out with the no-wrap width
        // stays on one row wider than the viewport instead
        // of folding (the R6 editor residual).
        let ctx = egui::Context::default();
        let long = format!("let x = {};", "a".repeat(200));
        let mut rows = 0usize;
        let mut width = 0.0f32;
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let mut job = egui::text::LayoutJob::simple(
                    long.clone(),
                    egui::FontId::monospace(14.0),
                    egui::Color32::WHITE,
                    super::editor_wrap_max_width(true, 800.0),
                );
                job.wrap.max_width = super::editor_wrap_max_width(true, 800.0);
                let galley = ui.fonts(|f| f.layout_job(job));
                rows = galley.rows.len();
                width = galley.size().x;
            });
        });
        assert_eq!(rows, 1, "no-wrap code line must not fold");
        assert!(width > 800.0, "galley wider than viewport: {width}");
    }

    #[test]
    fn r6_first_paragraph_top_top_level_only() {
        // Document-opening top-level paragraph: space.
        assert!(super::first_paragraph_top_applies(0, 0, true));
        assert!(super::first_paragraph_top_applies(0, 3, true));
        // Quote child of the first block (parent idx 0,
        // source_start 2): no space.
        assert!(!super::first_paragraph_top_applies(0, 2, false));
        // Later blocks / YAML-offset paragraphs: no space.
        assert!(!super::first_paragraph_top_applies(1, 0, true));
        assert!(!super::first_paragraph_top_applies(0, 40, true));
    }

    #[test]
    fn r6_longest_line_layout_width_covers_tab_and_cjk() {
        // D-10: chars * width('M') under-measured Tab/CJK
        // lines; the layout width must cover the expanded
        // tab line and beat the old estimate for it.
        let ctx = egui::Context::default();
        let font = egui::FontId::monospace(14.0);
        let mut width = 0.0f32;
        let mut m_width = 0.0f32;
        let mut expanded_width = 0.0f32;
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                m_width = ui
                    .fonts(|f| {
                        f.layout_no_wrap("M".to_string(), font.clone(), egui::Color32::WHITE)
                    })
                    .size()
                    .x;
                expanded_width = ui
                    .fonts(|f| {
                        f.layout_no_wrap(
                            format!("{}code", " ".repeat(32)),
                            font.clone(),
                            egui::Color32::WHITE,
                        )
                    })
                    .size()
                    .x;
                width = super::longest_line_layout_width(
                    ui,
                    "short\n\t\t\t\t\t\t\t\tcode\n中文中文中文中文中文中文",
                    font.clone(),
                    4,
                    egui::Color32::WHITE,
                );
            });
        });
        // 8 tabs at tab_width 4 + "code": covered at its
        // actual layout width (spaces are narrower than M
        // in the fallback font, so compare layouts, not
        // cell counts).
        assert!(
            width >= expanded_width - 0.5,
            "tab line covered: {width} vs {expanded_width}"
        );
        // Old estimate for that line: 12 chars * M.
        assert!(width > 12.0 * m_width);
    }

    #[test]
    fn editor_spell_ranges_cover_active_block() {
        // F-39: the block under the cursor must report its
        // misspellings too (all four), while markers, inline
        // code and link URLs stay unflagged.
        let mut checker = crate::spell::SpellChecker::new();
        let ext = openmd_markdown::Extensions::default();
        let src = "Thiss is a tset of speling erors here.";
        let ranges = super::editor_misspelling_ranges(
            src,
            &openmd_markdown::BlockKind::Paragraph,
            &ext,
            &mut checker,
        );
        let words: Vec<&str> = ranges.iter().map(|r| &src[r.clone()]).collect();
        assert_eq!(words, ["Thiss", "tset", "speling", "erors"]);
        // Heading prefix / code span / link URL not flagged;
        // the misspelled link text is.
        let src = "# Hedding `coed` [lable](https://exampel.com) end";
        let ranges = super::editor_misspelling_ranges(
            src,
            &openmd_markdown::BlockKind::Heading(1),
            &ext,
            &mut checker,
        );
        let words: Vec<&str> = ranges.iter().map(|r| &src[r.clone()]).collect();
        assert_eq!(words, ["Hedding", "lable"]);
        // Correct text: no waves.
        let ranges = super::editor_misspelling_ranges(
            "This is correct text here.",
            &openmd_markdown::BlockKind::Paragraph,
            &ext,
            &mut checker,
        );
        assert!(ranges.is_empty(), "{ranges:?}");
    }

    #[test]
    fn monocolor_emoji_forces_text_presentation() {
        assert_eq!(super::monocolor_emoji_text("a \u{2764}\u{fe0f} b"), "a \u{2764}\u{fe0e} b");
        assert_eq!(super::monocolor_emoji_text("\u{1f600}"), "\u{1f600}\u{fe0e}");
        assert_eq!(super::monocolor_emoji_text("plain"), "plain");
    }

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
    fn code_token_colors_match_typora_palette() {
        // R4 D-44: docstring body / annotation / operator /
        // interpolation colours.
        let tokens = crate::theme::github_theme();
        let theme = code_theme_from_tokens(&tokens);
        let runs_for = |lang: &str, code: &str| -> Vec<(Color32, String)> {
            let syntax = syntax_for_lang(lang);
            let mut hl = syntect::easy::HighlightLines::new(syntax, &theme);
            let mut out = Vec::new();
            for line in syntect::util::LinesWithEndings::from(code) {
                for (style, text) in hl.highlight_line(line, syntax_set()).unwrap() {
                    out.push((
                        Color32::from_rgb(
                            style.foreground.r,
                            style.foreground.g,
                            style.foreground.b,
                        ),
                        text.to_string(),
                    ));
                }
            }
            out
        };
        let py = runs_for(
            "python",
            "def greet(name: str) -> str:\n    \"\"\"Return a greeting.\"\"\"\n    return f\"Hello, {name}!\"\n",
        );
        let color_of = |runs: &[(Color32, String)], needle: &str| {
            runs.iter()
                .find(|(_, t)| t.contains(needle))
                .map(|(c, _)| *c)
        };
        assert_eq!(color_of(&py, "str"), Some(tokens.code_type), "{py:?}");
        assert_eq!(
            color_of(&py, "Return"),
            Some(tokens.code_operator),
            "{py:?}"
        );
        assert!(
            py.iter().any(|(c, t)| *c == tokens.code_variable
                && (t.contains("name") || t.contains('{'))),
            "{py:?}"
        );
        let rs = runs_for("rust", "println!(\"value = {value}\");\n");
        assert!(
            rs.iter().any(|(c, t)| *c == tokens.code_builtin
                || (*c == tokens.code_variable && t.contains("value"))),
            "{rs:?}"
        );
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
    fn code_lang_box_face_and_press_defer() {
        // R20 btn20: Typora hover/press face 248 on
        // Github, ours was white 255.
        let face = code_lang_box_face(&crate::theme::github_theme());
        assert_eq!((face.r(), face.g(), face.b()), (248, 248, 248));
        // Only the exact press-seed frame defers the
        // tools + suggestion row; the next frame (and
        // other blocks / no stamp) show them.
        assert!(code_lang_press_defer(Some((3, 100)), 3, 100));
        assert!(!code_lang_press_defer(Some((3, 100)), 3, 101));
        assert!(!code_lang_press_defer(Some((3, 100)), 4, 100));
        assert!(!code_lang_press_defer(None, 3, 100));
        // dyn19 A (R30 fresh first press): a press starting
        // on the painted language box is owned by the box,
        // not by the following block's row it floats over;
        // a press starting elsewhere in that row is not.
        let rects = vec![(
            5,
            egui::Rect::from_min_size(
                egui::pos2(1019.0, 339.0),
                egui::vec2(182.0, 26.0),
            ),
        )];
        assert!(code_lang_box_owns_press(
            &rects,
            egui::pos2(1110.0, 352.0)
        ));
        assert!(!code_lang_box_owns_press(
            &rects,
            egui::pos2(300.0, 352.0)
        ));
        assert!(!code_lang_box_owns_press(
            &[],
            egui::pos2(1110.0, 352.0)
        ));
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
    fn dyn18c_code_lang_esc_commits_like_enter() {
        // R29 A esc29c: Esc rolled the label back
        // (489B ```python) where Typora commits it
        // (488B ```rustx) and keeps focus in the box;
        // Enter committed on both sides. Esc over the
        // suggestion list (py + Down) still commits the
        // typed text, not the selected suggestion and
        // not a cancel. Only a blur onto the list
        // defers, to the clicked suggestion.
        use CodeLangLostFocus::*;
        assert_eq!(code_lang_lost_focus(true, false, false), CommitKeepFocus);
        assert_eq!(code_lang_lost_focus(true, false, true), CommitKeepFocus);
        assert_eq!(code_lang_lost_focus(false, true, false), CommitKeepFocus);
        assert_eq!(code_lang_lost_focus(false, true, true), CommitKeepFocus);
        assert_eq!(code_lang_lost_focus(false, false, false), Commit);
        assert_eq!(
            code_lang_lost_focus(false, false, true),
            DeferToSuggestion
        );
        // Live write-through: typing commits, invalid
        // input and the unchanged label write nothing,
        // clearing the box clears the fence.
        assert_eq!(
            code_lang_live_commit("rustx", "python").as_deref(),
            Some("rustx")
        );
        assert_eq!(code_lang_live_commit("python", "python"), None);
        assert_eq!(code_lang_live_commit("a b", "python"), None);
        assert_eq!(
            code_lang_live_commit("", "python").as_deref(),
            Some("text")
        );
        assert_eq!(code_lang_live_commit("", "text"), None);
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

    #[test]
    fn aligned_cell_galley_origin() {
        // D-95 regression: centre/right columns must not
        // flush-left; the galley origin is centre/right edge.
        assert_eq!(
            aligned_galley_x(openmd_markdown::Align::Center, 100.0, 200.0),
            200.0
        );
        assert_eq!(
            aligned_galley_x(openmd_markdown::Align::Right, 100.0, 200.0),
            300.0
        );
    }
}
