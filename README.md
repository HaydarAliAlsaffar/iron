# Iron

A light, private web browser for the Mac. It uses the system's own engine (WebKit), so it stays small and fast.

Built with Tauri 2: a Rust core and a Svelte + TypeScript interface.

## What it does
- Tabs, history, bookmarks, find in page (Cmd+F) and print (Cmd+P).
- Built-in ad blocking with EasyList, EasyPrivacy and the uBlock Origin lists, plus a mode per site.
- Apple Passwords: fills, saves and updates logins, and fills verification codes, with Touch ID.
- Opens links from other apps once you make it your default browser.
- Your own CSS and JavaScript per site (File > Open User Scripts Folder).
- Background tabs can sleep after 30 minutes to free memory (View > Sleep Background Tabs).
- Profiles, each with its own sign-ins, history and bookmarks (File > Profile).
- Bookmark sync between Macs through a folder in iCloud Drive (File > Sync, off by default).
- An optional Claude sidebar, if you have Claude Code installed.

## Status
- macOS: works, used daily. Built and tested on Apple Silicon.
- Windows: not finished.
- The app is not signed or notarized. You build it yourself, so macOS trusts your own copy.

## Build it
You need:
- A Mac with macOS 14 or later (macOS 26 is what it is tested on).
- Xcode Command Line Tools: `xcode-select --install`
- Rust: https://rustup.rs
- Node.js 20 or later: https://nodejs.org

Then:

```bash
git clone https://github.com/HaydarAliAlsaffar/iron.git
cd iron/app
npm ci
npm run tauri build
```

The app is at `app/src-tauri/target/release/bundle/macos/Iron.app`. Copy it to Applications:

```bash
ditto src-tauri/target/release/bundle/macos/Iron.app /Applications/Iron.app
```

To make it your default browser: System Settings > Desktop & Dock > Default web browser.

## Optional extras
- **Apple Passwords** needs Google Chrome installed. Iron runs Apple's own Passwords helper through it in the background.
- **Claude sidebar** needs the Claude Code command line tool (`claude`) and your own Claude account. Iron never stores an API key.

## Folders
- `app/` the browser
- `docs/` decisions, spike results and a plain-words guide to each module (`docs/MODULES.md`)
- `spikes/` small tests that checked risky ideas before they went in the app
- `study/` notes on how other browsers work
- `filters/` ad block sources, custom rules and site modes

## Tests
```bash
cd app/src-tauri && cargo test
cd app && npm run check
```

## License
GPL-3.0-or-later. See `LICENSE`.

Iron includes uBlock Origin scriptlets (GPL-3.0) in `app/src-tauri/resources/`. The filter lists are downloaded at run time and keep their own licenses.
