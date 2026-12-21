//! Pandoc import/export (Typora §11): extended formats through an
//! external Pandoc ≥ 2.0 binary.
//!
//! Export goes internal AST → Pandoc JSON → target format (never a plain
//! `pandoc file.md` re-parse, which would lose what the user sees —
//! Typora does the same via its internal AST), resolving relative
//! images against the document directory under a forced UTF-8 locale.
//! Import goes `pandoc -f <fmt> -t gfm`, extracting container-format
//! images into an `assets/` folder next to the imported document and
//! rewriting raw `<img>` tags to Markdown images. Pandoc is not
//! bundled: when it is missing the app shows install instructions
//! instead of failing silently.

use openmd_markdown::ParsedDoc;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Process-unique suffix for temp files/dirs: pid + nanosecond
/// timestamp + an atomic counter. Pid+millis alone collided when
/// parallel exports (or parallel `cargo test` cases) started in the
/// same millisecond — one export overwrote another's temp JSON and
/// Pandoc converted the wrong document.
fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{}-{}", std::process::id(), nanos, n)
}

/// Pandoc's stderr warning lines (trimmed, non-empty), surfaced in
/// the status message by both export and import so dropped content
/// (e.g. an image Pandoc could not fetch) is never silent.
fn stderr_warning_lines(stderr: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Export formats in File → Export with Pandoc:
/// (menu label, pandoc writer name, file extension).
pub const EXPORT_FORMATS: &[(&str, &str, &str)] = &[
    ("Word (.docx)", "docx", "docx"),
    ("OpenOffice", "odt", "odt"),
    ("RTF", "rtf", "rtf"),
    ("Epub", "epub", "epub"),
    ("LaTeX", "latex", "tex"),
    ("Media Wiki", "mediawiki", "wiki"),
    ("reStructuredText", "rst", "rst"),
    ("Textile", "textile", "textile"),
    ("OPML", "opml", "opml"),
];

/// Import formats in File → Import with Pandoc:
/// (menu label, file extensions, pandoc reader name).
pub const IMPORT_FORMATS: &[(&str, &[&str], &str)] = &[
    ("Word (.docx)", &["docx"], "docx"),
    ("LaTeX (.tex/.latex)", &["tex", "ltx", "latex"], "latex"),
    ("reStructuredText (.rst)", &["rst", "rest"], "rst"),
    ("Org (.org)", &["org"], "org"),
    ("MediaWiki (.wiki)", &["wiki", "dokuwiki"], "mediawiki"),
    ("Textile (.textile)", &["textile"], "textile"),
    ("OPML (.opml)", &["opml"], "opml"),
    ("EPUB (.epub)", &["epub"], "epub"),
];

/// Find the pandoc binary: `OPENMD_PANDOC` wins, otherwise PATH.
fn config_string(key: &str) -> Option<String> {
    let text = std::fs::read_to_string(crate::config::config_path()).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get(key)?.as_str().map(|s| s.to_string())
}

pub fn find_pandoc() -> Option<PathBuf> {
    // Settings → Export → Pandoc Path wins over auto-detection.
    if let Some(p) = config_string("pandoc_path") {
        if !p.trim().is_empty() {
            let pb = PathBuf::from(p.trim());
            if pb.exists() {
                return Some(pb);
            }
        }
    }
    if let Ok(p) = std::env::var("OPENMD_PANDOC") {
        if !p.trim().is_empty() {
            let pb = PathBuf::from(&p);
            if pb.exists() {
                return Some(pb);
            }
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        // Windows looks for pandoc.exe; Unix for pandoc.
        #[cfg(windows)]
        let names = ["pandoc.exe", "pandoc"];
        #[cfg(not(windows))]
        let names = ["pandoc"];
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// `pandoc --version` first line ("pandoc 3.1.3"), but only when the
/// major version is ≥ 2. `None` when pandoc is missing or too old.
pub fn pandoc_version() -> Option<String> {
    let exe = find_pandoc()?;
    let out = Command::new(exe).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let first = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    let version = first.strip_prefix("pandoc ")?.trim().to_string();
    let major: u64 = version.split('.').next()?.parse().ok()?;
    if major >= 2 {
        Some(version)
    } else {
        None
    }
}

pub fn pandoc_available() -> bool {
    pandoc_version().is_some()
}

/// Writers whose readers handle SVG images poorly (old Word, RTF
/// viewers, LaTeX): diagram SVGs are rasterised to PNG for them.
/// HTML/EPUB/MediaWiki keep the crisp embedded SVG.
fn writer_wants_png(writer: &str) -> bool {
    matches!(writer, "docx" | "rtf" | "odt" | "latex")
}

/// Pick the UTF-8 locale to force on Pandoc child processes.
///
/// Pandoc (a Haskell binary) decodes file paths with the locale
/// encoding: under a non-UTF-8 locale (`C`/`POSIX`, the default in
/// many desktop/CI environments) a Chinese image path fails to
/// fetch — the image silently becomes its alt text, or the whole
/// export errors. Forcing a UTF-8 locale makes literal and
/// percent-encoded CJK/space paths resolve uniformly.
///
/// Returns `None` when the inherited locale is already UTF-8 (keep
/// it — the user's language choice wins) or when no UTF-8 locale
/// is available to force.
fn pick_utf8_locale(available: &[String], current: Option<&str>) -> Option<String> {
    fn is_utf8(s: &str) -> bool {
        let l = s.to_ascii_lowercase();
        l.contains("utf-8") || l.contains("utf8")
    }
    if current.is_some_and(is_utf8) {
        return None;
    }
    const PREFERRED: &[&str] = &["C.UTF-8", "C.utf8", "en_US.UTF-8", "en_US.utf8"];
    for pref in PREFERRED {
        if let Some(found) = available.iter().find(|a| a.eq_ignore_ascii_case(pref)) {
            return Some(found.clone());
        }
    }
    available.iter().find(|a| is_utf8(a)).cloned()
}

/// The locale to force, probed once per process via `locale -a`.
/// When probing is impossible (no `locale` binary) Linux still gets
/// `C.UTF-8`, which glibc/musl provide virtually everywhere; other
/// platforms keep the inherited locale rather than naming one that
/// may not exist there.
fn utf8_locale_to_force() -> Option<String> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Option<String>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let current = std::env::var("LC_ALL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| std::env::var("LANG").ok().filter(|s| !s.trim().is_empty()));
            let probed: Option<Vec<String>> = Command::new("locale")
                .arg("-a")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .collect()
                });
            match probed {
                Some(available) => pick_utf8_locale(&available, current.as_deref()),
                None => {
                    let current_utf8 = current.as_deref().is_some_and(|c| {
                        let l = c.to_ascii_lowercase();
                        l.contains("utf-8") || l.contains("utf8")
                    });
                    if !current_utf8 && cfg!(target_os = "linux") {
                        Some("C.UTF-8".to_string())
                    } else {
                        None
                    }
                }
            }
        })
        .clone()
}

fn apply_utf8_locale(cmd: &mut Command) {
    if let Some(locale) = utf8_locale_to_force() {
        cmd.env("LANG", &locale).env("LC_ALL", &locale);
    }
}

/// Make `path` absolute against the process cwd (no symlink
/// resolution, works for paths that do not exist yet). Needed
/// because Pandoc children run with the document directory as cwd,
/// which would otherwise reinterpret relative input/output paths.
fn absolutize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

/// Directory Pandoc should resolve relative image paths against:
/// the document's own directory when the document is saved, else
/// the export target's directory (where the user just chose to put
/// the result), else the process cwd (the pre-v11 behaviour).
fn resolve_export_dir(doc_dir: Option<&Path>, out: &Path) -> PathBuf {
    let candidates = [
        doc_dir.map(|p| p.to_path_buf()),
        out.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf()),
        std::env::current_dir().ok(),
    ];
    for candidate in candidates.into_iter().flatten() {
        let abs = absolutize(&candidate);
        if abs.is_dir() {
            return std::fs::canonicalize(&abs).unwrap_or(abs);
        }
    }
    absolutize(Path::new("."))
}

/// Percent-decode a path (`my%20pic.png` → `my pic.png`,
/// `%E4%B8%AD…` → the CJK name). `+` stays a literal plus (this
/// is a path, not a query string). `None` on malformed escapes or
/// non-UTF-8 results, so the caller keeps the original text.
fn percent_decode_str(text: &str) -> Option<String> {
    if !text.contains('%') {
        return Some(text.to_string());
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Normalise one local image target for Pandoc: `file://` URLs
/// become plain paths, query/fragment suffixes drop, and
/// percent-escapes decode to the literal file name, so
/// `sub/my%20pic.png`, `sub/my pic.png` and `sub/中文 图.png` all
/// reach Pandoc in the same form (which it then resolves against
/// the document directory under a UTF-8 locale). Remote/data/
/// anchor targets return `None` (leave untouched).
fn normalize_local_image_target(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty()
        || url.starts_with('#')
        || url.starts_with("data:")
        || url.starts_with("mailto:")
        || url.contains("://") && !url.starts_with("file://")
    {
        return None;
    }
    let mut path = url;
    if let Some(rest) = url.strip_prefix("file://") {
        // file:///abs/path → /abs/path; file://host/path → /path;
        // file:///C:/path → C:/path.
        path = if rest.starts_with('/') {
            rest
        } else {
            match rest.find('/') {
                Some(at) => &rest[at..],
                None => rest,
            }
        };
        if path.len() > 3
            && path.starts_with('/')
            && path.as_bytes()[2] == b':'
            && path.as_bytes()[1].is_ascii_alphabetic()
        {
            path = &path[1..];
        }
    } else if let Some(rest) = url.strip_prefix("file:") {
        path = rest;
    }
    let path = path.split(['#', '?']).next().unwrap_or(path);
    if path.is_empty() {
        return None;
    }
    match percent_decode_str(path) {
        Some(decoded) if decoded != url => Some(decoded),
        _ => None,
    }
}

/// Apply [`normalize_local_image_target`] to every Image node in
/// the Pandoc JSON.
fn normalize_image_targets(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::Array(items) => items.iter_mut().for_each(normalize_image_targets),
        Value::Object(map) => {
            if map.get("t").and_then(|t| t.as_str()) == Some("Image") {
                if let Some(target) = map
                    .get_mut("c")
                    .and_then(|c| c.as_array_mut())
                    .and_then(|c| c.get_mut(2))
                    .and_then(|t| t.as_array_mut())
                    .and_then(|t| t.first_mut())
                {
                    if let Some(url) = target.as_str() {
                        if let Some(normalized) = normalize_local_image_target(url) {
                            *target = Value::String(normalized);
                        }
                    }
                }
            }
            map.values_mut().for_each(normalize_image_targets);
        }
        _ => {}
    }
}

/// True when the document can produce a Pandoc `Image` node: an
/// image span anywhere (blocks, containers, list items, table
/// cells, footnote definitions) or a diagram block (exported as
/// an embedded SVG/PNG image).
fn doc_has_images(parsed: &ParsedDoc) -> bool {
    fn spans_have_image(spans: &[openmd_markdown::InlineSpan]) -> bool {
        spans.iter().any(|s| s.image.is_some())
    }
    fn blocks_have_image(blocks: &[openmd_markdown::Block]) -> bool {
        blocks.iter().any(|b| {
            matches!(b.kind, openmd_markdown::BlockKind::Diagram { .. })
                || spans_have_image(&b.spans)
                || b.rows.iter().flatten().any(|cell| spans_have_image(cell))
                || b.items.iter().any(|item| {
                    spans_have_image(&item.spans) || blocks_have_image(&item.children)
                })
                || blocks_have_image(&b.children)
        })
    }
    blocks_have_image(&parsed.blocks)
        || parsed
            .footnotes
            .iter()
            .any(|f| spans_have_image(&f.spans))
}

/// Export `parsed` to `out` in Pandoc format `writer` (e.g. "docx"):
/// write the JSON AST to a temp file and run
/// `pandoc -f json -t <writer> -o <out> <tmp.json>` with the
/// document directory as cwd and `--resource-path`, so relative
/// image paths resolve against the document — never against
/// whatever directory the app happened to be launched from.
/// `doc_dir` is the saved document's directory (`None` for an
/// unsaved document; see [`resolve_export_dir`] for the fallback).
/// The JSON is encoded for the target writer (docx gets raw
/// OpenXML highlight runs), and diagram images are SVG or PNG per
/// [`writer_wants_png`].
///
/// On success returns Pandoc's stderr warning lines (e.g. an image
/// that could not be fetched and became its alt text) so the UI
/// can surface them instead of silently dropping content.
#[allow(dead_code)]
pub fn export_via_pandoc(
    parsed: &ParsedDoc,
    title: &str,
    writer: &str,
    out: &Path,
    doc_dir: Option<&Path>,
) -> Result<Vec<String>, String> {
    export_via_pandoc_with_options(parsed, title, writer, out, doc_dir, true)
}

pub fn export_via_pandoc_with_options(
    parsed: &ParsedDoc,
    title: &str,
    writer: &str,
    out: &Path,
    doc_dir: Option<&Path>,
    sanitize_html: bool,
) -> Result<Vec<String>, String> {
    let exe = find_pandoc().ok_or_else(|| "Pandoc is not installed".to_string())?;
    let (mut json, mut warnings) =
        openmd_markdown::pandoc::to_pandoc_json_with_options_warnings(parsed, title, writer, sanitize_html);
    // The three image passes below each walk the whole JSON tree
    // (a million Value nodes on a large document) looking for
    // Image nodes. When the parsed document contains no image
    // span and no diagram block, the AST cannot contain an Image
    // node either (cover-image metadata is handled separately
    // below), so all three are provable no-ops and are skipped.
    let has_images = doc_has_images(parsed);
    if has_images && writer_wants_png(writer) {
        rasterize_svg_images(&mut json);
    }
    if has_images {
        normalize_image_targets(&mut json);
    }
    // A document must not make Pandoc embed arbitrary local files
    // by calling them images (or a cover image): local targets
    // are validated (extension + magic) before Pandoc sees them.
    // LaTeX validates inside prepare_latex_images (it also
    // accepts PDF figures).
    sanitize_cover_image_meta(&mut json, parsed, doc_dir, &mut warnings);
    if has_images && writer != "latex" {
        sanitize_pandoc_images(&mut json, parsed, doc_dir, &mut warnings);
    }

    // Standalone variables: `toc: true` (and friends) only take
    // effect with --standalone / --toc. A `[toc]` block already
    // produces a real TOC (field / \tableofcontents), so the
    // metadata flag must not add a second one.
    let has_toc_block = doc_has_toc_block(&parsed.blocks);
    let toc_meta = json["meta"]["toc"]["t"] == "MetaBool"
        && json["meta"]["toc"]["c"] == serde_json::Value::Bool(true);
    let want_toc_flag = toc_meta && !has_toc_block;
    if has_toc_block {
        if let Some(meta) = json.get_mut("meta").and_then(|m| m.as_object_mut()) {
            meta.remove("toc");
        }
    }
    if writer == "latex" {
        // Independent document: preamble/title/author come from the
        // standalone template + metadata; images are made
        // compilable (downloaded/copied/placeholder) beforehand.
        if has_images {
            prepare_latex_images(&mut json, parsed, out, doc_dir, &mut warnings);
        }
        // The `\hl{` (soul) check runs on the serialized text
        // below instead of serializing the whole tree twice.
        if doc_has_cjk(&parsed.blocks)
            && json["meta"].get("CJKmainfont").is_none()
        {
            if let Some(meta) = json.get_mut("meta").and_then(|m| m.as_object_mut()) {
                meta.insert(
                    "CJKmainfont".to_string(),
                    serde_json::json!({
                        "t": "MetaInlines",
                        "c": [{"t": "Str", "c": "Noto Sans CJK SC"}]
                    }),
                );
            }
        }
    }

    let mut text = serde_json::to_string(&json).map_err(|e| e.to_string())?;
    if writer == "latex" && text.contains("\\hl{") {
        add_header_include(&mut json, "\\usepackage{soul}");
        text = serde_json::to_string(&json).map_err(|e| e.to_string())?;
    }
    let tmp = std::env::temp_dir().join(format!("openmd-pandoc-{}.json", unique_suffix()));
    std::fs::write(&tmp, text).map_err(|e| format!("cannot write temp file: {}", e))?;
    let work_dir = resolve_export_dir(doc_dir, out);
    let mut cmd = Command::new(exe);
    cmd.arg("-f").arg("json").arg("-t").arg(writer);
    if matches!(writer, "latex" | "html" | "html5") {
        cmd.arg("--standalone");
    }
    if want_toc_flag {
        cmd.arg("--toc");
    }
    // Per-format extra arguments from Settings → Export.
    if let Some(args) = config_string("export_extra_args").or_else(|| {
        let text = std::fs::read_to_string(crate::config::config_path()).ok()?;
        let value: serde_json::Value = serde_json::from_str(&text).ok()?;
        value
            .get("export_extra_args")?
            .get(writer)?
            .as_str()
            .map(|s| s.to_string())
    }) {
        for arg in args.split_whitespace() {
            cmd.arg(arg);
        }
    }
    cmd.arg(format!("--resource-path={}", work_dir.display()))
        .arg("-o")
        .arg(absolutize(out))
        .arg(&tmp)
        .current_dir(&work_dir);
    apply_utf8_locale(&mut cmd);
    let result = cmd
        .output()
        .map_err(|e| format!("cannot run pandoc: {}", e));
    let _ = std::fs::remove_file(&tmp);
    let output = result?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        warnings.extend(stderr_warning_lines(&output.stderr));
        // Post-process shading/field support Pandoc cannot express:
        // ODT highlight style definition, RTF highlight colour
        // index, docx update-fields-on-open for the TOC field.
        let out_abs = absolutize(out);
        let post = match writer {
            "odt" => odt_inject_highlight_style(&out_abs),
            "rtf" => rtf_resolve_highlight(&out_abs),
            "docx" if has_toc_block => docx_enable_update_fields(&out_abs),
            _ => Ok(false),
        };
        if let Err(e) = post {
            warnings.push(format!("{writer} post-processing failed: {e}"));
        }
        Ok(warnings)
    } else {
        let err = stderr.trim();
        if err.is_empty() {
            Err(format!(
                "Pandoc export to {writer} failed (pandoc exited with status {})",
                output.status
            ))
        } else {
            Err(format!("Pandoc export to {writer} failed: {err}"))
        }
    }
}

// ---------------------------------------------------------------------------
// Standalone variables, LaTeX media, and output post-processing
// ---------------------------------------------------------------------------

/// True when any block (at any depth) is a `[toc]` block.
fn doc_has_toc_block(blocks: &[openmd_markdown::Block]) -> bool {
    blocks.iter().any(|b| {
        matches!(b.kind, openmd_markdown::BlockKind::Toc)
            || doc_has_toc_block(&b.children)
            || b.items.iter().any(|item| doc_has_toc_block(&item.children))
    })
}

/// True when the document text contains CJK characters (the LaTeX
/// template then needs a CJK main font to compile under XeLaTeX).
fn doc_has_cjk(blocks: &[openmd_markdown::Block]) -> bool {
    fn spans_cjk(spans: &[openmd_markdown::InlineSpan]) -> bool {
        spans.iter().any(|s| {
            s.text
                .chars()
                .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
        })
    }
    blocks.iter().any(|b| {
        spans_cjk(&b.spans)
            || doc_has_cjk(&b.children)
            || b.items.iter().any(|item| {
                spans_cjk(&item.spans) || doc_has_cjk(&item.children)
            })
            || b.rows.iter().flatten().any(|cell| spans_cjk(cell))
    })
}

/// Append a raw LaTeX line to the `header-includes` metadata
/// (creating it when absent), unless already present.
fn add_header_include(json: &mut serde_json::Value, line: &str) {
    use serde_json::{json, Value};
    let Some(meta) = json.get_mut("meta").and_then(|m| m.as_object_mut()) else {
        return;
    };
    let entry = meta
        .entry("header-includes".to_string())
        .or_insert_with(|| json!({"t": "MetaList", "c": []}));
    // Normalise a scalar header-includes into a list.
    if entry["t"] != "MetaList" {
        let old = entry.clone();
        *entry = json!({"t": "MetaList", "c": [old]});
    }
    let Some(list) = entry["c"].as_array_mut() else {
        return;
    };
    let already = list.iter().any(|item| {
        item.to_string().contains(line.trim_start_matches('\\'))
    });
    if !already {
        list.push(json!({
            "t": "MetaBlocks",
            "c": [{"t": "RawBlock", "c": ["latex", line]}]
        }));
    }
    let _ = Value::Null;
}

/// Escape text for a raw LaTeX placeholder.
fn escape_latex_text(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\textbackslash{}"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '$' => out.push_str("\\$"),
            '&' => out.push_str("\\&"),
            '#' => out.push_str("\\#"),
            '%' => out.push_str("\\%"),
            '_' => out.push_str("\\_"),
            '^' => out.push_str("\\textasciicircum{}"),
            '~' => out.push_str("\\textasciitilde{}"),
            '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Image file extension LaTeX can include, by magic bytes; `None`
/// for formats pdflatex/xelatex cannot embed (WebP/GIF/BMP/SVG —
/// those are converted to PNG by the caller).
fn latex_image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.starts_with(b"%PDF") {
        Some("pdf")
    } else {
        None
    }
}

/// Bytes in a LaTeX-includable form: PNG/JPEG/PDF pass through,
/// SVG rasterises, everything else decodable converts to PNG.
fn latex_ready_image(bytes: &[u8]) -> Option<(Vec<u8>, &'static str)> {
    if let Some(ext) = latex_image_ext(bytes) {
        return Some((bytes.to_vec(), ext));
    }
    if crate::images::is_svg_bytes(bytes) {
        let svg = String::from_utf8_lossy(bytes);
        let (png, _, _) = svg_to_png(&svg)?;
        return Some((png, "png"));
    }
    let img = crate::images::decode_raster_bytes(bytes)?;
    let mut png = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut png),
        image::ImageFormat::Png,
    )
    .ok()?;
    Some((png, "png"))
}

/// Collect every Image target URL in the Pandoc JSON.
fn collect_image_targets(value: &serde_json::Value, out: &mut Vec<String>) {
    use serde_json::Value;
    match value {
        Value::Array(items) => items.iter().for_each(|v| collect_image_targets(v, out)),
        Value::Object(map) => {
            if map.get("t").and_then(|t| t.as_str()) == Some("Image") {
                if let Some(url) = map
                    .get("c")
                    .and_then(|c| c.get(2))
                    .and_then(|t| t.get(0))
                    .and_then(|u| u.as_str())
                {
                    out.push(url.to_string());
                }
            }
            map.values().for_each(|v| collect_image_targets(v, out));
        }
        _ => {}
    }
}

/// Relative path from directory `from` to file `to` (both absolute),
/// with `/` separators, or `None` when they share no root.
fn relative_path(from: &Path, to: &Path) -> Option<String> {
    let from_parts: Vec<String> = from
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let to_parts: Vec<String> = to
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let mut common = 0;
    while common < from_parts.len()
        && common < to_parts.len()
        && from_parts[common] == to_parts[common]
    {
        common += 1;
    }
    if common == 0 {
        return None;
    }
    let mut rel: Vec<String> = vec!["..".to_string(); from_parts.len() - common];
    rel.extend(to_parts[common..].iter().cloned());
    Some(rel.join("/"))
}

/// Fetch remote images in parallel (bounded concurrency), so a
/// LaTeX export with several slow remote images waits for the
/// slowest one, not the sum. Returns url → bytes (absent = failed).
fn fetch_remote_parallel(urls: &[String]) -> std::collections::HashMap<String, Vec<u8>> {
    let mut out = std::collections::HashMap::new();
    for chunk in urls.chunks(8) {
        let results: Vec<(String, Option<Vec<u8>>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|url| {
                    scope.spawn(move || {
                        (url.clone(), crate::images::remote_image_bytes(url))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| (String::new(), None)))
                .collect()
        });
        for (url, bytes) in results {
            if let Some(bytes) = bytes {
                out.insert(url, bytes);
            }
        }
    }
    out
}

/// Whether a resolved local file may be handed to Pandoc as an
/// image: extension and magic bytes must agree (PDF figures only
/// where `allow_pdf`, i.e. LaTeX).
fn valid_pandoc_image_file(path: &Path, allow_pdf: bool) -> bool {
    if crate::images::validate_image_file(path) {
        return true;
    }
    if allow_pdf
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
    {
        use std::io::Read as _;
        let mut head = [0u8; 5];
        return std::fs::File::open(path)
            .and_then(|mut f| f.read_exact(&mut head))
            .is_ok()
            && &head == b"%PDF-";
    }
    false
}

fn resolve_pandoc_local(
    url: &str,
    parsed: &ParsedDoc,
    doc_dir: Option<&Path>,
) -> Option<PathBuf> {
    crate::images::ImageCache::resolve(
        doc_dir,
        parsed.front_matter.root_url.as_deref(),
        url,
    )
    .filter(|p| p.is_file())
}

/// Replace local Image nodes whose target exists but is not
/// actually an image with a visible placeholder + warning, so
/// Pandoc never embeds an arbitrary file. Remote/data/missing
/// targets are left for Pandoc (which warns on missing itself).
fn sanitize_pandoc_images(
    json: &mut serde_json::Value,
    parsed: &ParsedDoc,
    doc_dir: Option<&Path>,
    warnings: &mut Vec<String>,
) {
    fn walk(
        value: &mut serde_json::Value,
        parsed: &ParsedDoc,
        doc_dir: Option<&Path>,
        warnings: &mut Vec<String>,
    ) {
        use serde_json::Value;
        match value {
            Value::Array(items) => {
                for item in items {
                    walk(item, parsed, doc_dir, warnings);
                }
            }
            Value::Object(map) => {
                if map.get("t").and_then(|t| t.as_str()) == Some("Image") {
                    let url = map
                        .get("c")
                        .and_then(|c| c.get(2))
                        .and_then(|t| t.get(0))
                        .and_then(|u| u.as_str())
                        .map(|s| s.to_string());
                    if let Some(url) = url {
                        let local = !crate::images::is_http_url(&url)
                            && !crate::images::is_data_url(&url)
                            && !url.starts_with('#');
                        if local {
                            if let Some(path) = resolve_pandoc_local(&url, parsed, doc_dir) {
                                if !valid_pandoc_image_file(&path, false) {
                                    warnings.push(format!(
                                        "not an image, not embedded: {url}"
                                    ));
                                    let alt: String = map
                                        .get("c")
                                        .and_then(|c| c.get(1))
                                        .and_then(|a| a.as_array())
                                        .map(|inlines| {
                                            inlines
                                                .iter()
                                                .filter_map(|i| {
                                                    i.get("c").and_then(|c| c.as_str())
                                                })
                                                .collect::<Vec<_>>()
                                                .join(" ")
                                        })
                                        .unwrap_or_default();
                                    let label = if alt.trim().is_empty() {
                                        "[image]".to_string()
                                    } else {
                                        format!("[image: {}]", alt.trim())
                                    };
                                    *map = serde_json::json!({"t": "Str", "c": label})
                                        .as_object()
                                        .cloned()
                                        .unwrap_or_default();
                                    return;
                                }
                            }
                        }
                    }
                }
                for v in map.values_mut() {
                    walk(v, parsed, doc_dir, warnings);
                }
            }
            _ => {}
        }
    }
    walk(json, parsed, doc_dir, warnings);
}

/// YAML `cover-image:` must not pass a local path through to
/// Pandoc unchecked (epub would embed whatever file it names).
/// Remote covers pass; a local cover must resolve to a real
/// image file, otherwise it is dropped with a warning.
fn sanitize_cover_image_meta(
    json: &mut serde_json::Value,
    parsed: &ParsedDoc,
    doc_dir: Option<&Path>,
    warnings: &mut Vec<String>,
) {
    let Some(meta) = json.get_mut("meta").and_then(|m| m.as_object_mut()) else {
        return;
    };
    let Some(cover) = meta.get("cover-image").cloned() else {
        return;
    };
    // MetaInlines [Str, Space, …] or MetaString.
    let text = match cover.get("t").and_then(|t| t.as_str()) {
        Some("MetaString") => cover
            .get("c")
            .and_then(|c| c.as_str())
            .unwrap_or_default()
            .to_string(),
        _ => cover
            .get("c")
            .and_then(|c| c.as_array())
            .map(|inlines| {
                inlines
                    .iter()
                    .map(|i| match i.get("t").and_then(|t| t.as_str()) {
                        Some("Space") => " ".to_string(),
                        _ => i
                            .get("c")
                            .and_then(|c| c.as_str())
                            .unwrap_or_default()
                            .to_string(),
                    })
                    .collect::<String>()
            })
            .unwrap_or_default(),
    };
    let text = text.trim().to_string();
    if text.is_empty() || crate::images::is_http_url(&text) || crate::images::is_data_url(&text) {
        return;
    }
    let ok = resolve_pandoc_local(&text, parsed, doc_dir)
        .is_some_and(|path| valid_pandoc_image_file(&path, false));
    if !ok {
        meta.remove("cover-image");
        warnings.push(format!(
            "cover-image is not a readable image file, dropped: {text}"
        ));
    }
}

/// Make every image in a LaTeX export compilable: remote and
/// `data:` images are downloaded/decoded into a `<stem>-media/`
/// folder next to the `.tex` (remote fetches in parallel), local
/// images keep a path relative to the `.tex` when that path is
/// plain ASCII without spaces (otherwise they are copied into the
/// media folder), SVG/WebP/GIF convert to PNG, and missing or
/// unfetchable images become a visible `\textit{[image: alt]}`
/// placeholder plus a warning — never a `\includegraphics` of a
/// URL or a nonexistent file, which would fail compilation.
fn prepare_latex_images(
    json: &mut serde_json::Value,
    parsed: &ParsedDoc,
    out: &Path,
    doc_dir: Option<&Path>,
    warnings: &mut Vec<String>,
) {
    use std::collections::HashMap;
    let out_abs = absolutize(out);
    let out_dir = out_abs
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let stem = out_abs
        .file_stem()
        .map(|s| sanitize_media_stem(&s.to_string_lossy()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "document".to_string());
    let media_dir_name = format!("{stem}-media");
    let media_dir = out_dir.join(&media_dir_name);

    let mut targets = Vec::new();
    collect_image_targets(json, &mut targets);
    targets.sort();
    targets.dedup();
    // Remote fetches first, in parallel.
    let remote_urls: Vec<String> = targets
        .iter()
        .filter(|u| crate::images::is_http_url(u))
        .cloned()
        .collect();
    let fetched = fetch_remote_parallel(&remote_urls);

    // url -> Some(new target) | None (placeholder)
    let mut mapping: HashMap<String, Option<String>> = HashMap::new();
    let mut counter = 0usize;
    let mut write_media = |bytes: &[u8],
                           warnings: &mut Vec<String>|
     -> Option<String> {
        // Magic must name an image (or PDF figure) before the
        // bytes are media-ised into the export folder.
        if crate::images::image_magic_kind(bytes).is_none() && !bytes.starts_with(b"%PDF-") {
            warnings.push("image data is not a recognised image, skipped for LaTeX export".to_string());
            return None;
        }
        let Some((ready, ext)) = latex_ready_image(bytes) else {
            warnings.push("image could not be converted for LaTeX export".to_string());
            return None;
        };
        if let Err(e) = crate::images::ensure_real_dir(&media_dir) {
            warnings.push(format!(
                "cannot create {} for LaTeX images: {e}",
                media_dir.display()
            ));
            return None;
        }
        // Never overwrite an existing file in the media folder
        // (a previous export's images, or the user's own files):
        // take the next free imgN name, create_new so a symlink
        // planted at that name is not followed either.
        use std::io::Write as _;
        loop {
            counter += 1;
            let name = format!("img{counter}.{ext}");
            let dest = media_dir.join(&name);
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dest)
            {
                Ok(mut file) => match file.write_all(&ready) {
                    Ok(()) => return Some(format!("{media_dir_name}/{name}")),
                    Err(e) => {
                        warnings.push(format!("cannot write LaTeX image {name}: {e}"));
                        return None;
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    warnings.push(format!("cannot write LaTeX image {name}: {e}"));
                    return None;
                }
            }
        }
    };
    for url in &targets {
        let resolved: Option<String> = if crate::images::is_http_url(url) {
            match fetched.get(url) {
                Some(bytes) => write_media(bytes, warnings),
                None => {
                    warnings.push(format!(
                        "remote image could not be fetched for LaTeX export: {url}"
                    ));
                    None
                }
            }
        } else if crate::images::is_data_url(url) {
            match crate::images::decode_data_url(url) {
                Some(bytes) => write_media(&bytes, warnings),
                None => {
                    warnings.push(
                        "data: image could not be decoded for LaTeX export".to_string(),
                    );
                    None
                }
            }
        } else {
            // Local file: resolve like the GUI/PDF (percent-decoding,
            // typora-root-url), then reference it relative to the
            // .tex when the path is LaTeX-safe, else copy it.
            let path = crate::images::ImageCache::resolve(
                doc_dir,
                parsed.front_matter.root_url.as_deref(),
                url,
            );
            match path {
                Some(path) if path.is_file() && !valid_pandoc_image_file(&path, true) => {
                    warnings.push(format!(
                        "not an image, not included in LaTeX export: {url}"
                    ));
                    None
                }
                Some(path) if path.is_file() => {
                    let abs = absolutize(&path);
                    let rel = relative_path(&out_dir, &abs);
                    // LaTeX-special characters in a path (% $ & _
                    // { } ~ ^ # \\ and friends) break
                    // \includegraphics even when ASCII: only a
                    // conservative alphabet stays a direct
                    // reference, everything else is copied to the
                    // media folder under a generated name.
                    let safe = rel.as_deref().is_some_and(|r| {
                        r.chars().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '+')
                        })
                    });
                    let is_svg = abs
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
                    if safe && !is_svg {
                        rel
                    } else {
                        match std::fs::read(&abs) {
                            Ok(bytes) => write_media(&bytes, warnings),
                            Err(e) => {
                                warnings.push(format!(
                                    "cannot read image {} for LaTeX export: {e}",
                                    abs.display()
                                ));
                                None
                            }
                        }
                    }
                }
                _ => {
                    warnings.push(format!(
                        "image not found for LaTeX export: {url}"
                    ));
                    None
                }
            }
        };
        mapping.insert(url.clone(), resolved);
    }

    fn rewrite(value: &mut serde_json::Value, mapping: &std::collections::HashMap<String, Option<String>>) {
        use serde_json::Value;
        match value {
            Value::Array(items) => items.iter_mut().for_each(|v| rewrite(v, mapping)),
            Value::Object(map) => {
                if map.get("t").and_then(|t| t.as_str()) == Some("Image") {
                    let url = map
                        .get("c")
                        .and_then(|c| c.get(2))
                        .and_then(|t| t.get(0))
                        .and_then(|u| u.as_str())
                        .map(|s| s.to_string());
                    if let Some(url) = url {
                        match mapping.get(&url) {
                            Some(Some(new_target)) => {
                                if let Some(slot) = map
                                    .get_mut("c")
                                    .and_then(|c| c.get_mut(2))
                                    .and_then(|t| t.get_mut(0))
                                {
                                    *slot = Value::String(new_target.clone());
                                }
                            }
                            Some(None) => {
                                // Placeholder: visible, compilable.
                                let alt: String = map
                                    .get("c")
                                    .and_then(|c| c.get(1))
                                    .and_then(|a| a.as_array())
                                    .map(|inlines| {
                                        inlines
                                            .iter()
                                            .filter_map(|i| {
                                                i.get("c").and_then(|c| c.as_str())
                                            })
                                            .collect::<Vec<_>>()
                                            .join(" ")
                                    })
                                    .unwrap_or_default();
                                let label = if alt.trim().is_empty() {
                                    "[image]".to_string()
                                } else {
                                    format!("[image: {}]", alt.trim())
                                };
                                *map = serde_json::json!({
                                    "t": "RawInline",
                                    "c": ["latex", format!(
                                        "\\textit{{{}}}",
                                        escape_latex_text(&label)
                                    )]
                                })
                                .as_object()
                                .cloned()
                                .unwrap_or_default();
                                return;
                            }
                            None => {}
                        }
                    }
                }
                map.values_mut().for_each(|v| rewrite(v, mapping));
            }
            _ => {}
        }
    }
    rewrite(json, &mapping);
}

// --- Minimal zip rewrite (ODT style injection, docx updateFields) ---

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *slot = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

struct ZipEntry {
    name: String,
    data: Vec<u8>,
}

/// Read all entries of a zip file (stored or deflated). Malformed
/// input is an error, never a panic; ZIP64 containers are
/// reported as unsupported instead of being silently misread.
fn read_zip(path: &Path) -> Result<Vec<ZipEntry>, String> {
    use std::io::Read as _;
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    // End of central directory: scan back for the signature. The
    // record is 22 bytes plus an optional comment; a signature
    // without room for the fixed part is not a zip.
    let eocd = bytes
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .filter(|at| at + 22 <= bytes.len())
        .ok_or("not a zip file")?;
    let u16le = |o: usize| -> Result<usize, String> {
        bytes
            .get(o..o + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
            .ok_or_else(|| "corrupt zip: truncated field".to_string())
    };
    let u32le = |o: usize| -> Result<usize, String> {
        bytes
            .get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
            .ok_or_else(|| "corrupt zip: truncated field".to_string())
    };
    let count = u16le(eocd + 10)?;
    let central_size = u32le(eocd + 12)?;
    let mut pos = u32le(eocd + 16)?;
    if count == 0xFFFF || central_size == 0xFFFF_FFFF || pos == 0xFFFF_FFFF {
        return Err("ZIP64 container not supported for post-processing".to_string());
    }
    if pos.checked_add(central_size).is_none_or(|end| end > bytes.len()) {
        return Err("corrupt zip central directory".to_string());
    }
    // Total decompressed cap: post-processing rewrites small XML
    // entries; a zip bomb must not exhaust memory.
    const MAX_TOTAL_UNCOMPRESSED: usize = 512 * 1024 * 1024;
    let mut total_uncompressed = 0usize;
    let mut entries = Vec::new();
    for _ in 0..count {
        if bytes.get(pos..pos + 4) != Some(b"PK\x01\x02".as_slice()) {
            return Err("corrupt zip central directory".to_string());
        }
        let method = u16le(pos + 10)?;
        let comp_size = u32le(pos + 20)?;
        let uncomp_size = u32le(pos + 24)?;
        let name_len = u16le(pos + 28)?;
        let extra_len = u16le(pos + 30)?;
        let comment_len = u16le(pos + 32)?;
        let local_off = u32le(pos + 42)?;
        if comp_size == 0xFFFF_FFFF || uncomp_size == 0xFFFF_FFFF || local_off == 0xFFFF_FFFF {
            return Err("ZIP64 container not supported for post-processing".to_string());
        }
        total_uncompressed = total_uncompressed
            .checked_add(uncomp_size)
            .filter(|t| *t <= MAX_TOTAL_UNCOMPRESSED)
            .ok_or("zip entries too large for post-processing")?;
        let name_bytes = bytes
            .get(pos + 46..pos + 46 + name_len)
            .ok_or("corrupt zip entry name")?;
        // Entry names are UTF-8 (flag 0x800) in everything Pandoc
        // writes; lossy-decoding a non-UTF-8 name would rename
        // the entry on rewrite, so refuse instead.
        let name = String::from_utf8(name_bytes.to_vec())
            .map_err(|_| "zip entry name is not valid UTF-8".to_string())?;
        // Local header: data follows its name/extra fields.
        if bytes.get(local_off..local_off + 4) != Some(b"PK\x03\x04".as_slice()) {
            return Err("corrupt zip local header".to_string());
        }
        let lname_len = u16le(local_off + 26)?;
        let lextra_len = u16le(local_off + 28)?;
        let data_start = local_off
            .checked_add(30 + lname_len + lextra_len)
            .ok_or("corrupt zip local header")?;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or("truncated zip entry")?;
        let comp = bytes
            .get(data_start..data_end)
            .ok_or("truncated zip entry")?;
        let data = match method {
            0 => {
                if comp.len() != uncomp_size {
                    return Err("corrupt zip entry size".to_string());
                }
                comp.to_vec()
            }
            8 => {
                let mut out = Vec::new();
                flate2::read::DeflateDecoder::new(comp)
                    .take(uncomp_size as u64 + 1)
                    .read_to_end(&mut out)
                    .map_err(|e| format!("zip inflate failed: {e}"))?;
                if out.len() != uncomp_size {
                    return Err("corrupt zip entry size".to_string());
                }
                out
            }
            _ => return Err(format!("unsupported zip method {method}")),
        };
        entries.push(ZipEntry { name, data });
        pos = pos
            .checked_add(46 + name_len + extra_len + comment_len)
            .ok_or("corrupt zip central directory")?;
    }
    Ok(entries)
}

/// Write entries as a zip (`mimetype` first and stored, per ODF;
/// the rest deflated), atomically: a failure mid-write never
/// leaves a truncated container behind. Anything that would need
/// ZIP64 (entry count/size/offset past the classic limits) is an
/// error instead of a silently corrupt file.
fn write_zip(path: &Path, entries: &[ZipEntry]) -> Result<(), String> {
    use std::io::Write as _;
    if entries.len() >= 0xFFFF {
        return Err("too many zip entries for post-processing (ZIP64 required)".to_string());
    }
    let mut ordered: Vec<&ZipEntry> = entries.iter().collect();
    ordered.sort_by_key(|e| if e.name == "mimetype" { 0 } else { 1 });
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for entry in &ordered {
        if entry.name.len() >= 0xFFFF {
            return Err(format!("zip entry name too long: {}", entry.name));
        }
        let stored = entry.name == "mimetype";
        let (method, comp): (u16, Vec<u8>) = if stored {
            (0, entry.data.clone())
        } else {
            let mut enc =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(&entry.data).map_err(|e| e.to_string())?;
            (8, enc.finish().map_err(|e| e.to_string())?)
        };
        if comp.len() >= 0xFFFF_FFFF || entry.data.len() >= 0xFFFF_FFFF || out.len() >= 0xFFFF_FFFF {
            return Err("zip entry too large for post-processing (ZIP64 required)".to_string());
        }
        let crc = crc32(&entry.data);
        let local_off = out.len() as u32;
        let name = entry.name.as_bytes();
        let push16 = |v: u16, buf: &mut Vec<u8>| buf.extend_from_slice(&v.to_le_bytes());
        let push32 = |v: u32, buf: &mut Vec<u8>| buf.extend_from_slice(&v.to_le_bytes());
        // DOS date 1980-01-01 (the earliest representable): a zero
        // month/day is invalid and strict unzip tools reject it.
        const DOS_DATE: u16 = (1 << 5) | 1;
        out.extend_from_slice(b"PK\x03\x04");
        push16(20, &mut out);
        push16(0x800, &mut out); // UTF-8 names
        push16(method, &mut out);
        push16(0, &mut out); // mod time
        push16(DOS_DATE, &mut out);
        push32(crc, &mut out);
        push32(comp.len() as u32, &mut out);
        push32(entry.data.len() as u32, &mut out);
        push16(name.len() as u16, &mut out);
        push16(0, &mut out);
        out.extend_from_slice(name);
        out.extend_from_slice(&comp);

        central.extend_from_slice(b"PK\x01\x02");
        push16(20, &mut central);
        push16(20, &mut central);
        push16(0x800, &mut central);
        push16(method, &mut central);
        push16(0, &mut central);
        push16(DOS_DATE, &mut central);
        push32(crc, &mut central);
        push32(comp.len() as u32, &mut central);
        push32(entry.data.len() as u32, &mut central);
        push16(name.len() as u16, &mut central);
        push16(0, &mut central);
        push16(0, &mut central);
        push16(0, &mut central);
        push16(0, &mut central);
        push32(0, &mut central);
        push32(local_off, &mut central);
        central.extend_from_slice(name);
    }
    if out.len() >= 0xFFFF_FFFF || central.len() >= 0xFFFF_FFFF {
        return Err("zip container too large for post-processing (ZIP64 required)".to_string());
    }
    let central_off = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(ordered.len() as u16).to_le_bytes());
    out.extend_from_slice(&(ordered.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&central_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    crate::util::write_atomic(path, &out).map_err(|e| e.to_string())
}

/// Transform one text entry inside a zip container in place.
/// `Ok(true)` when the entry changed.
fn rewrite_zip_text_entry(
    path: &Path,
    entry_name: &str,
    transform: impl Fn(&str) -> Option<String>,
) -> Result<bool, String> {
    let mut entries = read_zip(path)?;
    let Some(entry) = entries.iter_mut().find(|e| e.name == entry_name) else {
        return Ok(false);
    };
    // Strict UTF-8: lossy decoding would rewrite invalid bytes
    // as U+FFFD and pollute the entry on the way back out.
    let text = String::from_utf8(entry.data.clone())
        .map_err(|_| format!("zip entry {entry_name} is not valid UTF-8"))?;
    let Some(new_text) = transform(&text) else {
        return Ok(false);
    };
    if new_text == text {
        return Ok(false);
    }
    entry.data = new_text.into_bytes();
    write_zip(path, &entries)?;
    Ok(true)
}

/// ODT highlight: define the `OpenMDHighlight` automatic style the
/// raw spans reference (Pandoc writes the spans, the style
/// definition is ours to inject).
fn odt_inject_highlight_style(path: &Path) -> Result<bool, String> {
    rewrite_zip_text_entry(path, "content.xml", |xml| {
        if !xml.contains("OpenMDHighlight")
            || xml.contains("style:name=\"OpenMDHighlight\"")
        {
            return None;
        }
        let style = "<style:style style:name=\"OpenMDHighlight\" style:family=\"text\">\
                     <style:text-properties fo:background-color=\"#ffff00\"/>\
                     </style:style>";
        if let Some(at) = xml.find("</office:automatic-styles>") {
            let mut out = xml.to_string();
            out.insert_str(at, style);
            Some(out)
        } else if let Some(at) = xml.find("<office:body>") {
            let mut out = xml.to_string();
            out.insert_str(
                at,
                &format!("<office:automatic-styles>{style}</office:automatic-styles>"),
            );
            Some(out)
        } else {
            None
        }
    })
}

/// docx TOC field: ask Word to update fields on open so the TOC
/// (and PAGEREF page numbers) refresh without manual intervention.
fn docx_enable_update_fields(path: &Path) -> Result<bool, String> {
    rewrite_zip_text_entry(path, "word/settings.xml", |xml| {
        if xml.contains("updateFields") {
            return None;
        }
        let at = xml.rfind("</w:settings>")?;
        let mut out = xml.to_string();
        out.insert_str(at, "<w:updateFields w:val=\"true\"/>");
        Some(out)
    })
}

/// RTF highlight: replace the `\highlightOPENMDHL` placeholder with
/// the colour-table index of yellow, adding yellow to the table
/// when Pandoc's table does not already contain it.
fn rtf_resolve_highlight(path: &Path) -> Result<bool, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    if !text.contains("\\highlightOPENMDHL") {
        return Ok(false);
    }
    let (text, index) = match text.find("{\\colortbl") {
        Some(start) => {
            let Some(rel_end) = text[start..].find('}') else {
                return Ok(false);
            };
            let end = start + rel_end;
            let table = &text[start..end];
            // Entries: index 0 is the text before the first ';'
            // (usually empty = automatic colour).
            let entries: Vec<&str> = table.split(';').collect();
            let yellow = entries.iter().position(|e| {
                let e = e.replace([' ', '\n', '\r'], "");
                e.contains("\\red255\\green255\\blue0")
            });
            match yellow {
                Some(idx) => (text.clone(), idx),
                None => {
                    // New entry goes before the closing brace; its
                    // index is the number of ';' already present.
                    let idx = table.matches(';').count();
                    let mut out = text.clone();
                    out.insert_str(end, "\\red255\\green255\\blue0;");
                    (out, idx)
                }
            }
        }
        None => {
            // No colour table: insert one after the first line.
            let at = text.find('\n').map(|i| i + 1).unwrap_or(text.len());
            let mut out = text.clone();
            out.insert_str(at, "{\\colortbl;\\red255\\green255\\blue0;}\n");
            (out, 1)
        }
    };
    let text = text.replace("\\highlightOPENMDHL", &format!("\\highlight{index}"));
    crate::util::write_atomic(path, text.as_bytes()).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Pick the Pandoc reader for an import file from its extension.
pub fn reader_for_extension(ext: &str) -> Option<&'static str> {
    let ext = ext.to_ascii_lowercase();
    for (_, exts, reader) in IMPORT_FORMATS {
        if exts.contains(&ext.as_str()) {
            return Some(reader);
        }
    }
    None
}

/// Import `path` to Markdown: `pandoc -f <reader> -t gfm --wrap=none`.
/// Returns the converted Markdown text plus Pandoc's stderr warning
/// lines (same contract as [`export_via_pandoc`], so the UI can
/// surface e.g. an image Pandoc dropped instead of hiding it).
///
/// For container formats (docx/epub) embedded images are extracted
/// with `--extract-media` into `<target_dir>/assets/` — next to
/// where the imported `.md` will live — and the Markdown is
/// rewritten to reference them (`![alt](assets/<stem>-rId20.png)
/// {width=192}`), so the result displays in Preview/PDF instead of
/// pointing at a `media/…` path that was never written. Extracted
/// names are prefixed with the source stem; a name collision with
/// different bytes gets a `-1`, `-2`, … suffix, while re-importing
/// the same image reuses the existing file. `target_dir` defaults
/// to the source file's directory. Documents without images create
/// no `assets/` directory and import exactly as before.
pub fn import_via_pandoc(
    path: &Path,
    target_dir: Option<&Path>,
) -> Result<(String, Vec<String>), String> {
    let exe = find_pandoc().ok_or_else(|| "Pandoc is not installed".to_string())?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_string();
    let reader = reader_for_extension(&ext)
        .ok_or_else(|| format!("Unsupported file type for import: .{}", ext))?;
    let target = target_dir
        .map(absolutize)
        .or_else(|| {
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(absolutize)
        })
        .unwrap_or_else(|| absolutize(Path::new(".")));
    let file_label = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    // Container formats carry their images inside the file; without
    // --extract-media Pandoc emits media/… references to files it
    // never writes, so every imported image is a broken link.
    let extract_media = matches!(reader, "docx" | "epub");
    let staging = if extract_media {
        std::fs::create_dir_all(&target).map_err(|e| {
            format!(
                "Pandoc import failed for \"{file_label}\": cannot create {}: {e}",
                target.display()
            )
        })?;
        let dir = target.join(format!(".openmd-pandoc-import-{}", unique_suffix()));
        std::fs::create_dir_all(&dir).map_err(|e| {
            format!(
                "Pandoc import failed for \"{file_label}\": cannot create {}: {e}",
                dir.display()
            )
        })?;
        Some(dir)
    } else {
        None
    };
    let mut cmd = Command::new(exe);
    cmd.arg("-f")
        .arg(reader)
        .arg("-t")
        .arg("gfm")
        .arg("--wrap=none")
        // Standalone: metadata (title/author/date/tags from epub
        // or docx core properties) comes back as YAML front
        // matter instead of being dropped.
        .arg("--standalone");
    if let Some(dir) = &staging {
        cmd.arg(format!("--extract-media={}", dir.display()));
    }
    cmd.arg(absolutize(path));
    if target.is_dir() {
        cmd.current_dir(&target);
    }
    apply_utf8_locale(&mut cmd);
    let output = cmd.output();
    let cleanup = |staging: &Option<PathBuf>| {
        if let Some(dir) = staging {
            let _ = std::fs::remove_dir_all(dir);
        }
    };
    let output = match output {
        Ok(output) => output,
        Err(e) => {
            cleanup(&staging);
            return Err(format!(
                "Pandoc import failed for \"{file_label}\" ({reader}): cannot run pandoc: {e}"
            ));
        }
    };
    if !output.status.success() {
        cleanup(&staging);
        let err = String::from_utf8_lossy(&output.stderr);
        let err = err.trim();
        return Err(if err.is_empty() {
            format!(
                "Pandoc import failed for \"{file_label}\" ({reader}): pandoc exited with status {}",
                output.status
            )
        } else {
            format!("Pandoc import failed for \"{file_label}\" ({reader}): {err}")
        });
    }
    let warnings = stderr_warning_lines(&output.stderr);
    let md = match String::from_utf8(output.stdout) {
        Ok(md) => md,
        Err(e) => {
            cleanup(&staging);
            return Err(format!(
                "Pandoc import failed for \"{file_label}\" ({reader}): pandoc returned non-UTF-8 output: {e}"
            ));
        }
    };
    let media = match &staging {
        Some(dir) => {
            let stem = path
                .file_stem()
                .map(|s| sanitize_media_stem(&s.to_string_lossy()))
                .unwrap_or_default();
            match relocate_extracted_media(dir, &target, &stem) {
                Ok(media) => media,
                Err(e) => {
                    cleanup(&staging);
                    return Err(format!(
                        "Pandoc import failed for \"{file_label}\" ({reader}): {e}"
                    ));
                }
            }
        }
        None => std::collections::HashMap::new(),
    };
    cleanup(&staging);
    Ok((postprocess_imported_markdown(&md, &media), warnings))
}

/// File-name-safe version of the source stem for prefixing
/// extracted media (`my report.docx` → `my report`, path-hostile
/// characters become `-`).
fn sanitize_media_stem(stem: &str) -> String {
    let cleaned: String = stem
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '-'
            } else {
                c
            }
        })
        .collect();
    cleaned.trim().trim_matches('.').chars().take(60).collect()
}

/// All files under `dir`, as paths relative to `dir`, sorted.
fn collect_files(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, base, out);
            } else if let Ok(rel) = path.strip_prefix(base) {
                out.push(rel.to_path_buf());
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn same_file_bytes(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if ma.len() != mb.len() {
        return false;
    }
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(ba), Ok(bb)) => ba == bb,
        _ => false,
    }
}

/// Move Pandoc's extracted media from the staging directory into
/// `<target>/assets/`, returning a map from every reference form
/// Pandoc may have emitted (absolute staging path, `media/<name>`,
/// bare `<name>`) to the final `assets/<name>` reference. No
/// extracted files → empty map and no `assets/` directory created.
fn relocate_extracted_media(
    staging: &Path,
    target: &Path,
    stem: &str,
) -> Result<std::collections::HashMap<String, String>, String> {
    let files = collect_files(staging);
    let mut map = std::collections::HashMap::new();
    if files.is_empty() {
        return Ok(map);
    }
    let assets = target.join("assets");
    crate::images::ensure_real_dir(&assets)
        .map_err(|e| format!("cannot create {}: {e}", assets.display()))?;
    for rel in &files {
        let Some(file_name) = rel.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let desired = if stem.is_empty() || file_name.starts_with(&format!("{stem}-")) {
            file_name.clone()
        } else {
            format!("{stem}-{file_name}")
        };
        let (stem_part, ext_part) = match desired.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
            _ => (desired.clone(), String::new()),
        };
        let source = staging.join(rel);
        let mut n = 0u32;
        let (final_name, reuse) = loop {
            let name = if n == 0 {
                desired.clone()
            } else {
                format!("{stem_part}-{n}{ext_part}")
            };
            let candidate = assets.join(&name);
            if std::fs::symlink_metadata(&candidate).is_err() {
                break (name, false);
            }
            // A symlinked candidate is a collision, never a
            // reuse/overwrite target.
            if std::fs::symlink_metadata(&candidate)
                .is_ok_and(|m| !m.file_type().is_symlink())
                && same_file_bytes(&source, &candidate)
            {
                break (name, true);
            }
            n += 1;
        };
        if !reuse {
            let dest = assets.join(&final_name);
            if std::fs::rename(&source, &dest).is_err() {
                std::fs::copy(&source, &dest)
                    .map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
                let _ = std::fs::remove_file(&source);
            }
        }
        let reference = format!("assets/{final_name}");
        map.insert(rel.to_string_lossy().replace('\\', "/"), reference.clone());
        map.insert(source.to_string_lossy().into_owned(), reference.clone());
        map.insert(file_name, reference);
    }
    Ok(map)
}

/// Resolve an image reference from Pandoc's output to the final
/// `assets/…` reference, tolerating `./` prefixes, absolute
/// staging paths and percent-encoding.
fn lookup_extracted_media(
    src: &str,
    media: &std::collections::HashMap<String, String>,
) -> Option<String> {
    if media.is_empty() {
        return None;
    }
    let decoded = percent_decode_str(src).unwrap_or_else(|| src.to_string());
    let trimmed = decoded.trim_start_matches("./");
    let mut candidates = vec![src.to_string(), decoded.clone(), trimmed.to_string()];
    if let Some(at) = trimmed.rfind("/media/") {
        candidates.push(trimmed[at + 1..].to_string());
    }
    if let Some(name) = trimmed.rsplit('/').next() {
        candidates.push(name.to_string());
    }
    candidates.iter().find_map(|c| media.get(c).cloned())
}

// ---------------------------------------------------------------------------
// Imported-Markdown post-processing
// ---------------------------------------------------------------------------
//
// Pandoc's gfm writer emits container-format images as raw HTML
// (`<img src="media/rId20.png" style="width:2in;height:1.5in"
// alt="…" />`, epub wraps them in <figure>/<figcaption>) plus a
// duplicate paragraph repeating the alt text. Our preview/PDF
// renderers understand Markdown images with `{width=N}`, not raw
// <img> blocks, so convert: raw <img> → ![alt](src){width=N},
// figure wrappers drop (a figcaption repeating the alt drops
// with them; an authored caption differing from the alt stays as
// a paragraph), the duplicate alt paragraph drops, and
// extracted-media references point at the relocated assets/ files
// with image_markdown's destination encoding. Literal code
// (fenced blocks and inline spans) is never rewritten.

/// Callout kind named by a class list (`callout note`, epub's
/// `note`, GitHub `markdown-alert-note`, …).
fn callout_kind_in_classes(classes: &[String]) -> Option<&'static str> {
    for c in classes {
        let c = c.to_ascii_lowercase();
        for kind in ["note", "tip", "important", "warning", "caution"] {
            if c == kind || c.ends_with(&format!("-{kind}")) || c.ends_with(&format!("_{kind}")) {
                // A bare `note` class is only a callout when the
                // element also looks alert-like or stands alone as
                // a div/section (checked by caller context); here
                // any exact kind class counts.
                return Some(match kind {
                    "note" => "NOTE",
                    "tip" => "TIP",
                    "important" => "IMPORTANT",
                    "warning" => "WARNING",
                    _ => "CAUTION",
                });
            }
        }
    }
    None
}

fn class_list(attrs: &[(String, String)]) -> Vec<String> {
    attr_value(attrs, "class")
        .unwrap_or("")
        .split_whitespace()
        .map(|s| s.to_string())
        .collect()
}

/// Find the matching close tag for an element opened at `open_end`
/// (just past its `>`), counting nested same-name elements.
/// Returns (inner_end, after_close).
fn matching_close(md: &str, name: &str, open_end: usize) -> Option<(usize, usize)> {
    // Single pass over '<' positions: searching separately for
    // the next open and next close rescans to the end of the
    // document for every nested element (quadratic on deeply
    // nested spans/divs).
    let bytes = md.as_bytes();
    let mut depth = 1usize;
    let mut pos = open_end;
    while pos < bytes.len() {
        let rel = md[pos..].find('<')?;
        let at = pos + rel;
        let rest = &md[at + 1..];
        let closing = rest.starts_with('/');
        let name_start = at + 1 + usize::from(closing);
        let tag_name = &md[name_start..];
        if tag_name.len() >= name.len()
            && tag_name[..name.len()].eq_ignore_ascii_case(name)
        {
            let after = bytes.get(name_start + name.len()).copied();
            if matches!(after, Some(b) if b.is_ascii_whitespace() || b == b'>' || b == b'/') {
                if closing {
                    depth -= 1;
                    if depth == 0 {
                        return Some((at, html_tag_end(md, at).unwrap_or(md.len())));
                    }
                } else {
                    // Self-closing nested elements do not nest.
                    let end = html_tag_end(md, at).unwrap_or(md.len());
                    if !md[at..end].trim_end().ends_with("/>") {
                        depth += 1;
                    }
                    pos = end;
                    continue;
                }
            }
        }
        pos = at + 1;
    }
    None
}

/// Convert a callout element's inner Markdown to a GitHub alert
/// blockquote, dropping the duplicated bold label paragraph our
/// own Pandoc export inserts.
fn callout_markdown_depth(kind: &str, inner: &str, depth: usize) -> String {
    let inner = normalize_imported_structure_depth(inner, depth + 1);
    let mut lines: Vec<&str> = inner.trim().lines().collect();
    // Drop leading **Note** / **WARNING** label line/paragraph.
    if let Some(first) = lines.first() {
        let t = first.trim().trim_matches('*').trim();
        if t.eq_ignore_ascii_case(kind) {
            lines.remove(0);
            while lines.first().is_some_and(|l| l.trim().is_empty()) {
                lines.remove(0);
            }
        }
    }
    let mut out = format!("> [!{kind}]\n");
    for line in lines {
        if line.trim().is_empty() {
            out.push_str(">\n");
        } else {
            out.push_str("> ");
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
    out
}

/// Strip epub/Pandoc structural residue and restore OpenMD
/// constructs on import:
/// - `<div class="section">`/`<section>`/generic div+span wrappers
///   drop, content kept;
/// - callout divs (our epub export: `div.callout.note`) become
///   `> [!NOTE]` alerts again;
/// - toc divs/navs become `[toc]` again;
/// - `<span class="mark">`/`<mark>` become `==highlight==`;
/// - heading/code/link attribute blocks (`{#id .class}`) drop.
/// Literal code (fenced/inline) is never rewritten.
fn normalize_imported_structure(md: &str) -> String {
    normalize_imported_structure_depth(md, 0)
}

/// Nesting cap for imported-structure normalisation: pathological
/// `<span><span>…` / callout nesting returns the inner text
/// as-is past this depth instead of recursing without bound.
const IMPORT_MAX_DEPTH: usize = 64;

fn normalize_imported_structure_depth(md: &str, depth: usize) -> String {
    if depth > IMPORT_MAX_DEPTH {
        return md.to_string();
    }
    // Fenced-div form first (Pandoc markdown writer): ::: {.callout .note}
    let md_owned;
    let md = if md.contains(":::") {
        md_owned = normalize_fenced_divs(md, depth);
        &md_owned
    } else {
        md
    };
    let protected = protected_code_ranges(md);
    let mut out = String::with_capacity(md.len());
    let mut pos = 0usize;
    while pos < md.len() {
        // Next tag-like '<'.
        let Some(rel) = md[pos..].find('<') else {
            out.push_str(&md[pos..]);
            break;
        };
        let at = pos + rel;
        if let Some(end) = protected_end(&protected, at) {
            out.push_str(&md[pos..end]);
            pos = end;
            continue;
        }
        // Parse tag name.
        let rest = &md[at + 1..];
        let closing = rest.starts_with('/');
        let name_start = at + 1 + usize::from(closing);
        let name: String = md[name_start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect::<String>()
            .to_ascii_lowercase();
        if name.is_empty() {
            out.push_str(&md[pos..at + 1]);
            pos = at + 1;
            continue;
        }
        let Some(tag_end) = html_tag_end(md, at) else {
            out.push_str(&md[pos..]);
            break;
        };
        let body = md[name_start + name.len()..tag_end - 1]
            .trim_end()
            .trim_end_matches('/');
        let attrs = parse_html_attrs(body);
        let classes = class_list(&attrs);
        let self_closing = md[at..tag_end].trim_end().ends_with("/>");
        match name.as_str() {
            "div" | "section" | "nav" | "article" | "main" | "header" | "footer" | "aside" => {
                out.push_str(&md[pos..at]);
                if closing || self_closing {
                    pos = tag_end;
                    continue;
                }
                // A bare `contents` class is ordinary prose
                // markup far more often than a TOC: only a nav
                // landmark (or an explicit toc class/id) counts,
                // otherwise real content would be replaced by
                // [toc] and lost.
                let is_toc = classes.iter().any(|c| {
                    matches!(c.to_ascii_lowercase().as_str(), "toc" | "table-of-contents")
                }) || (name == "nav"
                    && classes.iter().any(|c| c.eq_ignore_ascii_case("contents")))
                    || attr_value(&attrs, "id").is_some_and(|i| i.eq_ignore_ascii_case("toc"));
                if is_toc {
                    if let Some((_, after)) = matching_close(md, &name, tag_end) {
                        if !out.ends_with("\n\n") && !out.is_empty() { out.push_str("\n\n"); }
                        out.push_str("[toc]\n\n");
                        pos = after;
                        continue;
                    }
                }
                if let Some(kind) = callout_kind_in_classes(&classes) {
                    // Only treat as callout when explicitly marked
                    // as one: a lone class="note" is ordinary
                    // prose markup (footnote/sidebar notes), and
                    // converting it would rewrite the author's
                    // structure. Unmarked wrappers just drop.
                    let marked = classes.iter().any(|c| {
                        let c = c.to_ascii_lowercase();
                        c.contains("callout") || c.contains("alert")
                    });
                    if marked {
                        if let Some((inner_end, after)) = matching_close(md, &name, tag_end) {
                            if !out.ends_with("\n\n") && !out.is_empty() { out.push_str("\n\n"); }
                            out.push_str(&callout_markdown_depth(kind, &md[tag_end..inner_end], depth));
                            out.push('\n');
                            pos = after;
                            continue;
                        }
                    }
                }
                // Generic wrapper: drop the tag, keep content.
                pos = tag_end;
            }
            "span" | "mark" => {
                out.push_str(&md[pos..at]);
                if closing || self_closing {
                    pos = tag_end;
                    continue;
                }
                let is_mark = name == "mark"
                    || classes.iter().any(|c| c.eq_ignore_ascii_case("mark"));
                if let Some((inner_end, after)) = matching_close(md, &name, tag_end) {
                    let inner = normalize_imported_structure_depth(&md[tag_end..inner_end], depth + 1);
                    if is_mark && !inner.trim().is_empty() {
                        out.push_str("==");
                        out.push_str(inner.trim());
                        out.push_str("==");
                    } else {
                        out.push_str(&inner);
                    }
                    pos = after;
                } else {
                    pos = tag_end;
                }
            }
            "a" if !closing && attr_value(&attrs, "href").is_none() => {
                // Anchor-only <a id="..."></a> residue: drop.
                out.push_str(&md[pos..at]);
                pos = tag_end;
            }
            _ => {
                out.push_str(&md[pos..tag_end]);
                pos = tag_end;
            }
        }
    }
    strip_attr_blocks(&out)
}

/// `::: {.callout .note}` … `:::` and `::: toc` fenced divs.
fn normalize_fenced_divs(md: &str, depth: usize) -> String {
    // A ::: sample inside a code fence is literal text, not a
    // fenced div: never start (or close) a div on a protected line.
    let protected = protected_code_ranges(md);
    let mut line_offsets = Vec::new();
    {
        let mut offset = 0usize;
        for line in md.split_inclusive('\n') {
            line_offsets.push(offset);
            offset += line.len();
        }
    }
    let line_in_code = |idx: usize| {
        line_offsets
            .get(idx)
            .is_some_and(|off| protected_end(&protected, *off).is_some())
    };
    let mut out = String::with_capacity(md.len());
    let lines: Vec<&str> = md.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if !line_in_code(i) {
            if let Some(rest) = trimmed.strip_prefix(":::") {
            let rest = rest.trim().trim_start_matches('{').trim_end_matches('}');
            let classes: Vec<String> = rest
                .split_whitespace()
                .map(|c| c.trim_start_matches('.').to_string())
                .collect();
            // Find closing ::: at same nesting (simple: next bare :::),
            // skipping ::: lines inside code samples.
            let mut j = i + 1;
            let mut nest = 1usize;
            while j < lines.len() && nest <= IMPORT_MAX_DEPTH {
                if !line_in_code(j) {
                    let t = lines[j].trim();
                    if t.starts_with(":::") && t.len() > 3 {
                        nest += 1;
                    } else if t == ":::" {
                        nest -= 1;
                        if nest == 0 { break; }
                    }
                }
                j += 1;
            }
            if j < lines.len() && nest == 0 {
                let inner = lines[i + 1..j].join("\n");
                if classes.iter().any(|c| c.eq_ignore_ascii_case("toc")) {
                    out.push_str("[toc]\n\n");
                } else if let Some(kind) = callout_kind_in_classes(&classes) {
                    out.push_str(&callout_markdown_depth(kind, &inner, depth));
                    out.push('\n');
                } else {
                    out.push_str(&inner);
                    out.push_str("\n\n");
                }
                i = j + 1;
                continue;
            }
            }
        }
        out.push_str(line);
        out.push('\n');
        i += 1;
    }
    out
}

/// True when `inner` (between braces) is a Pandoc attribute
/// block: every whitespace-separated token is `#id`, `.class`,
/// or `key=value` / `key="value"`, with identifier characters.
/// Prose in braces (`# Title {draft notes}`, `[x](y){.5}`) is
/// body text and must never be stripped.
fn is_attr_block(inner: &str) -> bool {
    let ident = |t: &str| {
        !t.is_empty()
            && t.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
            && t.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_')
    };
    let mut any = false;
    for token in inner.split_whitespace() {
        any = true;
        if let Some(rest) = token.strip_prefix('#').or_else(|| token.strip_prefix('.')) {
            if !ident(rest) {
                return false;
            }
        } else if let Some((key, value)) = token.split_once('=') {
            let value = value.trim_matches(|c| c == '"' || c == '\'');
            if !ident(key) || value.is_empty() || value.contains(['{', '}']) {
                return false;
            }
        } else {
            return false;
        }
    }
    any
}

/// Drop Pandoc attribute blocks: heading `{#id .class}`, code fence
/// ```{.python} → ```python, link/image `){.class}`.
fn strip_attr_blocks(md: &str) -> String {
    let protected = protected_code_ranges(md);
    let mut out = String::with_capacity(md.len());
    let mut offset = 0usize;
    for line in md.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        // Inside a fenced code block: literal, never rewritten
        // (the fence lines themselves are handled below).
        let in_code = protected.iter().any(|(a, b)| line_start > *a && line_start < *b);
        if in_code {
            out.push_str(line);
            continue;
        }
        let content = line.trim_end_matches(['\n', '\r']);
        let nl = &line[content.len()..];
        let trimmed = content.trim_start();
        // Code fence with attribute info string.
        if (trimmed.starts_with("```") || trimmed.starts_with("~~~"))
            && trimmed.contains("{.")
            && trimmed
                .find('{')
                .zip(trimmed.rfind('}'))
                .is_some_and(|(o, c)| c > o && is_attr_block(&trimmed[o + 1..c]))
        {
            let fence_len = trimmed.bytes().take_while(|b| *b == b'`' || *b == b'~').count();
            let fence = &trimmed[..fence_len];
            let lang = trimmed[fence_len..]
                .split_whitespace()
                .find_map(|t| t.trim_start_matches('{').strip_prefix('.'))
                .unwrap_or("")
                .trim_end_matches('}');
            out.push_str(fence);
            out.push_str(lang);
            out.push_str(nl);
            continue;
        }
        // Heading trailing {#id .class} — only a real heading
        // (`#` + space) and only a real attribute block, so
        // `# Title {draft notes}` keeps its body text.
        let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
        if (1..=6).contains(&hashes)
            && trimmed[hashes..].starts_with([' ', '\t'])
        {
            if let Some(open) = content.rfind(" {") {
                let tail = content.trim_end();
                if tail.ends_with('}')
                    && is_attr_block(&tail[open + 2..tail.len() - 1])
                {
                    out.push_str(content[..open].trim_end());
                    out.push_str(nl);
                    continue;
                }
            }
        }
        out.push_str(line);
    }
    // Link/image attribute suffixes outside code: `){.class}`.
    let text = out;
    let protected = protected_code_ranges(&text);
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    while let Some(rel) = text[pos..].find("){") {
        let at = pos + rel;
        if protected_end(&protected, at).is_some() {
            out.push_str(&text[pos..at + 2]);
            pos = at + 2;
            continue;
        }
        if let Some(close) = text[at..].find('}') {
            let inner = &text[at + 2..at + close];
            if is_attr_block(inner) {
                out.push_str(&text[pos..at + 1]);
                pos = at + close + 1;
                continue;
            }
        }
        out.push_str(&text[pos..at + 2]);
        pos = at + 2;
    }
    out.push_str(&text[pos..]);
    out
}

fn postprocess_imported_markdown(
    md: &str,
    media: &std::collections::HashMap<String, String>,
) -> String {
    let text = normalize_imported_structure(md);
    let text = strip_figure_wrappers(&text);
    let text = convert_img_tags(&text, media);
    let text = rewrite_markdown_image_srcs(&text, media);
    drop_duplicate_alt_paragraphs(&text)
}

/// Case-insensitive substring search from byte offset `from`.
fn find_ci(haystack: &str, needle: &str, from: usize) -> Option<usize> {
    let hay = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || from + needle.len() > hay.len() {
        return None;
    }
    (from..=hay.len() - needle.len())
        .find(|&i| hay[i..i + needle.len()].eq_ignore_ascii_case(needle))
}

/// End of the HTML tag starting at `start` (index just past `>`),
/// respecting quoted attribute values.
fn html_tag_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = start;
    while i < bytes.len() {
        match (quote, bytes[i]) {
            (Some(q), b) if b == q => quote = None,
            (None, b'"') => quote = Some(b'"'),
            (None, b'\'') => quote = Some(b'\''),
            (None, b'>') => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    None
}

/// Byte ranges of `md` that are literal code — fenced blocks
/// (``` / ~~~) and inline code spans — where imported-HTML
/// post-processing must not touch anything: a code sample showing
/// `<img …>` or `<figure>` is the author's text, not markup to
/// convert (Pandoc's gfm writer preserves it literally).
fn protected_code_ranges(md: &str) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    // Fenced blocks, line by line.
    let mut fence: Option<(u8, usize, usize)> = None; // (char, len, start)
    let mut offset = 0usize;
    let mut prev_blank_or_start = true;
    let mut indented_start: Option<usize> = None;
    for line in md.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let indent = content.len() - content.trim_start_matches(' ').len();
        // Blockquote fences (`> ``` `) are code too.
        let mut rest = if indent <= 3 { &content[indent..] } else { "" };
        while let Some(after) = rest.strip_prefix('>') {
            rest = after.strip_prefix(' ').unwrap_or(after);
            let ind = rest.len() - rest.trim_start_matches(' ').len();
            if ind > 3 {
                rest = "";
                break;
            }
            rest = &rest[ind..];
        }
        // Indented code blocks: 4+ spaces after a blank line (or
        // at the start), continuing through indented/blank lines.
        if fence.is_none() {
            let indented = indent >= 4 && !content.trim().is_empty();
            if indented && (prev_blank_or_start || indented_start.is_some()) {
                if indented_start.is_none() {
                    indented_start = Some(offset);
                }
            } else if !content.trim().is_empty() {
                if let Some(start) = indented_start.take() {
                    ranges.push((start, offset));
                }
            }
        }
        prev_blank_or_start = content.trim().is_empty();
        let run = rest.bytes().take_while(|b| *b == b'`' || *b == b'~').count();
        let fence_char = rest.as_bytes().first().copied();
        match fence {
            None => {
                if run >= 3
                    && matches!(fence_char, Some(b'`') | Some(b'~'))
                    && rest[..run].bytes().all(|b| b == fence_char.unwrap())
                    // A backtick fence's info string cannot contain
                    // backticks (that would be inline code instead).
                    && !(fence_char == Some(b'`') && rest[run..].contains('`'))
                {
                    fence = Some((fence_char.unwrap(), run, offset));
                }
            }
            Some((ch, len, start)) => {
                if fence_char == Some(ch)
                    && run >= len
                    && rest[..run].bytes().all(|b| b == ch)
                    && rest[run..].trim().is_empty()
                {
                    ranges.push((start, offset + line.len()));
                    fence = None;
                }
            }
        }
        offset += line.len();
    }
    if let Some((_, _, start)) = fence {
        ranges.push((start, md.len()));
    }
    if let Some(start) = indented_start {
        ranges.push((start, md.len()));
    }
    // Inline code spans outside the fences: a run of N backticks
    // closed by a run of exactly N, within one paragraph.
    let bytes = md.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(&(_, end)) = ranges.iter().find(|(s, e)| i >= *s && i < *e) {
            i = end;
            continue;
        }
        if bytes[i] != b'`' || (i > 0 && bytes[i - 1] == b'\\') {
            i += 1;
            continue;
        }
        let run_start = i;
        while i < bytes.len() && bytes[i] == b'`' {
            i += 1;
        }
        let run_len = i - run_start;
        // Find the closing run of exactly the same length.
        let mut j = i;
        let mut close_end = None;
        while j < bytes.len() {
            if ranges.iter().any(|(s, e)| j >= *s && j < *e) {
                break;
            }
            if bytes[j] == b'\n' {
                // Blank line: the span cannot cross paragraphs.
                let after = md[j + 1..].trim_start_matches([' ', '\t']);
                if after.starts_with('\n') || after.is_empty() {
                    break;
                }
            }
            if bytes[j] == b'`' {
                let cs = j;
                while j < bytes.len() && bytes[j] == b'`' {
                    j += 1;
                }
                if j - cs == run_len {
                    close_end = Some(j);
                    break;
                }
            } else {
                j += 1;
            }
        }
        if let Some(end) = close_end {
            ranges.push((run_start, end));
            i = end;
        }
    }
    ranges.sort_unstable();
    ranges
}

/// End of the protected range containing `pos`, if any.
fn protected_end(ranges: &[(usize, usize)], pos: usize) -> Option<usize> {
    ranges
        .iter()
        .find(|(s, e)| pos >= *s && pos < *e)
        .map(|(_, e)| *e)
}

/// Normalised comparison form for alt/caption text: HTML tags
/// stripped, entities unescaped, whitespace collapsed.
fn normalize_caption_text(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        plain.push_str(&rest[..at]);
        match html_tag_end(rest, at) {
            Some(end) => rest = &rest[end..],
            None => {
                plain.push_str(&rest[at..]);
                rest = "";
                break;
            }
        }
    }
    plain.push_str(rest);
    // Markdown-escaped alt (`图 \[x\]`) compares equal to the plain
    // caption text (`图 [x]`).
    let plain = plain
        .replace("\\[", "[")
        .replace("\\]", "]")
        .replace("\\\\", "\\");
    unescape_xml(&plain)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Alt texts of images (`<img alt=…>` and `![alt](…)`) in a slice,
/// for deciding whether a figcaption merely repeats the alt.
fn image_alts_in(text: &str) -> Vec<String> {
    let mut alts = Vec::new();
    let mut pos = 0;
    while let Some(at) = find_ci(text, "<img", pos) {
        let Some(end) = html_tag_end(text, at) else { break };
        let body = text[at + 4..end - 1].trim_end().trim_end_matches('/');
        let attrs = parse_html_attrs(body);
        if let Some(alt) = attr_value(&attrs, "alt") {
            alts.push(normalize_caption_text(alt));
        }
        pos = end;
    }
    let mut pos = 0;
    while let Some(rel) = text[pos..].find("![") {
        let at = pos + rel;
        if let Some(close) = text[at + 2..].find("](") {
            alts.push(normalize_caption_text(&text[at + 2..at + 2 + close]));
            pos = at + 2 + close + 2;
        } else {
            break;
        }
    }
    alts
}

/// Remove `<figure…>`/`</figure>` wrappers (keeping their content).
/// A `<figcaption>` that merely repeats the figure image's alt text
/// is dropped with the wrapper; an authored caption that differs
/// from the alt is kept as its own paragraph — deleting it would
/// silently lose the author's words. Literal code (fenced/inline)
/// is never touched.
fn strip_figure_wrappers(md: &str) -> String {
    let protected = protected_code_ranges(md);
    let mut out = String::with_capacity(md.len());
    let mut pos = 0;
    loop {
        let next_fig = find_ci(md, "<figure", pos);
        let next_cap = find_ci(md, "<figcaption", pos);
        let next_close = find_ci(md, "</figure", pos);
        let next = [next_fig, next_cap, next_close]
            .into_iter()
            .flatten()
            .min();
        let Some(at) = next else {
            out.push_str(&md[pos..]);
            break;
        };
        if let Some(end) = protected_end(&protected, at) {
            // Literal code sample: copy it through untouched.
            out.push_str(&md[pos..end]);
            pos = end;
            continue;
        }
        out.push_str(&md[pos..at]);
        if Some(at) == next_cap {
            let open_end = html_tag_end(md, at).unwrap_or(md.len());
            let close = find_ci(md, "</figcaption", open_end);
            let (inner, end) = match close {
                Some(close) => (
                    &md[open_end..close],
                    html_tag_end(md, close).unwrap_or(md.len()),
                ),
                None => ("", open_end),
            };
            let caption = normalize_caption_text(inner);
            // Alts of the enclosing figure's image(s): search back
            // to the <figure> (or a bounded window) and forward to
            // </figure> in case the caption precedes the image.
            let back_from = md[..at]
                .rfind("<figure")
                .filter(|f| at - f < 8192)
                .filter(|f| {
                    // Not a figure that already closed before us.
                    md[..at].rfind("</figure").is_none_or(|c| c < *f)
                })
                .unwrap_or_else(|| at.saturating_sub(8192));
            let fwd_to = find_ci(md, "</figure", end)
                .filter(|f| f - end < 8192)
                .unwrap_or(end);
            let mut alts = image_alts_in(&md[back_from..at]);
            alts.extend(image_alts_in(&md[end..fwd_to]));
            if caption.is_empty() || alts.iter().any(|alt| *alt == caption) {
                // Duplicate of the alt text: drop it.
            } else {
                // Authored caption: keep it as its own paragraph.
                if !out.ends_with("\n\n") && !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(inner.trim());
                out.push_str("\n\n");
            }
            pos = end;
        } else {
            pos = html_tag_end(md, at).unwrap_or(md.len());
        }
    }
    out
}

/// Parse the attributes of an HTML tag body (the text between the
/// tag name and `>`, self-closing slash already stripped).
/// Names are lower-cased; values are entity-unescaped.
fn parse_html_attrs(body: &str) -> Vec<(String, String)> {
    let bytes = body.as_bytes();
    let mut attrs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = body[name_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let value_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                value = body[value_start..i].to_string();
                i = (i + 1).min(bytes.len());
            } else {
                let value_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                value = body[value_start..i].to_string();
            }
        }
        if !name.is_empty() {
            attrs.push((name, unescape_xml(&value)));
        }
    }
    attrs
}

fn attr_value<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

/// A CSS length in pixels at 96 dpi (`2in` → 192, `5cm` → 189,
/// `12pt` → 16, `300px`/bare `300` → 300). Percentages and
/// viewport units have no fixed pixel size → `None`.
fn css_length_px(value: &str) -> Option<u32> {
    let value = value.trim().trim_end_matches("!important").trim();
    let num_end = value
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(value.len());
    let number: f64 = value[..num_end].parse().ok()?;
    let px = match value[num_end..].trim() {
        "" | "px" => number,
        "in" => number * 96.0,
        "cm" => number * 96.0 / 2.54,
        "mm" => number * 96.0 / 25.4,
        "pt" => number * 96.0 / 72.0,
        "pc" => number * 16.0,
        _ => return None,
    };
    if px > 0.0 && px.is_finite() {
        Some(px.round() as u32)
    } else {
        None
    }
}

/// Display width of an imported `<img>`: `style="width:…"` wins,
/// then the `width` attribute.
fn img_width_px(attrs: &[(String, String)]) -> Option<u32> {
    if let Some(style) = attr_value(attrs, "style") {
        for decl in style.split(';') {
            if let Some((name, value)) = decl.split_once(':') {
                if name.trim().eq_ignore_ascii_case("width") {
                    if let Some(px) = css_length_px(value) {
                        return Some(px);
                    }
                }
            }
        }
    }
    attr_value(attrs, "width").and_then(css_length_px)
}

/// `![alt](src)`, or Typora's `<img … width="N" />` form when
/// a display width is known (R3 D-68; the invented `{width=N}`
/// is only still parsed, never written). Destination encoding is delegated to
/// [`openmd_markdown::image_markdown`] — the same rule inserted /
/// pasted images use — so a local path containing `#`, `?`, `%` or
/// spaces (e.g. assets extracted from `issue #3.docx`) is
/// percent-encoded inside an angle destination and round-trips
/// through the resolver instead of breaking at the fragment/query
/// split. Alt whitespace is collapsed first (Pandoc alt text can
/// span lines).
fn markdown_image(alt: &str, src: &str, width: Option<u32>) -> String {
    let alt: String = alt.split_whitespace().collect::<Vec<_>>().join(" ");
    let image = openmd_markdown::image_markdown(&alt, src);
    match width {
        Some(w) => {
            let esc = |t: &str| {
                t.replace('&', "&amp;")
                    .replace('"', "&quot;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
            };
            // Same destination encoding as Markdown form
            // (local `#`/`?`/`%` percent-encoded), minus the
            // angle brackets: a raw `#` in src would be read
            // back as a fragment and break the image.
            let dest = image_dest_markdown(src);
            let dest = dest
                .strip_prefix('<')
                .and_then(|d| d.strip_suffix('>'))
                .unwrap_or(&dest);
            format!(
                "<img src=\"{}\" alt=\"{}\" width=\"{w}\" />",
                esc(dest),
                esc(&alt)
            )
        }
        None => image,
    }
}

/// Just the destination part of [`openmd_markdown::image_markdown`]
/// output (`<assets/issue %233.png>` or a bare path), for rewriting
/// an existing image/reference destination in place.
fn image_dest_markdown(src: &str) -> String {
    let image = openmd_markdown::image_markdown("", src);
    image
        .strip_prefix("![](")
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap_or(src)
        .to_string()
}

/// Convert every raw `<img …>` tag to a Markdown image, pointing
/// extracted media at its relocated `assets/…` file.
fn convert_img_tags(md: &str, media: &std::collections::HashMap<String, String>) -> String {
    let protected = protected_code_ranges(md);
    let mut out = String::with_capacity(md.len());
    let mut pos = 0;
    while let Some(at) = find_ci(md, "<img", pos) {
        if let Some(end) = protected_end(&protected, at) {
            // Literal `<img>` in a code sample: leave it alone.
            out.push_str(&md[pos..end]);
            pos = end;
            continue;
        }
        // "<image…" or "<imgfoo" is not an img tag.
        let after = md.as_bytes().get(at + 4).copied();
        if !matches!(after, Some(b) if b.is_ascii_whitespace() || b == b'/' || b == b'>') {
            out.push_str(&md[pos..at + 4]);
            pos = at + 4;
            continue;
        }
        let Some(end) = html_tag_end(md, at) else {
            break;
        };
        let body = md[at + 4..end - 1].trim_end().trim_end_matches('/');
        let attrs = parse_html_attrs(body);
        let Some(src) = attr_value(&attrs, "src").filter(|s| !s.trim().is_empty()) else {
            out.push_str(&md[pos..end]);
            pos = end;
            continue;
        };
        out.push_str(&md[pos..at]);
        let src = lookup_extracted_media(src, media).unwrap_or_else(|| src.to_string());
        let alt = attr_value(&attrs, "alt").unwrap_or("");
        out.push_str(&markdown_image(alt, &src, img_width_px(&attrs)));
        pos = end;
    }
    out.push_str(&md[pos..]);
    out
}

/// Rewrite Markdown-form image destinations (and reference
/// definitions) that point at extracted media to their relocated
/// `assets/…` files. Other images are left byte-identical.
fn rewrite_markdown_image_srcs(
    md: &str,
    media: &std::collections::HashMap<String, String>,
) -> String {
    if media.is_empty() {
        return md.to_string();
    }
    let protected = protected_code_ranges(md);
    let mut out = String::with_capacity(md.len());
    let mut pos = 0;
    while let Some(rel) = md[pos..].find("![") {
        let at = pos + rel;
        if let Some(end) = protected_end(&protected, at) {
            out.push_str(&md[pos..end]);
            pos = end;
            continue;
        }
        // Find the closing ]( honouring escaped brackets in alt.
        let bytes = md.as_bytes();
        let mut i = at + 2;
        let mut dest_start = None;
        while i + 1 < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b']' && bytes[i + 1] == b'(' {
                dest_start = Some(i + 2);
                break;
            }
            if bytes[i] == b'\n' {
                break;
            }
            i += 1;
        }
        let Some(dest_start) = dest_start else {
            out.push_str(&md[pos..at + 2]);
            pos = at + 2;
            continue;
        };
        // Destination: <…> or bare up to whitespace / ')'.
        let (src, src_end) = if md[dest_start..].starts_with('<') {
            match md[dest_start..].find('>') {
                Some(rel_end) => (
                    &md[dest_start + 1..dest_start + rel_end],
                    dest_start + rel_end + 1,
                ),
                None => {
                    out.push_str(&md[pos..at + 2]);
                    pos = at + 2;
                    continue;
                }
            }
        } else {
            let mut end = dest_start;
            while end < bytes.len()
                && !bytes[end].is_ascii_whitespace()
                && bytes[end] != b')'
            {
                end += 1;
            }
            (&md[dest_start..end], end)
        };
        match lookup_extracted_media(src, media) {
            Some(reference) => {
                out.push_str(&md[pos..dest_start]);
                // Same encoding rule as inserted images: `#`/`?`/`%`
                // in the extracted name must not reach the resolver
                // raw (fragment/query stripping would break it).
                out.push_str(&image_dest_markdown(&reference));
                pos = src_end;
            }
            None => {
                out.push_str(&md[pos..src_end]);
                pos = src_end;
            }
        }
    }
    out.push_str(&md[pos..]);
    // Reference definitions: `[id]: media/x.png` (never inside code).
    let protected = protected_code_ranges(&out);
    let mut result = String::with_capacity(out.len());
    let mut offset = 0usize;
    for line in out.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let newline = &line[content.len()..];
        let trimmed = content.trim_start();
        let mut rewritten = None;
        if protected_end(&protected, offset).is_none() && trimmed.starts_with('[') {
            if let Some((label, rest)) = trimmed.split_once("]:") {
                let rest = rest.trim_start();
                let dest_end = rest
                    .find(|c: char| c.is_whitespace())
                    .unwrap_or(rest.len());
                let dest = rest[..dest_end].trim_matches(|c| c == '<' || c == '>');
                if let Some(reference) = lookup_extracted_media(dest, media) {
                    let indent = &content[..content.len() - trimmed.len()];
                    rewritten = Some(format!(
                        "{indent}{label}]: {}{}",
                        image_dest_markdown(&reference),
                        &rest[dest_end..]
                    ));
                }
            }
        }
        result.push_str(rewritten.as_deref().unwrap_or(content));
        result.push_str(newline);
        offset += line.len();
    }
    result
}

/// Drop the duplicate alt-text paragraph Pandoc emits after a
/// container-format image: a lone `![alt](assets/…)` line followed
/// (blank lines aside) by a paragraph that is exactly the alt
/// text. Only our relocated `assets/` images are considered, so
/// authored captions elsewhere survive.
fn drop_duplicate_alt_paragraphs(md: &str) -> String {
    let lines: Vec<&str> = md.lines().collect();
    // Line start offsets, to keep code samples out of this too.
    let protected = protected_code_ranges(md);
    let mut line_offsets = Vec::with_capacity(lines.len());
    let mut offset = 0usize;
    for line in md.split_inclusive('\n') {
        line_offsets.push(offset);
        offset += line.len();
    }
    let in_code = |idx: usize| {
        line_offsets
            .get(idx)
            .is_some_and(|off| protected_end(&protected, *off).is_some())
    };
    let mut drop = vec![false; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        if in_code(i) {
            continue;
        }
        let Some(alt) = lone_assets_image_alt(line.trim()) else {
            continue;
        };
        if alt.is_empty() {
            continue;
        }
        let mut j = i + 1;
        while j < lines.len() && lines[j].trim().is_empty() {
            j += 1;
        }
        if j < lines.len()
            && !in_code(j)
            && lines[j].trim() == alt
            && (j + 1 == lines.len() || lines[j + 1].trim().is_empty())
        {
            drop[j] = true;
        }
    }
    if !drop.iter().any(|d| *d) {
        return md.to_string();
    }
    let out: Vec<&str> = lines
        .iter()
        .enumerate()
        .filter(|(i, _)| !drop[*i])
        .map(|(_, l)| *l)
        .collect();
    let mut text = out.join("\n");
    if md.ends_with('\n') {
        text.push('\n');
    }
    // The removed paragraph leaves doubled blank lines; collapse
    // runs of 3+ newlines back to a single blank line.
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    text
}

/// The alt text when `line` is exactly one Markdown image pointing
/// at `assets/…` (optional `{width=N}`), else `None`.
fn lone_assets_image_alt(line: &str) -> Option<String> {
    if let Some(tag) = line.strip_prefix("<img ") {
        let attrs = parse_html_attrs(tag);
        let src = attr_value(&attrs, "src")?;
        if !src.starts_with("assets/") {
            return None;
        }
        return Some(attr_value(&attrs, "alt").unwrap_or_default().to_string());
    }
    let rest = line.strip_prefix("![")?;
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b']' && bytes[i + 1] == b'(' {
            break;
        }
        i += 1;
    }
    if i + 1 >= bytes.len() {
        return None;
    }
    let alt = &rest[..i];
    let after = &rest[i + 2..];
    // Angle destinations (`<assets/issue %233 (1).png>`, the form
    // image_markdown emits for `#`/`%`/space names) may contain
    // `)` — find the closing `>)`, not the first `)`.
    let (dest, dest_end) = if let Some(angle) = after.strip_prefix('<') {
        let gt = angle.find('>')?;
        if !angle[gt + 1..].starts_with(')') {
            return None;
        }
        (&angle[..gt], gt + 2)
    } else {
        let end = after.find(')')?;
        (after[..end].trim(), end)
    };
    if !dest.starts_with("assets/") {
        return None;
    }
    let tail = after[dest_end + 1..].trim();
    if !tail.is_empty()
        && !(tail.starts_with("{width=") && tail.ends_with('}'))
    {
        return None;
    }
    Some(
        alt.replace("\\[", "[")
            .replace("\\]", "]")
            .replace("\\\\", "\\"),
    )
}

// ---------------------------------------------------------------------------
// Diagram SVG -> PNG rasterisation (no external rsvg-convert needed)
// ---------------------------------------------------------------------------
//
// Rasterisation goes through the full SVG renderer in `images.rs`
// (the same one GUI/PDF use): `<g transform>`, `<use>`, gradients,
// clip paths, inline styles and text with system-font fallback.
// The old diagram-only subset silently dropped unknown elements
// and `<g transform>`; it is gone. Rendering is 2x on white; on
// any failure the caller keeps the SVG image.

use base64::Engine as _;

/// Replace every `data:image/svg+xml;base64,...` Image target in the
/// Pandoc JSON with a rasterised PNG data URI, pinning the display
/// size to the SVG's own dimensions (the PNG is 2x for sharpness;
/// without width/height Pandoc would lay it out at 2x size in Word).
/// Images that fail to rasterise keep their SVG target.
fn rasterize_svg_images(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::Array(items) => {
            for item in items {
                rasterize_svg_images(item);
            }
        }
        Value::Object(map) => {
            if map.get("t").and_then(|t| t.as_str()) == Some("Image") {
                if let Some(c) = map.get_mut("c").and_then(|c| c.as_array_mut()) {
                    rasterize_image_node(c);
                }
            }
            for (_, v) in map.iter_mut() {
                rasterize_svg_images(v);
            }
        }
        _ => {}
    }
}

fn rasterize_image_node(c: &mut [serde_json::Value]) {
    use serde_json::Value;
    if c.len() < 3 {
        return;
    }
    let Some(url) = c[2]
        .as_array()
        .and_then(|t| t.first())
        .and_then(|u| u.as_str())
        .map(|s| s.to_string())
    else {
        return;
    };
    let Some(b64) = url.strip_prefix("data:image/svg+xml;base64,") else {
        return;
    };
    let Ok(svg_bytes) = base64::engine::general_purpose::STANDARD.decode(b64) else {
        return;
    };
    let Ok(svg) = String::from_utf8(svg_bytes) else {
        return;
    };
    let Some((png, w, h)) = svg_to_png(&svg) else {
        return;
    };
    let uri = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&png)
    );
    if let Some(target) = c[2].as_array_mut() {
        if let Some(slot) = target.first_mut() {
            *slot = Value::String(uri);
        }
    }
    // Pin display size (attr = [id, classes, [[key, value], ...]]),
    // preserving any existing id/classes/other key-values.
    if let Some(attr) = c[0].as_array_mut() {
        while attr.len() < 3 {
            attr.push(Value::Array(Vec::new()));
        }
        if let Some(kvs) = attr[2].as_array_mut() {
            kvs.retain(|kv| {
                !matches!(
                    kv.as_array()
                        .and_then(|p| p.first())
                        .and_then(|k| k.as_str()),
                    Some("width") | Some("height")
                )
            });
            kvs.push(serde_json::json!(["width", format!("{}px", fmt_dim(w))]));
            kvs.push(serde_json::json!(["height", format!("{}px", fmt_dim(h))]));
        }
    }
}

fn fmt_dim(v: f32) -> String {
    if (v - v.round()).abs() < 0.01 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.1}")
    }
}

/// Rasterise an SVG to PNG bytes at 2x on white, through the same
/// full SVG renderer the GUI/PDF use (`images::rasterize_svg`):
/// `<g transform>`, `<use>`, gradients, patterns, clip paths,
/// inline styles and text with font fallback all render, instead
/// of the old diagram-only subset that silently dropped unknown
/// elements. Returns `(png, svg_width, svg_height)`; `None` when
/// the SVG has no usable dimensions or encoding fails (the caller
/// then keeps the SVG image).
fn svg_to_png(svg: &str) -> Option<(Vec<u8>, f32, f32)> {
    let (w, h) = crate::images::svg_natural_size_bytes(svg.as_bytes())?;
    if w <= 0.0 || h <= 0.0 || !w.is_finite() || !h.is_finite() {
        return None;
    }
    // 2x for sharpness, capped per axis so a huge diagram cannot
    // OOM the export (the renderer additionally caps total pixels).
    let scale = 2.0f32.min(8192.0 / w).min(8192.0 / h);
    let target_w = ((w * scale).ceil() as u32).clamp(1, 8192);
    let raster = crate::images::rasterize_svg(svg.as_bytes(), Some(target_w))?;
    // Composite over white (diagram PNGs sit on the page; a
    // transparent background would turn black in some readers).
    let mut rgba = raster.rgba;
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3] as f32 / 255.0;
        for ch in 0..3 {
            px[ch] = (px[ch] as f32 * a + 255.0 * (1.0 - a)).round() as u8;
        }
        px[3] = 255;
    }
    let img = image::RgbaImage::from_raw(raster.width, raster.height, rgba)?;
    let mut png = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut png),
        image::ImageFormat::Png,
    )
    .ok()?;
    Some((png, w, h))
}


#[cfg(test)]
mod tests {
    use super::*;
    use openmd_markdown::Extensions;

    fn sample_doc() -> ParsedDoc {
        openmd_markdown::parse(
            "# Demo\n\nHello **world**.\n\n- [ ] todo\n- [x] done\n\n| A | B |\n| --- | ---: |\n| 1 | 2 |\n",
            &Extensions::default(),
        )
    }

    #[test]
    fn doc_has_images_detects_spans_diagrams_and_footnotes() {
        let ext = Extensions::default();
        assert!(!doc_has_images(&sample_doc()));
        let with_img = openmd_markdown::parse("text ![alt](pic.png) more\n", &ext);
        assert!(doc_has_images(&with_img));
        let in_table = openmd_markdown::parse(
            "| A |\n| --- |\n| ![x](y.png) |\n",
            &ext,
        );
        assert!(doc_has_images(&in_table));
        let in_footnote = openmd_markdown::parse(
            "ref[^1]\n\n[^1]: ![x](y.png)\n",
            &ext,
        );
        assert!(doc_has_images(&in_footnote));
        let diagram_ext = Extensions { diagrams: true, ..ext };
        let diagram = openmd_markdown::parse(
            "```mermaid\nflowchart TD\n A --> B\n```\n",
            &diagram_ext,
        );
        assert!(doc_has_images(&diagram));
    }

    #[test]
    fn pandoc_is_found_here() {
        // On this dev VM pandoc 3.1.3 is installed; elsewhere the test
        // below covers the missing case instead.
        if pandoc_available() {
            assert!(pandoc_version().unwrap().starts_with('3'));
        }
    }

    #[test]
    fn export_docx_and_latex_via_pandoc() {
        if !pandoc_available() {
            // Missing pandoc must fail with an install hint, not panic.
            let err = export_via_pandoc(
                &sample_doc(),
                "Demo",
                "docx",
                &std::env::temp_dir().join("openmd-no-pandoc.docx"),
                None,
            )
            .unwrap_err();
            assert!(err.contains("not installed"), "{}", err);
            return;
        }
        let dir = std::env::temp_dir().join("openmd-pandoc-test");
        std::fs::create_dir_all(&dir).unwrap();
        let docx = dir.join("out.docx");
        export_via_pandoc(&sample_doc(), "Demo", "docx", &docx, None).unwrap();
        assert!(docx.exists());
        assert!(std::fs::metadata(&docx).unwrap().len() > 1000);
        let tex = dir.join("out.tex");
        export_via_pandoc(&sample_doc(), "Demo", "latex", &tex, None).unwrap();
        let tex_text = std::fs::read_to_string(&tex).unwrap();
        assert!(tex_text.contains("\\section{Demo}"));
        assert!(tex_text.contains("\\textbf{world}"));
        let _ = std::fs::remove_file(&docx);
        let _ = std::fs::remove_file(&tex);
    }

    #[test]
    fn import_docx_roundtrip() {
        if !pandoc_available() {
            return;
        }
        let dir = std::env::temp_dir().join("openmd-pandoc-test");
        std::fs::create_dir_all(&dir).unwrap();
        let docx = dir.join("roundtrip.docx");
        export_via_pandoc(&sample_doc(), "Demo", "docx", &docx, None).unwrap();
        let md = import_via_pandoc(&docx, Some(&dir)).unwrap().0;
        assert!(md.contains("Demo"), "{}", md);
        assert!(md.contains("Hello"), "{}", md);
        assert!(md.contains("world"), "{}", md);
        let _ = std::fs::remove_file(&docx);
    }

    #[test]
    fn import_rejects_unknown_extension() {
        let err = import_via_pandoc(Path::new("file.xyz"), None)
            .unwrap_err();
        // Pandoc missing and unknown extension both error; the
        // extension check runs first only when pandoc exists.
        assert!(
            err.contains("Unsupported") || err.contains("not installed"),
            "{}",
            err
        );
    }

    #[test]
    fn reader_for_extension_table() {
        assert_eq!(reader_for_extension("docx"), Some("docx"));
        assert_eq!(reader_for_extension("DOCX"), Some("docx"));
        assert_eq!(reader_for_extension("tex"), Some("latex"));
        assert_eq!(reader_for_extension("rst"), Some("rst"));
        assert_eq!(reader_for_extension("org"), Some("org"));
        assert_eq!(reader_for_extension("epub"), Some("epub"));
        assert_eq!(reader_for_extension("md"), None);
    }
    fn rich_doc() -> ParsedDoc {
        let mut ext = Extensions::default();
        ext.highlight = true;
        ext.diagrams = true;
        openmd_markdown::parse(
            "---\ntitle: 我的文档标题\nauthor: Alice\n---\n\n[toc]\n\n# 第一章\n\n正文 ==高亮文字== 继续。\n\n## 小节甲\n\n内容。\n\n```mermaid\ngraph TD\nA[开始] --> B[结束]\n```\n\n# 第二章\n\n结尾。\n",
            &ext,
        )
    }

    #[test]
    fn svg_to_png_rasterizes_diagram() {
        // Real generator output: rects, polyline + marker arrowhead,
        // centred Chinese labels.
        let svg = openmd_markdown::diagram_svg(
            "mermaid",
            "graph TD\nA[开始] --> B{判断}\nB --> C[结束]\n",
        )
        .expect("diagram svg");
        let (png, w, h) = svg_to_png(&svg).expect("rasterize");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "PNG magic");
        let img = image::load_from_memory(&png).expect("decode png").to_rgba8();
        // 2x the SVG's own dimensions.
        assert_eq!(img.width(), (w * 2.0).ceil() as u32);
        assert_eq!(img.height(), (h * 2.0).ceil() as u32);
        // Not all white: node borders, edges, arrowhead, text.
        let non_white = img
            .pixels()
            .filter(|p| p[0] < 250 || p[1] < 250 || p[2] < 250)
            .count();
        assert!(non_white > 500, "only {non_white} non-white pixels");
        // Garbage in, None out (caller keeps the SVG then).
        assert!(svg_to_png("not svg").is_none());
        assert!(svg_to_png("<svg width=\"0\" height=\"0\"></svg>").is_none());
    }

    #[test]
    fn writer_png_selection() {
        assert!(writer_wants_png("docx"));
        assert!(writer_wants_png("rtf"));
        assert!(!writer_wants_png("html"));
        assert!(!writer_wants_png("epub"));
    }

    fn unzip_entry(docx: &Path, entry: &str) -> Option<String> {
        let out = Command::new("unzip")
            .arg("-p")
            .arg(docx)
            .arg(entry)
            .output()
            .ok()?;
        if out.status.success() {
            Some(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            None
        }
    }

    #[test]
    fn export_rich_doc_html_docx_rtf_via_pandoc() {
        if !pandoc_available() {
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "openmd-pandoc-rich-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let doc = rich_doc();

        // HTML: background highlight, TOC links to heading ids,
        // diagram stays embedded SVG.
        let html_path = dir.join("rich.html");
        export_via_pandoc(&doc, "fallback", "html", &html_path, None).unwrap();
        let html = std::fs::read_to_string(&html_path).unwrap();
        assert!(html.contains("<mark"), "mark element: {html}");
        assert!(
            html.contains("background-color: #ffff00"),
            "highlight background: {html}"
        );
        assert!(html.contains("高亮文字"), "{html}");
        assert!(html.contains("href=\"#"), "toc link: {html}");
        assert!(html.contains("第一章"), "toc entry: {html}");
        assert!(
            html.contains("data:image/svg+xml;base64,"),
            "diagram svg in html: {html}"
        );
        assert!(!html.contains("data:image/png"), "no png in html: {html}");

        // docx: YAML title, TOC entries as anchored hyperlinks,
        // real Word highlighting, diagram as embedded PNG.
        let docx = dir.join("rich.docx");
        export_via_pandoc(&doc, "fallback", "docx", &docx, None).unwrap();
        assert!(std::fs::metadata(&docx).unwrap().len() > 1000);
        if let Some(listing) = Command::new("unzip")
            .arg("-l")
            .arg(&docx)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        {
            assert!(
                listing.contains("word/media/") && listing.contains(".png"),
                "png media in docx: {listing}"
            );
            assert!(!listing.contains(".svg"), "no svg media: {listing}");
        }
        if let Some(document) = unzip_entry(&docx, "word/document.xml") {
            assert!(document.contains("我的文档标题"), "yaml title: {document}");
            assert!(
                document.contains("w:highlight") && document.contains("yellow"),
                "highlight shading: {document}"
            );
            assert!(document.contains("高亮文字"), "{document}");
            assert!(
                document.contains("w:anchor="),
                "toc hyperlink anchor: {document}"
            );
            assert!(
                document.contains("bookmarkStart"),
                "heading bookmark: {document}"
            );
            assert!(document.contains("第一章"), "toc entry: {document}");
            assert!(document.contains("第二章"), "toc entry: {document}");
            // The 2x PNG must be laid out at the SVG's own size:
            // wp:extent cx is in EMU (9525 per px at 96 dpi).
            let svg = openmd_markdown::diagram_svg(
                "mermaid",
                "graph TD\nA[开始] --> B[结束]\n",
            )
            .unwrap();
            let svg_w: f32 = svg
                .split("width=\"")
                .nth(1)
                .and_then(|s| s.split('"').next())
                .and_then(|s| s.parse().ok())
                .unwrap();
            let cx: f64 = document
                .split("wp:extent cx=\"")
                .nth(1)
                .and_then(|s| s.split('"').next())
                .and_then(|s| s.parse().ok())
                .expect("image extent in document.xml");
            let expected = svg_w as f64 * 9525.0;
            assert!(
                (cx - expected).abs() / expected < 0.02,
                "extent cx {cx} vs expected {expected} (svg width {svg_w}px)"
            );
        }
        if let Some(core) = unzip_entry(&docx, "docProps/core.xml") {
            assert!(core.contains("我的文档标题"), "core title: {core}");
        }

        // RTF: diagram embedded as PNG blip, highlight text present.
        let rtf_path = dir.join("rich.rtf");
        export_via_pandoc(&doc, "fallback", "rtf", &rtf_path, None).unwrap();
        let rtf = std::fs::read_to_string(&rtf_path).unwrap();
        assert!(rtf.contains("pngblip"), "png in rtf");
        if std::env::var_os("OPENMD_KEEP_PANDOC_TEST").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
    /// Unique scratch directory for one test (removed by caller).
    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openmd-pandoc-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup_scratch(dir: &Path) {
        if std::env::var_os("OPENMD_KEEP_PANDOC_TEST").is_none() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    fn write_png(path: &Path, rgb: [u8; 3]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        image::RgbImage::from_pixel(40, 30, image::Rgb(rgb))
            .save(path)
            .unwrap();
    }

    fn zip_listing(path: &Path) -> String {
        Command::new("unzip")
            .arg("-l")
            .arg(path)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    }

    #[test]
    fn ordered_list_exports_to_all_six_formats() {
        // Regression (v11 P0): any ordered list used to fail every
        // Pandoc export with a JSON triple error (missing delim).
        if !pandoc_available() {
            return;
        }
        let dir = scratch_dir("ordered");
        let doc = openmd_markdown::parse(
            "# 列表\n\n3. 三\n4. 四\n   1) 七\n   2) 八\n5. 五\n\n- [ ] 待办\n\n1) 甲\n2) 乙\n",
            &Extensions::default(),
        );
        for (writer, ext) in [
            ("docx", "docx"),
            ("odt", "odt"),
            ("epub", "epub"),
            ("latex", "tex"),
            ("rtf", "rtf"),
            ("mediawiki", "wiki"),
        ] {
            let out = dir.join(format!("ordered.{ext}"));
            let warnings = export_via_pandoc(&doc, "列表", writer, &out, Some(&dir))
                .unwrap_or_else(|e| panic!("{writer} export failed: {e}"));
            assert!(warnings.is_empty(), "{writer} warnings: {warnings:?}");
            assert!(
                std::fs::metadata(&out).unwrap().len() > 100,
                "{writer} output too small"
            );
        }
        let tex = std::fs::read_to_string(dir.join("ordered.tex")).unwrap();
        assert!(tex.contains("enumerate"), "latex list: {tex}");
        assert!(tex.contains('三') && tex.contains('七'), "items: {tex}");
        let wiki = std::fs::read_to_string(dir.join("ordered.wiki")).unwrap();
        assert!(wiki.contains("start=\"3\""), "mediawiki start: {wiki}");
        cleanup_scratch(&dir);
    }

    #[test]
    fn export_relative_images_resolve_against_doc_dir() {
        // Regression (v11 P0): relative images resolved against the
        // process cwd, so exporting from anywhere else silently
        // turned local images into alt text; Chinese/space paths
        // also failed under a non-UTF-8 locale. The test process
        // cwd is the crate directory — not the document directory.
        if !pandoc_available() {
            return;
        }
        let dir = scratch_dir("relimg");
        let doc_dir = dir.join("文档 目录");
        write_png(&doc_dir.join("sub/中文 图.png"), [200, 30, 30]);
        write_png(&doc_dir.join("sub/my pic.png"), [30, 200, 30]);
        write_png(&doc_dir.join("sub/plain.png"), [30, 30, 200]);
        let doc = openmd_markdown::parse(
            "# 图\n\n![中文](<sub/中文 图.png>)\n\n![空格](sub/my%20pic.png)\n\n![普通](sub/plain.png)\n",
            &Extensions::default(),
        );
        // Output lives in yet another directory.
        let out_dir = dir.join("elsewhere");
        std::fs::create_dir_all(&out_dir).unwrap();
        let docx = out_dir.join("imgs.docx");
        let warnings = export_via_pandoc(&doc, "图", "docx", &docx, Some(&doc_dir)).unwrap();
        assert!(warnings.is_empty(), "fetch warnings: {warnings:?}");
        let listing = zip_listing(&docx);
        let media = listing.matches("word/media/").count();
        assert_eq!(media, 3, "all three images embedded: {listing}");
        cleanup_scratch(&dir);
    }

    #[test]
    fn locale_and_image_target_normalisation() {
        // Already UTF-8: keep the user's locale.
        assert_eq!(
            pick_utf8_locale(&["C.UTF-8".into()], Some("zh_CN.UTF-8")),
            None
        );
        // Non-UTF-8 inherited: prefer C.UTF-8, fall back in order.
        assert_eq!(
            pick_utf8_locale(
                &["C".into(), "en_US.utf8".into(), "C.utf8".into()],
                Some("C")
            ),
            Some("C.utf8".to_string())
        );
        assert_eq!(
            pick_utf8_locale(&["C".into(), "POSIX".into()], None),
            None
        );
        assert_eq!(
            normalize_local_image_target("sub/my%20pic.png").as_deref(),
            Some("sub/my pic.png")
        );
        assert_eq!(
            normalize_local_image_target("sub/%E4%B8%AD%E6%96%87.png").as_deref(),
            Some("sub/中文.png")
        );
        assert_eq!(
            normalize_local_image_target("file:///tmp/a%20b.png").as_deref(),
            Some("/tmp/a b.png")
        );
        assert_eq!(normalize_local_image_target("sub/plain.png"), None);
        assert_eq!(
            normalize_local_image_target("https://x.io/a%20b.png"),
            None
        );
        assert_eq!(normalize_local_image_target("data:image/png;base64,AA"), None);
    }

    #[test]
    fn import_docx_with_image_extracts_and_rewrites() {
        // Regression (v11 P0): imported docx images referenced a
        // media/… path that was never extracted — every image was a
        // broken link, as raw <img> plus a duplicate alt paragraph.
        if !pandoc_available() {
            return;
        }
        let dir = scratch_dir("import-img");
        let doc_dir = dir.join("src");
        write_png(&doc_dir.join("red.png"), [200, 30, 30]);
        let doc = openmd_markdown::parse(
            "# 标题\n\n![红色 alt](red.png){width=192}\n\n正文。\n",
            &Extensions::default(),
        );
        let docx = dir.join("report.docx");
        export_via_pandoc(&doc, "标题", "docx", &docx, Some(&doc_dir)).unwrap();
        assert!(zip_listing(&docx).contains("word/media/"));

        let target = dir.join("imported");
        std::fs::create_dir_all(&target).unwrap();
        let md = import_via_pandoc(&docx, Some(&target)).unwrap().0;
        assert!(!md.contains("{width="), "no invented width syntax: {md}");
        assert!(!md.contains("media/"), "no dangling media ref: {md}");
        // Exactly one alt occurrence: the duplicate paragraph is gone.
        assert_eq!(md.matches("红色 alt").count(), 1, "{md}");
        // Markdown image with relocated assets/ file and width.
        let image_line = md
            .lines()
            .find(|l| l.contains("红色 alt"))
            .unwrap_or_else(|| panic!("image line in: {md}"));
        assert!(image_line.contains("assets/report-"), "{image_line}");
        assert!(image_line.contains("width=\"192\""), "{image_line}");
        // The referenced file exists and is the exported PNG, and
        // our own parser sees an image span (Preview/PDF path).
        let parsed = openmd_markdown::parse(&md, &Extensions::default());
        let img = parsed
            .blocks
            .iter()
            .flat_map(|b| b.spans.iter())
            .find_map(|s| s.image.clone())
            .expect("image span in imported md");
        assert_eq!(img.width, Some(192));
        let on_disk = target.join(&img.url);
        assert!(on_disk.is_file(), "referenced file exists: {on_disk:?}");
        assert_eq!(
            std::fs::read(&on_disk).unwrap(),
            std::fs::read(doc_dir.join("red.png")).unwrap(),
            "extracted bytes match the source image"
        );
        // No staging directory left behind.
        assert!(
            !std::fs::read_dir(&target)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(".openmd-")),
            "staging cleaned up"
        );

        // Re-importing the same file reuses the same assets name
        // (identical bytes), it does not pile up -1 copies.
        let md2 = import_via_pandoc(&docx, Some(&target)).unwrap().0;
        assert_eq!(md, md2);
        let assets: Vec<_> = std::fs::read_dir(target.join("assets"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(assets.len(), 1, "one extracted file after re-import");

        // A different image under the same stem/name gets a -1
        // suffix instead of overwriting.
        write_png(&doc_dir.join("red.png"), [30, 30, 200]);
        export_via_pandoc(&doc, "标题", "docx", &docx, Some(&doc_dir)).unwrap();
        let md3 = import_via_pandoc(&docx, Some(&target)).unwrap().0;
        assert!(md3.contains("-1."), "collision suffix: {md3}");
        let assets: Vec<_> = std::fs::read_dir(target.join("assets"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(assets.len(), 2);
        cleanup_scratch(&dir);
    }

    #[test]
    fn import_epub_with_image_and_no_image_docx() {
        if !pandoc_available() {
            return;
        }
        let dir = scratch_dir("import-epub");
        let doc_dir = dir.join("src");
        write_png(&doc_dir.join("red.png"), [200, 30, 30]);
        let doc = openmd_markdown::parse(
            "# 标题\n\n![红色 alt](red.png){width=192}\n\n正文。\n",
            &Extensions::default(),
        );
        let epub = dir.join("book.epub");
        export_via_pandoc(&doc, "标题", "epub", &epub, Some(&doc_dir)).unwrap();
        let target = dir.join("imported");
        std::fs::create_dir_all(&target).unwrap();
        let md = import_via_pandoc(&epub, Some(&target)).unwrap().0;
        // Width is preserved as an <img> tag (pandoc 3.1.3
        // emits it that way; markdown_image keeps width by
        // design), everything else is plain Markdown.
        assert!(
            md.contains("<img src=\"assets/book-file0.png\"")
                && md.contains("width=\"192\""),
            "{md}"
        );
        assert!(!md.contains("<figure"), "{md}");
        assert!(!md.contains("figcaption"), "{md}");
        assert_eq!(md.matches("红色 alt").count(), 1, "{md}");
        let parsed = openmd_markdown::parse(&md, &Extensions::default());
        let img = parsed
            .blocks
            .iter()
            .flat_map(|b| b.spans.iter())
            .find_map(|s| s.image.clone())
            .expect("image span in imported epub md");
        assert!(target.join(&img.url).is_file(), "{}", img.url);

        // No-image document: imports as before, creates no assets/.
        let plain_docx = dir.join("plain.docx");
        export_via_pandoc(&sample_doc(), "Demo", "docx", &plain_docx, None).unwrap();
        let target2 = dir.join("plain-imported");
        std::fs::create_dir_all(&target2).unwrap();
        let md = import_via_pandoc(&plain_docx, Some(&target2)).unwrap().0;
        assert!(md.contains("Demo"), "{md}");
        assert!(!target2.join("assets").exists(), "no assets dir");
        cleanup_scratch(&dir);
    }

    #[test]
    fn import_failure_error_is_readable() {
        if !pandoc_available() {
            return;
        }
        let dir = scratch_dir("import-bad");
        let bad = dir.join("broken.docx");
        std::fs::write(&bad, b"this is not a docx").unwrap();
        let err = import_via_pandoc(&bad, Some(&dir)).unwrap_err();
        assert!(err.contains("broken.docx"), "{err}");
        assert!(err.contains("Pandoc import failed"), "{err}");
        // Staging directory cleaned up even on failure.
        assert!(
            !std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(".openmd-")),
            "staging cleaned up on failure"
        );
        cleanup_scratch(&dir);
    }

    #[test]
    fn postprocess_converts_img_figure_and_widths() {
        let mut media = std::collections::HashMap::new();
        media.insert(
            "media/rId20.png".to_string(),
            "assets/report-rId20.png".to_string(),
        );
        let md = "# T\n\n<figure>\n<img src=\"./media/rId20.png\" style=\"width:5cm;height:3cm\" alt=\"图 [x]\" />\n<figcaption aria-hidden=\"true\">图 [x]</figcaption>\n</figure>\n\n图 [x]\n\n<img src=\"https://x.io/a.png\" width=\"120\" alt=\"remote\" />\n\n![keep](other.png)\n\ncaption\n";
        let out = postprocess_imported_markdown(md, &media);
        assert!(
            out.contains("<img src=\"assets/report-rId20.png\" alt=\"图 [x]\" width=\"189\" />"),
            "{out}"
        );
        assert!(!out.contains("figure"), "{out}");
        // Duplicate alt paragraph after the assets image is gone;
        // the unrelated caption after a non-assets image stays.
        assert_eq!(out.matches("图 [x]").count(), 1, "{out}");
        assert!(out.contains("<img src=\"https://x.io/a.png\" alt=\"remote\" width=\"120\" />"), "{out}");
        assert!(out.contains("![keep](other.png)"), "{out}");
        assert!(out.contains("caption"), "{out}");
        // CSS length conversions (96 dpi).
        assert_eq!(css_length_px("2in"), Some(192));
        assert_eq!(css_length_px("25.4mm"), Some(96));
        assert_eq!(css_length_px("72pt"), Some(96));
        assert_eq!(css_length_px("50%"), None);
    }

    #[test]
    fn unique_suffix_never_repeats_and_warnings_parse() {
        // Regression: pid+millis temp names collided across parallel
        // exports/tests in the same millisecond.
        let mut seen = std::collections::HashSet::new();
        for _ in 0..2000 {
            assert!(seen.insert(unique_suffix()), "duplicate temp suffix");
        }
        assert_eq!(
            stderr_warning_lines(b"[WARNING] Could not fetch resource x\n\n  [WARNING] y  \n"),
            vec![
                "[WARNING] Could not fetch resource x".to_string(),
                "[WARNING] y".to_string()
            ]
        );
        assert!(stderr_warning_lines(b"").is_empty());
    }

    #[test]
    fn postprocess_keeps_authored_caption_and_code_literals() {
        // Regression: figcaptions differing from the alt were deleted
        // outright, and literal <img>/<figure> inside code samples
        // were converted/stripped as if they were markup.
        let mut media = std::collections::HashMap::new();
        media.insert(
            "media/rId20.png".to_string(),
            "assets/report-rId20.png".to_string(),
        );
        let md = concat!(
            "<figure>\n",
            "<img src=\"media/rId20.png\" alt=\"猫\" />\n",
            "<figcaption>作者图注：摄于二零二四</figcaption>\n",
            "</figure>\n\n",
            "<figure>\n",
            "<img src=\"media/rId20.png\" alt=\"狗\" />\n",
            "<figcaption>狗</figcaption>\n",
            "</figure>\n\n",
            "```html\n",
            "<figure><img src=\"media/rId20.png\" alt=\"code\"><figcaption>code cap</figcaption></figure>\n",
            "![code](media/rId20.png)\n",
            "[ref]: media/rId20.png\n",
            "```\n\n",
            "行内 `<img src=\"media/rId20.png\" alt=\"inline\">` 与 `<figure>` 是字面。\n",
        );
        let out = postprocess_imported_markdown(md, &media);
        // Authored caption survives as a paragraph; the image converts.
        assert!(out.contains("![猫](assets/report-rId20.png)"), "{out}");
        assert!(out.contains("作者图注：摄于二零二四"), "{out}");
        // Caption repeating the alt still drops (only the alt remains).
        assert_eq!(out.matches('狗').count(), 1, "{out}");
        // Fenced code is byte-identical: no conversion, no stripping,
        // no markdown/reference rewriting inside it.
        assert!(
            out.contains("<figure><img src=\"media/rId20.png\" alt=\"code\"><figcaption>code cap</figcaption></figure>"),
            "{out}"
        );
        assert!(out.contains("![code](media/rId20.png)"), "{out}");
        assert!(out.contains("[ref]: media/rId20.png"), "{out}");
        // Inline code is literal too.
        assert!(
            out.contains("`<img src=\"media/rId20.png\" alt=\"inline\">`"),
            "{out}"
        );
        assert!(out.contains("`<figure>`"), "{out}");
        assert!(!out.contains("![inline]"), "{out}");
    }

    #[test]
    fn postprocess_encodes_hash_question_percent_space_in_assets() {
        // Regression: assets extracted from `issue #3.docx` were
        // referenced with a raw `#`, so the resolver treated the rest
        // as a fragment and the image broke. Import must use the
        // same destination encoding as inserted images.
        let mut media = std::collections::HashMap::new();
        media.insert(
            "media/rId20.png".to_string(),
            "assets/issue #3?x%y z-rId20.png".to_string(),
        );
        let md = concat!(
            "<img src=\"media/rId20.png\" alt=\"图\" />\n\n",
            "![图二](media/rId20.png)\n\n",
            "[id]: media/rId20.png\n",
        );
        let out = postprocess_imported_markdown(md, &media);
        let encoded = "<assets/issue %233%3Fx%25y z-rId20.png>";
        assert_eq!(out.matches(encoded).count(), 3, "{out}");
        assert!(!out.contains("issue #3"), "raw # leaked: {out}");
        // And our own parser resolves it back to the literal name.
        let parsed = openmd_markdown::parse(&out, &Extensions::default());
        let img = parsed
            .blocks
            .iter()
            .flat_map(|b| b.spans.iter())
            .find_map(|s| s.image.clone())
            .expect("image span");
        assert_eq!(
            percent_decode_str(&img.url).as_deref(),
            Some("assets/issue #3?x%y z-rId20.png"),
            "url {}",
            img.url
        );
    }

    #[test]
    fn import_docx_with_hash_percent_space_stem() {
        // End-to-end version of the encoding regression: the source
        // stem carries `#`, `?` (sanitised to `-` on disk), `%` and
        // a space, and the extracted asset must still resolve.
        if !pandoc_available() {
            return;
        }
        let dir = scratch_dir("import-hash");
        let doc_dir = dir.join("src");
        write_png(&doc_dir.join("red.png"), [200, 30, 30]);
        let doc = openmd_markdown::parse(
            "# 标题\n\n![红色](red.png)\n",
            &Extensions::default(),
        );
        let docx = dir.join("issue #3?x%y z.docx");
        export_via_pandoc(&doc, "标题", "docx", &docx, Some(&doc_dir)).unwrap();
        let target = dir.join("imported");
        std::fs::create_dir_all(&target).unwrap();
        let (md, warnings) = import_via_pandoc(&docx, Some(&target)).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(md.contains("%23"), "encoded #: {md}");
        assert!(md.contains("%25"), "encoded %: {md}");
        assert!(!md.contains("](assets/issue #"), "raw # dest: {md}");
        let parsed = openmd_markdown::parse(&md, &Extensions::default());
        let img = parsed
            .blocks
            .iter()
            .flat_map(|b| b.spans.iter())
            .find_map(|s| s.image.clone())
            .expect("image span in imported md");
        let decoded = percent_decode_str(&img.url).unwrap_or(img.url.clone());
        assert!(
            target.join(&decoded).is_file(),
            "referenced file exists: {decoded} (md: {md})"
        );
        cleanup_scratch(&dir);
    }
    #[test]
    fn epub_import_residue_and_roundtrip_constructs() {
        let md = "---\ntitle: My Book\nauthor: Alice\n---\n\n<div class=\"section\" id=\"ch1\">\n\n# Chapter {#ch1 .unnumbered}\n\n<div class=\"toc\">\n\n- [Chapter](#ch1)\n\n</div>\n\n<div class=\"callout note\">\n\n**Note**\n\nCareful <span class=\"mark\">highlighted</span> and <span>plain</span> text.\n\n</div>\n\n<section class=\"level2\">\n\n## Part\n\nBody.\n\n</section>\n\n</div>\n";
        let out = postprocess_imported_markdown(md, &Default::default());
        assert!(out.starts_with("---\ntitle: My Book"), "{out}");
        assert!(out.contains("# Chapter"), "{out}");
        assert!(!out.contains("{#ch1"), "{out}");
        assert!(out.contains("[toc]"), "{out}");
        assert!(out.contains("> [!NOTE]"), "{out}");
        assert!(out.contains("==highlighted=="), "{out}");
        assert!(out.contains("plain text"), "{out}");
        assert!(!out.contains("<div"), "{out}");
        assert!(!out.contains("<span"), "{out}");
        assert!(!out.contains("<section"), "{out}");
        assert!(!out.contains("**Note**"), "label duplicated: {out}");
    }

    #[test]
    fn epub_import_code_samples_untouched_and_latex_extension() {
        let md = "```html\n<div class=\"section\"><span class=\"mark\">x</span></div>\n```\n\n`<span class=\"mark\">y</span>`\n";
        let out = postprocess_imported_markdown(md, &Default::default());
        assert!(out.contains("<div class=\"section\">"), "{out}");
        assert_eq!(reader_for_extension("latex"), Some("latex"));
        assert_eq!(reader_for_extension("LaTeX"), Some("latex"));
    }

    #[test]
    fn epub_export_import_roundtrip_constructs() {
        if !pandoc_available() {
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "openmd-v13g-epub-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut ext = Extensions::default();
        ext.highlight = true;
        ext.callouts = true;
        let parsed = openmd_markdown::parse(
            "---\ntitle: Round Trip\nauthor: Alice\n---\n\n[toc]\n\n# Chapter One\n\nText ==highlighted== here.\n\n> [!WARNING]\n> Be careful.\n\n# Chapter Two\n\nEnd.\n",
            &ext,
        );
        let epub = dir.join("book.epub");
        export_via_pandoc(&parsed, "fallback", "epub", &epub, Some(&dir)).unwrap();
        assert!(epub.is_file());
        let (md, _warnings) = import_via_pandoc(&epub, Some(&dir)).unwrap();
        assert!(md.contains("title: Round Trip"), "front matter lost:\n{md}");
        assert!(md.contains("Alice"), "author lost:\n{md}");
        assert!(md.contains("[toc]"), "toc not restored:\n{md}");
        assert!(md.contains("==highlighted=="), "highlight not restored:\n{md}");
        assert!(md.contains("[!WARNING]"), "callout not restored:\n{md}");
        assert!(!md.contains("<div"), "div residue:\n{md}");
        assert!(!md.contains("<span"), "span residue:\n{md}");
        assert!(!md.contains("<section"), "section residue:\n{md}");
        let _ = std::fs::remove_dir_all(&dir);
    }

}

#[cfg(test)]
mod v13f_tests {
    use super::*;
    use openmd_markdown::Extensions;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openmd-v13f-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn odt_highlight_style_injected() {
        let dir = scratch("odt");
        let path = dir.join("doc.odt");
        let entries = vec![
            ZipEntry {
                name: "mimetype".to_string(),
                data: b"application/vnd.oasis.opendocument.text".to_vec(),
            },
            ZipEntry {
                name: "content.xml".to_string(),
                data: b"<?xml version=\"1.0\"?><office:document-content><office:automatic-styles><style:style style:name=\"T1\"/></office:automatic-styles><office:body><text:p><text:span text:style-name=\"OpenMDHighlight\">hot</text:span></text:p></office:body></office:document-content>".to_vec(),
            },
        ];
        write_zip(&path, &entries).unwrap();
        assert!(odt_inject_highlight_style(&path).unwrap());
        let back = read_zip(&path).unwrap();
        // mimetype stays first (ODF requirement).
        assert_eq!(back[0].name, "mimetype");
        let content = String::from_utf8_lossy(
            &back.iter().find(|e| e.name == "content.xml").unwrap().data,
        )
        .into_owned();
        assert!(
            content.contains("style:name=\"OpenMDHighlight\""),
            "{content}"
        );
        assert!(content.contains("fo:background-color=\"#ffff00\""), "{content}");
        // Idempotent.
        assert!(!odt_inject_highlight_style(&path).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn docx_update_fields_injected() {
        let dir = scratch("docx");
        let path = dir.join("doc.docx");
        write_zip(
            &path,
            &[ZipEntry {
                name: "word/settings.xml".to_string(),
                data: b"<w:settings><w:compat/></w:settings>".to_vec(),
            }],
        )
        .unwrap();
        assert!(docx_enable_update_fields(&path).unwrap());
        let back = read_zip(&path).unwrap();
        let settings = String::from_utf8_lossy(&back[0].data).into_owned();
        assert!(settings.contains("<w:updateFields w:val=\"true\"/>"), "{settings}");
        assert!(!docx_enable_update_fields(&path).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rtf_highlight_index_resolved() {
        let dir = scratch("rtf");
        // Table without yellow: appended, index = semicolon count.
        let path = dir.join("a.rtf");
        std::fs::write(
            &path,
            "{\\rtf1\\ansi\n{\\colortbl;\\red0\\green0\\blue0;}\n{\\highlightOPENMDHL hot}\n}",
        )
        .unwrap();
        assert!(rtf_resolve_highlight(&path).unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\\red255\\green255\\blue0;"), "{text}");
        assert!(text.contains("{\\highlight2 hot}"), "{text}");
        assert!(!text.contains("OPENMDHL"), "{text}");

        // Table already containing yellow at index 1: reused.
        let path = dir.join("b.rtf");
        std::fs::write(
            &path,
            "{\\rtf1\n{\\colortbl;\\red255\\green255\\blue0;\\red0\\green0\\blue0;}\n{\\highlightOPENMDHL hot}}",
        )
        .unwrap();
        assert!(rtf_resolve_highlight(&path).unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("{\\highlight1 hot}"), "{text}");
        assert_eq!(text.matches("red255").count(), 1, "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn latex_images_made_compilable() {
        let dir = scratch("latex");
        let doc_dir = dir.join("docs");
        let out_dir = dir.join("out");
        std::fs::create_dir_all(&doc_dir).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();
        // Local image with a space in the name (copied to media),
        // a missing image (placeholder), and a data: image.
        image::RgbImage::from_pixel(8, 8, image::Rgb([255, 0, 0]))
            .save(doc_dir.join("my pic.png"))
            .unwrap();
        let mut png = Vec::new();
        image::RgbImage::from_pixel(4, 4, image::Rgb([0, 255, 0]))
            .write_to(
                &mut std::io::Cursor::new(&mut png),
                image::ImageFormat::Png,
            )
            .unwrap();
        use base64::Engine as _;
        let data_url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&png)
        );
        let text = format!(
            "# T\n\n![local](my%20pic.png)\n\n![gone](missing.png)\n\n![inline]({data_url})\n"
        );
        let parsed = openmd_markdown::parse(&text, &Extensions::default());
        let mut json =
            openmd_markdown::pandoc::to_pandoc_json_for(&parsed, "T", "latex");
        let mut warnings = Vec::new();
        prepare_latex_images(
            &mut json,
            &parsed,
            &out_dir.join("doc.tex"),
            Some(&doc_dir),
            &mut warnings,
        );
        let s = json.to_string();
        assert!(s.contains("doc-media/img"), "media image: {s}");
        assert!(!s.contains("missing.png"), "no missing include: {s}");
        assert!(s.contains("[image: gone]"), "placeholder: {s}");
        assert!(!s.contains("data:image"), "no data uri: {s}");
        assert!(
            warnings.iter().any(|w| w.contains("missing.png")),
            "{warnings:?}"
        );
        // Media files really written.
        let media: Vec<_> = std::fs::read_dir(out_dir.join("doc-media"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(media.len(), 2, "local copy + data image");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn svg_png_g_transform_use_and_unknown() {
        // <g transform> moves the rect; <use> clones it; unknown
        // elements are ignored, not fatal.
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
<defs><rect id="r" x="0" y="0" width="20" height="20" fill="#ff0000"/></defs>
<unknown-element foo="bar"/>
<g transform="translate(60,60)"><use href="#r"/></g>
<g transform="rotate(0) scale(1)"><rect x="5" y="5" width="10" height="10" fill="#0000ff"/></g>
</svg>"##;
        let (png, w, h) = svg_to_png(svg).expect("rasterize");
        assert_eq!((w, h), (100.0, 100.0));
        let img = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!((img.width(), img.height()), (200, 200));
        // Transformed red rect at ~(70,70) user units -> (140,140) px.
        let px = img.get_pixel(140, 140);
        assert!(px[0] > 200 && px[1] < 80, "red at transformed pos: {px:?}");
        // Blue rect near origin.
        let px = img.get_pixel(20, 20);
        assert!(px[2] > 200 && px[0] < 80, "blue: {px:?}");
        // Nothing at the untransformed use position centre (10,10)
        // beyond the blue rect: (30,30)px = (15,15) user is white.
        let px = img.get_pixel(30, 30);
        assert!(px[0] > 250 && px[1] > 250 && px[2] > 250, "white: {px:?}");
    }
    #[test]
    fn zip_malformed_zip64_and_utf8_are_errors_not_panics() {
        let dir = scratch("zipfix");
        // Truncated EOCD signature.
        let path = dir.join("a.zip");
        std::fs::write(&path, b"PK\x05\x06\x00\x00").unwrap();
        assert!(read_zip(&path).is_err());
        // Garbage / empty.
        std::fs::write(&path, b"").unwrap();
        assert!(read_zip(&path).is_err());
        std::fs::write(&path, b"not a zip at all........").unwrap();
        assert!(read_zip(&path).is_err());
        // Valid zip, then corrupt the central directory offset.
        write_zip(&path, &[ZipEntry { name: "x.xml".into(), data: b"<x/>".to_vec() }]).unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        // DOS date must be a real date (1980-01-01), not month/day 0.
        assert_eq!(&bytes[12..14], &33u16.to_le_bytes());
        let eocd = bytes.windows(4).rposition(|w| w == b"PK\x05\x06").unwrap();
        bytes[eocd + 16..eocd + 20].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        std::fs::write(&path, &bytes).unwrap();
        assert!(read_zip(&path).is_err());
        // ZIP64 sentinel count.
        write_zip(&path, &[ZipEntry { name: "x.xml".into(), data: b"<x/>".to_vec() }]).unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        let eocd = bytes.windows(4).rposition(|w| w == b"PK\x05\x06").unwrap();
        bytes[eocd + 10..eocd + 12].copy_from_slice(&0xFFFFu16.to_le_bytes());
        std::fs::write(&path, &bytes).unwrap();
        let err = read_zip(&path).err().expect("zip64 must error");
        assert!(err.contains("ZIP64"), "{err}");
        // Invalid UTF-8 entry content: rewrite refuses, file intact.
        write_zip(&path, &[ZipEntry {
            name: "content.xml".into(),
            data: vec![0xFF, 0xFE, b'<', b'x'],
        }]).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(rewrite_zip_text_entry(&path, "content.xml", |_| Some("<y/>".into())).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_postprocess_code_samples_and_false_positives() {
        let media = std::collections::HashMap::new();
        // ::: and <div> inside code fences / indented code survive.
        let md = "```\n::: {.callout .note}\ninside code\n:::\n<div class=\"toc\">x</div>\n```\n\n    <div class=\"note\">indented</div>\n\nReal text.\n";
        let out = postprocess_imported_markdown(md, &media);
        assert!(out.contains("::: {.callout .note}"), "{out}");
        assert!(out.contains("<div class=\"toc\">x</div>"), "{out}");
        assert!(out.contains("indented"), "{out}");
        assert!(!out.contains("[toc]"), "{out}");
        // class=contents / lone class=note keep their content as prose.
        let md = "<div class=\"contents\">\n\nChapter body here.\n\n</div>\n\n<div class=\"note\">\n\nA sidebar note.\n\n</div>\n";
        let out = postprocess_imported_markdown(md, &media);
        assert!(out.contains("Chapter body here."), "{out}");
        assert!(out.contains("A sidebar note."), "{out}");
        assert!(!out.contains("[toc]"), "{out}");
        assert!(!out.contains("[!NOTE]"), "{out}");
        // Marked callout still converts.
        let md = "<div class=\"callout note\">\n\nCareful.\n\n</div>\n";
        let out = postprocess_imported_markdown(md, &media);
        assert!(out.contains("[!NOTE]"), "{out}");
        // Attr stripping does not eat prose braces.
        let md = "# Title {draft notes}\n\n# Real {#id .unnumbered}\n\n[x](https://e.com){.5} and [y](https://e.com){.class}\n";
        let out = postprocess_imported_markdown(md, &media);
        assert!(out.contains("# Title {draft notes}"), "{out}");
        assert!(out.contains("# Real"), "{out}");
        assert!(!out.contains("{#id"), "{out}");
        assert!(out.contains("{.5}"), "{out}");
        assert!(!out.contains("{.class}"), "{out}");
        // Deep nesting terminates.
        let md = format!("{}deep{}", "<span>".repeat(5000), "</span>".repeat(5000));
        let out = postprocess_imported_markdown(&md, &media);
        assert!(out.contains("deep"));
    }

    #[test]
    fn latex_media_no_overwrite_special_chars_and_non_image() {
        let dir = scratch("latexfix");
        let doc_dir = dir.join("docs");
        let out_dir = dir.join("out");
        std::fs::create_dir_all(&doc_dir).unwrap();
        std::fs::create_dir_all(out_dir.join("doc-media")).unwrap();
        std::fs::write(out_dir.join("doc-media/img1.png"), "victim").unwrap();
        image::RgbImage::from_pixel(4, 4, image::Rgb([9, 9, 9]))
            .save(doc_dir.join("a%b_c.png"))
            .unwrap();
        std::fs::write(doc_dir.join("secret.txt"), "top secret").unwrap();
        let text = "# T\n\n![x](a%b_c.png)\n\n![y](secret.txt)\n";
        let parsed = openmd_markdown::parse(text, &Extensions::default());
        let mut json = openmd_markdown::pandoc::to_pandoc_json_for(&parsed, "T", "latex");
        normalize_image_targets(&mut json);
        let mut warnings = Vec::new();
        prepare_latex_images(&mut json, &parsed, &out_dir.join("doc.tex"), Some(&doc_dir), &mut warnings);
        let s = json.to_string();
        assert_eq!(std::fs::read_to_string(out_dir.join("doc-media/img1.png")).unwrap(), "victim");
        assert!(s.contains("doc-media/img2.png"), "{s}");
        assert!(!s.contains("secret.txt"), "{s}");
        assert!(s.contains("[image: y]"), "{s}");
        assert!(warnings.iter().any(|w| w.contains("secret.txt")), "{warnings:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cover_image_and_pandoc_images_validated() {
        let dir = scratch("coverfix");
        std::fs::write(dir.join("secret.txt"), "top secret").unwrap();
        image::RgbImage::from_pixel(4, 4, image::Rgb([1, 1, 1]))
            .save(dir.join("cover.png"))
            .unwrap();
        let text = "---\ntitle: T\ncover-image: secret.txt\n---\n\n![x](secret.txt)\n\n![ok](cover.png)\n";
        let parsed = openmd_markdown::parse(text, &Extensions::default());
        let mut json = openmd_markdown::pandoc::to_pandoc_json_for(&parsed, "T", "epub");
        let mut warnings = Vec::new();
        sanitize_cover_image_meta(&mut json, &parsed, Some(&dir), &mut warnings);
        sanitize_pandoc_images(&mut json, &parsed, Some(&dir), &mut warnings);
        let s = json.to_string();
        assert!(json["meta"].get("cover-image").is_none(), "{s}");
        assert!(!s.contains("secret.txt"), "{s}");
        assert!(s.contains("cover.png"), "{s}");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        // A real cover image passes.
        let text = "---\ntitle: T\ncover-image: cover.png\n---\n\nBody.\n";
        let parsed = openmd_markdown::parse(text, &Extensions::default());
        let mut json = openmd_markdown::pandoc::to_pandoc_json_for(&parsed, "T", "epub");
        let mut warnings = Vec::new();
        sanitize_cover_image_meta(&mut json, &parsed, Some(&dir), &mut warnings);
        assert!(json["meta"].get("cover-image").is_some());
        assert!(warnings.is_empty(), "{warnings:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

}

/// Unescape XML entities in SVG label/attribute text (the copy
/// that lived in the removed diagram-subset rasteriser).
fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(semi) = rest.find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..semi];
        match ent {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                if let Ok(n) = u32::from_str_radix(&ent[2..], 16) {
                    if let Some(c) = char::from_u32(n) {
                        out.push(c);
                    }
                }
            }
            _ if let Some(num) = ent.strip_prefix('#') => {
                if let Ok(n) = num.parse::<u32>() {
                    if let Some(c) = char::from_u32(n) {
                        out.push(c);
                    }
                }
            }
            _ => {
                out.push('&');
                out.push_str(ent);
                out.push(';');
            }
        }
        rest = &rest[semi + 1..];
    }
    out.push_str(rest);
    out
}
