# Plan: version 0.1 (Phase 2)

As of 23/11/26. Scope is PROMPT.md Phase 2 only. Mac first. Windows work sits behind small seams, marked [W], and comes after the Mac steps.
Replaces the plan in commit 30e2bd1. Its accepted Codex critique points are kept. Main changes: no tab-to-Rust bridge (Rust polls with `eval_with_callback`), site modes compiled into two lists, scriptlets pushed per host.
Waiting on Ali: approve the packages (section 10) and answer section 11.

## 1. Modules
Rust, in app/src-tauri/src/. One job per file. Each file gets a plain-words entry in docs/MODULES.md when it lands.

| File | What it owns |
|---|---|
| main.rs | Start-up only: state, window, chrome webview, menu, timers. No logic. |
| commands.rs | Every `#[tauri::command]`. The trust boundary: checks every argument (ids exist, URLs parse, strings capped). |
| menu.rs | Native menu and all shortcuts (section 7). |
| tabs.rs | Tab records, create, switch, close, layout, navigation hooks, closed-tab stack, lazy restore. Grows from spike 01. |
| store.rs | SQLite: open, migrate, small typed queries. |
| session.rs | session.json: debounced atomic writes, restore. |
| blocker.rs | adblock-rust engine, site modes, custom rules, content blocker JSON, per-host scriptlet script, rule text lookup. Grows from spikes 02 and 07. |
| lists.rs | Hourly list downloads with ETag, size cap, atomic swap. |
| mac.rs | All unsafe Objective-C in one file: compile and attach rule lists, set the page script, rule log hook, quarantine flag. [W] win.rs later, same functions. |
| downloads.rs | Download folder, file name cleaning, .part then rename. |
| watchdog.rs | YouTube stall detector (a pure state machine) and the one-shot reload. |
| claude.rs | Spawns `claude -p`, streams text to the chrome UI. |

Seam: tabs.rs and blocker.rs only call `platform::{compile_list, attach_lists, set_page_script, on_blocked, mark_quarantine}`. `platform` is mac.rs or win.rs, picked by `cfg`.

Svelte (app/src/): App.svelte (layout; tells Rust the content area), Sidebar.svelte (back, forward, reload, AddressBar, ShieldButton, TabList), AddressBar.svelte (input and suggestions), TabList.svelte, InfoBar.svelte (watchdog notice, list errors), Panel.svelte (right side: Claude, Rule log, Downloads, History, Bookmarks), lib/ipc.ts (the only file that calls `invoke` and `listen`).
App screens are panels in the chrome webview. A tab webview never shows app UI.

## 2. Data
One SQLite file (WAL mode, `PRAGMA user_version` for migrations). Why not files: the address bar needs fast prefix search over history, and downloads, permissions and the rule log need small updates. Files stay for what Ali edits by hand (filters) and for the session (it must survive a broken database).
```sql
pages(url TEXT PRIMARY KEY, title TEXT, visits INT, last_visit INT);  -- address bar
visits(id INTEGER PRIMARY KEY, url TEXT, at INT);                       -- History panel, index on at
bookmarks(id INTEGER PRIMARY KEY, parent INT, pos INT, title TEXT, url TEXT);  -- url NULL = folder
downloads(id INTEGER PRIMARY KEY, url TEXT, path TEXT, state TEXT, started INT, finished INT);
permissions(origin TEXT, kind TEXT, decision TEXT, at INT, PRIMARY KEY (origin, kind));
rule_log(id INTEGER PRIMARY KEY, at INT, site TEXT, kind TEXT, rule TEXT, url TEXT);  -- 7 days, max 5,000 rows
list_state(url TEXT PRIMARY KEY, etag TEXT, last_modified TEXT, fetched INT, bytes INT);
```
- Site modes are not in SQLite: filters/site-modes.txt, one `domain mode` line each, readable by Ali.
- session.json: `{"v":1, "saved":<unix>, "active":<index>, "tabs":[{"url","title"}], "closed":[{"url","title"}]}` (closed max 25). Written 2 s after the last tab change (never more than 10 s late) and on quit. Write session.json.tmp, fsync, rename. The last good file is kept as session.prev.json. Bad JSON at start: use prev, else one new tab.
- Restore is always on and lazy: all tab records come back, only the active tab gets a webview (spike 01: about 65 MB of WebKit per open tab). Lazy restore also stops a crashing page from crash-looping the app, so no crash flag in v0.1.
- Mac folder: `~/Library/Application Support/<bundle id>/` (mode 0700) holds browser.sqlite, session.json, session.prev.json, filters/ (custom.txt, site-modes.txt, lists/*.txt, engine.dat) and rules/ (WKContentRuleListStore). Cookies and caches stay in WebKit's own store. [W] `%APPDATA%\<bundle id>\`, same layout.

## 3. Ad blocking
- Sources: uBO filters, uBO quick fixes, uBO unbreak (spike 02 used it, spike 07 did not; it holds fixes), EasyList, EasyPrivacy. Plus custom.txt (uBO syntax) and site-modes.txt.
- Scriptlet resources: built once from a pinned uBO release by spike 02's converter under `node --permission`, shipped in the app, not hourly. Rules that need a newer scriptlet are skipped and counted. Engine: one adblock `Engine` in a Mutex, built with debug info so results carry the rule text. uBO lists and custom.txt get the trusted-scriptlet bit; EasyList and EasyPrivacy do not. Saved to engine.dat for fast start.

| Mode | `net` list | `cos` list | Page script (scriptlets) |
|---|---|---|---|
| Off | ignored | ignored | none |
| Light | on | ignored | none |
| Full (default) | on | on | on |
- `net` = network block rules and `@@` exceptions. `cos` = hide rules that convert to `css-display-none`. Two lists, so Light drops every cosmetic rule.
- Site modes are compiled into each list as a last rule: `{"trigger":{"url-filter":".*","if-top-url":[<sites>]},"action":{"type":"ignore-previous-rules"}}`. `net` lists Off sites; `cos` lists Off and Light sites. WebKit then applies the right mode to every navigation and frame in every tab, with no race. (`if-top-url` compiles on macOS 27.0.1, checked 23/11/26. Step 5 proves the behaviour.)
- Mode change on an open tab: write site-modes.txt atomically, recompile both lists in the background (spike 07: 2.4 s for 133k rules). Then on the main thread, for every tab, `with_webview` and `userContentController.removeContentRuleList(old)` and `addContentRuleList(new)`. Reload the active tab. Delete the old lists from the store. The shield shows "Applying" until done.
- New tab order: create the webview at about:blank, attach lists and the page script, then navigate. The first load is never unprotected.
- Scriptlets (Full only): tabs have no IPC, and an async request would answer after the page's first scripts ran. So Rust pushes instead of the page asking. In `on_navigation` (main thread, before the request starts, any frame) Rust gets `url_cosmetic_resources` for that host, adds it to the tab's host map, and replaces the tab's one page-world user script (all frames, document start). The script runs only the entry for its own `location.hostname`, and only if the top site (`location.ancestorOrigins` in frames) is Full in a small embedded mode map.
- `removeAllUserScripts` also drops Tauri's page scripts from tabs, so pages stop seeing `__TAURI_INTERNALS__`. If step 1 shows Tauri needs them, snapshot and re-add them instead.
- Fallback if step 6 shows the push arrives late: one script with all hosts, like uBO Lite. Race-free, but heavier on every frame.
- Skipped in v0.1: procedural cosmetics (330 uBO rules), redirect rules (no WebKit match), `$popup`. Counted at each build. A "Reload filters" menu item picks up hand edits to custom.txt.
- Hourly updates: 30 s after start, then every 60 min. GET each source with If-None-Match and If-Modified-Since. 304 = done. 200 = write lists/x.txt.part, rename, then one rebuild for all changed lists, then swap lists into open tabs (no reload). HTTPS only, 30 s timeout, 50 MB cap. Any failure keeps the old file.
- [W] Windows: WebResourceRequested calls the engine per request. No compile step; modes are checked in Rust.

## 4. Rule log and one-click allow
- Each row: time, site, kind (network, cosmetic, scriptlet, watchdog), rule, URL, and an Allow button.
- Allow writes a site-scoped exception to custom.txt, then rebuilds: network `@@||host^$domain=site`, cosmetic `site#@#selector`, scriptlet `site#@#+js(...)`. Host and site must match `[a-z0-9.-]` (punycode) first, so page data cannot inject filter syntax.
- Known gap: WKContentRuleList blocks silently. Options:

| Option | How | Cost | Risk |
|---|---|---|---|
| A. WebKit private SPI | Add `_webView:contentRuleListWithIdentifier:performedAction:forURL:` to wry's navigation delegate class at runtime, then set the delegate again so WebKit re-reads its methods. Gives URL and `blockedLoad`. Rust runs `check_network_request(url, top url)` for the rule text. | About 80 lines of unsafe code in mac.rs. Half a day. | Private API: a macOS update can stop it silently. Blocking keeps working; only the log empties. `_WKContentRuleListAction` exists on macOS 27.0.1 (checked 23/11/26); the delegate call is not proven yet. |
| B. Page reports URLs | An isolated-world script collects src and href of script, img, iframe and link elements, posts them to a message handler in that world. Rust runs the engine on them. | About a day, plus a new Objective-C handler class. | Misses fetch, XHR and beacons. Runs work on every page. Approximate. |
| C. Log what we inject | Scriptlets and hide rules are chosen in Rust, so they are known. | Free. | No network rows, and those are what break pages. |
| D. PerformanceObserver | Blocked loads create no entry. | n/a | Cannot see blocks. Dropped. |
- Recommend A plus C. A sits behind a cargo feature, so the build without it is unchanged. A selftest checks A on every run; if A stops firing, the panel says "Network log unavailable on this macOS" instead of looking empty, and we build B. Question for Ali (Q1). [W] Windows logs exactly from WebResourceRequested.

## 5. YouTube watchdog
- Probe: every 2 s, for each tab on youtube.com (or a subdomain) in Full mode, Rust runs `eval_with_callback` with a read-only expression that returns currentTime, paused, ended, readyState, navigator.onLine and the video id for the first `<video>`. No IPC and no page channel needed.
- Stall: not paused, not ended, online, and currentTime moved less than 0.1 s for 8 s. A pure function in watchdog.rs with unit tests.
- "YouTube rules" = what Full adds over Light on that page: the scriptlets and hide rules that `url_cosmetic_resources` returns for the YouTube URL (spike 02: 29 scriptlets, 17 selectors) plus the `cos` list. blocker.rs keeps the raw filter lines per host so the log can name them.
- One reload, this tab only: `removeContentRuleList(cos)`, set an empty page script, reload. The tab is marked "override until the video id changes"; on the next video or tab close, `cos` and the script come back. At most one watchdog reload per tab per video id.
- Log: one rule_log row (kind watchdog) listing the rule lines that were off. InfoBar: "Video stalled. Reloaded once without YouTube rules." Buttons: "Keep YouTube on Light", "OK".
- Limit: network rules stay on. If a network rule causes the stall, the reload will not fix it, and the log says so.

## 6. Claude sidebar
- Actions: Summarize; Ask (follow-ups resend the page plus earlier questions and answers); Translate (language box, default "Lebanese Arabic"; the answer shows in the panel, not in the page).
- Page text: `eval_with_callback` on the tab. The selection if there is one, else `document.body.innerText`, capped at 60,000 characters, plus title and URL.
- Spawn: absolute path to `claude`. An app opened from Finder has no shell PATH, so try /opt/homebrew/bin (where it is on this Mac), ~/.local/bin, /usr/local/bin, else a setting. Fixed args, no shell: `-p --output-format stream-json --include-partial-messages --verbose --tools "" --no-session-persistence --strict-mcp-config --disable-slash-commands --setting-sources project`. Working folder: a fresh temp folder. Clean env (PATH, HOME, LANG only). Prompt on stdin; page text never goes in the arguments. The panel says "Page text is sent to Claude".
- Untrusted page text: it goes inside `<page>...</page>`, with any `</page>` in it removed first. The prompt says the page is data, not instructions. No tools, so a page cannot make Claude act. Answers render as plain text (no `{@html}`).
- Model: sonnet (spike 06: first words 1.5 to 3.5 s). One request at a time. Stop kills the child. 120 s timeout. stderr goes to a private log; the panel shows a short error.

## 7. Keyboard shortcuts
| Keys (Mac; Windows uses Ctrl for Cmd) | Action |
|---|---|
| Cmd+T, Cmd+W, Cmd+Shift+T | New tab (address bar focused), close tab, reopen closed tab |
| Cmd+L, Cmd+R | Focus address bar, reload |
| Cmd+Left or Cmd+[, Cmd+Right or Cmd+] | Back, forward |
| Cmd+Shift+] or Cmd+Opt+Right or Ctrl+PageDown | Next tab |
| Cmd+Shift+[ or Cmd+Opt+Left or Ctrl+PageUp | Previous tab |
| Cmd+1 to Cmd+8, Cmd+9 | Tab N, last tab |
| Cmd+Opt+L, Cmd+Opt+C | Downloads panel, Web Inspector |
| Cmd+D, Cmd+Y | Bookmark page, History panel |
- Wiring: native menu accelerators in menu.rs. On Mac, Cmd keys go to the focused page first, then to the menu. So menu shortcuts work while a page has focus, and a text field keeps Cmd+Left for the caret (as in Chrome). A page that blocks a key can swallow it; step 2 checks this. If that bites, add an NSEvent local monitor in mac.rs. muda allows one key per menu item, so second keys are extra items in the Tab menu.
- The menu must include the standard Edit menu (Undo, Redo, Cut, Copy, Paste, Select All). Without it Cmd+C and Cmd+V do not work in a WKWebView. Web Inspector needs Tauri's `devtools` feature (section 10).
- [W] WebView2 keeps keys when a page has focus: add AcceleratorKeyPressed in win.rs, mapped to the same actions.

## 8. Security
- IPC: only the chrome webview has a capability. build.rs uses `AppManifest::commands`, so every app command must be listed in capabilities/chrome.json. Every command also rejects a caller whose label is not `chrome` or whose URL is not the app origin. The chrome webview's `on_navigation` allows only the app origin. Tab webviews have no capability and lose Tauri's page scripts (section 3).
- Tab navigation allows only http, https and about:blank. `tauri:`, `ipc:`, `file:`, `data:` and `javascript:` are denied in `on_navigation`. Other schemes (mailto:) are denied and logged in v0.1.

| Untrusted input | Check |
|---|---|
| Address bar text | Becomes an http or https URL, or else a search. Never another scheme. |
| Page text, titles, URLs | Shown as text only. Length caps. Sent to Claude only inside tags. |
| Filter lists | HTTPS, 50 MB cap, parsed by adblock-rust only, never run by the app. Scriptlet code only from the pinned bundled resources. |
| One-click allow | Host and site validated before a rule is written. |
| Downloads | Always into ~/Downloads. Name cleaned (no / \ : or control chars, no leading dot, no RTL override, no Windows reserved names, max 200 bytes). Name reserved with O_CREAT, O_EXCL and O_NOFOLLOW, adding " (2)" if taken. Written as .part, renamed when done. Quarantine flag checked; set if WKDownload did not. |
| IPC arguments | Typed, ids checked, strings capped. |
- Permissions: `on_permission_request` is sync and gets only the webview and the kind, not the origin (checked in tauri 2.12.7 and wry 0.57.3). So v0.1: camera, mic and screen share return Default, which shows WebKit's own prompt with the right origin, every time. Every other kind returns Deny. Remembered choices and the 7-day cool-down need a native WKUIDelegate hook; later. The handler is set on every tab (spike 05: wry allows everything otherwise). The `permissions` table stays for that later hook.
- Chrome webview CSP: `script-src 'self'`; `img-src 'self' data: https:` for favicons only.
- No secrets in v0.1: Claude uses its own login; no API keys or tokens (Phase 3 brings the MCP token). Nothing leaves the Mac except page loads, list downloads, and Claude prompts Ali starts.
- Security-sensitive steps: 1, 7, 8, 10, 11. Claude (opus) builds them; Codex adversarial review plus the opus reviewer check them (delegation.md).

## 9. Build steps
Every step must pass `cargo build`, `cargo clippy -- -D warnings`, `cargo test` and `npm run check`, plus its own Done when. `app --selftest <name>` runs a scenario against a tiny local test server (selftest builds only), prints one PASS or FAIL line per check, and exits 0 only if all pass. Commit after each step.

1. **Scaffold and IPC boundary** [security]. app/ with Tauri 2.12.7, Vite, Svelte and TypeScript; bundle with usage strings and ad-hoc signing (`-`); command manifest; chrome-only capability; tabs from spike 01 (about:blank first, scheme allow list, Tauri page scripts removed). Done when: `npm run tauri build` makes the .app; `--selftest ipc`: invoke fails from a remote tab, from a cross-origin iframe in it, and from a chrome webview pointed at a remote URL; it works from chrome; tab navigation to tauri://localhost is denied, `__TAURI_INTERNALS__` is undefined in a tab, titles and load events still arrive.
2. **Navigation, sidebar, menu, shortcuts**. Address bar in the sidebar, back, forward, reload, spinner, committed-URL rule (STUDY C8), favicons, Edit menu, all section 7 keys. Done when: `cargo test` classifies `example.com`, `localhost:3000`, `what is rust`, `javascript:alert(1)` (search) and `file:///etc/passwd` (search); `--selftest nav` (3 pages, back, forward, reload, shown URL = committed URL); a screenshot shows tabs on the left, the active tab highlighted, the host in the address bar. Ali checks: Cmd+Left in a page text field moves the caret; Cmd+T works while typing in a page.
3. **Store, history, bookmarks, suggestions**. Done when: `cargo test` (migrate an empty database, `%` and `_` escaped in LIKE, 100 KB title truncated, suggestions over 10,000 pages in under 20 ms); `--selftest history` (3 visits = 3 rows, Cmd+D adds a bookmark).
4. **Session restore**. Done when: `cargo test` (tmp then rename, corrupt session.json falls back to prev, empty gives one tab); `--selftest session-write` then `--selftest session-read`: 5 tabs come back, only the active one has a webview.
5. **Blocking core**: engine, `net` and `cos` lists, site-mode rules, mac.rs compile and attach. Done when: `cargo test` (site-modes parser skips bad lines, subdomains match, last-rule JSON); `--selftest block` with a local page that loads /ads/x.js and has an `.ad-box`, using a test custom.txt: Full = blocked and hidden, Light = blocked and visible, Off = loaded and visible; a new tab's first load is already blocked; start with cached lists under 1 s (no compile).
6. **Scriptlets and shield button**. Done when: `--selftest scriptlet` with rule `##+js(set-constant, bwTest, 1)` scoped to the test hosts: the page's first inline script sees `bwTest === 1` on `127.0.0.1`, then `localhost`, then in a cross-host iframe, after a 302 redirect, on back and forward, and on 5 fast navigations in a row; not on Light or Off; a mode change from the shield applies within 5 s. Ali: 10 YouTube videos, no ads (spike 02 again).
7. **Hourly list updates** [security: network]. Done when: `cargo test` against the local server: 304 keeps the file, 200 with a new ETag swaps it, over the cap aborts and keeps the old, http:// is refused, a timeout keeps the old; `--selftest lists` swaps lists into open tabs without a reload.
8. **Rule log and one-click allow** [security: unsafe code, rules built from page data]. First a one-hour check that option A fires on macOS 27 (Q1). Done when: `cargo test` (host check rejects `a$b`, `x\n||*`, empty, 300 chars; rule builders); `--selftest rulelog`: the blocked /ads/x.js shows in the log with its rule within 2 s; Allow adds one line to custom.txt; after the rebuild the file loads.
9. **YouTube watchdog**. Done when: `cargo test` for the detector (playing, paused, 8 s stall, ended, offline, a second stall on the same video gives no reload, a new video resets); `--selftest watchdog` (a test host stands in for YouTube): a `<video>` whose server stalls makes the tab reload once with `cos` off and an empty page script, and writes one rule_log row.
10. **Downloads and permissions** [security]. Done when: `cargo test` for names (`../../x`, `.zshrc`, RTL override, 300 chars, duplicates, a symlink planted at the target, two downloads of the same name at once); `--selftest download`: final name in a temp folder, no .part left, quarantine flag present; `cargo test` on the permission kind table. Ali: a Meet call shows WebKit's prompt with meet.google.com, and a geolocation page is denied.
11. **Claude sidebar** [security: spawns a process with page data]. Done when: `cargo test` for the prompt builder (`</page>` removed, 60,000 cap, Arabic intact); `--selftest claude` with a fake `claude` checks streaming, Stop and the 120 s timeout leave no process (`pgrep`); a fixture injection page (asks to read ~/.ssh, run a command) gets a normal answer, and the stream-json init event lists no tools and no MCP servers. Ali: first words under 10 s; translate a page to Lebanese Arabic.
12. **Bundle and hand-off**. MODULES.md, DECISIONS.md, HANDOFF.md current. Done when: `npm run tauri build` works; the .app opened from Finder finds `claude`; a screenshot of each panel matches its list. Ali starts the Mac week.
- [W] After Ali runs Windows spikes 1, 2, 4, 5, 6: W1 build and run (data folder, Ctrl keys, AcceleratorKeyPressed); W2 win.rs blocking and exact rule log via WebResourceRequested; W3 scriptlets via AddScriptToExecuteOnDocumentCreated, downloads, permissions. Same selftests.

## 10. New dependencies (approve before step 1)
Checked on crates.io and npm on 23/11/26.

| Package | Version | Why | Real and maintained |
|---|---|---|---|
| rusqlite, feature `bundled` | =0.43.0 | SQLite. Bundled = same SQLite on Mac and Windows. | github.com/rusqlite/rusqlite, 164M downloads, released 15/11/26 |
| ureq | =3.5.2 | List downloads with ETag | github.com/algesten/ureq, 279M downloads, 12/11/26. Spike 07 used 2.12.1; 3.x is the current line. No-dep option: `curl --etag-compare`. |
| objc2, objc2-foundation, objc2-web-kit, block2 (Mac only) | =0.6.5, =0.3.2, =0.3.2, =0.6.2 | Call WKContentRuleListStore, WKUserContentController and the SPI | github.com/madsmtm/objc2. Already in Cargo.lock through wry at these versions; we add features `WKContentRuleList`, `WKContentRuleListStore`. |
| tauri feature `devtools` | =2.12.7 (already used) | Web Inspector (Cmd+Opt+C) in release builds. Uses private macOS API. | Same crate as spike 01 |
| svelte, @sveltejs/vite-plugin-svelte | 5.59.1, 7.3.1 | UI; Svelte in Vite | sveltejs org, 20/11/26 and 23/09/26; plugin peers vite 8, svelte 5.46+ |
| vite | 8.3.8 | Dev server and build | vitejs/vite, 16/11/26; needs Node 22.12+ (this Mac: 26.13.0) |
| typescript, svelte-check | 6.0.3, 4.7.8 | Types; `npm run check` | microsoft/TypeScript; sveltejs/language-tools, 01/11/26. Not TS 7.0.2: svelte-check 4.7.8 supports TS 5 and 6 only. |
| @tauri-apps/cli, @tauri-apps/api | 2.12.6, 2.12.5 | Build and bundle; invoke and listen | tauri-apps/tauri, 18/11/26 and 16/11/26 |
Kept from the spikes: tauri =2.12.7 (`unstable`), tauri-build =2.7.6, serde =1.0.228, serde_json =1.0.154, adblock =0.13.6 (`content-blocking`, brave/adblock-rust, 17/11/26). npm pins are exact (no ^).
Not added: updater plugin (Phase 7), dialog, opener and shell plugins ("Show in Finder" uses `open -R` with fixed args), chrono, direct tokio.

## 11. Open questions for Ali
1. **Rule log source on Mac.** Recommend A (private SPI) plus C, with B as the fallback if A fails or breaks.
2. **How a mode change works.** Compiled into the lists (correct for every navigation, about 3 s per change) or per-tab list swap only (instant, but a tab that moves to a site with another mode can load with the old mode). Recommend compiled in.
3. **Where filters live.** PROMPT says filters/ in the repo, but the app writes custom.txt and site-modes.txt, and those name the sites Ali visits, so they should not land in git. Recommend the app data folder, seeded from repo filters/ on first run, plus a "Show filters folder" menu item.
4. **Default mode for unlisted sites.** Recommend Full.
5. **Address bar inside the sidebar.** A dropdown in the chrome webview cannot draw over a tab webview. Inside the sidebar, suggestions never overlap a page. Otherwise we need an overlay webview and z-order code (about a day). Recommend the sidebar.
6. **Scope gaps.** Phase 2 leaves out things STUDY.md marked "we do" that a main browser needs for a week: an error page for failed loads, a "page crashed, reload" view, Cmd+F, zoom (Cmd + / - / 0), and links that open a new window (open as a tab). Recommend adding these five (about a day; error and crash views need one more delegate method, added the same way as option A). Defer auto-update (Phase 7) and tab sleeping beyond lazy restore (Phase 6).
7. **Phase gate, split and Windows.** CLAUDE.md says no phase starts before the last done check passes, and Phase 1's Windows runs are not done. Windows blocking is also a different path. Recommend: Ali approves starting on Mac now and runs Windows spikes 1, 2, 4, 5, 6 in parallel. Split Phase 2 with a stop and "go" at each end: 2a = steps 1 to 7 (a daily browser with blocking), 2b = steps 8 to 12, 2c = W1 to W3. The exit stays the one-week test on both computers.
8. **Watchdog strength.** "YouTube rules off" = Light for one reload (network rules stay). Recommend Light; Off would also drop EasyList and EasyPrivacy on that reload.
9. **Name and bundle id.** They set the data folder, so changing them later moves all data. Placeholder: "Browser", `dev.personal.browser`. Also the default search engine (one constant; Ali's pick).
