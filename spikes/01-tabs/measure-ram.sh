#!/bin/zsh
# Usage: measure-ram.sh [pid]   (default: newest tabs-spike process)
# Sums resident memory (RSS) of the app plus every com.apple.WebKit.* process.
# Caveat: WebKit processes of other apps (Safari, etc.) are counted too. Quit them first.
pid="${1:-$(pgrep -n tabs-spike)}"
[[ -n "$pid" ]] || { echo "tabs-spike is not running" >&2; exit 1; }
ps -axo pid=,rss=,comm= | awk -v me="$pid" '
  $1 == me { app += $2 }
  index($0, "com.apple.WebKit.") { wk += $2; n++ }
  END { printf "RAM app=%.0f MB, WebKit=%.0f MB (%d procs), total=%.0f MB\n", app/1024, wk/1024, n, (app+wk)/1024 }'
