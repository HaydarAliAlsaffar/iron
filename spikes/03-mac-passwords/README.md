# Spike 03: Mac passwords

**Test:** apwlib returns a login; a script fills the form.

**Pass:** Logs into 3 sites Ali picks.

**If it fails:** Copy from the Passwords app. Ask Ali before choosing.

## Result

| OS | Pass/Fail | Notes |
|---|---|---|
| Mac | Pass | Ali tested 23/11/26 |
| Windows | | |

## How to run (Mac)
1. Build the tabs app once: `cd ../01-tabs/app/src-tauri && cargo build`.
2. `.venv/bin/python fill.py https://<login page>`. Use the final login page URL (after any redirect).
3. The first run starts apwlib's helper (a hidden Chrome or Brave with Apple's
   iCloud Passwords extension). macOS shows a 6-digit code; type it in the terminal.
4. The tabs app opens the page and fills the login. Click Log in yourself.

Setup: `uv venv --python 3.13 .venv && uv pip install --python .venv/bin/python apwlib==0.1.2 chauffeur==0.14.1` (Ali approved on 23/11/26 after a source read).

## Safety limits in this spike
- The password goes over stdin, never to a file or command line.
- It fills only the main frame of the exact origin given, only in the first 2 minutes, and never submits.
- Any script on that site can read a filled field. That is true of every password manager.
- A Codex security review (23/11/26) found sibling-subdomain and all-frames leaks; both fixed. Phase 5 must make fill user-triggered (Touch ID) instead of automatic.
