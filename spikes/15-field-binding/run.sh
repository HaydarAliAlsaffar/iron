#!/bin/bash
# Spike 15: gesture-to-field binding in a WKWebView with a private content world.
# See docs/PHASE6-PLAN.md step 1a and docs/SPIKES.md section 15.
#   ./run.sh measure   builds, runs every item, prints one PASS/FAIL/UNKNOWN line each. About 40 s.
# One borderless, near-invisible (alpha 0.01) window in a UIElement app started with `open -g`
# (no Dock icon, never activated). Events are NSEvents aimed at this app's own window only.
# No passwords. The .app is built in /tmp because iCloud adds Finder attributes inside Documents.
set -uo pipefail
cd "$(dirname "$0")"
case "${1:-}" in
  measure)
    mkdir -p build
    swiftc -O -swift-version 5 main.swift -o build/field15 2>&1 | grep -E "error" ; [ -x build/field15 ] || exit 1
    APP=/tmp/iron-spike15.app; OUT=/tmp/iron-spike15.out
    rm -rf "$APP" "$OUT"; mkdir -p "$APP/Contents/MacOS"
    cp build/field15 "$APP/Contents/MacOS/field15"
    cat > "$APP/Contents/Info.plist" <<PL
<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>field15</string><key>CFBundleIdentifier</key><string>local.iron.spike15</string>
<key>CFBundlePackageType</key><string>APPL</string><key>LSUIElement</key><true/></dict></plist>
PL
    codesign -s - --force "$APP" >/dev/null 2>&1
    open -g -n -W --stdout "$OUT" --stderr "$OUT" "$APP"
    cat "$OUT"; cp "$OUT" build/last-run.txt
    grep -q "^FAIL" "$OUT" && exit 1 || exit 0 ;;
  *) echo "usage: ./run.sh measure"; exit 2 ;;
esac
