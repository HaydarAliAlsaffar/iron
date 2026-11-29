# Brave

Sources: outside observation of the installed app, brave-core pinned at
`cf718e95ff57`, adblock-rust `1108c61472dd`, adblock-resources `b84ad0fd6663`.
Ids point to study/EVIDENCE.md.

Brave is Chromium underneath, so process model, tabs, navigation, storage,
profiles, permissions, downloads and crash recovery match study/chrome/NOTES.md
(same helper layout, O1, O4). Its profile folder is
`~/Library/Application Support/BraveSoftware/Brave-Browser` (blocked by macOS
privacy, so not listed). Updates come from BraveUpdater.app, a fork of the
Chromium updater (O4, C23).

## Shields: network blocking
- adblock-rust engine in Rust: network rules, cosmetic rules, redirect
  resources, uBO syntax (B1).
- The engine lives on its own task runner, away from the UI thread (B2).
- Two engines: one for default lists, one for extra lists (B3).
- Every request asks `ShouldStartRequest` before it leaves (B3).

## Shields: cosmetic filters
- Per frame, at ready-to-commit, Brave sets up an isolated JS world with an
  empty CSP and injects its cosmetic script (B5).
- The script hides generic selectors, watches the DOM with a MutationObserver,
  and asks the engine for new class/id rules in throttled batches (B6).

## Shields: scriptlets
- Scriptlets are "template" resources with `{{1}}` style parameters. Each list
  has a permission mask for which scriptlets it may use (B7). The engine returns
  the script for a URL with the cosmetic resources (B3).

## List updates
- Lists ship as signed CRX components, chosen from a catalog, delivered by the
  component updater (B4). A serialized engine (DAT cache) makes startup fast (B2).

## Why "Shields off" leaves some rules on
- Shields is a per-site switch, but not every protection reads it.
- Query parameter stripping reads it: off when Shields are off (B8).
- Debounce (skipping bounce-tracking redirects) only checks a global setting,
  so it still runs on a site with Shields off (B9). This is derived from the
  source, not tested in the app.
- Referrer capping only runs when Shields are up (B10).
- So the rule is: features wired to the per-site Shields value turn off; global
  privacy features do not.
