# Installing OpenMD (Linux)

OpenMD is a single self-contained binary (`openmd`). There is no
installer and nothing is written outside your home directory:
settings, dictionaries and drafts live under `~/.config/openmd/`.

## System requirements

| Requirement | Needed for | Notes |
|---|---|---|
| **glibc ≥ 2.35** | running at all | The release binary is built on Ubuntu 24.04 (glibc 2.39), but its hard symbol-version floor is 2.35 (`hypotf` from libm; everything else needs ≤ 2.34). Ubuntu 22.04+ (2.35), Debian 12+ (2.36), Fedora 36+ and Arch qualify. On glibc < 2.39 the loader may print a harmless `weak version 'GLIBC_2.39' not found` warning (two optional Rust-std process-spawning symbols are weak-linked) — the app runs normally. Ubuntu 20.04 / Debian 11 (glibc 2.31) cannot run it; build from source there (see below). |
| X11 or Wayland + OpenGL (Mesa) | the GUI window | Any normal desktop session. Headless export (`--export-html` / `--export-pdf`) needs no display. |
| `xdg-desktop-portal` (+ a backend such as `-gtk` or `-kde`) | native open/save dialogs | Without a portal, file dialogs may fall back or fail; editing, saving via Ctrl+S and drag-and-drop still work. Most desktops ship this already. |
| libhunspell (`libhunspell-1.7.so.0`) | **optional** — spellcheck only | Loaded at runtime. If it is missing, OpenMD starts normally and spellcheck is paused with an explanation in Settings → Editor. Install your distro's `libhunspell-1.7-0` (Debian/Ubuntu), `hunspell` (Fedora/Arch) package to enable it. Dictionaries: a built-in English (en_US) dictionary is included; other languages are picked up from `/usr/share/hunspell` automatically, or downloaded from Settings → Editor (40+ languages; the download is built into OpenMD over HTTPS — no `curl` or other external tool needed). |
| A CJK font | **optional** — full Chinese/Japanese/Korean coverage | OpenMD finds Noto CJK, Source Han, WenQuanYi and user fonts (`~/.local/share/fonts`) on all common distros. With no CJK font installed, an embedded subset (~6900 Hanzi: GB2312 plus common name characters) is used, so Chinese still renders — installing `fonts-noto-cjk` (Debian/Ubuntu), `noto-fonts-cjk` (Arch) or `google-noto-sans-cjk-fonts` (Fedora) gives full coverage. |
| `libxkbcommon-x11` (`libxkbcommon-x11.so.0`) | the GUI window on X11 | Loaded by the windowing stack. Most desktops ship it; on minimal installs add `libxkbcommon-x11-0` (Debian/Ubuntu), `libxkbcommon-x11` (Fedora/Arch). Without it the window may fail to open. Headless export needs neither this nor a display. |

Check your glibc version with `ldd --version`.

## Install

From the release tarball (`.tar.xz` and `.tar.gz` contain the
same files; pick either):

```sh
tar -xJf openmd-<version>-linux-x86_64.tar.xz
# …or, for the gzip variant:
# tar -xzf openmd-<version>-linux-x86_64.tar.gz
cd openmd-<version>-linux-x86_64
```

The unpacked directory contains the `openmd` binary, `LICENSE`,
this file (`INSTALL.md`), `UPDATE.md`, and `packaging/` with the
desktop entry and icons. Install from inside it:

# Binary (user-local, no sudo):
install -Dm755 openmd ~/.local/bin/openmd

# Desktop entry + icon (optional, for the app launcher / file association):
install -Dm644 packaging/openmd.desktop ~/.local/share/applications/openmd.desktop
install -Dm644 packaging/openmd.svg     ~/.local/share/icons/hicolor/scalable/apps/openmd.svg
install -Dm644 packaging/openmd.png     ~/.local/share/icons/hicolor/256x256/apps/openmd.png
```

Make sure `~/.local/bin` is on your `PATH`, then run `openmd`
(optionally with a file or folder: `openmd notes.md`).

For a system-wide install, use `/usr/local/bin`,
`/usr/local/share/applications` and `/usr/local/share/icons/...`
instead (with `sudo`).

## Uninstall

```sh
rm ~/.local/bin/openmd \
   ~/.local/share/applications/openmd.desktop \
   ~/.local/share/icons/hicolor/scalable/apps/openmd.svg \
   ~/.local/share/icons/hicolor/256x256/apps/openmd.png
rm -rf ~/.config/openmd   # settings, dictionaries, drafts (optional)
```

## Debian package (.deb)

Each release also ships a `.deb` for Debian/Ubuntu (amd64).
Download `openmd_<version>_amd64.deb` from the release page and
install it with apt (the `./` prefix matters — it tells apt this
is a local file, not a repository package):

```sh
sudo apt install ./openmd_<version>_amd64.deb
```

The package installs the binary to `/usr/bin`, the desktop entry
(with `text/markdown` file association) and icons, and declares
the glibc floor (≥ 2.35) plus the GUI libraries (including
`libxkbcommon-x11-0`) as dependencies, so apt pulls in anything
missing and refuses the package on too-old releases. libhunspell,
the portal and a CJK font are `Recommends`, matching their
optional status above. Uninstall with `sudo apt remove openmd`.

To build the `.deb` yourself from a release binary (no debhelper
needed):

```sh
cargo build --release -p openmd-app
packaging/build-deb.sh            # -> dist/openmd_<version>_<arch>.deb
sudo apt install ./dist/openmd_*.deb
```

Updates and making OpenMD the default Markdown editor:
see `packaging/UPDATE.md` (`openmd --check-update` queries the
GitHub Releases channel; nothing phones home unasked).

## Building from source (older glibc, other architectures)

```sh
# Rust toolchain + a C compiler; libhunspell headers are NOT needed
# (it is dlopened at runtime).
cargo build --release -p openmd-app
./target/release/openmd
```

A binary built on your own system links against your glibc, so
this is the way to run OpenMD on Ubuntu 20.04 / Debian 11.

## Troubleshooting

- **`version 'GLIBC_2.35' not found`** (or a higher hard version) —
  your distro's glibc is too old. Upgrade the distro or build from
  source (above). A **`weak version 'GLIBC_2.39' not found`**
  warning, by contrast, is harmless: those symbols are optional
  and the app runs without them.
- **Spellcheck says libhunspell was not found** — install the
  libhunspell package named in the table above, or point
  `OPENMD_HUNSPELL_LIB=/path/to/libhunspell.so.0` at a copy.
  Everything else works without it, including headless export.
- **Chinese shows as boxes for rare characters** — install a
  system CJK font (see table); the embedded subset covers GB2312 plus common name characters,
  not the full CJK block. Extra font folders can be added with
  `OPENMD_CJK_FONT_DIRS=/path/one:/path/two`.
- **Window does not open / `libxkbcommon-x11.so.0` not found** —
  install `libxkbcommon-x11-0` (Debian/Ubuntu) or your distro's
  equivalent (see the table above); the `.deb` declares it as a
  dependency, so this mainly affects tarball installs on minimal
  systems.
- **Open/save dialog does not appear** — install
  `xdg-desktop-portal` and a backend for your desktop.
