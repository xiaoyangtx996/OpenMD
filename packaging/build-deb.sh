#!/bin/sh
# Build a Debian package (.deb) for OpenMD from an already-built
# release binary. No debhelper / cargo-deb needed: this stages the
# usual FHS layout and calls dpkg-deb directly.
#
# Usage:
#   cargo build --release -p openmd-app
#   packaging/build-deb.sh [path-to-openmd-binary] [output-dir]
#
# Defaults: binary = target/release/openmd, output dir = dist/.
# The package version is read from the binary itself
# (`openmd --version`), so it can never drift from the code.
# Architecture comes from `dpkg --print-architecture` of the build
# machine; cross-built binaries need OPENMD_DEB_ARCH set explicitly.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
BIN=${1:-"$ROOT/target/release/openmd"}
OUT=${2:-"$ROOT/dist"}
ARCH=${OPENMD_DEB_ARCH:-$(dpkg --print-architecture)}

if [ ! -x "$BIN" ]; then
    echo "build-deb: binary not found or not executable: $BIN" >&2
    echo "build it first: cargo build --release -p openmd-app" >&2
    exit 1
fi

case "$ARCH" in
    *[!a-z0-9-]*|'') echo "build-deb: invalid architecture: $ARCH" >&2; exit 1 ;;
esac

VERSION=$("$BIN" --version | awk '{print $2}')
case "$VERSION" in
    *[!0-9.]*|.*|*.|*..*|'')
        echo "build-deb: cannot parse version from '$BIN --version'" >&2; exit 1 ;;
    [0-9]*.[0-9]*.[0-9]*) ;;
    *) echo "build-deb: cannot parse version from '$BIN --version'" >&2; exit 1 ;;
esac

STAGE=$(mktemp -d)
chmod 755 "$STAGE"
trap 'rm -rf "$STAGE"' EXIT

# --- payload -------------------------------------------------------
install -Dm755 "$BIN" "$STAGE/usr/bin/openmd"
install -Dm644 "$ROOT/packaging/openmd.desktop" \
    "$STAGE/usr/share/applications/openmd.desktop"
install -Dm644 "$ROOT/packaging/openmd.svg" \
    "$STAGE/usr/share/icons/hicolor/scalable/apps/openmd.svg"
install -Dm644 "$ROOT/packaging/openmd.png" \
    "$STAGE/usr/share/icons/hicolor/256x256/apps/openmd.png"
install -Dm644 "$ROOT/LICENSE" "$STAGE/usr/share/doc/openmd/copyright"
install -Dm644 "$ROOT/packaging/INSTALL.md" \
    "$STAGE/usr/share/doc/openmd/INSTALL.md"
install -Dm644 "$ROOT/packaging/UPDATE.md" \
    "$STAGE/usr/share/doc/openmd/UPDATE.md"

# Installed size in KiB, as dpkg expects.
SIZE=$(du -sk "$STAGE/usr" | awk '{print $1}')

# --- dependencies, derived from the binary -------------------------
# The glibc floor is the highest non-weak GLIBC_x.y symbol version
# the binary actually references (weak references, e.g. the
# optional GLIBC_2.39 process-spawning symbols, must not raise the
# floor). Hard-linked libraries (DT_NEEDED) are mapped to Debian
# packages. A locally built binary on a newer glibc therefore
# produces a package apt refuses on older releases, instead of one
# that installs and cannot start. If objdump is unavailable or the
# binary is not ELF, fall back to the documented release floor
# (2.35, see INSTALL.md) with a loud warning.
GLIBC_FLOOR=""
DEPENDS=""
add_dep() {
    case ", $DEPENDS," in
        *", $1,"*) ;;
        *) DEPENDS=${DEPENDS:+$DEPENDS, }$1 ;;
    esac
}
if command -v objdump >/dev/null 2>&1 && objdump -p "$BIN" >/dev/null 2>&1; then
    GLIBC_FLOOR=$(objdump -T "$BIN" 2>/dev/null | awk '
        /\(GLIBC_[0-9]+\.[0-9]+\)/ {
            # Weak symbols carry a "w" flag field; skip them.
            weak = 0
            for (i = 1; i <= NF; i++) if ($i == "w") weak = 1
            if (weak) next
            for (i = 1; i <= NF; i++) {
                if ($i ~ /^\(GLIBC_[0-9]+\.[0-9]+\)$/) {
                    v = $i; gsub(/[()]/, "", v); sub(/^GLIBC_/, "", v)
                    split(v, a, ".")
                    if (a[1] * 1000 + a[2] > best) { best = a[1] * 1000 + a[2]; floor = v }
                }
            }
        }
        END { if (floor != "") print floor }')
    # Map DT_NEEDED sonames to packages. libm/libdl/libpthread/
    # librt and the loader are part of libc6 on modern Debian.
    for soname in $(objdump -p "$BIN" | awk '$1 == "NEEDED" { print $2 }'); do
        case "$soname" in
            libc.so.6|libm.so.6|libdl.so.2|libpthread.so.0|librt.so.1|ld-linux*.so.*)
                if [ -n "$GLIBC_FLOOR" ]; then
                    add_dep "libc6 (>= $GLIBC_FLOOR)"
                else
                    add_dep "libc6"
                fi ;;
            libgcc_s.so.1) add_dep "libgcc-s1" ;;
            libstdc++.so.6) add_dep "libstdc++6" ;;
            libxkbcommon.so.0) add_dep "libxkbcommon0" ;;
            libxkbcommon-x11.so.0) add_dep "libxkbcommon-x11-0" ;;
            libwayland-client.so.0) add_dep "libwayland-client0" ;;
            libwayland-cursor.so.0) add_dep "libwayland-cursor0" ;;
            libwayland-egl.so.1) add_dep "libwayland-egl1" ;;
            libGL.so.1) add_dep "libgl1" ;;
            libEGL.so.1) add_dep "libegl1" ;;
            libX11.so.6) add_dep "libx11-6" ;;
            libX11-xcb.so.1) add_dep "libx11-xcb1" ;;
            libxcb.so.1) add_dep "libxcb1" ;;
            libXcursor.so.1) add_dep "libxcursor1" ;;
            libXi.so.6) add_dep "libxi6" ;;
            libXrender.so.1) add_dep "libxrender1" ;;
            libfontconfig.so.1) add_dep "libfontconfig1" ;;
            libfreetype.so.6) add_dep "libfreetype6" ;;
            *)
                echo "build-deb: WARNING: no package mapping for NEEDED $soname; add one to build-deb.sh" >&2 ;;
        esac
    done
else
    echo "build-deb: WARNING: objdump unavailable or binary not ELF; assuming glibc floor 2.35" >&2
fi
if [ -z "$DEPENDS" ]; then
    DEPENDS="libc6 (>= ${GLIBC_FLOOR:-2.35}), libgcc-s1"
fi
# GUI libraries the binary dlopens (winit/glutin: X11 + Wayland +
# EGL/GL). They are not DT_NEEDED, so the derivation above cannot
# see them; without them a minimal Debian installs fine and then
# the window never opens, so they are Depends, not Recommends.
# libhunspell is dlopened too but only gates spellcheck, and the
# portal / CJK font are runtime niceties: those stay Recommends.
for pkg in libxkbcommon0 libxkbcommon-x11-0 libwayland-client0 \
           libwayland-egl1 libegl1 libgl1 libx11-6 libx11-xcb1 \
           libxcb1 libxcursor1 libxi6 libxrender1; do
    add_dep "$pkg"
done
echo "build-deb: Depends: $DEPENDS" >&2

# --- control -------------------------------------------------------
mkdir -p "$STAGE/DEBIAN"
chmod 755 "$STAGE/DEBIAN"
find "$STAGE/usr" -type d -exec chmod 755 {} +
cat > "$STAGE/DEBIAN/control" <<EOF
Package: openmd
Version: $VERSION
Section: editors
Priority: optional
Architecture: $ARCH
Maintainer: OpenMD contributors <xiaoyangtx996@users.noreply.github.com>
Installed-Size: $SIZE
Depends: $DEPENDS
Recommends: libhunspell-1.7-0, xdg-desktop-portal, fonts-noto-cjk
Homepage: https://github.com/xiaoyangtx996/OpenMD
Description: Typora-style WYSIWYG Markdown editor
 OpenMD is a fast, single-binary Markdown editor with a
 Typora-style WYSIWYG preview, math and diagram rendering,
 spellcheck, and HTML/PDF/Pandoc export. It edits Markdown
 files only.
 .
 The .desktop entry registers OpenMD for text/markdown, so it
 appears in "Open With" menus; make it the default with:
   xdg-mime default openmd.desktop text/markdown
EOF

# Refresh the desktop/icon caches when the tools exist. The package
# deliberately does NOT steal the default-handler association for
# text/markdown: that is the user's choice (see UPDATE.md).
cat > "$STAGE/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
exit 0
EOF
chmod 755 "$STAGE/DEBIAN/postinst"
cp "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/postrm"
chmod 755 "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/postrm"
chmod 644 "$STAGE/DEBIAN/control"

mkdir -p "$OUT"
DEB="$OUT/openmd_${VERSION}_${ARCH}.deb"
dpkg-deb --build --root-owner-group "$STAGE" "$DEB" >/dev/null
echo "$DEB"
