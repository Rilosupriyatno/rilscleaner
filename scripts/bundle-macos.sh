#!/bin/sh
# Build RilsCleaner.app from a compiled binary.
# Usage: scripts/bundle-macos.sh <binary> <output-folder>
set -e
BIN="$1"
DEST="$2"
[ -x "$BIN" ] && [ -n "$DEST" ] || {
  echo "Pakai: $0 <binary> <folder-tujuan>" >&2
  exit 1
}
cd "$(dirname "$0")/.."
APP="$DEST/RilsCleaner.app/Contents"
mkdir -p "$APP/MacOS" "$APP/Resources"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
SET="$TMP/RilsCleaner.iconset"
mkdir "$SET"
for s in 16 32 128 256 512; do
  sips -z $s $s assets/icon.png --out "$SET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s*2)) $((s*2)) assets/icon.png --out "$SET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$SET" -o "$APP/Resources/RilsCleaner.icns"

VER=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cat > "$APP/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDisplayName</key><string>RilsCleaner</string>
	<key>CFBundleExecutable</key><string>RilsCleaner</string>
	<key>CFBundleIconFile</key><string>RilsCleaner</string>
	<key>CFBundleIdentifier</key><string>local.rilscleaner</string>
	<key>CFBundleName</key><string>RilsCleaner</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>$VER</string>
	<key>CFBundleVersion</key><string>$VER</string>
	<key>LSMinimumSystemVersion</key><string>11.0</string>
	<key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

# macOS shows the menu-bar name from the bundle's own executable, so copy (not link) it.
rm -f "$APP/MacOS/RilsCleaner"  # a fresh file, so macOS does not reuse the old signature
cp "$BIN" "$APP/MacOS/RilsCleaner"
codesign --force --deep --sign - "$DEST/RilsCleaner.app" 2>/dev/null || true
touch "$DEST/RilsCleaner.app"   # make Finder and Launchpad reread the icon
