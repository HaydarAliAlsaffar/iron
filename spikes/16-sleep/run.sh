#!/bin/bash
# Spike 16: can WKWebView.interactionState put a closed tab's history back into a fresh view?
# See docs/PHASE7-COMFORT-PLAN.md item 4 and docs/SPIKES.md section 16.
#   ./run.sh measure   builds, runs every check, prints one PASS/FAIL line each. About 20 s.
# Hidden window, accessory app, no focus taken. Local test server on 127.0.0.1:8716 only.
set -uo pipefail
cd "$(dirname "$0")"
case "${1:-}" in
  measure)
    mkdir -p build
    swiftc -O -swift-version 5 main.swift -o build/sleep16 2>&1 | grep -E "error"; [ -x build/sleep16 ] || exit 1
    python3 -I server.py 8716 & SRV=$!
    trap 'kill $SRV 2>/dev/null' EXIT
    sleep 0.5
    APP=/tmp/iron-spike16.app; OUT=/tmp/iron-spike16.out
    rm -rf "$APP" "$OUT"; mkdir -p "$APP/Contents/MacOS"
    cp build/sleep16 "$APP/Contents/MacOS/sleep16"
    cat > "$APP/Contents/Info.plist" <<PL
<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>sleep16</string><key>CFBundleIdentifier</key><string>local.iron.spike16</string>
<key>CFBundlePackageType</key><string>APPL</string><key>LSUIElement</key><true/>
<key>NSAppTransportSecurity</key><dict><key>NSAllowsLocalNetworking</key><true/></dict></dict></plist>
PL
    codesign -s - --force "$APP" >/dev/null 2>&1
    open -g -n -W --stdout "$OUT" --stderr "$OUT" "$APP"
    cat "$OUT"; cp "$OUT" build/last-run.txt
    grep -q "^FAIL" "$OUT" && exit 1 || exit 0 ;;
  *) echo "usage: ./run.sh measure"; exit 2 ;;
esac
