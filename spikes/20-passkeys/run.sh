#!/bin/bash
# Spike 20: which passkey (WebAuthn) paths does an ad-hoc signed app get? See docs/SPIKES.md section 20.
#   ./run.sh measure   builds, runs the probe twice (plain, then with the web-browser entitlement). About 1 min.
# Every WebAuthn call is aborted after 4 s and every ASAuthorization flow cancelled: nothing is created.
# The apps live in ~/Library/Caches/iron-spike20 (codesign refuses bundles in iCloud-synced Documents; not /tmp).
set -uo pipefail
cd "$(dirname "$0")"
OUTDIR="$HOME/Library/Caches/iron-spike20"
case "${1:-}" in
  measure)
    mkdir -p build "$OUTDIR"
    swiftc -O -swift-version 5 main.swift -o build/passkey20 2>&1 | grep -E "error"; [ -x build/passkey20 ] || exit 1
    python3 -I -m http.server 8720 --bind 127.0.0.1 --directory web >/dev/null 2>&1 & SRV=$!
    trap 'kill $SRV 2>/dev/null' EXIT
    sleep 0.5
    for kind in plain browser; do
      APP="$OUTDIR/Spike20-$kind.app"; OUT="$OUTDIR/$kind.out"
      rm -rf "$APP" "$OUT"; mkdir -p "$APP/Contents/MacOS"
      cp build/passkey20 "$APP/Contents/MacOS/passkey20"; cp Info.plist "$APP/Contents/Info.plist"
      if [ "$kind" = browser ]; then codesign -s - --force --entitlements browser.entitlements "$APP"; else codesign -s - --force "$APP"; fi
      echo "===== $kind: $(codesign -d --entitlements - "$APP" 2>/dev/null | grep -c public-key-credential) entitlement line(s)"
      T="$(date '+%Y-%m-%d %H:%M:%S')"
      open -n -W --stdout "$OUT" --stderr "$OUT" "$APP"; echo "open exit: $?"
      cat "$OUT" 2>/dev/null
      echo "----- unified log since $T (filtered)"
      /usr/bin/log show --start "$T" --style compact --predicate '(subsystem == "com.apple.WebKit" AND category == "WebAuthn") OR subsystem BEGINSWITH "com.apple.AuthenticationServices" OR process == "amfid" OR process == "AuthenticationServicesAgent" OR sender == "AppleMobileFileIntegrity"' 2>/dev/null \
        | grep -v -E "runningboard|linkd|launchd\[|gamepolicyd|syspolicyd|CoreServicesUIAgent" | grep -i -E "spike20|passkey20|entitle|webauthn|associat|passkey|amfi|denied|notallowed|not allowed|constraint|reject" | cut -c1-400 | tail -n 40
      echo "----- crash reports"
      ls -t "$HOME/Library/Logs/DiagnosticReports" 2>/dev/null | grep -i passkey20 | head -3 || echo "none"
    done
    rm -rf "$OUTDIR/Spike20-plain.app" "$OUTDIR/Spike20-browser.app"
    exit 0 ;;
  *) echo "usage: ./run.sh measure"; exit 2 ;;
esac
