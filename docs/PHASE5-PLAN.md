# Phase 5 plan (Mac): passwords through a hidden Chrome helper

Written 26/11/26 by the architect, revised the same day after a Codex critique (10 findings, all accepted). Nothing is built yet.
Route (Ali, 26/11/26): option (a), a hidden Google Chrome running Apple's iCloud Passwords extension, as in spike 03. The native route is closed: spike 11 showed Apple's helper only starts under one of 34 signed browsers.
Read for it: CLAUDE.md, PROMPT.md, PHASE4-PLAN section 8, SPIKES 3 and 11, spikes/03 and 11, DECISIONS, project memory, the apwlib 0.1.2 and chauffeur 0.14.1 source in spikes/03-mac-passwords/.venv (both MIT).

## 0. Scope and facts
Goal: Iron fills logins from Apple Passwords, after Ali's click and Touch ID. Done check: fill works on 10 sites Ali uses. Windows waits for 2c.
Facts found in the source (they shape the plan):
- apwlib's daemon is Python. It starts detached (`start_new_session`), so it outlives its caller. Clients talk to it over ~/.apwlib/apw.sock (mode 0600, newline JSON).
- chauffeur starts Chrome with `--remote-debugging-port=<free port on 127.0.0.1> --enable-unsafe-extension-debugging`. That CDP port has no password. While paired, any local process can attach and read every saved login, with no click and no Touch ID from Ali. A socket peer check does not cover it. So apwlib as it is (H2) is not the plan's default.
- Apple's extension is downloaded from clients2.google.com at every start. The CRX signature is not checked. The copy is cached in ~/.apwlib and loaded unpacked, with apwlib's bridge.js added to Apple's background.js.
- The throwaway Chrome profile is wiped at the next start, not at stop.
- There is no "list names" call: asking for a URL returns every login for it, with passwords. So Touch ID comes before the request, not only before the fill.
- The pairing (SRP) lives only in the extension worker's memory. Each helper start needs a new 6-digit code.
- The helper's parent is Chrome, which is on Apple's list. That is why route (a) works, and a fake Chrome cannot start the helper.

## 1. Spikes
Any check that cannot finish, or gives an unclear answer, counts as unresolved. Unresolved is treated like FAIL.
Spike 12-apw-helper (`run.sh measure`, hidden, running now, apwlib form): (a) RAM, (b) start time, (c) start and idle stop, (d) no window, Dock icon or focus change, (e) own profile, (f) download and CRX check, (g) the CDP port seen from a second process, (h) the pipe route basics, (i) Touch ID can run unsigned. Its numbers inform spike 13; they do not decide the route.
Spike 13-apw-pipe (step 0, the decision gate, throwaway). A Rust stand-in for Iron (one WKWebView, like spike 10) and a separate supervisor process. `run.sh gate`; Ali is present for (p) to (r), about 5 min.
- (m) Verify: download the CRX with ureq and check the CRX3 signature with Security.framework (RSA SHA-256). The key's SHA-256 must map to Apple's ID pejdijmoenmkgeppbflobdenhhabjlaj. Must refuse: one changed byte in a packed file, a CRX signed with another key, a tampered cached CRX, a truncated file. Each refusal loads nothing.
- (n) Load over the pipe: the stand-in starts Chrome with `--headless=new --remote-debugging-pipe` (fds 3 and 4) and a 0700 throwaway profile in its own folder, then loads the just-verified copy with `Extensions.loadUnpacked`.
- (o) No attach point: lsof finds no TCP or UDP listener in the whole tree, and no DevToolsActivePort file. A second `chrome --user-data-dir=<same> --remote-debugging-port=9333` does not open a port or a window. No apw.sock and no Python.
- (p) Pair: Ali types the code macOS shows into the stand-in. A wrong code fails and does not hang.
- (q) Canary: the supervisor makes a random password and never prints it. The stand-in saves it as a login for iron-canary.example.com (helper cmd 6), reads it back (cmd 5), and fills it into a fixture page's main frame. The fixture reports a match by hash only. Then a clean stop: the tree and Apple's helper are gone within 2 s. Ali deletes the canary login in Passwords afterwards.
- (r) Crash: pair again, then `kill -9` the stand-in. Before any restart, Chrome and Apple's helper must exit within 2 s (pipe EOF). Print what is left and when.
- (s) Disk: the supervisor searches for the canary while paired, after the fill, right after the kill -9 and after a restart. Paths: ~/Library/Caches, ~/Library/Application Support, ~/Library/WebKit, ~/Library/HTTPStorages, ~/Library/Logs (DiagnosticReports too), the Darwin temp and cache folders, the throwaway profile, and `/usr/bin/log show` for the run. Positive control: the canary written to one searched folder must be found. Result wording: "not found in the tested paths", never "nothing on disk".
- (t) Touch ID, required: from an ad-hoc signed .app started with `open`, `deviceOwnerAuthenticationWithBiometrics` gives yes, cancel, and "not available" with the lid closed.
- (u) Repeat (a), (b) and (d) from spike 12 for the pipe form.
Gate: all PASS means Iron builds H1. Any FAIL or unresolved means stop and bring Ali the options: (b) copy from the Passwords app, or H2, stated plainly as "while paired, any program on this Mac can read every saved password without Touch ID". There is no silent fallback to H2 and no fallback around Touch ID.

## 2. How Iron talks to the helper (H1)
- Iron starts /Applications/Google Chrome.app itself (by path, never Brave or auto), as its child in its own process group. Flags: `--headless=new --remote-debugging-pipe --enable-unsafe-extension-debugging --user-data-dir=<Iron folder>/apw-chrome --no-first-run --no-default-browser-check`. Empty env plus HOME and LANG. fds 3 and 4 are set with `pre_exec` and `dup2` (libc). Iron copies Apple's native messaging manifest into the profile, as apwlib does.
- Iron's CDP client speaks JSON with a null byte after each message, over the pipe only. It sends only what it needs: attach to Apple's worker, `Extensions.loadUnpacked`, and evaluate in the worker. No port, no socket, no Python.
- Iron's bridge script (its own, pattern from apwlib) is privileged code: it sits inside Apple's worker next to the session key. Sec review. One request at a time, a fixed message shape, timeouts, and it never logs values.
- Extension: Iron keeps the downloaded CRX file, not an unpacked folder. Before every load, the cached one too, Iron checks the signature and the ID again, then unpacks into a fresh 0700 folder with its own small zip reader over flate2. It refuses absolute paths, `..`, links and files over a size cap. It adds the bridge, loads the folder and deletes it at stop. Any failed check fails closed: "Iron could not check Apple's extension." A new download happens once a week or after a load error, and it goes through the same checks.
- Missing pieces (shown in the key menu, plain words): no Chrome: "Passwords need Google Chrome. Iron runs it hidden, with its own empty profile." No Apple manifest: "Turn on Passwords in iCloud settings." The first download fails: "Iron could not get Apple's extension. Check your connection." The helper dies: "Passwords stopped. Try again." The next click starts fresh.
- Lifetime: it starts on Ali's first fill click. It stops after 5 min with no fill, and at screen lock, sleep, quit and "Lock passwords" in the key menu. If Iron is killed, pipe EOF ends Chrome (spike r). A sweep at launch (same uid, exact user-data-dir) is recovery only, not the protection. The profile is deleted at stop and at launch.

## 3. Pairing code UX
- On a fresh start Iron asks the bridge for a challenge, and macOS shows the code. Iron's chrome shows a bar in the confirm bar slot: "Type the 6-digit code macOS is showing." Six boxes, paste allowed, Connect and Cancel.
- The bar is chrome only, like every confirm. A page cannot draw, read or answer it. The code goes from the chrome to Rust (a chrome-only command). Rust checks for exactly 6 ASCII digits, then sends it on. Never logged.
- Wrong code: "That code did not work. macOS will show a new one." After 3 wrong codes, or 120 s, or Cancel, the helper stops.
- The key button shows a small dot while paired.

## 4. Fill rules
- Product limit, stated plainly in the docs and the key menu: the site that receives a fill can read the password. That is true of every password manager. Iron fills only where Ali asks.
- Trigger: a key button in the address bar on https pages, and a menu item. Iron runs no script on pages until Ali clicks (light-browser rule). The key menu and the Touch ID reason show the destination host in ASCII form before anything is fetched.
- Refused, and the helper is never asked: agent tabs, hidden pages, tabs in Claude's group, tabs a sidebar job uses, non-https pages. No MCP tool, agent tool or tab IPC reaches the password code.
- Touch ID is required, `deviceOwnerAuthenticationWithBiometrics` only, on every click. If Touch ID is off or not available: "Iron fills passwords only after Touch ID." Retrieval stops. A Mac password or click-only fallback needs Ali to choose it.
- Order on click: record the tab id, whether it is visible and active, its agent and job owner (none), its main-frame origin and its navigation count. Touch ID. Start or pair the helper if needed. Check all of them again, then ask for logins for that exact origin. Several logins: the chrome shows a picker (usernames, control and bidi characters stripped). Check all of them again right before the fill. Any change aborts with "The page changed. Nothing was filled."
- Fill: one script in Iron's private world, main frame only. The script checks `window.top === window` and `location.origin` again. It fills the visible password field and the username field before it in the same form. It never submits.
- Seal: a tab that ever got a fill is sealed for the rest of its life. It can never be shared with Claude, joined to the group, used by a job, or read by any agent tool. Tabs it opens (popups, `_blank`) are sealed too. The flag is never cleared. Step 4 checks whether session restore brings back form values. If it does, a sealed tab restores sealed (a session.json field, Ali's OK).
- After the fill Iron overwrites its own copy. Values never reach Claude, logs, the rule log, the activity log or disk. Copies in Chrome and WebKit memory are out of Iron's hands; the idle stop limits them.

## 5. Threats
1. A local process reads the paired vault. H1 has no debugging port and no apw.sock, so a local program can no longer read the vault with no effort (spike 13 o). Programs running as Ali are out of scope, as for every app he runs: the pipe and the 0700 modes do not stop them. Limit stated plainly: Chrome keeps its own one-instance socket (SingletonSocket) in the profile, which takes a command line from a second launch by the same user. In spike 13 a forwarded URL and `--load-extension` did nothing (Chrome 158), but that is Chrome behaviour, not a guarantee. H2 is never the default.
2. Iron killed while paired: pipe EOF ends Chrome (spike r, selftest run.sh line). The launch sweep is recovery only.
3. A tampered extension or cache: CRX signature and ID checked before every load, fail closed, unpacked fresh each start. Right before `Extensions.loadUnpacked`, every unpacked file is hashed again against the verified zip, and any change, extra file, link or opened-up folder fails closed (spike 13). That narrows the check-to-load window but cannot close it: Chrome reads some files later, and a same-user program can write to the folder at any time (out of scope, see 1). The bridge is privileged code with Sec review.
4. Lookalike origin: Iron asks for the exact origin of the URL it loaded and shows the ASCII host first. Apple decides which logins match that origin. Limit found in spike 13: a password request returns every match for the host encrypted, and the bridge decrypts the whole reply before it filters, so logins Apple matches (possibly parent domains too) are read inside the worker, never sent over the pipe. Step 2 adds Iron's usernames-first protocol: ask for usernames only, then the one password the user picked.
5. A cross-origin frame or a navigation during the flow: main frame only; tab, owner, visibility, origin and navigation count checked before retrieval and before the fill, and again in the script.
6. The page reads the filled field: a product limit (section 4). Never auto-fill, never submit.
7. Leak to Claude: refused tabs, then the seal for life. No tool, chrome-only IPC.
8. Logs and disk: no values logged, profile deleted, canary searched at four moments with a separate positive control. The canary is saved to Passwords on purpose; the claim is only "not found in the tested paths and encodings, outside the vault". Unreadable, skipped or missing paths make it UNRESOLVED.
9. Pairing code: chrome-only bar, 3 tries, 120 s.
10. Memory: Iron's copy overwritten, the helper stopped after idle.

## 6. Steps
Each step is one commit. `cargo test`, `npm run check` and the full hidden selftest pass before the next, Phase 3 and 4 groups included. Tests run hidden and never take focus. "Sec" = opus builds, Codex adversarial review, opus review.
0. Spikes 12 and 13 (section 1). Done when every line prints, and either the gate passes or Ali has picked an option.
1. Extension fetch and check (Sec). Files: new mac/crx.rs (download, CRX3 check, ID, zip reader), Cargo.toml (flate2 and libc as direct dependencies; both already in the tree).
   Checks: cargo test with real Apple CRX bytes plus a changed byte, a wrong key, a wrong ID, a tampered cache, a truncated file, a zip with `..`, a link and an oversized entry: each refused, nothing unpacked.
2. Helper over the pipe (Sec). Files: new passwords.rs (portable: origin rule, code check, message build and parse), new mac/apw.rs (spawn, fds, CDP client, idle, lock, sleep and quit stop, sweep), new mac/apw_bridge.js, confirm.rs (pair kind), main.rs, the capability, the selftest attack list.
   Checks: cargo test (origin rule: https only, exact host and port, punycode, trailing dot, userinfo refused; code: 6 digits only; parser: malformed, wrong types, over 1 MB refused; timeouts). IRON_ONLY_PW with a fake Chrome (a test binary that speaks the pipe and returns canary logins): start on click, idle stop (test timer), quit stop, 3 wrong codes stop it, tabs calling the new commands get the ACL refusal, frontmost app unchanged. A run.sh line runs `kill -9` on the selftest Iron while paired; the fake Chrome must exit within 2 s.
3. Touch ID gate (Sec). Files: new mac/auth.rs (LAContext through objc2 `msg_send`, LocalAuthentication linked in build.rs, no new crate). The selftest gets a yes, no and unavailable seam under the `selftest` feature only.
   Checks: a cargo test that a normal build has no seam. IRON_ONLY_PW: "no" and "unavailable" each mean the fake Chrome got 0 requests.
4. Fill and seal (Sec). Files: passwords.rs, mac/channel.rs (fill in the private world), tabs.rs (rechecks, seal, popups inherit it), agent_tools.rs and agent.rs (sealed tabs refused everywhere), AddressBar.svelte (key button, picker), menu.rs.
   Checks: IRON_ONLY_PW on fixture pages: main-frame fields filled, 0 submits; a cross-origin frame not filled. Test gates change each recorded item (tab hidden, tab shared, a job takes it, origin, navigation count, tab closed) between Touch ID and retrieval and between retrieval and fill: each aborts, and nothing is filled or fetched. Agent tab, hidden page, Claude group and http are each refused with 0 fetches. A sealed tab refuses share, group, a job and every agent tool; its popup is sealed. The canary is not in Iron's logs, session.json, history or data folder. Median visible load with the helper running is printed next to the baseline. The fixture's http 127.0.0.1 origin is allowed only under the `selftest` feature.
5. Setup states and docs. Not Sec. The missing-piece messages of section 2, each forced in IRON_ONLY_PW. Update DECISIONS, MODULES, SPIKES, HANDOFF.
6. Ali's 10-site check, by hand. Include one two-step login, one site with several saved logins, and one with the login in a frame (expected: not filled). Watch for: the code bar, Touch ID each time, nothing submitted, no Chrome window or Dock icon, "Share with Claude" refused on a filled tab, and the helper gone 5 min later (Activity Monitor).

## 7. Cut (not in Phase 5)
Saving new passwords (the spike's cmd 6 canary only), one-time codes, filling inside frames, copy to clipboard, a Touch ID reuse window, a Mac password fallback, a setting for the idle time, H2 as a shipped default, Windows (2c).
