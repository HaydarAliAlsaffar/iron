# Plan: version 0.1

Written 23/11/26 by the architect. Source: PROMPT.md Phase 2, STUDY.md, SPIKES.md, HANDOFF.md.
Updated 23/11/26 with the Codex critique (log at the end). Nothing here is built yet.

## 1. Scope
In v0.1 (from PROMPT.md Phase 2):
- Vertical tab sidebar, address bar with search, back, forward, reload.
- History, bookmarks, downloads, session restore.
- Ad blocking per site: Off (nothing), Light (network rules only), Full. Hourly list updates. Sources and custom rules in filters/.
- Rule log panel with one-click allow.
- YouTube watchdog: video stalls 8 s, reload once with YouTube rules off, log the rules.
- Claude sidebar: summarize, ask the page, translate (Lebanese Arabic by default).
- Shortcuts from STUDY.md.
- Carried from Phase 1: permission handler (deny by default), tab webviews get no IPC, app bundle with camera and mic usage strings and an ad-hoc signature, lean `claude -p` flags, no `--bare`.
- Small STUDY.md items needed to feel finished: error page with retry, links that open a new window open a new tab, "Restore tabs" after a crash.

Deferred: profiles, tab sleeping, user scripts and CSS, sync (Phase 6). MCP (Phase 3). Passwords (Phase 5). Auto-update (Phase 7). Download pause and resume (no Tauri API). Remote search suggestions. Crash dumps.

Kept open for later phases: tab code lives in one Rust module that both UI commands and the Phase 3 MCP server can call. Each tab is built by one function, so Phase 4 can pass its own data store.

### Challenge: Phase 2 is too big for one phase
It holds a full browser, a blocking system and an AI sidebar on two systems. Proposal, if Ali agrees (question 1 decides the start):
- 2a (Mac): steps 0 to 12. A browser Ali can use daily, with blocking.
- 2b (Mac): steps 13 to 17. Rule log, watchdog, Claude sidebar.
- 2c (Windows): port. The Phase 2 exit stays the one-week test on both computers.
Each part ends with a stop and Ali's "go".

## 2. Architecture
One window. The chrome webview (Svelte UI) fills it. Each tab is a child webview over the content area (spike 01).

Rust modules in app/src-tauri/src (explained in MODULES.md as they land):
- main.rs: start, window, menu, wiring. tabs.rs: tab list, create, switch, close, closed-tab stack, layout; the only code that builds a tab.
- nav.rs: input to URL or search, scheme allowlist (http, https), load events, error page.
- menu.rs: native menu with shortcuts. It catches keys while a tab has focus; chrome JS cannot.
- ipc_guard.rs: one check every command calls first (see IPC rules below).
- db.rs: SQLite, schema version, migrations. history.rs, bookmarks.rs: store, query, suggestions.
- session.rs: session file (temp file, then rename), "running" flag for crash restore.
- permissions.rs: decisions and prompts (see step 7). downloads.rs: events, safe names, list.
- filters.rs: lists, custom rules, site modes, hourly update, engine build (adblock-rust).
- mac/blocker.rs: compile and attach WKContentRuleLists. mac/channel.rs: private-world bridge.
- cosmetics.rs: scriptlets and hide CSS. watchdog.rs: stall state machine. rulelog.rs: per-tab log.
- claude.rs: spawn `claude -p`, stream the answer.

UI components (app/src): App, TabSidebar, AddressBar, NavButtons, BookmarksView, HistoryView, DownloadsView, PermissionPrompt, ShieldButton, RuleLogPanel, ClaudePanel, ErrorPage.

IPC commands (chrome only): new_tab, close_tab, switch_tab, reopen_closed_tab, navigate, go_back, go_forward, reload, suggest, list_history, delete_history, add_bookmark, remove_bookmark, list_bookmarks, list_downloads, show_download, answer_permission, set_site_mode, get_site_mode, rule_log, allow_rule, claude_ask, claude_cancel, restore_session. Events: tabs-changed, permission-request, downloads-changed, rulelog-changed. Claude streams on a Tauri Channel.

IPC rules: the capability lists each command by name for the `chrome` webview and the local app origin only. ipc_guard.rs also rejects any caller whose label is not `chrome` or whose URL is not the app origin. The chrome webview's `on_navigation` allows only the app origin, so it can never load a remote page. CSP: `default-src 'self'`, no remote scripts, no `unsafe-eval`.

Data (app data folder, for example ~/Library/Application Support/<bundle id>/): browser.db (history, bookmarks, downloads, permissions); session.json and running.flag; filters/ with sources.json, lists/ (with ETags), custom.txt, sites.json (JSON so Phase 6 can sync it). Cookies and caches stay in WebKit's store.

How a tab talks to Rust (Mac, proven in step 0 first):
- Rust to tab: rule lists and page-world scriptlets. Step 0 decides between swapping them per navigation and a fixed setup that needs no swap.
- Tab to Rust: a script in a private WKContentWorld posts to a handler that exists only in that world. Messages are reports, not facts: Rust takes frame and origin from WKScriptMessage (not from the payload), accepts only main-frame messages from the tab's current origin, tags each with a navigation counter and drops stale ones, rate-limits per tab (20 per second, page text only after a user click in the sidebar), caps size, and removes the handler when the tab closes.

## 3. Build steps
Each step is one commit. "Sec" = security-sensitive: opus builds, Codex adversarial review, opus reviewer. "Codex" = good Codex job.

0. Mac spike in spikes/08-mac-swap (throwaway). Prove with local fixture pages:
   a) a rule list and user scripts installed from `on_navigation` apply on the first load, after a 302 redirect, on back and forward, and on fast repeat navigations;
   b) Tauri's own init scripts survive (snapshot `userScripts` at creation and re-add them after any remove);
   c) a scriptlet runs in the page world while the bridge lives in the private world;
   d) a cross-origin iframe gets its own host's scriptlets, not the main page's;
   e) an attached list really blocks a known ad URL, and an exception in the same list unblocks it.
   Done when: a selftest prints PASS or FAIL for each of a to e. Fallback if swap timing cannot be guaranteed: no swaps at all. Scriptlets ship as one script for all frames, keyed by host name (the uBO Lite way), and each frame picks its own. Site modes go into the one compiled list as `ignore-previous-rules` rules for Off and Light sites, recompiled in the background on a mode change (a few seconds, then reload that tab). Ali picks if both fail.
1. Scaffold app/ (Sec: IPC). Tauri 2.12.7 + Svelte + TS. Port spike 01 layout. Capability, ipc_guard.rs, chrome navigation lock and CSP as above. Bundle with usage strings, ad-hoc sign.
   Done when: `npm run check` and `cargo test` pass; `npm run tauri build` makes the .app; `codesign -dv` shows ad-hoc; `--selftest` calls every command from a remote tab, a cross-origin iframe in that tab, and a chrome webview pointed at a remote URL, and all are denied.
2. Tabs and navigation. Closed-tab stack, new-window links open a tab, URL shown only after commit, error page with retry.
   Done when: `cargo test` covers input parsing (URL, search, javascript:, file:, empty, 10 kB) (Codex writes them); `--selftest` opens, switches, closes, reopens.
3. Menu and shortcuts. Every STUDY.md shortcut.
   Done when: `--selftest` compares menu accelerators to a table; Ali tries each (checklist).
4. Database (Codex). Schema v1, migrations by `user_version`.
   Done when: `cargo test` migrates a temp database from empty and reopens it unchanged.
5. History, bookmarks, suggestions. Prefix match and visit count; open tabs and bookmarks first.
   Done when: `cargo test` ranking cases pass (Codex); Ali types in the address bar.
6. Session restore and crash flag.
   Done when: `cargo test` checks the atomic write; a script runs the app, `kill -9`, runs it again, and the selftest sees "Restore tabs".
7. Permissions (Sec). Checked in tauri 2.12.7 and wry 0.57.3: `on_permission_request` is sync and gets only the webview and the kind, no origin. On Mac, returning Default shows WebKit's own prompt. So v0.1: camera, mic and screen share return Default (WebKit's prompt, which shows the origin, asked each time); every other kind returns Deny. Per-origin memory and the 7-day cool-down need a native WKUIDelegate hook with a deferred decision; that is a follow-up spike, not v0.1, unless Ali wants it now (question 9).
   Done when: `cargo test` on the kind table; Ali checks a webcam page shows WebKit's prompt with the right origin, and a geolocation page is denied.
8. Downloads (Sec: file paths). Destination is always inside ~/Downloads. Name cleaned (no separators, no leading dots, no control chars, Windows reserved names, 200-byte cap). The file is reserved with an exclusive create that does not follow symlinks (O_CREAT | O_EXCL | O_NOFOLLOW), adding " (2)" and so on if taken, and handed to WKDownload; step 8 checks WKDownload accepts a pre-created file, else reserve the name and verify after. Quarantine: if WebKit does not set `com.apple.quarantine`, we set it on finish.
   Done when: `cargo test` on `../../x`, empty, 300 chars, Unicode, `CON`, an existing name, a symlink planted at the target, and two downloads of the same name at once; Ali downloads a file and `xattr -l` shows the quarantine flag.
9. Filters core (Codex; network, so Codex adversarial review). Hourly fetch with ETag, https only, 30 MB cap, keep the last good copy, custom.txt, sites.json, engine build.
   Done when: `cargo test` with fixtures and a local server: 304 keeps the old list, a bad download keeps it, a timeout does not block start, and a list that fails conversion or WebKit compile leaves the last compiled list active.
10. Mac network blocking. Convert (spike 07). Two compiled lists: Full, and Light (no css-display-none). Compile off the main thread, swap when done. Attach by site mode, using what step 0 proved.
   Done when: `--selftest` checks the fixture ad URL is blocked in Full and Light and loads in Off, with three tabs on three modes open at once, and again after a list update while those tabs are open.
11. Bridge (Sec: tab to Rust). mac/channel.rs with the rules in section 2.
   Done when: `--selftest` shows the page world cannot see the handler; a private-world message arrives; oversized, malformed, subframe, wrong-origin, stale (after navigation) and flooding messages are dropped and logged; a page that fakes DOM video events cannot produce more than the rate limit.
12. Scriptlets and cosmetics. Per frame for Full sites, by the method step 0 picked. Resources from spike 02's converter (uBO 1.77.0, pinned commit).
   Done when: step 0 fixtures pass inside the app; Ali watches 10 YouTube videos with no ads. Stop: end of 2a.
13. Rule log. Shows only what we know: scriptlets and hide rules applied, watchdog events, and blocked requests only if step 16 lands. Applied and blocked are labelled apart; nothing guessed is shown as a block. One-click allow adds an `@@` rule for that site to custom.txt, or sets the site to Light.
   Done when: `cargo test` on allow-rule generation (Codex); Ali allows one rule and the page reloads with it off.
14. YouTube watchdog. Private-world script reports a stall: not paused, time unchanged 8 s. Rust reloads once per video with all YouTube rules off for that load (rule list and scriptlets), and logs the scriptlets and list that were off.
   Done when: `cargo test` on the state machine (once per video id, 8 s edge, paused does not count) (Codex); Ali checklist.
15. Claude sidebar (Sec: spawns a process with hostile page text). Page text over the bridge after a user click, 30k char cap. Argument list, no shell; text on stdin in `<page>` tags with an ignore-instructions line; temp folder as cwd; spike 06 flags (`--tools ""`, `--strict-mcp-config` with no config, `--setting-sources project` from an empty folder, `--disable-slash-commands`); a clean env (PATH, HOME, LANG only). Kill on cancel, tab close or 120 s, and no child left behind. Answer as plain text only. The panel says "Page text is sent to Claude" next to the buttons.
   Done when: `cargo test` checks page text never lands in the arguments; `--selftest` with a fake `claude` on PATH checks streaming, cancel and the timeout leave no process (`pgrep`); a fixture injection page (asks to read ~/.ssh, run a command, open a URL) gets a normal answer and the stream-json init event lists no tools and no MCP servers; Ali times a real answer (first words under 10 s).
16. Optional, timeboxed: Mac blocked-request log through private WebKit SPI, behind a cargo feature (question 3).
   Done when: `--selftest` sees the fixture ad URL in the log with the feature on; the build without it is unchanged.
17. Docs and polish. MODULES.md, DECISIONS.md, HANDOFF.md, Ali's checklist. Stop: end of 2b.

2c (Windows) gets its own short plan after the Windows spikes: WebView2 request filter, `data_directory`, PermissionRequested (it gives the origin and a deferral), `chrome.webview` bridge.

## 4. Dependencies (checked with cargo search and npm view, 23/11/26)
Rust, proven in spikes: tauri =2.12.7 (unstable), tauri-build =2.7.6, serde =1.0.228, serde_json =1.0.154, adblock =0.13.6 (content-blocking).
Rust, new (Ali approves):
- rusqlite =0.43.0, feature bundled: history, bookmarks, downloads, permissions. Same SQLite on both systems.
- ureq =3.5.2: list downloads with ETag. Spike 07 used 2.12.1.
- objc2 =0.6.5, objc2-foundation =0.3.2, objc2-web-kit =0.3.2, block2 =0.6.2 (macOS only): rule lists, user scripts, content worlds. Already in Cargo.lock through wry.
- Later, Windows only: webview2-com =0.39.1 (already in the tree).
npm (new): svelte 5.59.1, @sveltejs/vite-plugin-svelte 7.3.1, vite 8.3.8, typescript 6.0.3 (svelte-check rejects 7.x), svelte-check 4.7.8, @tauri-apps/api 2.12.5, @tauri-apps/cli 2.12.6.
Not added: tokio, tempfile, uuid, a markdown renderer, Tauri plugins.

## 5. Platform plan
Mac first if Ali approves (question 1). Mac code lives under `mac/`, shared code (tabs, db, filters, claude, UI) has no Mac calls, so Windows is a new `win/` folder. The Windows bridge and permission APIs are richer than the Mac ones, so the Mac design is the harder case.

## 5b. Phase 3 addition: the sidebar as an agent (Ali, 25/11/26)
Ali wants a Claude in Chrome experience: the sidebar clicks, types and browses in his tabs. It joins Phase 3 and reuses its MCP tools, so there is one set of agent tools, not two.
- The sidebar's `claude -p` gets Iron's own MCP server as its only tool source (`--strict-mcp-config` with that one server, built-in tools still off). Claude Code in a terminal uses the same server.
- Off by default. Per-site permission. The agent's tabs get a colored border.
- Confirm in the chrome (not in the page) before send, pay, delete, login, downloads and leaving the allowed sites.
- Page text stays untrusted data. Tool results go back as data. Every action is logged in the rule log panel and can be stopped with one click.
- Built in and custom, no added libraries, no cost when the agent is off.
- Done check: from the sidebar, Claude opens a page, reads it, clicks and types in a form, and stops to ask before submitting.

## 5c. Phase 4 addition: borrowed sign-ins for headless mode (Ali, 25/11/26)
Headless mode keeps its own profile, but it can ask to borrow Ali's sign-in for one site.
- The agent asks; Iron shows the request in its own window (never in a page). Ali approves one site at a time.
- Only that site's cookies are copied into the agent profile (WKHTTPCookieStore, exact host and its subdomains). Nothing else moves: no other sites, no saved passwords, no local storage.
- Grants are listed in settings and can be revoked. Revoking deletes the copied cookies from the agent profile. Grants also expire (default 24 h).
- The copy is one way: cookies the agent's session sets never flow back into Ali's profile.
- Confirm-before-risky-steps still applies (send, pay, delete, login, downloads).
- Risk to accept: with a borrowed sign-in, the agent acts as Ali on that site. Banking, email and password sites are refused by default.
- Done check: Ali approves one site, the headless agent reads a signed-in page there, a revoke signs it out, and Ali's own profile is unchanged.

## 6. Open questions for Ali
Answered 23/11/26: Mac first (1b), split yes, name Iron (bundle id app.iron.browser), search Google. The rest follow the recommendations below.
1. Phase gate: CLAUDE.md says no phase starts before the last done check passes, and Phase 1's Windows runs are not done. Options: (a) run Windows spikes 1, 2, 4, 5, 6 first, then start Phase 2; (b) approve starting 2a on Mac now, Windows spikes in parallel, Windows results reviewed before 2c. Recommend (b) if the PC is not free this week, else (a). Ali's call.
2. Split Phase 2 into 2a, 2b, 2c with the one-week test on both as the exit? Recommend yes.
3. Mac blocked-request log needs private WebKit SPI added to wry's delegate class at run time; macOS updates can break it. Recommend: step 16, one session at most, behind a flag. Without it the log shows applied rules and watchdog events only.
4. filters/ location. Recommend the app data folder, seeded from app/filters-default/, with a menu item to open it.
5. Default search engine. Recommend DuckDuckGo, changeable later.
6. Claude model. Recommend sonnet (1.5 to 3.5 s first words in spike 06).
7. App name and bundle id. Needed in step 1; macOS ties camera grants to it.
8. Watchdog semantics: "YouTube rules off" means the rule list and scriptlets for one reload. Recommend yes.
9. Permissions in v0.1: WebKit's prompt each time (no memory), others denied. Recommend yes; remembered choices in Phase 6.

Risks: frames on Off sites lose blocking too (mode follows the top site, like Brave). YouTube can cause real stalls; capped at one reload per video and logged. WebKit shares content processes, so one crash can hit several tabs; show a reload view.

## Critique log (Codex, 23/11/26)
- 1 swap timing: accepted. Step 0 a, with a no-swap fallback.
- 2 init scripts, frames, worlds: accepted. Step 0 b to d.
- 3 bridge trust: accepted. Section 2 rules, step 11 tests. "Bound to an outstanding user action" applies to page text only; stall reports cannot wait for a click.
- 4 IPC: accepted. ipc_guard.rs, chrome navigation lock, step 1 tests.
- 5 permissions: accepted, checked in source (sync, kind only). Step 7 rewritten.
- 6 downloads: accepted. Step 8.
- 7 Claude containment: accepted. Step 15.
- 8 blocking semantics: accepted. Step 0 e, steps 13 and 14, question 8.
- 9 Windows gate: not decided here; question 1. Exit stays the test on both computers.
- 10 extra checks: accepted. Steps 9, 10, 15.
