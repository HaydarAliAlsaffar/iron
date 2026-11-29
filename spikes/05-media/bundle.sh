#!/bin/bash
# Terminal shells may not have Rust on PATH yet.
export PATH="$HOME/.cargo/bin:$PATH"
# Spike 05: wrap the spike 01 tabs binary in a minimal .app so macOS will ask
# for camera, mic and screen access (a bare binary has no usage strings, and
# macOS kills an app that touches the camera without them).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
src="$here/../01-tabs/app/src-tauri"
app="$here/out/Media Spike.app"

(cd "$src" && cargo build --release)
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp "$src/target/release/tabs-spike" "$app/Contents/MacOS/tabs-spike"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>dev.spike.media</string>
  <key>CFBundleName</key><string>Media Spike</string>
  <key>CFBundleExecutable</key><string>tabs-spike</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.0.1</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSCameraUsageDescription</key><string>Web pages you allow can use the camera.</string>
  <key>NSMicrophoneUsageDescription</key><string>Web pages you allow can use the microphone.</string>
</dict></plist>
PLIST
# Ad-hoc signature only (no Apple Developer account), so TCC can track the app.
codesign --force --deep --sign - "$app"
echo "Built: $app"
echo "Open it with: open \"$app\""
