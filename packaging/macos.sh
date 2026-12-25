#!/bin/bash
# Build SpotVisual-<version>-macos-universal.dmg from the two release binaries.
# usage: packaging/macos.sh <output dir>   (run from the repository root)
set -euo pipefail
OUT=$1
VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

APP="$TMP/dmg/SpotVisual.app/Contents"
mkdir -p "$APP/MacOS" "$APP/Resources/licenses" "$TMP/icon.iconset"
lipo -create -output "$APP/MacOS/spotvisual" \
    target/{aarch64,x86_64}-apple-darwin/release/spotvisual
for s in 16 32 128 256 512; do
    sips -z $s $s packaging/spotvisual-macos.png --out "$TMP/icon.iconset/icon_${s}x$s.png" >/dev/null
    d=$((s * 2))
    sips -z $d $d packaging/spotvisual-macos.png --out "$TMP/icon.iconset/icon_${s}x$s@2x.png" >/dev/null
done
iconutil -c icns "$TMP/icon.iconset" -o "$APP/Resources/spotvisual.icns"
cp LICENSE-MIT LICENSE-APACHE assets/fonts/OFL-*.txt assets/fonts/LICENSE-Lucide.txt "$APP/Resources/licenses/"
cp assets/fonts/OFL.txt "$APP/Resources/licenses/OFL-Inter.txt"
cat >"$APP/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>SpotVisual</string>
    <key>CFBundleIdentifier</key><string>io.github.honestyan.SpotVisual</string>
    <key>CFBundleExecutable</key><string>spotvisual</string>
    <key>CFBundleIconFile</key><string>spotvisual</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$VERSION</string>
    <key>LSMinimumSystemVersion</key><string>${MACOSX_DEPLOYMENT_TARGET:-11.0}</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.music</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$APP/Info.plist"
# Ad-hoc signature: Apple silicon runs nothing without one. Not notarized.
codesign --force --sign - "$TMP/dmg/SpotVisual.app"
codesign --verify --strict "$TMP/dmg/SpotVisual.app"
ln -s /Applications "$TMP/dmg/Applications"
# On the build machines this fails now and then with "Resource busy".
for try in 1 2 3 4 5; do
    hdiutil create -volname SpotVisual -srcfolder "$TMP/dmg" -format UDZO -ov \
        "$OUT/SpotVisual-$VERSION-macos-universal.dmg" && break
    [ $try -lt 5 ] || exit 1
    sleep 10
done
