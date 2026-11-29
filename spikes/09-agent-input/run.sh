#!/bin/bash
# Terminal shells may not have Rust on PATH yet.
. "$HOME/.cargo/env"
set -euo pipefail
cd "$(dirname "$0")"
exec cargo run --quiet -- "$@"
