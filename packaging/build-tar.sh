#!/bin/sh
# Build the Linux release tarballs (.tar.gz and .tar.xz) for OpenMD
# from an already-built release binary.
#
# Usage:
#   cargo build --release -p openmd-app
#   packaging/build-tar.sh <binary> <version> [outdir]
#
# Example:
#   packaging/build-tar.sh target/release/openmd 15.0.0 dist
#
# Produces, in [outdir] (default: dist/):
#   openmd-<version>-linux-x86_64.tar.gz
#   openmd-<version>-linux-x86_64.tar.xz
#
# Each archive contains a single top-level directory
# openmd-<version>-linux-x86_64/ holding:
#   openmd                      the binary (0755)
#   packaging/openmd.desktop    desktop entry (0644)
#   packaging/openmd.svg        scalable icon (0644)
#   packaging/openmd.png        256x256 icon (0644)
#   LICENSE                     MIT license (0644)
#   INSTALL.md                  install instructions (0644)
#   UPDATE.md                   update / file-association notes (0644)
# so the steps in INSTALL.md work verbatim after unpacking.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)

if [ $# -lt 2 ] || [ $# -gt 3 ]; then
    echo "usage: $0 <binary> <version> [outdir]" >&2
    echo "example: $0 target/release/openmd 15.0.0 dist" >&2
    exit 1
fi

BIN=$1
VERSION=$2
OUT=${3:-"$ROOT/dist"}

if [ ! -f "$BIN" ] || [ ! -x "$BIN" ]; then
    echo "build-tar: binary not found or not executable: $BIN" >&2
    echo "build it first: cargo build --release -p openmd-app" >&2
    exit 1
fi

# Version must be a plain dotted number (15.0.0), matching the
# release tag / `openmd --version` format; anything else would
# produce a misleading archive name.
case "$VERSION" in
    *[!0-9.]*|.*|*.|*..*|'')
        echo "build-tar: invalid version: $VERSION (expected e.g. 15.0.0)" >&2
        exit 1 ;;
    [0-9]*.[0-9]*.[0-9]*) ;;
    *)
        echo "build-tar: invalid version: $VERSION (expected e.g. 15.0.0)" >&2
        exit 1 ;;
esac

for tool in tar gzip xz; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "build-tar: required tool not found on PATH: $tool" >&2
        exit 1
    fi
done

for f in packaging/openmd.desktop packaging/openmd.svg \
         packaging/openmd.png LICENSE packaging/INSTALL.md \
         packaging/UPDATE.md; do
    if [ ! -f "$ROOT/$f" ]; then
        echo "build-tar: missing package file: $ROOT/$f" >&2
        exit 1
    fi
done

NAME="openmd-$VERSION-linux-x86_64"

STAGE=$(mktemp -d)
chmod 755 "$STAGE"
trap 'rm -rf "$STAGE"' EXIT

# --- payload -------------------------------------------------------
# install -D creates parent directories; modes are pinned here
# (binary 0755, everything else 0644) regardless of umask or the
# modes in the checkout.
install -Dm755 "$BIN" "$STAGE/$NAME/openmd"
install -Dm644 "$ROOT/packaging/openmd.desktop" \
    "$STAGE/$NAME/packaging/openmd.desktop"
install -Dm644 "$ROOT/packaging/openmd.svg" \
    "$STAGE/$NAME/packaging/openmd.svg"
install -Dm644 "$ROOT/packaging/openmd.png" \
    "$STAGE/$NAME/packaging/openmd.png"
install -Dm644 "$ROOT/LICENSE" "$STAGE/$NAME/LICENSE"
install -Dm644 "$ROOT/packaging/INSTALL.md" "$STAGE/$NAME/INSTALL.md"
install -Dm644 "$ROOT/packaging/UPDATE.md" "$STAGE/$NAME/UPDATE.md"
find "$STAGE/$NAME" -type d -exec chmod 755 {} +

mkdir -p "$OUT"

# --- archives ------------------------------------------------------
# Build one uncompressed tar, then compress it both ways so the
# .tar.gz and .tar.xz payloads are byte-identical. GNU tar flags
# (sorted names, root ownership) keep the archives reproducible
# when available; fall back to plain tar otherwise.
TARFILE="$STAGE/$NAME.tar"
if tar --version 2>/dev/null | grep -q "GNU tar"; then
    tar --sort=name --owner=0 --group=0 --numeric-owner \
        -cf "$TARFILE" -C "$STAGE" "$NAME"
else
    tar -cf "$TARFILE" -C "$STAGE" "$NAME"
fi

gzip -n -c "$TARFILE" > "$OUT/$NAME.tar.gz"
xz -c "$TARFILE" > "$OUT/$NAME.tar.xz"

echo "$OUT/$NAME.tar.gz"
echo "$OUT/$NAME.tar.xz"
