#!/bin/bash
# Terminal shells may not have Rust on PATH yet.
export PATH="$HOME/.cargo/bin:$PATH"
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release --manifest-path "convert/Cargo.toml"
"convert/target/release/mac-blocking-spike"
swift "compile/compile.swift"
