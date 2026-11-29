#!/bin/bash
# Spike 10. Terminal shells may not have Rust on PATH yet.
. "$HOME/.cargo/env"
set -uo pipefail
cd "$(dirname "$0")"
[ "${1:-}" = "--all" ] || { echo "usage: ./run.sh --all"; exit 2; }
cargo build --quiet || exit 1
BIN="$PWD/target/debug/headless-store-spike"
L="$HOME/Library"
OUT="$(mktemp -d)"
rnd() { echo "S10CANARY$(openssl rand -hex 12)"; }
export CANARY1="$(rnd)" CANARY2="$(rnd)" CANARY_CTL="$(rnd)"

# Paths WebKit could write to: this spike's own folders (by exe name and bundle id) and the shared WebKit ones.
shopt -s nullglob
paths=()
for base in "$L/WebKit" "$L/HTTPStorages" "$L/Caches" "$L/Containers" "$(getconf DARWIN_USER_CACHE_DIR)" "$(getconf DARWIN_USER_TEMP_DIR)"; do
  for n in "$base"/*headless-store-spike* "$base"/*dev.spike.headlessstore* "$base"/com.apple.WebKit.*; do
    [ -e "$n" ] && paths+=("$n")
  done
done
shopt -u nullglob
# scan <canary>: prints the files that contain it (none: empty).
scan() { grep -rlaF -- "$1" "${paths[@]}" 2>/dev/null; }

# Start clean: this spike's own default-store folders only (never Iron's app.iron.browser).
rm -rf "$L/WebKit/headless-store-spike" "$L/Caches/headless-store-spike" "$L/HTTPStorages/headless-store-spike" 2>/dev/null

echo "== run 1: checks a to k =="
"$BIN" --all 2>&1 | tee "$OUT/all.txt" | grep -v '^D_RUST' 
RC=${PIPESTATUS[0]}
sleep 4

summ="no files found in ${#paths[@]} folders under ~/Library/WebKit, ~/Library/HTTPStorages, ~/Library/Caches, ~/Library/Containers and the Darwin user cache and temp folders (this spike's own: headless-store-spike*, dev.spike.headlessstore*; shared: com.apple.WebKit.*)"
d_files="$(scan "$CANARY1")"
ctl_files="$(scan "$CANARY_CTL")"
echo "INFO d control (canary written to the spike's own persistent default store): ${ctl_files:-not found, so the control did not flush either}" | sed "s|$HOME|~|g"
d_rust="$(grep '^D_RUST' "$OUT/all.txt" | head -1)"

echo "== kill -9 run =="
"$BIN" --crash > "$OUT/crash.txt" 2>&1 &
CP=$!
for _ in $(seq 1 60); do grep -q '^READY' "$OUT/crash.txt" 2>/dev/null && break; sleep 0.5; done
grep -q '^READY' "$OUT/crash.txt" || { echo "FAIL (d) crash run never got ready"; cat "$OUT/crash.txt"; }
kill -9 "$CP" 2>/dev/null; wait "$CP" 2>/dev/null
sleep 1
n_files="$(scan "$CANARY2")"
echo "== restart =="
"$BIN" --restart 2>&1 | grep -E '^(RESTART|FAIL)'
sleep 4
n_files2="$(scan "$CANARY2")$(scan "$CANARY1")"

if [[ "$d_rust" == D_RUST\ PASS* && -z "$d_files" ]]; then
  echo "PASS (d) ${d_rust#D_RUST PASS } Canary (cookie, local storage, cached response) after release: $summ"
else
  echo "FAIL (d) ${d_rust:-no D_RUST line}; files holding the canary: ${d_files:-none}" | sed "s|$HOME|~|g"
fi
if [[ -z "$n_files" && -z "$n_files2" ]]; then
  echo "PASS (d, kill -9) after kill -9 mid-session, and again after a restart: $summ"
else
  echo "FAIL (d, kill -9) canary found in: $n_files $n_files2" | sed "s|$HOME|~|g"
fi
echo "INFO folders this spike created: $(ls -d "$L"/WebKit/*headless* "$L"/Caches/*headless* "$L"/HTTPStorages/*headless* 2>/dev/null | sed "s|$HOME|~|" | tr '\n' ' ')"
echo "== summary =="
grep -E '^(PASS|FAIL) \(' "$OUT/all.txt"
rm -rf "$OUT"
exit "$RC"
