# Spike 09: agent input (throwaway)

Question: does the Phase 3 design hold? This is step 0 of docs/PHASE3-PLAN.md. It checks a to j from that step.

## Run it

```
cd spikes/09-agent-input && ./run.sh --all
```

It prints one `PASS (x)` or `FAIL (x)` line per item a to j, then ALL PASS or SOME FAILED. Takes about 3 minutes, because it makes 3 short real `claude -p` runs (one waits 120 s on purpose). `./run.sh --web` skips the claude runs (a, b, j) and takes about 30 s.

Tests run in the background: the app uses the Prohibited activation policy (no Dock icon, never active), one window is never shown, and the other is shown but borderless and 20000 px off screen. No mouse or keyboard of the real machine is touched. A real claude run needs the machine's sign-in (Keychain), like the sidebar.

## What each check does

- a: a stub MCP server (newline JSON-RPC on a std `UnixListener`, socket 0600 in a 0700 folder inside NSTemporaryDirectory). A real `claude -p` with `--tools ""`, `--strict-mcp-config` and `--mcp-config` pointing at `/usr/bin/nc -U <socket>` must list and call the `ping` tool. Then a second run calls a tool that never answers, and the whole process group is killed: claude and nc must be gone and the socket must see EOF. `nc` is also tested alone: it must exit when the server closes, and the server must see EOF when nc's stdin closes.
- b: a `wait` tool answers after 120 s. Claude must still get the answer, with no timeout setting.
- c: native mouse and key events sent straight to the tab's WKWebView (mouseDown/mouseUp/keyDown/keyUp), in an active tab, a hidden tab, and the never-shown window.
- d: the page records `isTrusted` and `navigator.userActivation` for those events.
- e: a local event monitor like `watch_gestures` in mac.rs counts events. A click sent through `NSApplication.sendEvent` is the control and must count.
- f: `takeSnapshot` on a hidden tab, then count red and blue pixels and make a JPEG.
- g: element ids from a WeakMap in the private world (`WKContentWorld`), checked across calls, DOM moves, a page that breaks `WeakMap.prototype` and plants fake globals, and `pushState`.
- h: `Element.prototype.checkVisibility` in the private world.
- i: a per-tab content rule list (block `.*`, then `ignore-previous-rules` for one granted host). Fetch, image, a fetch redirect, a main-frame redirect and a direct visit to the ungranted host must never reach the server. A control tab without the list must reach it.
- j: path lengths (103 bytes binds, 104 fails), the real job path and the shipped path, folder and socket modes, `getpeereid`, and `nc` with a space in the path.

## Files

- `src/mcp.rs`: a, b, j (std only). `src/selftest.rs`: c to i. `src/mac.rs`: all Objective-C. `src/fixture.rs`: local server (logs every request with its Host header).
