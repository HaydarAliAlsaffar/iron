# Safari

Sources: outside observation of the installed app (Clean room) and public
WebKit and Apple docs. Safari itself is closed source; nothing inside the app
was read. Ids point to study/EVIDENCE.md.

## Processes
- Safari is the UI process. WebKit runs web content in separate XPC services:
  WebContent (plus EnhancedSecurity and CaptivePortal variants), Networking and
  GPU (O1, O4, W1).
- Extra Safari services seen running or installed: Safe Browsing service,
  bookmarks sync agent, data import service, content blocker loader, sandbox
  broker (O1, O3, O4).
- This is the same model our app gets on Mac, since WKWebView uses those same
  WebKit services.

## Content blockers
- An app extension ships a JSON list of rules (trigger + action). WebKit
  compiles it to bytecode once and runs it in the network process for every
  request. Actions: block, block-cookies, css-display-none (W2).
- The blocker never sees history or page URLs at run time (W2).
- Safari has a ContentBlockerLoader XPC service that loads these lists (O4,
  name only; how it works inside is unknown in Clean room).
- Any app can use the same engine through WKContentRuleListStore (W3).

## Extensions
- Safari web extensions are app extensions made from standard web extension
  files (W4).
- Since macOS 15.4, any app can load web extensions into WKWebView with
  WKWebExtensionController (W5). Big for us: this is a route for uBO Lite and
  maybe Apple's password extension.

## Storage and profiles
- Data lives in sandbox containers, blocked from outside reads (O3).
- WebKit gives each profile its own WKWebsiteDataStore by identifier, and a
  nonpersistent store for private windows (W6).

## Tabs, downloads, permissions, crashes
- Tab state can be saved and restored with interactionState (W7).
- Downloads with WKDownload (W8). Camera and mic prompts through the UI delegate
  (W9). A crashed web process calls webViewWebContentProcessDidTerminate (W10).
- Safari updates with macOS; no separate updater.
