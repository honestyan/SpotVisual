#!/bin/sh
# Build SpotVisual-<version>-x86_64.AppImage from target/release/spotvisual.
# Usage: packaging/appimage.sh <output-dir>
# Graphics, audio and Wayland libraries come from the host, as with the archive.
set -eu
cd "$(dirname "$0")/.."
OUT="${1:?output directory}"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
VERSION="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)"
GH="https://github.com/AppImage"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT INT TERM

# Pinned tools, checked before use.
curl -fsSL "$GH/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage" -o "$TMP/tool"
curl -fsSL "$GH/type2-runtime/releases/download/20251108/runtime-x86_64" -o "$TMP/runtime"
sha256sum -c - <<SUMS
ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0  $TMP/tool
2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d  $TMP/runtime
SUMS
chmod +x "$TMP/tool"

DIR="$TMP/SpotVisual.AppDir"
install -Dm755 target/release/spotvisual "$DIR/usr/bin/spotvisual"
ln -s usr/bin/spotvisual "$DIR/AppRun"
install -m644 packaging/spotvisual.desktop packaging/spotvisual.svg "$DIR/"
ln -s spotvisual.svg "$DIR/.DirIcon"
DOC="$DIR/usr/share/doc/spotvisual"
install -Dm644 -t "$DOC" LICENSE-MIT LICENSE-APACHE assets/fonts/OFL-*.txt \
    assets/fonts/LICENSE-Lucide.txt
install -m644 assets/fonts/OFL.txt "$DOC/OFL-Inter.txt"

# Extract-and-run: build machines often have no FUSE.
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$TMP/tool" --no-appstream \
    --runtime-file "$TMP/runtime" "$DIR" "$OUT/SpotVisual-$VERSION-x86_64.AppImage"
