# Spike 02: YouTube ad blocking

**Test:** adblock-rust scriptlets injected at page start.

**Pass:** 10 videos, no ads, no stalls, both OS.

**If it fails:** Load uBlock Origin Lite as an extension. Ask Ali before choosing.

## Result

| OS | Pass/Fail | Notes |
|---|---|---|
| Mac | Pass | Ali tested 23/11/26 |
| Windows | | |

## How to run

```
./run.sh
```

It builds `gen/`, downloads the lists into `lists/` (skipped if present), writes `out/youtube-inject.js`, then opens the tabs app from spike 01 with `--inject`. Open a YouTube video in a tab and watch.

## Notes

- **No network blocking on Mac.** WKWebView has no request hook (that is spike 07). This spike tests scriptlets and cosmetic hiding only.
- The pre-generated script is for YouTube only. The real app will ask the engine for each URL.
- `--inject` runs the script in every frame (see spike 01), so it also runs in YouTube's sub frames.
- Hide selectors only come from `url_cosmetic_resources`. Generic selectors (`hidden_class_id_selectors`) and procedural filters are not applied.
- Lists: uBO filters, quick-fixes, unbreak, and EasyList. uBO lists get the "trusted" scriptlet permission, EasyList does not.
- Scriptlets: `brave/adblock-resources` only has Brave's own scriptlets (no `set-constant`, `json-prune`), so they come from uBO itself, release 1.77.0, commit `07960e23ab0a994b4ffb88be35d625cd8aa6ad7b`. `tools/convert-scriptlets.mjs` turns uBO's modules into adblock-rust resources (function-style, which adblock 0.13.6 supports). It runs under `node --permission` with read-only access to the source folder.
