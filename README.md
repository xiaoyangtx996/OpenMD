# OpenMD

[English](README.md) | [简体中文](README.zh-CN.md)

> **Status (2026-12-15): development stopped.**  
> No more reinventing the wheel — use an existing Markdown editor instead (e.g. [Inkora](https://inkora.yomahub.com/), [Winc](https://github.com/DEEIX-AI/Winc), Typora).  
> This repository is kept as an archive only: no further UI/feature work. The local working copy was removed; clone from GitHub if you need the code or releases.

**A fast, Typora-aligned Markdown editor in Rust — it opens `.md`
files, edits them WYSIWYG-style, and does nothing else.**

OpenMD rebuilds Typora's live-editing experience as a native Rust
application: the block under your cursor shows its Markdown
source, everything else shows the rendered result. Like Typora it
is just a tool for opening and editing Markdown files — no Git, no
terminal, no LSP, no Vim mode, no IDE features. The goal is to
match Typora's features while beating it on performance: faster
cold start, lower memory, faster large-file opening, lower input
latency. **Current version: v1.0.0** — first release on this
repository. It ships as a single self-contained binary.

![OpenMD](image/Logo.png)

## Download & install

Get the latest release from
[GitHub Releases](https://github.com/xiaoyangtx996/OpenMD/releases).

### Windows x86_64

Download `openmd-<version>-windows-x86_64.zip`, unpack, and run
`openmd.exe` (or put it on your `PATH`).

### Linux x86_64

Each Linux release ships three assets with identical contents:

- `openmd-<version>-linux-x86_64.tar.xz` (or `.tar.gz`) — unpack
  and install user-locally, no sudo:

  ```sh
  tar -xJf openmd-<version>-linux-x86_64.tar.xz
  cd openmd-<version>-linux-x86_64
  install -Dm755 openmd ~/.local/bin/openmd
  install -Dm644 packaging/openmd.desktop ~/.local/share/applications/openmd.desktop
  install -Dm644 packaging/openmd.svg     ~/.local/share/icons/hicolor/scalable/apps/openmd.svg
  install -Dm644 packaging/openmd.png     ~/.local/share/icons/hicolor/256x256/apps/openmd.png
  ```

- `openmd_<version>_amd64.deb` — for Debian/Ubuntu:

  ```sh
  sudo apt install ./openmd_<version>_amd64.deb
  ```

**System requirements:** glibc ≥ 2.35 (Ubuntu 22.04+, Debian 12+,
Fedora 36+, Arch), an X11 or Wayland desktop with OpenGL, and
`libxkbcommon-x11` for the GUI window on X11 (the `.deb` pulls it
in automatically). Spellcheck additionally uses the system
`libhunspell` if present — everything else works without it.
Full details, uninstall steps and troubleshooting:
[`packaging/INSTALL.md`](packaging/INSTALL.md). Updates and
making OpenMD your default Markdown editor:
[`packaging/UPDATE.md`](packaging/UPDATE.md)
(`openmd --check-update` checks on demand; nothing phones home
unasked).

macOS packages are not published yet — see
[Known gaps](#known-gaps).

## Features

- **Live editing** — click a rendered block to edit its Markdown
  source in place (frameless, proportional font); blur or Enter
  commits and re-renders. Preview / Source (`Ctrl+/`, with line
  numbers and syntax coloring) / Split views, focus mode (F8),
  typewriter mode (F9), floating format toolbar on selection,
  `Esc` Emoji / inline-math completion, right-click menu with
  Format / Paragraph / Insert submenus, full menu keyboard
  navigation (Alt mnemonics, F10).
- **Cross-block selection** — drag across blocks in Preview/live
  view with a continuous highlight and edge auto-scroll;
  double-click-drag selects by word, triple-click-drag by block,
  `Shift`+arrows extend across blocks; typing, cut and undo act
  on the selection. `Ctrl+C` copies rich text and
  `Ctrl+Shift+C` copies Markdown source, with Typora-sampled
  semantics.
- **Full Markdown** — headings, lists, task lists, tables,
  blockquotes, fenced code with syntax highlighting, footnotes,
  definition lists, YAML/TOML front matter, `[toc]`, inline HTML
  subset, 600+ emoji shortcodes. Opens UTF-8, GBK/GB18030 and
  UTF-16 files and saves back in the original encoding.
- **Math** (extension, on by default for new installs) — inline
  `$...$` / `\(...\)` and block `$$...$$` / `\[...\]`, rendered by
  a built-in TeX subset engine (fractions, roots, matrices,
  align/gathered/multline, macros, `\ce`, …); exported as MathML
  in HTML and typeset in PDF. Unsupported input falls back to
  source text instead of rendering wrong.
- **Diagrams** (extension) — 23 Mermaid diagram types
  (flowchart, sequence, gantt, pie, class, state, ER, gitGraph,
  mindmap, journey, radar, treemap, quadrant, xychart, sankey,
  timeline, C4, block, packet, architecture, kanban, requirement,
  venn), plus flowchart.js and js-sequence syntax, drawn as
  native vector graphics and exported as SVG. Mermaid
  `themeVariables` (init directive and front matter) and
  xychart numeric axes are honored.
- **Callouts & inline extensions** — GitHub/Obsidian-style
  `> [!NOTE]` callouts, subscript/superscript/highlight,
  underline, each behind its own settings switch.
- **Tables** — insert with a row/column picker, toolbar and
  context menu for row/column insert/delete/move and column
  alignment, per-table column widths, row/column drag
  reordering, horizontal scrolling for over-wide tables,
  keyboard insert/delete-column shortcuts.
- **Images, end to end** — drag-and-drop and clipboard paste to
  insert, relative-path and copy-to-folder options
  (`typora-copy-images-to`, `typora-root-url`), remote
  `http(s)`/`data:` images with disk cache, SVG/GIF/WebP,
  corner-drag resizing that writes `{width=N}` back to the
  source, optional PicGo/custom uploader.
- **Files & windows** — sidebar file tree + outline + in-folder
  full-text search, quick open (`Ctrl+P`, fuzzy, `.gitignore`
  aware), recent files, reopen closed (`Ctrl+Shift+T`),
  multi-window (one document per window), session restore,
  autosave and draft recovery (including untitled documents),
  multi-file drag-and-drop (one window per file), Save As with
  encoding choice, window geometry and sidebar state restored
  across launches. Read-only files are never silently
  overwritten, new/rename never truncates an existing file, and
  if the open file is deleted externally the only copy is kept
  as a draft instead of being lost.
- **Find & replace** with match-case and Preview highlighting
  (including inside diagrams/code); word/character/line counts
  (including the uncommitted edit buffer) and reading time in
  the status bar.
- **Copy/paste semantics** — `Ctrl+C` copies rich text,
  `Ctrl+Alt+C` copies HTML, `Ctrl+Shift+C` copies Markdown;
  pasting HTML converts it to Markdown (smart paste),
  `Ctrl+Shift+V` pastes plain text.
- **Spellcheck** — Hunspell-based, built-in en_US, system
  dictionaries auto-discovered, 40+ languages downloadable from
  Settings (built-in HTTPS download, no external tools);
  suggestions, add-to-dictionary and ignore lists persist.
- **Themes** — five built in: **Github**, **Night**, **Sepia**,
  **Slate**, **Forest**, plus user themes as CSS-style token
  files in `~/.config/openmd/themes/` (hyphenated tokens,
  `rgb()`/`hsl()`/`var()`, alpha and named colors, content
  width / font size / line height / font family / code theme
  tokens), hot-reloaded on save.
- **Three UI languages** — English, 简体中文， 繁體中文， switchable
  live in Settings; defaults follow the system locale.
- **Custom keybindings** — Typora-style `conf.user.json` in the
  config directory (see the table below for defaults).
- **Export** — HTML (single file, themed, optional embedded
  images), PDF (typeset math, vector diagrams, embedded subset
  fonts, bookmarks, page setup), PNG, print, and — with
  [Pandoc](https://pandoc.org) ≥ 2.0 installed — docx / odt /
  rtf / epub / LaTeX / MediaWiki export plus import from docx,
  tex, rst, org, wiki, textile, opml and epub.
- **Headless CLI** — export without opening a window, including
  stdin/stdout pipelines:

  ```sh
  openmd --export-html out.html file.md
  openmd --export-pdf out.pdf --export-docx out.docx file.md
  cat file.md | openmd --export-html=- -
  openmd --help        # all options
  ```

Extension switches (math, diagrams, callouts, …) are on by
default for new installs (existing configs keep their settings);
toggle them in Settings → Markdown.

## Keyboard shortcuts

Defaults follow Typora's shortcut list. Every binding below can
be remapped in `conf.user.json` in the config directory
(e.g. `{"focus_mode": "F7"}`; Settings → Advanced can create and
reload the file). On macOS, read `Ctrl` as `Cmd`.

| Shortcut | Action |
|---|---|
| `Ctrl+N` | New document |
| `Ctrl+Shift+N` | New window |
| `Ctrl+Tab` | Next window |
| `Ctrl+O` | Open file |
| `Ctrl+P` | Quick open |
| `Ctrl+S` | Save |
| `Ctrl+Shift+S` | Save as |
| `Ctrl+,` | Settings |
| `Ctrl+W` | Close document |
| `Ctrl+Shift+T` | Reopen closed document |
| `Ctrl+Shift+F` | Search in folder |
| `Ctrl+Z` | Undo |
| `Ctrl+Shift+Z` | Redo |
| `Ctrl+Y` | Redo (alternate) |
| `Ctrl+X` | Cut |
| `Ctrl+C` | Copy (rich text) |
| `Ctrl+V` | Paste (smart: HTML → Markdown) |
| `Ctrl+Alt+C` | Copy as HTML |
| `Ctrl+Shift+C` | Copy as Markdown |
| `Ctrl+F` | Find |
| `Ctrl+H` | Replace |
| `Ctrl+A` | Select all |
| `Ctrl+1` | Heading 1 |
| `Ctrl+2` | Heading 2 |
| `Ctrl+3` | Heading 3 |
| `Ctrl+4` | Heading 4 |
| `Ctrl+5` | Heading 5 |
| `Ctrl+6` | Heading 6 |
| `Ctrl+0` | Paragraph |
| `Ctrl+T` | Insert table |
| `Ctrl+Enter` | Insert table row below |
| `Ctrl+Shift+Backspace` | Delete table row |
| `Ctrl+Shift+K` | Insert code block |
| `Ctrl+Shift+M` | Insert math block |
| `Ctrl+Shift+Q` | Quote block |
| `Ctrl+B` | Bold |
| `Ctrl+I` | Italic |
| <code>Ctrl+Shift+`</code> | Inline code |
| `Ctrl+K` | Insert link |
| `Ctrl+Shift+I` | Insert image |
| `Shift+Alt+5` | Strikethrough |
| `Ctrl+U` | Underline |
| `Ctrl+\` | Clear format |
| `Ctrl+Shift+[` | Ordered list |
| `Ctrl+Shift+]` | Unordered list |
| `Ctrl+=` | Promote heading |
| `Ctrl+-` | Demote heading |
| `Ctrl+]` | Indent list item |
| `Ctrl+[` | Outdent list item |
| `Ctrl+L` | Select line |
| `Ctrl+D` | Select word |
| `Ctrl+Shift+1` | Sidebar: Files panel |
| `Ctrl+Shift+2` | Sidebar: Outline panel |
| `Ctrl+Shift+3` | Sidebar: Search panel |
| `Ctrl+Shift+L` | Toggle sidebar |
| `Ctrl+/` | Toggle source mode |
| `F8` | Focus mode |
| `F9` | Typewriter mode |
| `F11` | Fullscreen |
| `Ctrl+Shift+=` | Zoom in |
| `Ctrl+Shift+-` | Zoom out |
| `Ctrl+Shift+0` | Reset zoom |

## Performance

Measured honestly, with the environment stated — no rounded-down
marketing numbers:

- **Application-side startup is ~12 ms.** In segmented profiling
  (`OPENMD_PROFILE_STARTUP=1`), OpenMD's own serial segment
  before the first frame is about 12 ms for an empty window
  (~15 ms opening a small file); font/config/draft preparation
  runs on a background thread overlapped with graphics
  initialization.
- **First frame under software rendering: ~160–175 ms.** Our CI
  measurements run under Xvfb + Mesa llvmpipe (no GPU), where GL
  context creation (~146 ms) and software presentation (~84 ms)
  dominate and cannot be compressed by application code. On a
  real GPU we estimate 55–99 ms to first frame — that is an
  estimate, not yet measured on real hardware.
- **Large files** — a 5.0 MB / 21,122-line document opens to
  first frame in roughly 0.3–0.6 s in the same software-rendered
  environment (virtualized rendering; only visible blocks are
  laid out), where Typora 1.14.9 refuses files above ~2 MB.
  Editing commits re-parse incrementally (~6 ms on that file
  instead of a full re-parse).
- **Size** — one stripped binary, about 26 MB (fat LTO since
  v16; ~13 MB gzipped), versus Typora's ~405 MB installed.

Details and history: [`CHANGELOG.md`](CHANGELOG.md).

## Known gaps

OpenMD is usable day to day, but not finished. Headlines:

- macOS packages, `.msi`/`.dmg` and code signing are pending.
  macOS native tabs are intentionally not implemented
  (multi-window instead).
- Sub-100 ms cold start is not reached under software rendering
  (see Performance); real-GPU numbers are unverified.
- Complex-text shaping is a minimal implementation (Arabic
  joining, simplified bidi); full GSUB ligatures, nested bidi
  and Thai combining marks need a real shaper. Emoji ZWJ
  sequences render split in the GUI.
- Some diagram types are approximations (C4/block containers,
  architecture edges, venn syntax). Cross-block selection has
  known boundaries: keyboard extension needs an existing
  document selection, and RTL/Indic offsets are approximated.
- Pandoc round-trips are tested at the JSON/synthetic level;
  real-Pandoc verification of every format is incomplete.

## Building from source

```sh
export PATH="$HOME/.cargo/bin:$PATH"   # if cargo is not on PATH yet
cargo build --release -p openmd-app
./target/release/openmd [file-or-folder]
cargo test --workspace
```

A Rust toolchain and a C compiler are enough on Linux;
libhunspell headers are not needed (spellcheck dlopens it at
runtime). If `libhunspell.so` lives in a non-standard directory
on your machine and linking fails to find it, add
`LIBRARY_PATH=<dir-containing-libhunspell.so>` to the build
command. Building on your own system also links against your
glibc, which is how to run OpenMD on distributions older than
the release floor (glibc < 2.35).

Release packages are built with `packaging/build-tar.sh
<binary> <version> [outdir]` (`.tar.gz` + `.tar.xz`) and
`packaging/build-deb.sh` (`.deb`). Contributing:
[`CONTRIBUTING.md`](CONTRIBUTING.md).

## Project notes

[Winc](https://github.com/DEEIX-AI/Winc) is a reference for two
things only: the choice of Rust as the implementation language,
and the performance bar (fast startup, fast file opening, no
input lag). It is not a feature or architecture reference —
OpenMD does not copy any Winc features, and its math/diagram
features follow Typora's behavior with our own implementation.
Winc is GPL-3.0; OpenMD is MIT and contains no Winc code.
Likewise, no Typora CSS, themes, icons or other assets are used;
themes and UI are our own.

Version history: [`CHANGELOG.md`](CHANGELOG.md).

## License

MIT — see [`LICENSE`](LICENSE).
