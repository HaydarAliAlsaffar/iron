# Spike 01: Tabs

**Test:** One window, tab strip, 10 child webviews, switch and close.

**Pass:** Smooth, no crashes, RAM recorded on both OS.

**If it fails:** wry directly, then Electron. Ask Ali before choosing.

## Result

| OS | Pass/Fail | Notes |
|---|---|---|
| Mac | Pass (self-test) | 10 tabs open, all 10 loaded in 1.2 to 2.6 s, switching and closing 5 took under 1 ms each, no crash. RAM with 10 tabs: about 650 to 780 MB total (app 115 MB + WebKit 530 to 660 MB in 4 to 5 procs). After closing 5: about 505 MB. Not checked by eye: the chrome UI (clicks, resize). Windows not tested. |
| Windows | | |

## Run it

```
cd app/src-tauri
cargo run                                 # one tab, open window
cargo run -- --selftest                   # 10 tabs, switch, close 5, print RAM, exit
cargo run -- --selftest --inject ../../x.js --profile name
../../measure-ram.sh [pid]                # RAM of a running instance
```

## How it works

- `app/dist/` is the chrome: plain HTML, CSS and JS. It draws the tab list on the left and the address bar on top. It talks to Rust with `invoke` and listens for the `tabs-changed` event. It only uses `textContent`, because page titles are untrusted.
- `src/main.rs` builds one window with no webview, then adds the chrome webview (label `chrome`) over the whole window. Each tab is a second webview (`tab-1`, `tab-2`, ...) added on top of the content area (right of 220 px, below 44 px). Showing a tab means `show()` on it and `hide()` on the rest. A window resize calls `layout()`, which moves every webview. State (tab list, active tab) lives in one `Mutex`. The commands (`new_tab`, `switch_tab`, `close_tab`, `navigate`, `go`, `list_tabs`) are what the chrome can call. They are `async` so they run off the main thread, because `add_child` waits for the main thread.
- `src/selftest.rs` is the `--selftest` driver and the RAM sum. It runs in its own thread and calls the same open, switch and close functions as the UI. RAM comes from `ps`.
- `capabilities/chrome.json` gives IPC to the `chrome` webview only. Tab webviews have no capability. The self-test proves it: a probe in tab 1 got `ipc=DENIED`.

## Findings

- Child webviews: `Window::add_child(WebviewBuilder, position, size)`. Needs Tauri feature `unstable`. Window made with `tauri::window::WindowBuilder` (no default webview). Tab URL: `WebviewUrl::External(url)`. Chrome: `WebviewUrl::App`.
- Per-webview calls used: `Webview::set_position`, `set_size`, `hide`, `show`, `close`, `navigate`, `reload`, `eval`.
- Events: `WebviewBuilder::on_page_load` (Started and Finished, gives the URL) and `WebviewBuilder::on_document_title_changed`. A failed load gives no Finished event, so the self-test uses its 20 s limit.
- `--inject <file.js>`: `WebviewBuilder::initialization_script_for_all_frames`. Runs at document start in every frame (main and sub frames). `initialization_script` is main frame only. Verified: tab 1 reported `inj=1` with the test script, `inj=undefined` without it.
- `--profile <name>`: `WebviewBuilder::data_store_identifier([u8; 16])` exists in tauri 2.12.7. macOS 14 or later only, unsupported on Windows (Windows needs `data_directory` instead). The name is hashed into the 16 bytes. The build and run work with it. NOT verified: that two profiles really keep separate cookies. `incognito(true)` gives a non-persistent store.
- Memory note: `ps` sums all `com.apple.WebKit.*` processes. The self-test skips ones that existed before launch. `measure-ram.sh` cannot, so quit Safari and other WebKit apps first.
- WebKit used only 4 to 5 processes for 11 webviews, so some tabs share a process. Crash isolation between tabs is weaker than in Chrome.
- Versions pinned: tauri =2.12.7, tauri-build =2.7.6, serde =1.0.228.
