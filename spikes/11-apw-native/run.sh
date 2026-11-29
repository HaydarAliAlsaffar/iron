#!/bin/bash
# Spike 11: Apple's password helper from a plain Rust binary. See README.md.
. "$HOME/.cargo/env"
set -uo pipefail
cd "$(dirname "$0")"
case "${1:-}" in
  probe)
    cargo build --quiet || exit 1
    START="$(date '+%Y-%m-%d %H:%M:%S')"
    MARK="$(mktemp)"  # crash reports newer than this file come from this run
    ./target/debug/apw-native-spike probe
    RC=$?
    sleep 2  # let ReportCrash write its report
    H=/System/Cryptexes/App/System/Library/CoreServices/PasswordManagerBrowserExtensionHelper.app
    echo "== why (the kernel line itself is not in the log on this Mac; these are the facts) =="
    codesign -v --strict "$H" 2>/dev/null && echo "helper signature: valid (so the kill is not a broken helper)"
    echo "caller signature: $(codesign -dv target/debug/apw-native-spike 2>&1 | grep -E '^Signature=') , no Team ID"
    CON="$(codesign -d -vvvvvv "$H" 2>&1 | awk '/Has Parent Launch Constraints/{f=1} f')"
    echo "helper parent launch constraint: entitlement web-browser.public-key-credential OR one of $(grep -c 'team-identifier' <<<"$CON") browser Team IDs"
    for f in $(find "$HOME/Library/Logs/DiagnosticReports" -name 'PasswordManagerBrowserExtensionHelper*' -newer "$MARK" 2>/dev/null); do
      echo "crash report: $f"
      grep -oE '"signal" *: *"[^"]*"' "$f" | head -n 1
      grep -oE '"parentPid" *: *[0-9]+' "$f" | head -n 1
    done
    rm -f "$MARK"
    exit "$RC" ;;
  pair|get)
    echo "not built: the probe FAILED (the helper only runs under a browser on Apple's list). See README.md."
    exit 2 ;;
  *) echo "usage: ./run.sh probe | pair | get <https://origin>"; exit 2 ;;
esac
