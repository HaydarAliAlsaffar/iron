#!/bin/zsh
# Terminal shells may not have Rust on PATH yet.
export PATH="$HOME/.cargo/bin:$PATH"
# Build the generator, make out/youtube-inject.js, then open the tabs app with it injected.
set -eu
here="${0:A:h}"
(cd "$here/gen" && cargo run --release)
cd "$here/../01-tabs/app/src-tauri"
cargo run -- --inject "$here/out/youtube-inject.js" --url "https://www.youtube.com"
