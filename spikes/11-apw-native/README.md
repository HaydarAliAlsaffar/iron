# Spike 11: Apple's password helper from Rust (Phase 5 step 0)

**Test:** a plain Rust binary starts Apple's native messaging helper the way a browser does and gets an answer.

**Result (26/11/26, macOS 27.0.1): FAIL.** macOS kills the helper at launch when Iron is its parent. `pair` and `get` are not built.

## How to run
`./run.sh probe` builds the spike, starts the helper once, sends `{"cmd":14}` (Hello: no pairing, no UI), and prints why it failed. It writes one crash report to `~/Library/Logs/DiagnosticReports` per run (no secrets in it).

## What a browser does
- Manifest: `/Library/Google/Chrome/NativeMessagingHosts/com.apple.passwordmanager.json` (name `com.apple.passwordmanager`, type stdio). Allowed origins: Apple's two extension IDs.
- Helper: `/System/Cryptexes/App/System/Library/CoreServices/PasswordManagerBrowserExtensionHelper.app/Contents/MacOS/PasswordManagerBrowserExtensionHelper`. Apple-signed, `LSUIElement`.
- Launch: the browser process runs the helper with the extension origin as its only argument (`chrome-extension://pejdijmoenmkgeppbflobdenhhabjlaj/`).
- Framing: each message is a 4-byte length (native byte order) and then UTF-8 JSON, both ways.
- The first message is `{"cmd":14}` (CmdHello, returns capabilities). Pairing is `cmd 2` (SRP; macOS shows a 6-digit code). After pairing, every request is `{cmd, tabId, frameId, url, payload: {QID, SMSG}}`, and SMSG is encrypted with the SRP session key. In spike 03 that crypto runs inside Apple's extension JS. apwlib only relays to it.

## Why it fails
The helper's code signature carries a **parent launch constraint** (shown by `codesign -d -vvvvvv`). The kernel lets the helper start only if the process that spawns it either:
- holds the entitlement `com.apple.developer.web-browser.public-key-credential` (needs a provisioning profile, so the paid Apple Developer Program, and Apple's approval), or
- is one of 34 named browsers, each matched by signing ID **and** Team ID (Chrome, Edge, Firefox, Arc/Dia, Brave, Vivaldi, Opera, Helium, Zen, and others).

Iron is ad-hoc signed with no Team ID, so it matches neither. What the probe saw:
- the write succeeded, no reply came, and the helper died with SIGKILL;
- crash report: `SIGKILL (Code Signature Invalid)`, parentPid = the spike, PC inside dyld, all registers zero, only dyld mapped, so the helper's own code never ran;
- `codesign -v --strict` on the helper: valid. So the constraint is the one failing check.

The helper also checks that its own constraints are present, and stops if they are missing ("does not have required parent launch constraints that prevent it from being run by unauthorized processes"). Apple built this to block callers like Iron. No code change gets past it, and bypasses (turning off SIP or AMFI, re-signing, patching) are off the table.

## Pairing storage (asked in the brief)
apwlib stores no pairing key. The SRP session lives only in the extension's service worker memory. apwlib's `~/.apwlib/config.json` holds settings only, and Apple's extension writes only UI flags to `chrome.storage`. So each fresh helper start needs a new 6-digit code. Nothing to move to the Keychain.
