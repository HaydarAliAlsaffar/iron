# Daily comfort plan (PROMPT.md Phase 6, Mac), 29/11/26

Goal: Iron is Ali's daily Mac browser. PROMPT.md's Phase 6 (PHASE6-PLAN.md is the password work).
Windows waits (memory mac-first). Built in, no new crates; new Cargo features on objc2 crates are fine.
Start after the passwords agent commits (mac/*, fake_chrome.rs, passwords.rs, selftest.rs). Revised
29/11/26 after a Codex critique (FAIL, 8 findings).
Iron is ad hoc signed (tauri.conf.json `signingIdentity: "-"`), not unsigned: macOS ties privacy and
Keychain answers to that signature, and it changes with each build.

## Lightness check (every item)
Same workload before and after, on the installed build: total footprint of Iron plus its WebKit
processes, CPU time, wakeups (`top -stats` or `powermetrics`), page load median, and wake latency for
sleeping. Process counts are notes only, never a pass or fail line: WebKit can share or keep processes.
Each item states its budget up front (default: load median +1 ms, footprint +1 MB, no new idle wakeups).

## Build order
1 links from other apps; 2 find, print, crash view, shortcuts; 3 user scripts and CSS; 4 tab sleeping
(opt-in until spike 16 passes); 5 profiles; 6 iCloud sync: built 29/11/26 (bookmarks only, docs/SYNC-SPEC.md, spike 17).

Each item ends with: cargo test, npm run check, its IRON_ONLY_* group and the full selftest ALL PASS,
lightness numbers in HANDOFF, commit, build, ditto to /Applications.

## 1. Open links from other apps, default browser (built 29/11/26, see HANDOFF; hand checks open)
- Now: Info.plist has no CFBundleURLTypes; main.rs's run loop handles only Exit (main.rs:800). A second
  Iron exits when the data folder lock is taken (main.rs:702). Links from Mail or Slack go nowhere.
- Change: Info.plist declares http and https only (CFBundleURLTypes). No HTML document type: Iron does
  not open file: pages, so it would be a false claim. main.rs takes `RunEvent::Opened { urls }` and only
  queues them; the queue is drained on a worker thread (never inside the event callback, which runs on
  main and could deadlock with tab work that waits for main) once session restore has finished
  (`session::start`, main.rs:788), not merely after setup.
- Each URL goes through the existing `check_target` and `open_locked` (scheme and length checks,
  tabs.rs:432, 1161). Queue cap 20, extra URLs dropped and counted in the log. At the tab cap: no tab,
  a short note in the chrome ("Too many tabs open"). Several URLs open in order, the last one active.
- A second process (for example a launch while Iron is running): it does not exit silently. It sends its
  URLs to the running Iron over a private Unix socket in the data folder (0600, same user check as the
  agent socket), then exits. If that fails it says so and exits.
- Ali's one manual step: System Settings, Desktop and Dock, Default web browser, pick Iron.
- Files: Info.plist, main.rs, tabs.rs (reuse only). Cost: none at page load.
- Checks (`IRON_ONLY_OPEN=1`, each "open: ..."): cold launch URL opens after restore, restored tabs
  intact; warm URL opens one active tab; 3 URLs in order; javascript:, data:, file:, 9000 chars refused;
  25 URLs, 20 kept, 5 logged; tab cap gives no tab and the note; a second process forwards its URL.
  Hand: Iron as default, click a link in Mail with Iron closed and with it open.
- Risk: low to medium (input from other apps; LaunchServices with an ad hoc build). `lsregister -f` is a
  diagnostic only, not a fix. Routing: implementer (sonnet); sonnet reviewer on the queue and socket.

## 2. Find, print, crash view, shortcuts (built 29/11/26, see HANDOFF; installed-app hand checks open)
- Find (Cmd+F, Cmd+G, Cmd+Shift+G, Esc): a small find bar in the chrome under the toolbar (DESIGN.md
  tokens, popover style), calling WKWebView `findString:withConfiguration:completionHandler:`
  (objc2-web-kit feature WKFindConfiguration). No page script. v1 shows "found" or "not found", no count.
- Print (Cmd+P): `printOperationWithPrintInfo:` then run it modal for the window. Known WebKit trap: set
  the operation view's frame or pages come out blank. Save as PDF comes free from the print sheet.
- Page crashed: Tauri 2.12 has a web content terminate hook (tauri manager/webview.rs:80, wry
  navigation.rs:150; confirm the builder method). On it, mark the tab failed and show "This page
  stopped. Reload".
- Shortcuts open since 24/11/26: Cmd+D bookmark this page, Cmd+Y history, Cmd+Shift+L sidebar.
- Files: menu.rs, tabs.rs, mac.rs (find and print calls), App.svelte plus a FindBar.svelte, Cargo.toml
  features. Cost: none until used.
- Checks (`IRON_ONLY_BASICS=1`): find hits a word and misses a missing one; Esc closes the bar, page keeps
  focus; killing the tab's WebContent shows the stopped page, Reload works; the print operation has a
  non-zero view frame. Hand, installed app: print a page to PDF (not blank), kill a WebContent.
- Risk: low on paper; not "done" until the installed-app hand checks pass. Routing: implementer
  (sonnet). Codex `review` only if the diff passes 150 lines.

## 3. User scripts and user CSS
- How slots inject now (mac/blocker.rs): per-tab WKUserContentController; scriptlets are a page-world
  map rebuilt from `shield::on_navigation`, which fires for frames too and cannot tell a frame from the
  top page (tabs.rs:1260, blocker.rs:249). So the scriptlet script checks the real host itself at run
  time. User scripts copy that pattern, not a "pick one site at navigation" design.
- Change: a folder `<profile data dir>/userscripts/`. File name is the site: `example.com.js` (Iron's own
  world "iron-user"), `example.com.page.js` (page world, for scripts that must touch page code),
  `example.com.css` (adoptedStyleSheets, CSP-safe like dark.js). One WKUserScript per world, main frame
  only, document start, holding every site's body keyed by host; at run time it reads
  `location.hostname` and runs only the matching entries. So redirects and back/forward run the right one.
- Matching: the exact host, then each parent by dropping labels, at most 10 steps, never a bare public
  suffix (`com`, `co.uk`; Iron's psl). Order: parent before child (`example.com` then `a.example.com`),
  CSS before JS, own world before page world.
- Plainly: a content world hides Iron's and the page's JavaScript globals and handlers from each
  other, but **they share the DOM**. The page can read or change anything a user script puts in the
  DOM. It is not a privacy wall.
- Loading rules (files are code): folder 0700; regular files only, O_NOFOLLOW, owned by Ali; 256 KB per
  file, 200 files; UTF-8; name must pass `filters::normalize_host`. Read at start and on Reload User
  Scripts (no file watcher). Never synced. Never in hidden pages. The "iron-user" world has no message
  handler, so it cannot reach the passwords or bridge worlds.
- Step 0 spike (in the selftest page server): redirect a.test to b.test, an iframe of b.test inside
  a.test, Back and Forward between them. Confirm which body runs in each before building.
- Files: new userscripts.rs, mac/blocker.rs, menu.rs. Cost: zero WKUserScripts when the folder is empty.
- Checks (`IRON_ONLY_USER=1`, each "user: ..."): a.test.js runs on a.test and x.a.test, not b.test;
  a redirect a.test to b.test runs only b's; an iframe runs nothing; Back and Forward run the right one;
  com.js refused; parent before child; page cannot see an iron-user global but sees a .page.js one;
  .css works under strict CSP; symlink, 300 KB, bad name skipped and logged; no `iron` handler in
  iron-user; none in hidden pages; empty folder adds no script.
- Risk: medium. Anything that can write the folder can run code on Ali's sites. Routing: implementer
  (sonnet); Codex `adversarial-review` on the loader, matching and world split.
- Built 29/11/26 (DECISIONS last row). Changes from this text: own-world JS runs through `new Function` in a
  try (one bad file stops only itself; works under a strict CSP); a 2 MB total cap and "no group or other write"
  on files added; the folder may be 0755 if only Ali can write it; CSS runs first (all sites), then JS; the
  selftest picks its site in the page path because a.test or a.localhost cannot load over http (ATS).

## 4. Tab sleeping (opt-in until spike 16 passes)
- **Built 29/11/26** (see HANDOFF). Spike 16 passed (SPIKES 16); the switch stays off by default until Ali's hand checks. Shown differences from this plan: wake builds on about:blank and waits for the view to stop loading (wry sends no page event for it); memory pressure is a once-a-minute sysctl read, not a push event; the idle check also needs no running download.
- Exists: `Tab.lazy` (tabs.rs:100): restored tabs have no webview until shown (`materialize`, tabs.rs:1419,
  which builds from a URL). `frozen` and `freeze` are the agent's state, not sleep. The tab cap counts
  live webviews only.
- Missing vs Chrome Memory Saver: putting a live background tab back to sleep, keeping its history.
- Spike 16 first (spikes/16-sleep, macOS 26): build a view with no load, apply `interactionState`, and
  check: one load not two, Back AND Forward, a redirect chain, a same-document (#hash, pushState) entry,
  reload after wake. Fail: stop and show Ali the URL-only fallback (wake reloads the last address,
  history lost, as restored tabs do now). He picks.
- Change: View > Sleep Background Tabs, **off by default** until the spike passes. A background tab idle
  30 min is slept by its own teardown path `sleep_locked`, not `close_locked` (that one removes the tab
  and feeds the closed stack, tabs.rs:1691): save the state, close only the view, `shield::forget`, set
  `lazy`. The tab record, its place and the closed stack stay as they were.
- Eligibility is async (media state comes back later), so: read the tab's commit count as a generation,
  ask, and in the reply take `op_lock` and sleep only if the generation, active tab, agent and share
  flags are unchanged. Anything changed: skip this round.
- Never slept: active, agent, hidden or sealed tabs, media playing, camera or mic on, a download
  running, or any page gesture (key, click, paste) since its last commit. Plainly: a slept page loses
  what the history does not hold (typed text, scroll inside apps, live connections, POST results).
- Under a macOS memory pressure warning, eligible tabs sleep at once (same checks).
- Files: tabs.rs, mac.rs, menu.rs. Cost: one 60 s timer, no page script.
- Checks (`IRON_ONLY_SLEEP=1`, idle 2 s, each "sleep: ..."): idle tab loses its view, keeps title, URL,
  place; wake, Back reaches the page before, Forward returns; closed stack unchanged; media, gesture,
  agent, active tabs stay awake; a tab activated between ask and reply is not slept; an agent tool call
  on a slept tab wakes or refuses. Lightness: footprint with 10 tabs, 9 slept; wake latency.
- Risk: medium to high (destructive, check-then-act; memory hidden-teardown). Routing: architect writes
  the lock and generation section; Codex builds (`task --write --fresh --effort high`); sonnet reviewer.

## 5. Profiles
- Now: everything keys off one `DataDir` (main.rs:633): browser.db, session.json, home, dark.json,
  filters/ with sites.json, apw helper folders. Visible tabs get WebKit's default store by leaving it
  unset (blocker.rs `new_config`); hidden pages use non-persistent stores (mac/stores.rs).
- Profile = a data dir plus a WebKit store. The first profile keeps today's dir and the default store
  (no data move). A new one gets `profiles/<uuid>/` and `dataStoreForIdentifier:` with that uuid
  (macOS 14+). `profiles.json` at the root: id, name, last used, state. One profile runs at a time.
- Start order: read `profiles.json` and pick the profile in `data_dir()`, before the lock, db, downloads,
  shield, dark and session start (main.rs:699 on). A bad or missing entry: the first profile, never
  a guess.
- Fail closed: every visible-view config sets the profile's store explicitly (also the first's
  `defaultDataStore`). If the store cannot be made, no view is built and the tab shows an error.
- Every cookie user, all through one `profile_store()` (no direct `defaultDataStore` left; grep check):
  mac/cookies.rs `store` (used by Brave import `set_all`, brave.rs:921 and 954, and by borrowed sign-ins),
  borrow.rs, the selftest's `Pick::Default`, every tab build path (open, restore, materialize, wake).
- Switch: File > Profile > name. Order: save the session, close views, wait for the session write and
  drop the data-folder lock, then `app.restart` with the new pick written first. If the new profile fails
  to open, start the old one and say why.
- Per profile (free from the data dir): cookies and storage, history, bookmarks, downloads list,
  session, home, permissions and grants, site modes, dark.json, user scripts, passwords pairing (pair
  once each). Rule list ids get the profile suffix.
- Delete (not the running profile, with a confirm), as states in profiles.json: `deleting`, then move
  the folder into `profiles/.trash/<uuid>` (same volume, recoverable), then `removeDataStoreForIdentifier`.
  If WebKit refuses, the state stays and the next start retries; Ali can undo until the store is gone.
- Files: new profiles.rs, main.rs, mac/blocker.rs, mac/cookies.rs, borrow.rs, brave.rs (call site),
  shield.rs (list ids), menu.rs. Cost: zero per page; a switch is a relaunch (measure).
- Checks (`IRON_ONLY_PROFILES=1`, each "profile: ..."): cookie and localStorage set in B not in A; a
  visit in B not in A's db; first profile keeps its cookie; Brave import in B lands only in B; a borrow
  in B copies only B's; forced store failure builds no view; no `defaultDataStore` outside
  `profile_store` (grep); forced restart failure reopens the old one; forced removal failure keeps the
  folder and retries; bad names refused.
- Risk: high (cookie isolation, imports, borrows, deletion). Routing: opus builds the store, cookie,
  start-order and delete parts; implementer (sonnet) the menu. Codex `adversarial-review` "can any page,
  import, borrow or agent tool reach another profile's cookies", then opus reviewer.
- Built 29/11/26 (DECISIONS last row, HANDOFF top). Changes from this text: a profile's folder is
  `profiles/<first 8 hex of its id>/`, not the whole uuid (a socket path must fit in 104 bytes; the full
  id put open.sock and agent.sock over it); rule list ids get no suffix (the rule list store is already
  per folder); no undo button (the folder stays in `profiles/.trash/<id>`); the group is
  `IRON_ONLY_PROFILES` with 20 lines and controls
  `IRON_PROFILE_CONTROL=store|db|apw|name|rootlock|nowait|alias|nomutex`; Windows opens only the first
  profile for now.
- Fix round 1 (29/11/26, Codex adversarial review): one lock on the data root, held for life, so two
  Irons never run at once (the per-profile lock alone let a switch run two); a switch leaves
  relaunches itself with a detached `open -n` (not Tauri's restart), and the new Iron waits for the
  old pid (fix round 2: `--after-pid`, kqueue, up to 60 s, replacing round 1's `switch.flag` and 10 s); the whole `profiles.json` is checked on every read (a shared 8-hex
  folder opens only the first profile and writes nothing); one in-process mutex around every
  read-modify-write, unique temp files, fsync then rename.

## 6. Sync of bookmarks and site modes
Built 29/11/26: v1, bookmarks only, exactly as docs/SYNC-SPEC.md (spike 17 in SPIKES.md, DECISIONS last row,
MODULES "sync.rs"). Site modes need their own spec (a second commit point). The notes below led to the spec.
Was deferred. The first draft (per-device files, wall-clock newest wins, 180-day tombstones) failed review:
it could lose or bring back data. The spec must cover, with tests for each:
- Identity: a shared sync-group id Ali picks or joins, separate from the local profile id and from a
  device id. First device setup, a second device joining, a copied data folder getting a new device id.
- Merge: per-item revisions (device id plus counter), not clock time. A fixed tie rule for every item
  type. Bootstrap: on join, local items are adds, never read as deletions.
- Stale devices and tombstones: a device back after the retention time must not bring deleted items back
  (for example it must re-join first).
- I/O: coordinated background reads and writes (NSFileCoordinator, never on main), handling for
  dataless and offline files, conflict versions merged before any copy is removed, local backup before
  each merge. The CloudDocs path is an experiment, not a promised iCloud API.
- A visible status (last sync time, or why it failed) in the menu.
- Spike 17 on the installed ad hoc build, macOS 26: privacy prompt, denial, rebuild, offline, evicted file.
Routing once specified: architect writes the spec; Codex the merge functions and tests; Codex
`adversarial-review` on the I/O.

## 7. Other daily-use gaps (ranked)
1. Ali's pending hand checks (HANDOFF top: real pairing, Touch ID, save bar, 10-site fill). 2. Items 1, 2.
3. Second window (Cmd+N): one "main" window, tabs.rs assumes it. Big; ask Ali. 4. Private window: a
non-persistent store, small once profiles exist; ask Ali. 5. Auto-update: Phase 7, a new crate (ask).
6. Flakes left as is: "names: an item from an older field menu" (1 in 5), Phase 5 dead-helper race.
7. Accepted trades: dark pages limits (24/11/26), a page open before pairing gets no field menu.
8. Downloads polish: nothing open in HANDOFF; wait for Ali's list.
