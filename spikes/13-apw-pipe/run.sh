#!/bin/bash
# Spike 13: Apple's iCloud Passwords extension in a hidden Chrome over --remote-debugging-pipe,
# driven from Rust. Phase 5 gate. See docs/PHASE5-PLAN.md section 1 and docs/SPIKES.md section 13.
#   ./run.sh measure   m n o r(unpaired) u. Hidden, no pairing, no code, no login. About 1.5 min.
#   ./run.sh ali       p q r(paired) s t. Ali at the keyboard, about 5 to 7 min.
#   ./run.sh test      cargo tests (CRX refusals, zip refusals, search).
set -uo pipefail
cd "$(dirname "$0")"
build() { cargo build --release --offline -q || exit 1; }
case "${1:-}" in
  measure) build; exec ./target/release/apw13 measure ;;
  ali) build; exec ./target/release/apw13 ali ;;
  test) exec cargo test --release --offline -q ;;
  filltest|searchtest) build; exec ./target/release/apw13 "$1" ;;
  *) echo "usage: ./run.sh measure | ali | test | filltest | searchtest"; exit 2 ;;
esac
