# Spike 18: real popups (29/11/26)

Question: can a Tauri child webview be WebKit's own popup, with opener, window name and POST body kept, so Pearson homework (MyLab, opened from Canvas) works? And can `window.close()` close it?

Run: `./run.sh` (or `SPIKE_UCC=offered ./run.sh`). One hidden window, a local fixture server, one PASS or FAIL line per check, a 90 s watchdog.

## How
- Tauri's `NewWindowResponse::Create` only takes a `WebviewWindow`, and tauri-runtime-wry then hands WebKit that window's *first* webview (lib.rs:4862-4875). A child webview cannot be returned.
- `vendor/tauri-runtime-wry` is 2.12.5 with one small patch (32 changed lines, lib.rs only, wired with `[patch.crates-io]`). `use_popup_webview(label)` sets a thread-local. After the `on_new_window` handler returns `Deny`, the patched code looks that label up and returns its WKWebView to WebKit. With no label, or without the patch, the answer stays Deny (fail closed).
- The handler builds the child inline on the main thread with `add_child`. It uses WebKit's offered configuration and `about:blank`, so wry starts no load of its own. `with_webview` also runs inline.
- `webViewDidClose:` is not in wry's UI delegate, so `class_addMethod` adds it (an addition, not a replacement). The class name is `wry::wkwebview::class::wry_web_view_ui_delegate::WryWebViewUIDelegate0.57.3`, so the class comes from a live webview's delegate and its name prefix is checked.

## Results (3 runs, ALL PASS; fresh controller twice, offered controller once)
- PASS window.open: page gets a window object; popup has `opener`, name "ironpop", reads the opener's title; one GET; init script present.
- PASS form POST target=_blank: one POST with the body. `opener` is null (WebKit's implicit noopener for _blank).
- PASS form POST target=named (new name): one POST with the body, name and opener kept.
- PASS `window.open('', name)` then POST to it: one create, one POST with the body into that popup.
- PASS `window.close()` in a popup closes its webview; the opener stays.
- PASS control: `window.close()` in a page Iron opened is ignored.
- PASS control: Deny with no label: page gets null, no request, no webview.
- A fresh `WKUserContentController` on the offered config keeps all of the above. Iron needs that (per-tab rule lists, scriptlets, bridge).

## Findings for the build
- WebKit calls `webViewDidClose:` for any script-closable page, including a top-level page with one history entry. Iron must close only tabs it opened as popups.
- Find the tab at callback time from the live webviews. A pointer map went stale: a closed popup's address was reused by a new view, and the wrong label closed in one run.
- No deadlock or RefCell panic building inline inside the WebKit callback (in this small app; Iron's build path still needs its own non-waiting variant).

Verdict: proceed.
