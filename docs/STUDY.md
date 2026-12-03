# Study: how Brave, Chrome and Safari work

Phase 0 output, 23/11/26. For each topic: how each browser does it, what we
do, what we skip. Ids in brackets point to study/EVIDENCE.md. Longer notes are
in study/chrome, study/brave and study/safari.

How the evidence was gathered: craft-anything in Clean room (it refuses to look
inside the apps, so no Deep mode), the live process list, and public Chromium,
Brave, WebKit, Apple and WebView2 sources pinned to a commit or date. Brave is
Chromium underneath, so where Brave is not named it behaves like Chrome.

## Process model
- Chrome and Brave: one browser process plus renderer, GPU and utility
  processes (network, storage, audio, video capture) [O1, O2]. One site per
  renderer on desktop [C1], a soft process cap [C2], a spare renderer kept
  warm [C3], and a separate crash handler process [C21].
- Safari: the app is the UI process; WebKit runs WebContent, Networking and
  GPU XPC services [O1, O4, W1].
- We do: let the engine own this. WKWebView brings the WebKit split on Mac and
  WebView2 brings the Chromium split on Windows [W1, M1]. Our Rust core is the
  "browser process": tabs, storage, blocking, MCP. Watch for dead content
  processes (W10 on Mac, WebView2 ProcessFailed on Windows) and show a
  "page crashed, reload" view.
- We skip: our own site isolation, process caps and spare processes. The engine
  does these and we cannot change them.

## Tabs
- Chrome: states ACTIVE, FROZEN, DISCARDED [C4]. A discarded tab keeps its
  strip entry and history but frees its renderer, and reloads on click [C5].
  Discards come from Memory Saver or memory pressure [C4].
- Safari: same idea inside WebKit; apps can save a tab's back/forward state
  with interactionState and restore it in a new web view [W7].
- We do: one child webview per tab. Each tab has a small Rust record (URL,
  title, favicon, saved state). After a tab sits in the background for a set
  time, save its state and destroy the webview ("sleeping" tab). Recreate it
  on click. Closed tabs go on a stack for Cmd+Shift+T.
- We skip: a FROZEN state (no engine API for it in a child webview) and
  memory-based discard heuristics in v0.1. A simple timer is enough.

## Navigation
- Chrome: beforeunload, request, redirects, MIME check, commit, loading [C6].
  Hooks at start, redirect, ready to commit and finish; throttles can block at
  each step [C7]. Pending URL and committed URL are kept apart for the address
  bar [C8]. Network failures show an error page in a special process and can
  retry when back online [C9]. 249 error codes [C10].
- Brave: adds throttles, for example the domain block page [B11].
- We do: map WKNavigationDelegate and WebView2 navigation events [M3] into one
  Rust event stream: started, redirected, committed, finished, failed. Only
  show the new URL in the address bar after commit, unless the user typed it
  (spoofing guard, C8). Our own error page for DNS, offline, refused, cert and
  redirect-loop cases, with a retry button and auto-retry when the network
  comes back [C9, C10].
- We skip: interstitials beyond cert errors in v0.1.

## Storage
- Chrome: one folder per profile under
  `~/Library/Application Support/Google/Chrome` [C11]. History, Favicons and
  Top Sites are SQLite; Bookmarks and Preferences are JSON; Cookies; Local
  State is per install [C12 to C14]. Sessions are append-only logs in
  `Sessions/` [C15], with serialized page state per history entry [C16].
- Safari: data sits in sandbox containers we cannot read [O3]. Cookies and
  caches are in WebKit's data store [W6].
- We do: an app data folder with one subfolder per profile. One SQLite file
  for history, bookmarks, downloads and permissions. A session file written
  atomically (temp file, then rename) a few seconds after any tab change.
  Cookies and caches stay in the engine's own store.
- We skip: Chrome's command-log session format (overkill for us), Top Sites
  thumbnails, and encrypted bookmarks.

## Profiles
- Chrome and Brave: a folder per profile; nothing is shared [C11].
- Safari: a WKWebsiteDataStore per profile identifier, and a nonpersistent
  store for private windows [W6].
- We do: profile = our data subfolder + its own engine store. Mac: data store
  by identifier [W6]. Windows: its own user data folder [M2]. Private window =
  nonpersistent store.
- We skip: profile pickers, avatars and sync in v0.1.
- To check in Phase 1: that Tauri 2 child webviews let us set the data store
  per webview on both platforms.

## Brave Shields
- Network blocking: adblock-rust checks every request before it leaves
  (ShouldStartRequest), with one engine for default lists and one for extras,
  on its own thread [B1 to B3].
- Cosmetic filters: per frame, at ready-to-commit, a script runs in an
  isolated JS world with an empty CSP. It hides generic selectors, watches the
  DOM, and asks the engine for new class/id rules in throttled batches [B5, B6].
- Scriptlets: "template" resources with `{{1}}` parameters; each list has a
  permission mask [B7].
- List updates: signed CRX components from a catalog, via the component
  updater; a serialized engine (DAT) makes startup fast [B2, B4].
- Why "Shields off" leaves some rules on: Shields is a per-site value and only
  features wired to it turn off. Query parameter stripping and referrer
  capping read it [B8, B10]. Debounce (skipping bounce-tracking redirects)
  only checks a global setting, so it keeps running [B9]. This is read from
  the source, not tested in the app.
- We do:
  - adblock-rust in the Rust core.
  - Mac network blocking: WKWebView gives an app no hook on each subresource
    request, so we convert rules to Apple's content blocker JSON with
    adblock-rust's `content-blocking` feature [B1] and load them through
    WKContentRuleListStore [W3]. This is the riskiest part of the plan and
    should be a Phase 1 test (rule count limits, compile time, what the
    conversion drops).
  - Windows network blocking: WebView2 resource request filter calling the
    engine directly.
  - Cosmetics and scriptlets: a document-start user script per frame that asks
    the core for that URL's cosmetic resources (CSS and scriptlets), like B5
    and B6.
  - Lists: download uBO and EasyList files on a timer with ETag checks,
    rebuild, and cache the serialized engine for fast start [B2].
  - Per-site modes live in filters/. We decide on purpose which protections
    are global and which follow the per-site switch, and show that in the UI.
- We skip: fingerprint farbling, debounce lists, CRX components and P3A.

## Safari content blockers and extensions
- Content blockers: an app extension ships JSON rules; WebKit compiles them to
  bytecode once and runs them in the network process; actions are block,
  block-cookies and css-display-none; blockers never see browsing history [W2].
  Safari has a ContentBlockerLoader XPC service for this [O4].
- Extensions: Safari web extensions are app extensions built from standard
  web extension files [W4]. Since macOS 15.4 any WKWebView app can load web
  extensions with WKWebExtensionController [W5].
- We do: use the same content blocker engine through WKContentRuleListStore
  [W3] (see Shields). Keep WKWebExtensionController in mind as the uBO Lite
  fallback and a possible route for Apple's password extension. Test it in
  Phase 1.
- We skip: building Safari extensions, and loading Safari's own installed
  extensions.

## Permissions
- Chrome: content settings keyed by site pattern, embedder pattern and type
  [C17]. One prompt at a time from a queue; camera and mic grouped; embargo
  after repeated blocks; quiet UI for spammy sites [C18].
- Safari: per-origin decisions through WKUIDelegate [W9].
- We do: a permissions table (origin, type, decision, date). One prompt at a
  time from a queue, camera and mic in one prompt, a 7-day cool-down after
  "Block". Mac: WKUIDelegate [W9]. Windows: WebView2 PermissionRequested.
- We skip: quiet UI and enterprise policies.

## Downloads
- Chrome: picks final and intermediate paths, checks danger type, prompts if
  needed [C19]; writes `.crdownload` and renames when done [C20].
- Safari: WKDownload in WebKit [W8].
- We do: WKDownload on Mac, WebView2 DownloadStarting on Windows. Write to a
  temporary name and rename on completion. A downloads list in SQLite with
  pause, resume, cancel and "show in folder".
- We skip: Safe Browsing danger checks in v0.1. Open question: does WKDownload
  set the macOS quarantine flag on its own? Check in Phase 2.

## Crash recovery
- Chrome: a clean-exit beacon written at shutdown and read at start [C22]; if
  missing it offers to restore the last session [C15]. A separate crashpad
  process writes crash dumps [C21].
- Safari: the web process can die alone; the app gets a callback [W10].
- We do: a "running" flag file set at start and cleared on clean quit. If it is
  still there at start, offer "Restore tabs". A dead page shows a reload view.
- We skip: crash dumps and uploads.

## Auto-update
- Chrome: GoogleUpdater, woken hourly by a LaunchAgent, checks the server only
  after 5+ hours, using the Omaha protocol [C23, C24, O4].
- Brave: BraveUpdater.app, the same updater [O4].
- Safari: updated by macOS.
- We do: Tauri's updater plugin with a signed update file on GitHub Releases.
  Check at launch and then every 5 hours. Its signing key is separate from
  Apple code signing, so it still works with no paid program.
- We skip: Omaha, background updater services and delta updates.

## Professional UI details
- Shortcuts (Chrome on Mac) [C26]: Cmd+Left/Right back and forward;
  Cmd+Shift+[ and ] or Cmd+Opt+Left/Right switch tabs; Ctrl+PageUp/Down too;
  Cmd+1 to 8 pick a tab, Cmd+9 the last tab; Cmd+Opt+L downloads; Cmd+Opt+I
  inspect (it names Safari's Web Inspector, see DECISIONS 03/12/26); Cmd+Opt+U view page source (added 03/12/26). Plus the usual Cmd+T, Cmd+W, Cmd+Shift+T, Cmd+L, Cmd+R, and
  Cmd+= / Cmd+- / Cmd+0 for page zoom. Added 29/11/26: Cmd+F find (Cmd+G next, Cmd+Shift+G
  previous), Cmd+P print, Cmd+D bookmark this page, Cmd+Shift+D bookmark all tabs, Cmd+Y history, Cmd+Shift+L sidebar.
- Tab strip [C27]: when you close tabs with the mouse, the other tabs keep
  their width until the mouse leaves the strip, so the next close button lands
  under the cursor.
- Address bar [C25]: many sources (history, bookmarks, open tabs, search
  suggestions) answer in their own time; results merge by score and update as
  they arrive; typing stops old queries. The top match fills in inline.
- Loading and errors [C6, C9]: a spinner per tab from start to finish, a
  progress line under the address bar, and calm error pages with a retry.
- We do: all of the above in v0.1, with Windows using Ctrl for Cmd.
- We skip: tab groups, hover cards, reading mode.

## Dark mode
- Dark Reader has four modes. Filter mode (invert the whole page, turn the hue back, invert media again) is the cheapest: one CSS rule, no per-site work. Dynamic mode rewrites every colour and needs a large engine. We use filter mode.
- It only helps on light pages. A page that is already dark (dark background, a dark `color-scheme` meta tag, or `prefers-color-scheme` styles) must be left alone, so we check after the page has started and remove the sheet if it is dark.
- A `<style>` element is blocked by a strict CSP. A constructed style sheet set through `document.adoptedStyleSheets` is not.
- It follows the Mac: the script listens to `prefers-color-scheme` and applies or removes itself when the Mac changes.
- Known limits: CSS background images are inverted with the page (only img, video, canvas, embed, object, iframe and picture are put back), and a page can flash light for a moment before the check runs.

## Open questions
- Tauri 2 child webview: per-webview data store, content rule lists and user
  scripts on both platforms (Phase 1).
- WKContentRuleList limits with full uBO + EasyList after conversion (Phase 1).
- WKDownload and the quarantine flag (Phase 2).
- Safari's ContentBlockerLoader internals: unknown, would need Deep mode. Not
  needed, since the public API covers what we use.

## Reader mode (03/12/26)
- Safari Reader and Brave Speedreader both rebuild the page from an extracted article. Iron does the same with its own small extractor (paragraph-weight pick of the container), and rebuilds the HTML from plain data instead of cleaning the page's markup, so a hole in cleaning cannot let a script through. Menu table row: `reader`, Cmd+Alt+R.


## Comfort batch 4 (03/12/26)
- Chrome's address bar answers a typed sum with a top row ("= 14"). Iron does the same with a 150 line parser of its own: numbers, + - * / % ^ and brackets, no eval. Only a sum with at least one operation counts, so "7" or "3.14" gets no row. Units and currency are not done: they need tables or a server.
- Chrome and Safari pinch to scale the page. Iron maps a pinch to the same zoom steps as Cmd+plus and Cmd+minus (one step per 0.2 of pinch), so the saved level for the site and the Zoom pill stay true. WebKit's own magnification is left off. Smart magnify (two finger double tap) is not handled.
- Chrome's "Bookmark all tabs" (Cmd+Shift+D) makes a folder of the open tabs. Iron names it "Tabs DD-MM-YY" and, because a bookmark is one row per address, leaves a tab that is already bookmarked where it is. Netscape bookmarks HTML is the format every browser exports (a `<DL>` list per folder, `<DT><H3>` for a folder name, `<DT><A HREF>` for a bookmark).
- Dragging a file out of a web view needs an AppKit dragging session (NSDraggingSource); an HTML5 drag cannot give a file path. Menu key table row added: `bookmark_all`, Cmd+Shift+D.
