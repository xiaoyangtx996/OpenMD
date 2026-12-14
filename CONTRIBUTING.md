# Contributing to OpenMD

Thanks for your interest. OpenMD is a Typora-style Markdown editor
in Rust — deliberately Markdown-only (no Git, terminal, LSP, Vim
mode or IDE features). Contributions that keep it fast and focused
are welcome. Issues and pull requests in English or 中文 are both
fine.

## Building

```sh
export PATH="$HOME/.cargo/bin:$PATH"   # if cargo is not on PATH yet
cargo build --release -p openmd-app
./target/release/openmd [file-or-folder]
```

- Rust toolchain + a C compiler are enough on Linux. libhunspell
  headers are **not** needed: spellcheck dlopens `libhunspell` at
  runtime and is simply paused when it is absent.
- If your machine keeps `libhunspell.so` in a non-standard
  directory and linking fails to find it, point the linker at it:
  `LIBRARY_PATH=<dir-containing-libhunspell.so> cargo build --release -p openmd-app`.

## Testing

```sh
cargo test --workspace
```

All tests must pass before a change is merged. For GUI-affecting
changes, also run the app (a virtual display such as Xvfb works)
and check the affected flow by hand; a screenshot in the PR helps.

## Layout

- `crates/openmd-core` — rope-backed document model, undo/redo,
  word counts. No UI dependencies.
- `crates/openmd-markdown` — parsing (pulldown-cmark) into the
  block model, TeX/diagram parsing, HTML/Pandoc export. No UI
  dependencies.
- `crates/openmd-app` — the eframe/egui application (binary
  `openmd`): rendering, menus, settings, PDF/PNG export, spellcheck.
- `packaging/` — install docs, `.desktop` entry, icons,
  `build-tar.sh` / `build-deb.sh` release packaging.
- `image/` — project logo and README assets.

## Commit conventions

- One logical change per commit; keep unrelated fixes separate.
- Subject line: short imperative summary, optionally prefixed with
  the area, e.g. `v15 ui: ...`, `fix(pdf): ...`, `docs: ...`.
- Explain *why* in the body when it is not obvious; note how the
  change was verified (tests run, manual GUI check, benchmark).
- Do not commit build output (`target/`, `dist/`) or local config.

## Ground rules

- **Do not copy Typora's assets.** No Typora CSS, themes, icons,
  fonts, images or text. Match its *behavior* with your own
  implementation and your own colors/wording, as the built-in
  themes do. The same applies to Winc (GPL-3.0): it is a
  reference for language choice and the performance bar only —
  no Winc code or features.
- Performance claims need measurements. If you change startup,
  parsing or rendering hot paths, measure before/after on the same
  machine and say what environment you measured in (a software-
  rendered Xvfb number is not a real-GPU number).
- Extension syntax (math, diagrams, callouts, …) stays off by
  default, matching Typora; new extensions need a settings switch.
- Unsupported input should degrade visibly (fall back to source
  text, show a placeholder, print an error) — never silently
  render something wrong or lose user text.

## License

By contributing you agree that your contributions are licensed
under the MIT License (see `LICENSE`).
