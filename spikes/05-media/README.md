# Spike 05: Media and DRM

**Test:** Netflix, screen share in a call, Pearson login.

**Pass:** All three work on both OS.

**If it fails:** A menu item that opens the site in another browser. Ask Ali before choosing.

## Result

| OS | Pass/Fail | Notes |
|---|---|---|
| Mac | Pass | Ali tested 23/11/26 |
| Windows | | |

## How to run (Mac)
1. `./bundle.sh` builds `out/Media Spike.app` from the spike 01 tabs app, with camera and mic usage text and an ad-hoc signature.
2. `open "out/Media Spike.app"`, then type each test site in the address bar.

## Found while building (23/11/26)
- wry (Tauri's webview layer) grants camera and mic to any site when the app sets no permission handler. Fine for this test. The real app must set `on_permission_request` and ask per site (STUDY.md, Permissions).
- A bare binary cannot use the camera on macOS: the app needs a bundle with usage strings. Phase 2 needs Tauri's bundler or this same Info.plist.
