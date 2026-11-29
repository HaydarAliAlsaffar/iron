# Spike 08: Mac swap timing (throwaway)

Question: can Rust change a tab's ad-block list and page scripts at the moment a navigation starts, early enough that the very first load is already covered? This is step 0 of docs/PLAN-v0.1.md.

## Run it

```
./run.sh --selftest
```

A window flashes. Each check opens its own tab, loads local fixture pages, and prints one line: PASS or FAIL. Exit code 0 only if all pass. Nothing touches the network except 127.0.0.1.

## The fixture

`src/fixture.rs` is a tiny web server on one port. `127.0.0.1` and `localhost` count as two different sites, so a page on one can embed a cross-origin iframe from the other. It serves a page, a 302 redirect, and a fake ad file `/ads/banner.js` that sets `window.__adLoaded = true`. If a list blocks the ad, the server never sees the request.

## What each check proves

- **a** Rust hooks `on_navigation`. For every navigation it swaps the rule list (on for 127.0.0.1, off for localhost) and replaces the page script with one made for that exact URL. The page checks it got the script for its own URL and the right ad result. Tested on: first load, a 302 redirect each way, back, forward, and 5 navigations fired with no waiting. If this fails, the plan's fallback is to compile site modes into the list (check f).
- **b** `removeAllUserScripts` also deletes Tauri's own init scripts. A control step shows they really vanish. Then we re-add the snapshot taken at tab creation and they are back.
- **c** A script in the page world sets a page global (this is what scriptlets do). A second script in a private WKContentWorld posts to a message handler that only that world has. The page sees `window.webkit.messageHandlers.bridge` as undefined, and the private world cannot see the page global. Rust reads the frame and origin from WebKit, not from the message.
- **d** A page on one host embeds an iframe from the other host. Each frame must run its own host's scriptlet. If this fails, the fallback is one script for all hosts, keyed by host name (also run and printed as INFO).
- **e** A compiled WKContentRuleList blocks the ad URL. An `ignore-previous-rules` rule in the same list lets one exact URL (`allow=1`) through.
- **f** An `ignore-previous-rules` rule with `if-top-url` exempts a whole site: the ad is blocked on 127.0.0.1 and loads on localhost, including inside iframes of an exempt top page.

## Files

- `src/mac.rs`: all unsafe Objective-C code. Each unsafe block has a comment on why it is sound.
- `src/selftest.rs`: the checks.
- `src/fixture.rs`: the local server.
