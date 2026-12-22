#!/bin/sh
# SpotVisual installer: downloads the latest release for Linux x86_64, checks
# its SHA-256 and installs it for the current user. Never uses sudo and never
# installs system packages.
#
#   curl -fsSL https://raw.githubusercontent.com/honestyan/SpotVisual/main/install.sh | sh
#
# Options (environment):  SPOTVISUAL_VERSION=v0.1.0  pin a release (default: latest)
#                         PREFIX=$HOME/.local        install prefix
# Uninstall:              curl -fsSL .../install.sh | sh -s -- --uninstall
set -eu

REPO="honestyan/SpotVisual"
TARGET="x86_64-unknown-linux-gnu"
ASSET="spotvisual-$TARGET.tar.gz"
PREFIX="${PREFIX:-$HOME/.local}"
BIN_DIR="$PREFIX/bin"
APP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
DESKTOP="$APP_DIR/spotvisual.desktop"
ICON="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/scalable/apps/spotvisual.svg"

say() { printf 'spotvisual: %s\n' "$*"; }
die() { printf 'spotvisual: error: %s\n' "$*" >&2; exit 1; }

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$BIN_DIR/spotvisual" "$DESKTOP" "$ICON"
    say "removed $BIN_DIR/spotvisual and $DESKTOP"
    say "settings and cache are kept in ~/.config/spotvisual and ~/.cache/spotvisual"
    exit 0
fi

[ "$(uname -s)" = "Linux" ] || die "only Linux is supported"
[ "$(uname -m)" = "x86_64" ] || die "only x86_64 builds are published; build from source on $(uname -m)"
for tool in curl tar sha256sum; do
    command -v "$tool" >/dev/null 2>&1 || die "'$tool' is required"
done

if [ -n "${SPOTVISUAL_VERSION:-}" ]; then
    BASE="https://github.com/$REPO/releases/download/$SPOTVISUAL_VERSION"
else
    BASE="https://github.com/$REPO/releases/latest/download"
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT INT TERM

say "downloading $ASSET (${SPOTVISUAL_VERSION:-latest})"
curl -fsSL "$BASE/$ASSET" -o "$TMP/$ASSET" || die "download failed: $BASE/$ASSET"
curl -fsSL "$BASE/$ASSET.sha256" -o "$TMP/$ASSET.sha256" || die "checksum download failed"
(cd "$TMP" && sha256sum -c "$ASSET.sha256" >/dev/null) || die "checksum mismatch, not installing"

tar -xzf "$TMP/$ASSET" -C "$TMP"
mkdir -p "$BIN_DIR" "$APP_DIR"
install -m 0755 "$TMP/spotvisual-$TARGET/spotvisual" "$BIN_DIR/spotvisual"

# Releases before 0.3.0 have no icon.
if [ -f "$TMP/spotvisual-$TARGET/spotvisual.svg" ]; then
    mkdir -p "$(dirname "$ICON")"
    install -m 0644 "$TMP/spotvisual-$TARGET/spotvisual.svg" "$ICON"
fi

cat > "$DESKTOP" <<DESKTOP_EOF
[Desktop Entry]
Type=Application
Name=SpotVisual
Comment=See the sound: kinetic-typography lyrics visualizer
Exec=$BIN_DIR/spotvisual
Icon=spotvisual
Terminal=false
Categories=AudioVideo;Audio;Player;
StartupNotify=true
DESKTOP_EOF

say "installed $("$BIN_DIR/spotvisual" --version) to $BIN_DIR/spotvisual"
say "added SpotVisual to the app menu ($DESKTOP)"
case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *) say "note: $BIN_DIR is not on your PATH; add it to run 'spotvisual' from a terminal" ;;
esac
say "run 'spotvisual doctor' to check graphics and audio, or open SpotVisual from the app menu"
