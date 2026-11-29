# Phase 4 plan (Mac): hidden pages and borrowed sign-ins

Written 26/11/26 by the architect, updated the same day with the Codex critique (9 findings, all accepted). Nothing is built yet. Ali said to go with the recommended options, so the picks below are made, not asked.
Read for it: CLAUDE.md, PROMPT.md, PLAN-v0.1 (5c), PHASE3-PLAN, DECISIONS, HANDOFF, project memory, tabs.rs (`build`, `open_agent`, `session_snapshot`), agent_tools.rs (`open_url`, `settle`), confirm.rs, mac/blocker.rs (`new_config`), mac/cookies.rs, wry 0.57.3 (wkwebview/mod.rs), objc2-web-kit 0.3.2.

## 0. Scope
PROMPT.md Phase 4: hidden webviews with a separate agent profile (never Ali's cookies); reads return text, links and the accessibility tree; screenshots only on request; several pages in parallel. Done check: Claude reads 5 pages at once and Ali's profile is untouched.
PLAN 5c adds borrowed sign-ins: per site, Ali approves in Iron's own window, only that site's cookies are copied, no passwords, revocable, 24 h expiry, one way.

Facts found in the source that shape the plan:
- Iron hands wry its own WKWebViewConfiguration (blocker::new_config). wry then uses that config's data store and ignores `incognito` and `data_store_identifier`. So Iron sets the store itself with `setWebsiteDataStore`. No new crate.
- `nonPersistentDataStore`, `getAllCookies`, `setCookie`, `deleteCookie` and `WKPreferences.inactiveSchedulingPolicy` (macOS 14+) are all in objc2-web-kit 0.3.2. Cargo.toml needs the `WKPreferences` feature only.
- The confirm bar is drawn by the chrome for any tab, so it already works for a page Ali cannot see.
- Agent tabs today are saved in session.json and write history. Hidden pages must skip both.
- `clear_agent` (Stop) turns agent tabs into normal tabs. Hidden pages need their own teardown (section 2).
- Let Claude Visit Any Site (grants.rs `anysite`, `auto_grants`) already exists. Hidden pages follow it.

## 1. Design
- "Headless" means hidden pages inside the running Iron: agent tabs that are never shown and use their own data store. No second process, no extra window, no Dock change. Iron must be open, as in Phase 3.
- One tool set. `open_url` gets three optional fields: `hidden` (bool), `sign_in` (bool, needs `hidden`), `wait` (bool, default true). `list_tabs` adds `hidden: true`. Every other tool works on hidden pages unchanged, if spike check (i) passes. If hidden input fails, hidden pages are read-only: `click` and `type` refuse them ("Hidden pages are read-only.") and Ali is told.
- Reads: `read_page` already returns text, links (`href`) and the element list with role, name, value and state. That list is the accessibility tree for Phase 4.
- Parallel: `wait: false` returns as soon as the page is building. `read_page` on a loading tab settles first (the same 10 s settle). Five opens return at once and the loads run together. Spike check (e) proves they overlap.
- Stores live in memory. Each has one owner: the job that opened it (a sidebar job's id, or 0 for external clients, which share). An owner has one anonymous store and one store per borrowed host. Two owners never share a store. mac/stores.rs keeps them, main thread only.
- Site access: hidden pages use Phase 3 grants and follow Let Claude Visit Any Site exactly as visible agent tabs do. With it on, a new https site gets a session grant with no bar; http, blocked sites and the explicit asks still ask or refuse; every redirect and main-frame commit is checked again. The switch never skips a borrow approval or a risk confirm.
- A hidden page is not in the tab strip, history, session.json, Home's most visited or the closed-tab stack. It denies every permission, needs a user action for media (no sound), skips the dark pages script, and keeps rule lists and the bridge. Downloads and popups are refused, as for every agent tab.
- Hidden pages use `inactiveSchedulingPolicy = none`, so WebKit does not slow them down. Visible tabs keep the default.
- The chrome's agent status shows "Claude: N hidden pages" next to Stop.

## 2. Teardown: Stop, revoke, job end
- Today `clear_agent` turns agent tabs into normal tabs. Hidden pages are closed instead, never turned into tabs.
- Each store has a generation number. Stop, the switch off, revoke, expiry and the owner's end bump it first, at once (an atomic, no lock shared with file calls).
- Every async step keeps the generation it started with and drops its work if it changed: a confirm wait, each cookie copy batch and its completion, the load after a copy, settle, `read_page` evals, and native input (inside `send_if_live`).
- Then the pages leave the tab list under the in-memory tab lock (never the operation lock on the main thread), their loads stop, and their views close on the main thread. A call holding an old id gets "gone". The store is released after its last view closes.
- Lifetimes: a hidden page closes after 10 min with no tool call, when no external client is connected (owner 0), at its owner's end, and at quit. Hidden pages count toward the 10 agent tabs.

## 3. Borrowed sign-ins
- Ask: `open_url {hidden, sign_in}` on a host with no live borrow. The normal site grant comes first, then a borrow bar: "Let Claude use your sign-in for www.example.com in a hidden page for 24 hours? It acts as you there." Same rules as every confirm: chrome only, single use, a real click inside the bar, 120 s means no. Every borrow needs this click; nothing skips it.
- Scope: the exact host Ali approves (lower case, IDN as punycode, as the URL parser gives it). Iron copies only the cookies WebKit would send to that host: host-only cookies whose domain is exactly the host, and domain cookies on the host or a parent of it that is not a public suffix (`psl`, already in the tree). A sibling (mail.example.com after www.example.com) needs its own approval. Partitioned cookies are skipped.
- Attributes stay as they are: the NSHTTPCookie objects from Ali's store are set unchanged, so host-only or domain, path, Secure, HttpOnly, SameSite and expiry do not change. Spike check (c2) proves WebKit keeps them.
- Copy is all or nothing. More than 300 matching cookies, a failed setCookie, a 20 s timeout (spike 10 saw one setCookie take 13 s) or a generation change: the store is dropped, nothing is granted, "Iron could not copy the sign-in." The page loads only after every completion.
- No matching cookie: "Iron has nothing to borrow for www.example.com." Nothing is granted. Iron does not say "signed out": the site may sign in another way.
- Network boundary of a borrowed page (spike check j):
  - Blocked before the request: a per-tab WKContentRuleList (blocker.rs already attaches lists per tab; spike 09 (i) proved the pattern) blocks every load to any host but the approved one: documents, frames, redirects, subresources, fetch, XHR, beacons, WebSockets. `on_navigation` (wry's decidePolicyForNavigationAction, sync, URL only) also cancels any frame or redirect to another host.
  - Backstop: a commit on another host closes the page.
  - Not contained, plainly: data the page sends to the approved host itself; DNS prefetch (a host name can leak through DNS); WebRTC; anything spike (j) shows the list misses. Pages that need other hosts (CDNs, sign-in hosts) break. That is the price.
- One way: the store is separate. Iron never writes to the default store in Phase 4.
- Grants live in memory, per owner: host, expiry (24 h), store. They end at revoke, expiry, Stop, the switch off, the owner's end, or quit.
- List and revoke: the rule log panel's Agent section lists borrowed hosts with time left and a Revoke button (new chrome-only commands `agent_borrows` and `agent_revoke`). Revoke runs the section 2 teardown for that store.
- Refused list: a small convenience list, not a boundary. Exact match on the registrable domain, in punycode: google.com, outlook.com, live.com, icloud.com, apple.com, yahoo.com, proton.me, 1password.com, bitwarden.com, lastpass.com, paypal.com. Everything else rests on Ali's approval, which every borrow needs anyway.
- Limits, plainly: a site whose sign-in lives on another host does not work. A site that keeps its sign-in in local storage does not work.

## 4. Threat model
1. Untrusted page text: same as Phase 3. Results start with the untrusted line, secret fields are masked, typed text is logged as length only. A borrowed page holds Ali's private data and that goes to Claude; it is what Ali approved.
2. Leaks through new URLs: hidden pages follow the grants and the Visit Any Site rules (section 1). Borrowed pages reach only their host (section 3).
3. Cookie scope: exact host plus the cookies it would really get, attributes unchanged, partitioned skipped, all or nothing. Siblings ask on their own.
4. Which host: the bar shows the host large, from the URL Iron will load, not from page text. A page cannot raise or answer the bar. The refused list is a convenience, not this control.
5. Other hosts using a borrowed session: blocked before the request by the one-host list and `on_navigation`, closed on a foreign commit. What is not contained is listed in section 3.
6. Stop and kill: the generation bump comes first, then the teardown in section 2. Nothing waits on a blocked thread.
7. Hidden pages left running: the lifetimes in section 2.
8. Data on disk: non-persistent stores only. No session, history or download entries; the activity log stays in memory, no query strings, no cookie values. The claim is only what was tested: "spike (d) found no canary in these paths after release and after a crash and restart". It is not "WebKit writes nothing".
9. Ali's profile: the default store, history, session.json and the tab strip are compared before and after in the selftest.
10. A hidden page using the Mac: no permissions, no sound, no popups, no downloads, rate buckets as Phase 3.
Risk to accept: with a borrowed sign-in the agent acts as Ali on that host for up to 24 h. Risk confirms (send, pay, delete, personal info) still ask.

## 5. Steps
Each step is one commit. `cargo test`, `npm run check` and the hidden selftest ALL PASS before the next, and the Phase 3 groups (IRON_ONLY_AGENT_READ, IRON_ONLY_AGENT_ACT, IRON_ONLY_CLAUDE_ACT) still pass. Tests run hidden, never take focus. "Sec" = opus builds, Codex adversarial review, opus review. Otherwise sonnet builds, sonnet review.

0. Spike 10-headless (selftest-only, throwaway), on Iron's real `new_config` path: rule lists, the dark script and the private-world bridge included.
   Store: (a) `setWebsiteDataStore(nonPersistent)` on that config loads a fixture with the rule lists and the bridge working; (b) two views on one store share cookies, two stores do not, and the default store neither sees nor is seen; (c) cookies from `getAllCookies` (HttpOnly too) set into a fresh store, after all completions, go out on the first request (the fixture echoes the Cookie header); (c2) they keep host-only or domain, path, Secure, HttpOnly and SameSite; (d) lifecycle: after the views close and the store is released, a new store has none of the old cookies, and no canary cookie or local storage value is found under ~/Library/WebKit, ~/Library/HTTPStorages and ~/Library/Caches for app.iron.browser, or in Iron's data folder; the same after `kill -9` mid-session and a restart.
   Speed and input: (e) five hidden loads overlap: the fixture logs each request's start and end, and all five are open at one moment; (f) setTimeout and requestAnimationFrame tick and IntersectionObserver fires while hidden, with `inactiveSchedulingPolicy = none`; (g) a screenshot of a hidden page in the new store is not blank; (h) memory per hidden page is printed; (i) a native click and typed text reach a hidden page in the new store, `isTrusted`, and the gesture monitor skips them.
   Network boundary: (j) on a page with the one-host list, a frame, a server redirect, an image, fetch, XHR, sendBeacon and a WebSocket to a second fixture host never reach it, and `on_navigation` sees the frame and the redirect. Whatever gets through (DNS prefetch, WebRTC) prints as a LIMIT line.
   Cancellation: (k) Stop during a blocked call (`open_url` waiting on a load, `read_page` settling, a confirm, a cookie copy held at a test gate) returns within 1 s and leaves no view.
   Only with Ali's OK: (l) `IRON_NET=1` checks an https first request with a Secure domain cookie on a public cookie echo site. There is no local TLS fixture.
   Done when PASS or FAIL prints for each. Fallbacks for Ali: for the store, a persistent `dataStoreForIdentifier` store removed at revoke and at launch (it writes to disk, so it needs Ali's explicit OK); for speed, one page at a time, or hidden pages in a separate never-shown window; for (i), read-only hidden pages; for (j), borrowed pages limited to what the list proved.
   Spike 10 results (26/11/26, commit 41f1f01): 11 of 12 PASS, (f) FAILs. Hidden pages are "hidden" to the page, so WebKit throttles timers (about 7 of 40 intervals, 1 animation frame in 2 s) whatever the scheduling policy; the private suppression key and an off-screen window change nothing. Loads, network, snapshots and input are fine. Fallbacks: one page at a time (does not help, throttling is per page), a never-shown window (that is what the test used), a sliver-visible window (shows on screen, not a plan option). Pick (Ali said use my picks): accept the throttling. `read_page` settle waits on Iron-side signals only (load finished, no network for 500 ms, DOM mutation count steady), never on page timers, and keeps the 10 s cap; a page that still is not ready says so ("Hidden page still loading; open it visible to finish."), and `open_url` with `hidden: false` is the way out. (j) also showed `on_navigation` sees only frames and redirects, so the one-host content rule list is the boundary for borrowed pages; keep it. A Secure cookie went out over http to 127.0.0.1, so Secure checks need https. (d) ran on the spike binary only; step 4 repeats it against Iron's own app.iron.browser folders. Not tested: DNS prefetch and WebRTC leaks (step 4 turns WebRTC off in hidden pages if the preference exists).
1. Hidden pages in the anonymous store, with `wait`. Not Sec.
   Files: mac/blocker.rs (`new_config` takes the store and the hidden flag), new mac/stores.rs, tabs.rs (`hidden` flag, skipped by strip, session, history, Home, closed stack), permissions.rs, agent_tools.rs (`hidden`, `wait`, settle in `read_page`, `list_tabs`, the read-only refusal if (i) failed), AgentBar.svelte, Cargo.toml (`WKPreferences` feature).
   Checks: cargo test (parse_open: `hidden`, `wait`, `sign_in` without `hidden` refused, unknown fields refused). IRON_ONLY_HEADLESS: a hidden page loads and is read; the visible view count and tabs-changed list are unchanged; history and session.json are unchanged; a cookie the hidden fixture sets is not in the default store and a default-store cookie is not seen; a camera request is denied; 5 delayed pages with `wait: false` overlap (fixture log) and are all read; Visit Any Site off, a new site asks; on, a new https site opens with no bar, http asks, a blocked site is refused, a redirect to http asks; the switch turned off while a call waits means the next commit asks; median visible load with 5 hidden pages open is printed next to the baseline (light-browser rule).
2. Teardown, generations, owners, lifetimes (Sec). Lands before any borrowed cookie exists.
   Files: mac/stores.rs (generations, owners), tabs.rs (`clear_agent` closes hidden pages: removal under the tab lock, close on the main thread), agent.rs (Stop, job end, no-client close), agent_tools.rs (generation checks), selftest gates like `PAUSE_NAV`.
   Checks: cargo test (generation and owner table). IRON_ONLY_HEADLESS race lines, each held at a selftest gate: Stop, the switch off and job end during a confirm, a load, a settle, a `read_page` eval and native input. Each returns within 1 s, no view remains, the id is "gone", and no hidden page became a normal tab. A sidebar job's pages and stores close at its end and external pages stay. Two owners do not see each other's anonymous cookies. Idle close (short test timer), no-client close, the 11th agent tab refused.
3. Borrowed sign-ins as one slice: approval, copy, lock, list, revoke, expiry (Sec).
   Files: new borrow.rs (portable: host scope, cookie filter, refused list, grants, expiry), mac/cookies.rs (`copy_host` into a store, all or nothing), mac/blocker.rs (the one-host list), confirm.rs (borrow kind), agent_tools.rs (`sign_in`), tabs.rs (close on a foreign commit), main.rs, build.rs, the capability, the selftest attack list (`agent_borrows`, `agent_revoke`), RuleLogPanel.svelte.
   Checks: cargo test, 30+ cases on real names: for www.example.com, its host-only cookie and `.example.com` kept, mail.example.com host-only and `.mail.example.com` dropped, `.co.uk` dropped, `evil-example.com` and `example.com.evil.com` dropped, partitioned skipped, attributes unchanged, 301 matches refused whole, refused list exact (punycode IDN, a subdomain of a listed domain refused, a lookalike not), expiry math.
   IRON_ONLY_BORROW (127.0.0.1 and localhost are the two fixture hosts; the selftest sets and deletes its own `iron_selftest_` cookies): approve, and the first request carries the 127.0.0.1 cookie but not the localhost one; deny carries none; Visit Any Site on still shows the borrow bar; an answer without a real click is refused; no match says "nothing to borrow"; a forced setCookie failure and a cap overflow grant nothing; a frame, image, fetch, beacon and redirect to localhost never reach it; a commit on localhost closes the page; a cookie the page sets is not in the default store, whose cookie list is identical before and after; revoke, expiry (test clock), Stop and job end each close the pages, and a new hidden page on that host carries no cookie; Stop during a copy held at a gate grants nothing; tabs calling `agent_borrows` or `agent_revoke` get the ACL refusal; the spike (d) canary check passes after revoke.
   https, domain and Secure cookies on real names: covered by the cargo tests, spike (l) if Ali allows it, and step 4 by hand.
4. Real checks and docs. Not Sec.
   Hidden `IRON_REAL_CLAUDE=1`: a real `claude -p` reads 5 fixture pages with `hidden` and `wait: false`. PASS = 5 reads, profile checks unchanged.
   Ali by hand: Claude Code in a terminal reads 5 real pages at once; borrow github.com, read a signed-in page, check gist.github.com is not signed in, revoke, read again with nothing borrowed; his own GitHub tab is still signed in.
   Update DECISIONS (also fix the stale "Agent control" row: it says 127.0.0.1 + token), MODULES, SPIKES, HANDOFF.

## 6. Decisions I picked
1. Hidden pages live inside the running Iron. No separate headless process.
2. One tool set: three optional `open_url` fields, nothing new.
3. Non-persistent stores in memory, one owner each: an anonymous store and one per borrowed host. A persistent store only with Ali's explicit OK.
4. Hidden pages follow Phase 3 grants and Visit Any Site exactly. The switch never skips a borrow or a risk confirm.
5. Parallel through `wait: false`, not concurrent calls on one connection (that would touch the Stop and input locks).
6. The borrow unit is the exact host Ali approves. Siblings ask on their own.
7. Borrow grants live in memory and end at quit. No schema change.
8. Teardown bumps a generation first; revoke drops the whole store, so cookies the agent session set go too.
9. A borrowed page is held to its host before any request (one-host list, `on_navigation`) and closed on a foreign commit.
10. The refused list is a small convenience list, not a boundary.
11. If hidden input fails the spike, hidden pages are read-only.
12. The sidebar agent gets hidden pages too, with its own stores.

## 7. Cut (optional, not in Phase 4)
1. A nested accessibility tree. The flat element list with roles stays.
2. A way to show a hidden page to Ali.
3. Running without Iron open (`iron --headless`).
4. Hidden reads with no site grant beyond what Visit Any Site already allows.
5. Overriding the refused list, or Ali's own list.
6. Saved borrow grants across restarts, and a separate settings screen.
7. Copying local storage or IndexedDB.
8. Strict agent tabs for visible tabs (Phase 3 step 6, still "later"). Borrowed pages get their one-host list.
9. Granting more hosts to a borrowed page (CDNs, sign-in hosts).
10. Windows (2c, after the Mac phases).

## 8. Phase 5 outline: passwords (Mac)
Moved to docs/PHASE5-PLAN.md (26/11/26). The route changed: spike 11 failed (Apple's helper only starts under a listed, signed browser), so Ali picked option (a), a hidden Chrome running Apple's extension as an outside helper. After the Codex critique, Iron drives that Chrome over a pipe (no apwlib) if spike 13 passes. The fill rules and threats from this outline are kept there.
