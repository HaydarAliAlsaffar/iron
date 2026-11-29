# Spike 07: Mac network blocking

Added 23/11/26 after Phase 0. WKWebView gives an app no hook on each
subresource request, so on Mac the network rules must go through WebKit's own
content blocker engine.

**Test:** Convert uBO filters, uBO Quick fixes, EasyList and EasyPrivacy to
Apple content blocker JSON with adblock-rust, then compile them with
WKContentRuleListStore.

**Pass:** The lists compile, and what gets dropped is covered by another layer
(scriptlets and cosmetics through user scripts).

**If it fails:** Load uBlock Origin Lite through WKWebExtensionController
(macOS 15.4+). Ask Ali before choosing.

## How to run
`bash run.sh`. It downloads the lists into lists/, converts them
(convert/, Rust), writes out/rules-N.json, then compiles each file in a temp
WebKit store (compile/compile.swift).

## Result (Mac, 23/11/26)

| List | Lines | Converted | Dropped | Main drop reasons |
|---|---|---|---|---|
| uBO filters | 10,792 | 2,325 | 3,729 | scriptlets 2,417, generichide 402, redirects 244, procedural cosmetics 330 |
| uBO quick fixes | 592 | 97 | 276 | scriptlets 173 |
| EasyList | 77,919 | 74,148 | 3,493 | `$popup` 2,977 (not a content blocker concept) |
| EasyPrivacy | 57,598 | 56,681 | 140 | `$ping` 56, redirects 30 |

- Total: 133,396 WebKit rules, one 14 MB JSON file.
- WebKit compiled all of it in one list in 2.4 s, no error. WebKit keeps the
  compiled list on disk, so later starts only load it.
- Pass for the network layer: EasyList and EasyPrivacy convert almost whole.

## What this means for the app
- Network rules: WKContentRuleList (this spike). Compile in the background
  after each list update, swap the list when done.
- uBO's strength is scriptlets, redirects and procedural cosmetics. All of
  those are dropped here and must come from the per-URL user script (spike 02).
- Redirect rules (swap a script for a harmless stub) have no WebKit
  equivalent. Those sites fall back to plain blocking, which can break pages.
  Watch for this in Phase 2.
- Exceptions only work inside one compiled list. Keep everything in one list
  while it fits; if we ever split, exceptions must be copied to each part.
- Not tested yet: attaching the list to a Tauri child webview. Tauri has no
  API for it, so Phase 2 must reach the WKWebView through
  `Webview::with_webview` and call `addContentRuleList` on its
  userContentController.
