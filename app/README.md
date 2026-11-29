# Iron

The real browser. Tauri 2 (Rust) with a Svelte + TypeScript UI.

## Commands
Run these from this folder. Put cargo on PATH first: `. "$HOME/.cargo/env"`.
- `npm ci`: install the pinned packages.
- `npm run check`: type check the UI.
- `cd src-tauri && cargo test && cargo clippy -- -D warnings`: Rust tests and lint.
- `npm run tauri build`: build `src-tauri/target/release/bundle/macos/Iron.app` (ad-hoc signed).
- `npm run tauri build -- --features selftest`, then
  `src-tauri/target/release/bundle/macos/Iron.app/Contents/MacOS/iron --selftest`: the IPC
  and tab safety test. Prints PASS or FAIL per case, exits 0 only if all pass. Runs with a
  hidden window and macOS activation policy Prohibited, so it never shows a window or
  takes focus. A normal build has no selftest code and ignores `--selftest`. Build it
  again without the feature before using the app.
- `IRON_REAL_LISTS=<folder of saved lists> ... --selftest` also prints how long the real lists take (convert, WebKit compile, swap, engine). Timing only.
- `scripts/gen-scriptlets.sh <uBO src/js folder>`: regenerates `src-tauri/resources/ubo-1.77.0-scriptlets.json`. Not part of the build.
- `npm run tauri dev`: run with the Vite dev server.

## Security notes
- Only the `chrome` webview has a capability (src-tauri/capabilities/chrome.json). Tabs get none.
- Every command calls `ipc_guard::guard` first (see docs/MODULES.md).
- CSP in tauri.conf.json: `default-src 'self'`, no remote scripts, no `unsafe-eval`.
- `devCsp` is used only by `tauri dev`. It adds two things the Vite dev server needs:
  `'unsafe-inline'` styles (Vite injects CSS as style tags) and a websocket to
  127.0.0.1:1420 (hot reload). Release builds use `csp` only. JSON has no comments,
  so the reason lives here.

## Threat model notes
- Web pages in tabs, and frames inside them, are hostile. A remote page can reach
  Tauri's IPC endpoint (`ipc://localhost`): tabs get `__TAURI_INTERNALS__`, and a page
  can steal the invoke key and hand it to a cross-origin frame. So the real lock is
  Tauri's ACL plus `ipc_guard`, not hiding the bridge. The selftest checks that every
  call gets Tauri's own "not allowed by ACL" reply. A timeout does not count as a pass.
- Tauri 2.12.7 skips the ACL for one internal command, `plugin:__TAURI_CHANNEL__|fetch`.
  Any page with the invoke key can call it. It only returns data queued for the
  caller's own webview label (tauri src/ipc/channel.rs `fetch` and `cache.remove`),
  so a tab cannot read the chrome's queue. In step 1 the chrome uses no Channels, so
  the selftest checks that a tab's calls reach the handler and get "data not found".
  When a step adds a Channel (Claude streaming, step 15), extend the selftest so the
  chrome has real queued data while a tab tries to fetch it.
- Tabs and every frame in them may only navigate to http, https, about:blank and
  about:srcdoc (`tabs::tab_may_load`). data: and blob: are refused for frames too,
  because `on_navigation` does not say which frame is navigating. WebKit already blocks
  page-made top-level data: loads (also after a 302) but allows top-level blob:.
- Popups from tabs are refused for now (step 2 turns them into tabs).
- Tabs also refuse Tauri's own hosts (tauri.localhost, ipc.localhost, asset.localhost)
  and the exact app origins, over http or https.
- Downloads (`downloads.rs`): the server picks only a file name, and it is cleaned (no
  separators, no leading dots, no control or bidi characters, no Windows reserved names,
  200 bytes). WebKit writes into a private staging folder (0700). A file reaches ~/Downloads
  only after it carries `com.apple.quarantine`, by a hard link that never replaces a file
  (or a no-follow exclusive copy across disks). A download needs the active tab and an unused
  real click or key press in a page (an AppKit event monitor; clicks and typing in our own UI
  and Cmd shortcuts do not count; one per tab, one download per click, cleared when a new
  page commits). One address downloads once at a time, and at most 100 files run or wait in staging. There
  is no byte cap (no progress events), so one huge response can still fill the disk.
  `show_download` takes an id from our own table, never a path. Only http and https.
- A symlinked ~/Downloads is allowed and followed (people move it to another disk). A page
  cannot create that link; a local user or program with your rights could point it elsewhere.
- Permissions (`permissions.rs`): camera, microphone and screen sharing get WebKit's own
  per-site prompt; every other kind is denied. The chrome webview denies everything.
  Geolocation never reaches our handler on macOS; a start-of-page script answers
  "denied", and the app has no location entitlement, so a page that gets around the
  script only waits forever. The bundle uses the hardened runtime with only the camera
  and audio-input entitlements (src-tauri/Entitlements.plist).
