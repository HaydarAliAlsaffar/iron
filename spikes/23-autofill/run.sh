#!/bin/bash
# Spike 23: address autofill store (S1 Keychain) and Contacts Me card (S3). See docs/SPIKES.md section 23.
#   ./run.sh s1   builds two ad-hoc apps (A and B, different code hashes) and a third program (C),
#                 then: A writes, reads, updates; the item's ACL; B reads and updates; C reads;
#                 the data-protection keychain; A deletes. Every process has Keychain user
#                 interaction off, so no prompt can show; each run has a 20 s limit.
#   ./run.sh s3   builds one ad-hoc app with NSContactsUsageDescription and reads only the
#                 Contacts authorization state (no prompt). `./run.sh s3 read` asks for real:
#                 only Ali should run that one, at the Mac.
# The apps live in ~/Library/Caches/iron-spike23 (codesign refuses bundles in iCloud Documents;
# not /tmp) and are removed at the end. The one test item has a random service name and is deleted.
set -uo pipefail
cd "$(dirname "$0")"
OUT="$HOME/Library/Caches/iron-spike23"
mkdir -p "$OUT"
limit() { perl -e 'alarm shift; exec @ARGV or exit 127' 20 "$@"; echo "(exit $?)"; }

app() { # app <name> <swift file> <build tag> [plist extra]
  local name="$1" src="$2" tag="$3" extra="${4:-}" a="$OUT/$1.app"
  rm -rf "$a"; mkdir -p "$a/Contents/MacOS"
  sed "s/__BUILD__/$tag/" "$src" > "$OUT/$name.swift"
  swiftc -O -swift-version 5 "$OUT/$name.swift" -o "$a/Contents/MacOS/$name" 2>&1 | grep -E "error" && exit 1
  cat > "$a/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>$name</string>
<key>CFBundleIdentifier</key><string>local.iron.spike23</string>
<key>CFBundleName</key><string>Spike23</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSUIElement</key><true/>
$extra
</dict></plist>
EOF
  codesign -s - --force "$a" 2>/dev/null
  echo "$name: $(codesign -dvvv "$a" 2>&1 | grep -E '^CDHash=' )"
}

case "${1:-}" in
  s1)
    SVC="Iron Autofill spike23-$(openssl rand -hex 6)"
    app S23A keychain.swift A; app S23B keychain.swift B; app S23C keychain.swift C
    A="$OUT/S23A.app/Contents/MacOS/S23A"; B="$OUT/S23B.app/Contents/MacOS/S23B"; C="$OUT/S23C.app/Contents/MacOS/S23C"
    limit "$A" write "$SVC"
    limit "$A" acl "$SVC"
    limit "$A" read "$SVC"
    limit "$B" read "$SVC"
    limit "$C" read "$SVC"
    limit "$B" update "$SVC"
    limit "$B" read "$SVC"
    limit "$B" acl "$SVC"
    limit "$A" read "$SVC"
    limit "$A" dp "$SVC"
    limit "$A" delete "$SVC"
    echo "left behind: $(security find-generic-password -s "$SVC" >/dev/null 2>&1 && echo YES || echo none)"
    rm -rf "$OUT"/S23A.app "$OUT"/S23B.app "$OUT"/S23C.app "$OUT"/*.swift
    ;;
  acl2)
    # Fix round 2 (03/12/26): the exact ACL path string, and whether another build (B) can read the
    # ACL with no prompt (it decides "could not read" vs "not Iron's" after a rebuild).
    SVC="Iron Autofill spike23-$(openssl rand -hex 6)"
    app S23A keychain.swift A; app S23B keychain.swift B
    A="$OUT/S23A.app/Contents/MacOS/S23A"; B="$OUT/S23B.app/Contents/MacOS/S23B"
    limit "$A" write "$SVC"
    limit "$A" acl "$SVC"
    limit "$B" acl "$SVC"
    limit "$A" delete "$SVC"
    echo "left behind: $(security find-generic-password -s "$SVC" >/dev/null 2>&1 && echo YES || echo none)"
    rm -rf "$OUT"/S23A.app "$OUT"/S23B.app "$OUT"/*.swift
    ;;
  s3)
    app S23Contacts contacts.swift A '<key>NSContactsUsageDescription</key><string>Spike 23 reads your Me card to test address import.</string>'
    limit "$OUT/S23Contacts.app/Contents/MacOS/S23Contacts" "${2:-status}"
    rm -rf "$OUT"/S23Contacts.app "$OUT"/*.swift
    ;;
  *) echo "usage: ./run.sh s1 | acl2 | s3 [read]"; exit 2 ;;
esac
rmdir "$OUT" 2>/dev/null
exit 0
