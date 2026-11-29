# Evidence ledger (Phase 0)

Every claim in docs/STUDY.md and study/*/NOTES.md cites an id from this list.
Collected 23/11/26.

How it was gathered:
- craft-anything was set to Clean room (Deep mode off). In Clean room it refuses
  every tool that looks inside a target (triage, plist, text read), so it gave
  no evidence ids for the three apps. Its brief, plan, unknowns and handoff are
  kept; the evidence is this file.
- Outside observation only: the live process list and folder names the OS let
  us see. The browsers' profile folders are blocked by macOS privacy
  (Operation not permitted), so no history, cookies or tabs were read.
- The open parts (Chromium, Brave, WebKit) come from public source, pinned to a
  commit. Apple and Microsoft docs are pages fetched on 23/11/26.

Pinned commits:
- chromium/chromium `c510abc5a1b8` (23/11/26)
- brave/brave-core `cf718e95ff57` (23/11/26)
- brave/adblock-rust `1108c61472dd` (17/11/26)
- brave/adblock-resources `b84ad0fd6663` (20/11/26)
- chromium/crashpad `f3769d9630dc` (06/11/26)
- MicrosoftDocs/edge-developer `34db6e7c589e` (19/11/26)

URL forms: `CR:path` = https://github.com/chromium/chromium/blob/c510abc5a1b8/path,
`BR:path` = https://github.com/brave/brave-core/blob/cf718e95ff57/path.

## Observations on this Mac (O)
| Id | What | Where |
|---|---|---|
| O1 | Running process names: Brave Browser + "Helper (Aperitif)" and "Helper (Aperitif Renderer)"; Google Chrome + "Helper (Aperitif)"; chrome_crashpad_handler x5; com.apple.WebKit.GPU, .Networking, .WebContent.EnhancedSecurity; com.apple.Safari.SafeBrowsing.Service; SafariBookmarksSyncAgent | study/observations/processes.txt |
| O2 | Chromium child process types from `--type=` flags: gpu-process, renderer, utility; utility sub-types NetworkService, StorageService, AudioService, VideoCaptureService, NodeService | study/observations/chromium_proc_types.txt |
| O3 | Safari sandbox containers (names only): com.apple.Safari, BrowserDataImportingService, CacheDeleteExtension, WebApp, CredentialProviderExtensionHelper and others. Profile folders blocked by macOS privacy | study/observations/safari_layout.txt |
| O4 | File names in the bundles (listed with `ls` before Clean room scope was clear; names only, no contents read): Chrome and Brave Helpers = Helper, Helper (GPU), Helper (Renderer), Helper (Alerts), Aperitif variants, chrome_crashpad_handler, GoogleUpdater.app / BraveUpdater.app. Safari XPCServices = BrowserDataImportingService, ContentBlockerLoader, SandboxBroker. WebKit.framework XPCServices = GPU, Networking, WebContent, WebContent.EnhancedSecurity, WebContent.CaptivePortal | this file only |

## Chromium (C)
| Id | What | Source |
|---|---|---|
| C1 | Full Site Isolation on desktop: each renderer locked to one site (scheme + eTLD+1) | CR:docs/process_model_and_site_isolation.md L141-150 |
| C2 | Soft process limit by memory, then same-site process reuse | same file L322-331 |
| C3 | Spare renderer process kept warm for the next tab | same file L476-479 |
| C4 | Tab lifecycle states ACTIVE, FROZEN, DISCARDED; discard reasons EXTERNAL, URGENT, PROACTIVE (Memory Saver), SUGGESTED, FROZEN_WITH_GROWING_MEMORY | CR:chrome/browser/resource_coordinator/lifecycle_unit_state.mojom |
| C5 | TabLifecycleUnit has Load(), Discard(reason), auto-discardable flag | CR:chrome/browser/resource_coordinator/tab_lifecycle_unit.h L78-87 |
| C6 | Navigation steps: beforeunload, request, redirects (3xx re-request), MIME check, commit IPC, loading | CR:docs/navigation.md L26-122 |
| C7 | Observer events DidStartNavigation, DidRedirectNavigation, ReadyToCommitNavigation, DidFinishNavigation; NavigationThrottles WillStartRequest/WillRedirectRequest/WillProcessResponse can defer, block or cancel | same file L130-178 |
| C8 | Last committed vs pending vs visible URL are separate; address bar rules | CR:docs/navigation_concepts.md L59-80 |
| C9 | Error pages: server 4xx/5xx render as normal pages; network failures and blocks show an error page in a special process; network failures may auto-reload when back online; interstitials are committed error pages | same file L196-230 |
| C10 | Net error codes list (249 codes), e.g. BLOCKED_BY_CLIENT -20, NAME_NOT_RESOLVED -105, INTERNET_DISCONNECTED -106, CERT_AUTHORITY_INVALID -202, TOO_MANY_REDIRECTS -310 | CR:net/base/net_error_list.h L91, 172, 175, 536, 636 |
| C11 | User data dir on Mac `~/Library/Application Support/Google/Chrome`; each profile is a subfolder, often `Default` | CR:docs/user_data_dir.md L7-11, L57-64 |
| C12 | Profile file names: Cookies, Preferences, Local State, Network Persistent State, Cache | CR:chrome/common/chrome_constants.h L63-110 |
| C13 | History, Favicons, Top Sites files | CR:components/history/core/browser/history_constants.cc L12-17 |
| C14 | Bookmarks file (`Bookmarks`, plus encrypted and account variants) | CR:components/bookmarks/common/bookmark_constants.cc L12-20 |
| C15 | Session files: folder `Sessions`, prefixes `Session_` and `Tabs_`, max 6 persisted navigations per tab entry | CR:components/sessions/core/session_constants.cc |
| C16 | Tab session history persisted as PageState per NavigationEntry for restore | CR:docs/session_history.md L73-80 |
| C17 | Permissions stored as content settings keyed by primary pattern, secondary pattern, type | CR:components/permissions/README.md L83-95 |
| C18 | PermissionRequestManager: one prompt at a time, queue of pending requests, camera+mic grouped, embargo after repeated denials, quiet UI | same file L126-211 |
| C19 | Downloads: target determiner picks virtual, local and intermediate paths, prompts if needed; danger types | CR:chrome/browser/download/download_target_determiner.h L36-55 |
| C20 | Safe downloads use a `.crdownload` intermediate name, renamed on completion | CR:chrome/browser/download/download_target_determiner.cc L103-104, L1152 |
| C21 | Crashpad: handler in a separate process snapshots the crashed client, writes a minidump to a local database, may upload | chromium/crashpad doc/overview_design.md L86-116 |
| C22 | Unclean shutdown detected with a clean-exit beacon written at shutdown and read at start | CR:docs/stability.md L272-290 |
| C23 | Updater: wake every hour; skips the check if the last one was under 5 hours ago (randomized); talks Omaha protocol | CR:docs/updater/design_doc.md L192-209 |
| C24 | Mac scheduler is a LaunchAgent (user) or LaunchDaemon (system) | same file L966-975 |
| C25 | Omnibox: AutocompleteController runs many providers, merges matches by relevance, async passes, Stop() cancels | CR:components/omnibox/browser/autocomplete_controller.h L67-114 |
| C26 | Mac shortcuts: Cmd+Left/Right back/forward; Cmd+Shift+[ ] and Cmd+Opt+Left/Right switch tabs; Ctrl+PageUp/Down; Cmd+1..8 tab N, Cmd+9 last tab; Cmd+Opt+L downloads; Cmd+Opt+C inspect | CR:chrome/browser/global_keyboard_shortcuts_mac.mm L87-153 |
| C27 | Tab closing mode: closing a tab with the mouse keeps tab widths fixed until the mouse leaves the strip, so the next close button lands under the cursor | CR:chrome/browser/ui/views/tabs/tab_strip.cc L2410-2421, tab_strip.h L412 |

## Brave (B)
| Id | What | Source |
|---|---|---|
| B1 | adblock-rust features: network blocking, cosmetic filtering, resource replacements, hosts syntax, uBO syntax, conversion to Apple content-blocking format (`content-blocking` feature), uBO resources for scriptlets (`resource-assembler`) | brave/adblock-rust README.md |
| B2 | AdBlockService owns an engine that lives on its own task runner; filter providers (component, custom, localhost, subscriptions); DAT cache for fast start | BR:components/brave_shields/core/browser/ad_block_service.h L54-61, L225-260 |
| B3 | Two engines: default lists and additional lists; ShouldStartRequest for network, UrlCosmeticResources for cosmetic; Serialize/LoadDAT | BR:components/brave_shields/core/browser/ad_block_engine_wrapper.h L31-102 |
| B4 | Lists ship as CRX components from a filter list catalog via component updater | BR:components/brave_shields/core/browser/ad_block_component_service_manager.h L35-74 |
| B5 | Cosmetic filters run in an isolated JS world with an empty CSP, set up on ReadyToCommitNavigation per frame | BR:components/cosmetic_filters/renderer/cosmetic_filters_js_render_frame_observer.cc L25-83 |
| B6 | Cosmetic script: MutationObserver, idle callbacks, throttled IPC to the Rust engine for new class/id rules, generichide, procedural filters | BR:components/cosmetic_filters/resources/data/content_cosmetic.ts L6-250 |
| B7 | Scriptlets are "template" resources with `{{1}}` params; lists carry a scriptlet permission mask | brave/adblock-resources README.md L17-91 |
| B8 | Query parameter filtering checks `IsBraveShieldsEnabled(url)`: off when Shields are off | BR:components/brave_shields/core/browser/brave_shields_settings_service.cc L472-478 |
| B9 | Debounce (bounce-tracker skipping) throttle only checks the global debounce pref, not per-site Shields | BR:components/debounce/content/browser/debounce_navigation_throttle.cc L86-103; components/debounce/core/browser/debounce_service.cc L59-64 |
| B10 | Referrer capping only when shields are up | BR:components/brave_shields/content/browser/brave_shields_util.cc (MaybeChangeReferrer) |
| B11 | Domain block interstitial is a NavigationThrottle | BR:components/brave_shields/content/browser/domain_block_navigation_throttle.cc |

## WebKit and Apple (W)
| Id | What | Source |
|---|---|---|
| W1 | WebKit2 split: UI process (app) and isolated web process | https://trac.webkit.org/wiki/WebKit2 |
| W2 | Content blockers: JSON rules (trigger + action), compiled to bytecode, run in the network subsystem; actions block, block-cookies, css-display-none; blockers never see history | https://webkit.org/blog/3476/content-blockers-first-look/ ; https://developer.apple.com/documentation/safariservices/creating-a-content-blocker |
| W3 | WKContentRuleListStore compiles and stores rule lists on disk; apply via the web view's userContentController | https://developer.apple.com/documentation/webkit/wkcontentruleliststore |
| W4 | Safari web extensions are app extensions (Safari 14+), built from Chrome/Firefox style JS, HTML, CSS | https://developer.apple.com/documentation/safariservices/safari-web-extensions |
| W5 | WKWebExtension and WKWebExtensionController let any app load web extensions into WKWebView (macOS 15.4+) | https://developer.apple.com/documentation/webkit/wkwebextensioncontroller |
| W6 | WKWebsiteDataStore: cookies and caches; nonpersistent store for private windows; persistent store per identifier for profiles | https://developer.apple.com/documentation/webkit/wkwebsitedatastore |
| W7 | WKWebView.interactionState saves and restores back/forward state into another web view (macOS 12+) | https://developer.apple.com/documentation/webkit/wkwebview/interactionstate |
| W8 | WKDownload (macOS 11.3+) | https://developer.apple.com/documentation/webkit/wkdownload |
| W9 | WKUIDelegate media capture permission callback per origin and frame (macOS 12+) | https://developer.apple.com/documentation/webkit/wkuidelegate |
| W10 | webViewWebContentProcessDidTerminate: called when the web content process dies | https://developer.apple.com/documentation/webkit/wknavigationdelegate |

## WebView2 (M)
| Id | What | Source |
|---|---|---|
| M1 | WebView2 uses the Edge (Chromium) process model: one browser process, renderers, GPU and helpers per user data folder | MicrosoftDocs/edge-developer microsoft-edge/webview2/concepts/process-model.md L11-54 |
| M2 | One user data folder (UDF) per environment; custom UDF location allowed | same repo concepts/user-data-folder.md L23-37 |
| M3 | Navigation events order | same repo concepts/navigation-events.md |
