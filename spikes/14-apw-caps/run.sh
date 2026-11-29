#!/bin/bash
# Spike 14 (Phase 6 step 0). See docs/PHASE6-PLAN.md step 0 and docs/SPIKES.md section 14.
#   ./run.sh caps   (a) capability values from Apple's cmd 14 hello. Hidden, unpaired, no code. About 3 s.
#   ./run.sh dry    (b, c, d) every planned send, secrets as hashes, plus the fake-helper bridge test.
#                   Starts nothing, sends nothing.
#   ./run.sh live   (b, c, d) Ali at the keyboard. Pairs, saves one canary login. Refuses piped input
#                   and sends nothing until "yes" is typed. About 5 minutes.
#   ./run.sh e      (e) Iron only: snapshot at a real Enter or click vs a page that clears and navigates.
#                   Hidden window, never activated, no helper. About 15 s.
#   ./run.sh test   cargo tests, the fake-helper bridge test, and the Ctrl-C/kill cleanup test (no Chrome).
set -uo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH" # Terminal shells may not have cargo on PATH
build() { cargo build --release --offline -q || exit 1; }
case "${1:-}" in
  caps) build; exec ./target/release/apw14 caps ;;
  dry) build; ./target/release/apw14 dry || exit 1; echo; echo "fake-helper bridge test:"; exec node test/bridge.test.mjs ;;
  live) build; exec ./target/release/apw14 live ;;
  test) build; cargo test --release --offline -q || exit 1; node test/bridge.test.mjs || exit 1; exec python3 -I test/sigint.py ;;
  e)
    mkdir -p build
    swiftc -O -swift-version 5 e/main.swift -o build/e14 2>&1 | grep -E "error"; [ -x build/e14 ] || exit 1
    # In /tmp: iCloud adds Finder attributes inside Documents and codesign refuses them.
    APP=/tmp/iron-spike14e.app; OUT=/tmp/iron-spike14e.out
    rm -rf "$APP" "$OUT"; mkdir -p "$APP/Contents/MacOS"
    cp build/e14 "$APP/Contents/MacOS/e14"
    cat > "$APP/Contents/Info.plist" <<PL
<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>e14</string><key>CFBundleIdentifier</key><string>local.iron.spike14e</string>
<key>CFBundlePackageType</key><string>APPL</string><key>LSUIElement</key><true/></dict></plist>
PL
    codesign -s - --force "$APP" >/dev/null 2>&1
    open -g -n -W --stdout "$OUT" --stderr "$OUT" "$APP"
    cat "$OUT"; cp "$OUT" build/e-last-run.txt; rm -rf "$APP" "$OUT"
    grep -q "^e PASS" build/e-last-run.txt ;;
  *) echo "usage: ./run.sh caps | dry | live | e | test"; exit 2 ;;
esac
