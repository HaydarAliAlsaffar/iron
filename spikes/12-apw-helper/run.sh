#!/bin/bash
# Spike 12: the apwlib helper (hidden Chrome + Apple's extension). See docs/PHASE5-PLAN.md section 1.
# measure: checks a to i, no human needed, hidden, no focus. ali: steps for Ali (j, k, l), not built yet.
set -uo pipefail
cd "$(dirname "$0")"
PY=../03-mac-passwords/.venv/bin/python
case "${1:-}" in
  measure)
    [ -x "$PY" ] || { echo "missing $PY (spike 03's venv)"; exit 1; }
    mkdir -p build
    [ build/probe -nt probe.swift ] || swiftc -O probe.swift -o build/probe || exit 1
    exec "$PY" -I measure.py ;;
  ali)
    cat <<'TXT'
Spike 12, steps for Ali (checks j, k, l). Not automated yet. Needs about 3 min with you present.
Before: add one throwaway login in the Passwords app: site iron-canary.example.com, any username,
        a random password (the spike will print one for you to use). Delete it after.
j. Pairing: start the helper, macOS shows a 6-digit code, type it. Then try a WRONG code once:
   it must fail and not hang. One login must come back for the canary site (lengths only printed).
k. Touch ID from the ad-hoc .app (build/Probe.app, opened with `open`): approve, cancel, and
   lid closed (no Touch ID) must each give the right result.
l. Disk: the canary password is not found in ~/.apwlib, the helper's Chrome profile,
   ~/Library/Caches, the Darwin temp folders or Iron's folders, after stop and after kill -9 plus restart.
TXT
    ;;
  *) echo "usage: ./run.sh measure | ali"; exit 2 ;;
esac
