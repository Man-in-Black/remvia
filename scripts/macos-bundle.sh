#!/usr/bin/env bash
# Baut Remvia.app aus remvia-agent (Hauptprogramm) und remvia-ui.
#
#   scripts/macos-bundle.sh <verzeichnis-mit-binaries> <ziel/Remvia.app> [version]
#
# Ad-hoc-signiert: macOS merkt sich die Freigaben (Bildschirmaufnahme,
# Bedienungshilfen) für die App; nach einem Update ggf. neu erteilen.
set -euo pipefail

bin=$1
app=$2
version=${3:-0.1.0}

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin/remvia-agent" "$bin/remvia-ui" "$app/Contents/MacOS/"
cp "$(dirname "$0")/../packaging/macos/remvia.icns" "$app/Contents/Resources/remvia.icns"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Remvia</string>
    <key>CFBundleDisplayName</key><string>Remvia</string>
    <key>CFBundleIdentifier</key><string>org.remvia.agent</string>
    <key>CFBundleExecutable</key><string>remvia-agent</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleIconFile</key><string>remvia</string>
    <key>CFBundleShortVersionString</key><string>${version}</string>
    <key>CFBundleVersion</key><string>${version}</string>
    <!-- ScreenCaptureKit gibt es ab macOS 12.3. -->
    <key>LSMinimumSystemVersion</key><string>12.3</string>
    <!-- Der Agent selbst hat kein Dock-Symbol; die Fenster (remvia-ui) schon. -->
    <key>LSUIElement</key><true/>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

codesign --force --deep --sign - "$app"
echo "→ $app"
