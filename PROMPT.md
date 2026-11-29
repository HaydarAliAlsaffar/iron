# Build prompt

Paste this into Claude Code from this folder. Work one phase at a time.

```
# Project: personal browser for Mac and Windows

You will build a professional-level personal web browser. Work in phases.
Stop at the end of each phase, report, and wait for my "go".
Read CLAUDE.md first. It holds the fixed decisions and rules.

## Phase 0: study Brave, Chrome and Safari
Goal: learn how professional browsers work before you write code.

1. Load the craft-anything skill. Call core_investigation_show first.
   Write the brief and plan before any analysis.
2. Targets: the installed Brave, Google Chrome and Safari apps on this Mac.
   Keep Clean room mode (the default). If a question needs Deep mode,
   stop and ask me.
3. Brave and Chromium are open source, and Safari's engine (WebKit) is too.
   For those parts, read the public source. That is faster than the binary.
4. Answer these questions, each with evidence:
   - Process model: which processes exist, and what each one does.
   - Tabs: how a tab is created, suspended, restored and closed.
   - Navigation: address bar to loaded page, including redirects and errors.
   - Storage: where history, bookmarks, cookies, downloads and sessions live.
   - Profiles: how data is kept apart.
   - Brave Shields: how network blocking, cosmetic filters and scriptlets
     run, how lists update, and why "Shields off" leaves some rules on.
   - Safari: how content blockers and extensions are loaded.
   - Permissions, downloads, crash recovery, auto-update.
   - UI details that feel professional: shortcuts, tab strip behavior,
     address bar suggestions, loading states, error pages.
5. Record findings with core_finding_record. Write core_handoff_write
   at the end of each turn. Put per-browser notes in study/brave,
   study/chrome and study/safari.
6. Output: docs/STUDY.md. For each topic: how each browser does it,
   what we will do, and what we will skip.

Done check: STUDY.md covers every question, and each claim has evidence.

## Phase 1: risk tests
Build six small throwaway tests in spikes/ (one folder each, the README
in each folder holds the test, pass rule and fallback). Record results in
docs/SPIKES.md.

1. Tabs: one window, tab strip, 10 child webviews, switch and close.
2. YouTube: adblock-rust scriptlets injected at page start.
3. Mac passwords: apwlib returns a login, a script fills the form.
4. Windows passwords: Apple's iCloud Passwords extension in WebView2.
5. Media: Netflix, screen share in a call, Pearson login.
6. Sidebar: `claude -p` receives page text and streams an answer.

If a test fails, show me the fallback. Do not choose alone.

Done check: a filled results table in docs/SPIKES.md, and my decision on each fail.

## Phase 2: version 0.1 (in app/)
Build only this:
- Vertical tab sidebar, address bar with search, back, forward, reload.
- History, bookmarks, downloads, session restore.
- Ad blocking with three modes per site: Off (everything off),
  Light (network rules only), Full. Hourly list updates. Sources and
  custom rules live in filters/.
- Rule log panel with one-click allow.
- YouTube watchdog: if a video stalls for 8 seconds, reload once with
  YouTube rules off and log the rule.
- Claude sidebar: summarize, ask the page, translate
  (Lebanese Arabic by default).
- Keyboard shortcuts that match what STUDY.md found.

Done check: I use it as my main browser on both computers for one week.
Fix the bugs I report before Phase 3.

## Phase 3: MCP server, visible mode
- Tools: list_tabs, open_url, read_page, click, type, scroll, screenshot.
- Agent works in its own tab group with a colored border.
- Off by default. Per-site permission.
- Confirm dialog before send, pay, delete or login.
- Each tool returns the page state after the action.

Done check: Claude Code opens, reads and clicks in my tabs,
and asks before a risky step.

## Phase 4: headless mode
- Hidden webviews with a separate agent profile. Never my cookies.
- Page reads return text, links and the accessibility tree.
  Screenshots only on request.
- Several pages in parallel.

Done check: Claude reads 5 pages at once and my profile is untouched.

## Phase 5: passwords
- Mac: apwlib bridge inside the app, with a Touch ID gate before fill.
- Windows: the path that passed test 4.

Done check: fill works on 10 sites that I use.

## Phase 6: daily comfort
Profiles, tab sleeping, user scripts and CSS, then sync of bookmarks
and the allowlist between Mac and Windows through an iCloud Drive file.

## Phase 7: share
README, build steps for both systems, license, unsigned releases on GitHub.

Start with Phase 0 now.
```
