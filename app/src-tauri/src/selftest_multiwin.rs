// IRON_ONLY_MULTIWIN: multi-window P1 and P4 (plan 2026-12-03-multi-window). Hidden windows only: nothing is
// shown or focused, so KEY (the front window) is moved with wins::set_key where a line needs another window in
// front. Control IRON_MULTIWIN_CONTROL=nochromeset: windows 2..8 never record their chrome view (wins.rs), so a
// click on chrome-2 looks like a page click and the click line fails.
use super::*;
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSView};
use objc2_foundation::NSPoint;
use std::sync::atomic::AtomicUsize;
use tauri::webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder};
use tauri::window::WindowBuilder;
use tauri::{LogicalPosition, LogicalSize, WebviewUrl};

static RAW_LOADED: AtomicUsize = AtomicUsize::new(0);

impl Run {
    pub(super) fn multiwin_group(&mut self) {
        let r = self.mw_two_windows();
        let (a1, b, b2) = match &r {
            Ok((_, ids)) => *ids,
            Err(_) => (0, 0, 0),
        };
        self.report("multiwin: window 2 opens with its own Home tab; each window lists only its own tabs (Rust and chrome-2's own list_tabs)", r.map(|(m, _)| m));
        if a1 == 0 {
            return;
        }
        let r = self.mw_switch(a1, b, b2);
        self.report("multiwin: a switch in window 2 leaves window 1's active tab; both stay shown; the front window's tab is window 1's", r);
        let r = self.mw_strips();
        self.report("multiwin: each chrome's tab strip shows only its own window's tabs (its own tabs-changed events)", r);
        let r = self.mw_event_leak(a1);
        self.report("multiwin fix 2.1: chrome-2 cannot hear window 1's tabs-changed or pw-pick through a raw Tauri listen (target Any, or chrome's label) (control rawlisten fails this)", r);
        let r = self.mw_pick_owner(a1);
        self.report("multiwin fix 2.2: a password picker goes to its own tab's window only; if the front window moved before it was in place it closes unshown (control keyemit fails this)", r);
        let r = self.mw_chrome2(a1, b2);
        self.report("multiwin: chrome-2's commands pass the guard and act on window 2 only (closing window 1's tab from chrome-2 is refused)", r);
        let r = self.mw_tab_cmds(a1, b);
        self.report("multiwin fix 1: site info, QR and Clear Site Data from chrome-2 refuse window 1's tab and work on its own", r);
        let r = self.mw_find(a1, b);
        self.report("multiwin fix 2: the find bar searches its own window's page, not the front window's", r);
        let r = self.mw_bad_labels();
        self.report("multiwin: an unregistered chrome-3 is refused by ipc_guard, and chrome-9 (not on the capability list) by the ACL", r);
        let r = self.mw_tab_acl();
        self.report("multiwin: a tab in window 2 gets ACL denials for every chrome command (new_tab included)", r);
        let r = self.mw_click(b);
        self.report("multiwin: a click on chrome-2 earns no gesture credit; a click on window 2's page does while window 2 is in front (control nochromeset fails this)", r);
        let r = self.mw_bar(a1);
        self.report("multiwin P4: a press on Allow's spot in chrome-2 does not answer the bar window 1 shows, nor does chrome-2's agent_answer; window 1's own click does", r);
        let r = self.mw_claude(a1);
        self.report("multiwin P4: a Claude answer goes on when another window comes to the front; a tab switch in its own window still stops it", r);
        let r = self.mw_resize(b);
        self.report("multiwin P4: resize_window on a shared tab in window 2 resizes window 2 only", r);
        let r = self.mw_move(a1);
        self.report("multiwin P2a: Tabs > Move Tab to New Window moves the same WebKit view (no reload, history.back works) into a new window; window 1 shows its neighbour", r.as_ref().map(|(m, _)| m.clone()).map_err(Clone::clone));
        let moved = r.ok().map(|(_, ids)| ids);
        let r = moved.ok_or_else(|| "skipped: the move line failed".to_string()).and_then(|(m, slot)| self.mw_move_empty(m, slot));
        self.report("multiwin P2a: moving a window's only tab closes the window it left", r);
        let r = self.mw_move_refused();
        self.report("multiwin P2a: a tab shared with Claude or with a filled password is refused and no window is built (control movenocheck fails this)", r);
        let r = self.mw_move_wake();
        self.report("multiwin P2a: a sleeping tab whose wake fails on the move stays open in the new window (the move is not undone)", r);
        let r = self.mw_move_fail();
        self.report("multiwin P2a fix: a failed reparent puts the tab back (same view, its window, active) and the new window goes", r);
        let r = self.mw_move_bar();
        self.report("multiwin P2a fix: a question bar about a tab that moves is answered no (control movekeepbar fails this)", r);
        let old2 = ipc_guard::Caller::from(2);
        let r = self.mw_close2(a1);
        self.report("multiwin: closing window 2 closes only its tabs (Recently Closed + its pages), frees its chrome label first, moves the front window to 1", r);
        let r = self.mw_reuse(old2);
        self.report("multiwin fix 5: a window rebuilt in slot 2 is a new generation; a call that saw the old window is refused at the op lock and by the popover", r);
        let r = self.mw_closing_keeps_popover();
        self.report("multiwin fix 3: closing a window leaves a popover meant for another window with that window", r);
        let r = self.mw_close1();
        self.report("multiwin: chrome-1 cannot put away window 2's popover; close window 1 with window 2 open, then a click on chrome-2 and a popover: no crash, the popover shows in window 2", r);
    }

    /// A new hidden window, its chrome loaded and mounted. Its slot.
    fn mw_open(&self) -> Result<u8, String> {
        let before = CHROME_LOADED.load(Ordering::SeqCst);
        let slot = crate::wins::open_for_test(&self.app)?;
        if !wait(|| CHROME_LOADED.load(Ordering::SeqCst) > before) {
            return Err(format!("chrome-{slot} did not load"));
        }
        sleep(Duration::from_millis(1500)); // let the UI mount and make its first calls
        Ok(slot)
    }

    fn mw_url(&self, n: &str) -> Url {
        Url::parse(&self.fx.url("127.0.0.1", &format!("/page?n={n}"))).unwrap()
    }

    fn mw_tab_in(&self, n: &str, slot: u8) -> Result<u32, String> {
        let id = tabs::open_in(&self.app, self.mw_url(n), slot)?;
        if !wait(|| self.sl_tab(id).is_some_and(|t| t.loaded)) {
            return Err(format!("page {n} did not load in window {slot}"));
        }
        Ok(id)
    }

    /// Run `expr` (a promise or value) in webview `label` and read its string back through a bookmark row
    /// (as `chrome_read` does). The row is removed again.
    fn mw_read(&self, label: &str, expr: &str) -> Result<String, String> {
        static N: AtomicUsize = AtomicUsize::new(0);
        let url = format!("http://127.0.0.1:1/mwread-{}", N.fetch_add(1, Ordering::SeqCst));
        let v = self.app.get_webview(label).ok_or("no such webview")?;
        v.eval(format!("(async () => {{ let t; try {{ t = String(await ({expr})); }} catch (e) {{ t = 'ERR ' + e; }} await window.__TAURI_INTERNALS__.invoke('add_bookmark', {{ url: '{url}', title: t.slice(0, 900) }}); }})()")).map_err(|e| e.to_string())?;
        let db = self.app.state::<crate::db::Db>();
        let find = || db.run(crate::bookmarks::list).unwrap_or_default().into_iter().find(|b| b.url == url);
        if !wait(|| find().is_some()) {
            return Err(format!("{label} did not answer {expr}"));
        }
        let b = find().ok_or("gone")?;
        let _ = db.run(|c| crate::bookmarks::remove(c, b.id));
        Ok(b.title)
    }

    fn mw_two_windows(&self) -> Result<(String, (u32, u32, u32)), String> {
        // File > New Window, the menu's own path (a test run keeps it hidden and unfocused).
        let before = CHROME_LOADED.load(Ordering::SeqCst);
        crate::menu::run(&self.app, "new_window")?;
        if !wait(|| CHROME_LOADED.load(Ordering::SeqCst) > before) {
            return Err("chrome-2 did not load after File > New Window".into());
        }
        sleep(Duration::from_millis(1500));
        let slot = if ipc_guard::is_built(2) { 2 } else { 0 };
        if slot != 2 || !ipc_guard::is_built(2) || self.app.get_webview("chrome-2").is_none() {
            return Err(format!("the new window took slot {slot}, chrome-2 registered {}", ipc_guard::is_built(2)));
        }
        if crate::wins::key() != 1 {
            return Err(format!("a hidden test window took the front: KEY {}", crate::wins::key()));
        }
        let a1 = self.mw_tab_in("mwa1", 1)?;
        let b = self.mw_tab_in("mwb1", 2)?;
        let b2 = self.mw_tab_in("mwb2", 2)?;
        let ids = |slot: u8| tabs::snapshot_win(&self.app, slot).tabs.iter().map(|t| t.id).collect::<Vec<_>>();
        let (w1, w2) = (ids(1), ids(2));
        let home2 = tabs::snapshot_win(&self.app, 2).tabs.iter().filter(|t| t.home).count();
        if !w1.contains(&a1) || w1.contains(&b) || w1.contains(&b2) || !w2.contains(&b) || !w2.contains(&b2) || w2.contains(&a1) || w1.iter().any(|i| w2.contains(i)) || home2 != 1 {
            return Err(format!("window 1 {w1:?}, window 2 {w2:?} (Home tabs in 2: {home2}); a1 {a1}, b {b}, b2 {b2}"));
        }
        // chrome-2's own list, through the real command and the guard.
        let listed = self.mw_read("chrome-2", "window.__TAURI_INTERNALS__.invoke('list_tabs').then(s => s.tabs.map(t => t.id).join(','))")?;
        let want = w2.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        if listed != want {
            return Err(format!("chrome-2's list_tabs gave {listed:?}, window 2 has {want:?}"));
        }
        Ok((format!("window 1 {w1:?}, window 2 {w2:?} (one Home); chrome-2's list_tabs {listed}"), (a1, b, b2)))
    }

    fn mw_switch(&self, a1: u32, b: u32, b2: u32) -> Result<String, String> {
        tabs::switch(&self.app, a1)?;
        tabs::switch(&self.app, b)?;
        let ok1 = wait(|| tabs::active_in(&self.app, 2) == Some(b));
        let (act1, act2) = (tabs::active_in(&self.app, 1), tabs::active_in(&self.app, 2));
        if !ok1 || act1 != Some(a1) || !tabs::shown(&self.app, a1) || !tabs::shown(&self.app, b) || tabs::active_id(&self.app) != Some(a1) {
            return Err(format!("after a switch to {b} in window 2: active 1 {act1:?}, 2 {act2:?}, shown a1 {}, b {}, front {:?}", tabs::shown(&self.app, a1), tabs::shown(&self.app, b), tabs::active_id(&self.app)));
        }
        tabs::switch(&self.app, b2)?;
        wait(|| tabs::active_in(&self.app, 2) == Some(b2));
        if tabs::shown(&self.app, b) || !tabs::shown(&self.app, b2) || tabs::active_in(&self.app, 1) != Some(a1) {
            return Err(format!("after a switch to {b2}: shown b {}, b2 {}, active 1 {:?}", tabs::shown(&self.app, b), tabs::shown(&self.app, b2), tabs::active_in(&self.app, 1)));
        }
        // The front window's tab (every gate reads it) follows KEY, not the last switch. KEY moves the real
        // way: WindowEvent::Focused(true)'s handler, on the main thread.
        self.mw_focus(2)?;
        let front2 = tabs::active_id(&self.app);
        self.mw_focus(1)?;
        let front1 = tabs::active_id(&self.app);
        if front2 != Some(b2) || front1 != Some(a1) {
            return Err(format!("front tab with window 2 in front {front2:?}, with window 1 {front1:?}"));
        }
        Ok(format!("window 1 kept {a1} through switches to {b} and {b2} in window 2; the front tab is {b2} with window 2 in front, {a1} with window 1"))
    }

    /// Round 2 finding 1. Tauri's bus filters by the target a listener names for itself, so a chrome that
    /// could listen would hear any other chrome's events. Chromes get no listen permission and their events
    /// go on their own Channel. Control rawlisten: a runtime capability lets chrome-2 listen, and Iron also
    /// sends on the bus (round 1's emit_to), which is how it was before this fix.
    fn mw_event_leak(&self, a1: u32) -> Result<String, String> {
        let control = std::env::var("IRON_MULTIWIN_CONTROL").is_ok_and(|v| v.split(',').any(|x| x == "rawlisten"));
        if control {
            use tauri::ipc::CapabilityBuilder;
            self.app.add_capability(CapabilityBuilder::new("mw-rawlisten").webview("chrome-2").local(true).permission("core:event:allow-listen")).map_err(|e| e.to_string())?;
            ipc_guard::RAW_EMIT.store(true, Ordering::SeqCst);
        }
        let js = format!(
            "(async () => {{ window.__mwleak = []; const I = window.__TAURI_INTERNALS__; const out = [];              for (const event of ['tabs-changed', 'pw-pick']) for (const target of [{{ kind: 'Any' }}, {{ kind: 'Webview', label: 'chrome' }}]) {{              const handler = I.transformCallback((e) => {{ const s = JSON.stringify(e.payload); window.__mwleak.push(event + ':' + (s.includes('mwleak-pick') || s.includes('\"id\":{a1},') ? 'W1' : 'other')); }});              out.push(target.kind + ' ' + event + ' ' + await I.invoke('plugin:event|listen', {{ event, target, handler }}).then(() => 'listening', (e) => 'refused')); }}              return out.join(', '); }})()"
        );
        let listen = self.mw_read("chrome-2", &js)?;
        // Window 1's news: a new tab list (a1 is in it) and a picker message chrome-1 ignores (seq 0).
        let x = self.mw_tab_in("mwleak", 1)?;
        ipc_guard::emit_win(&self.app, 1, "pw-pick", serde_json::json!({ "seq": 0, "pick": null, "probe": "mwleak-pick" }));
        sleep(Duration::from_millis(1500));
        let _ = tabs::close(&self.app, x);
        let got = self.mw_read("chrome-2", "'heard ' + (window.__mwleak || []).length + ': ' + (window.__mwleak || []).join(' ')")?;
        ipc_guard::RAW_EMIT.store(false, Ordering::SeqCst);
        let all_refused = listen.split(", ").all(|l| l.ends_with("refused")) && listen.split(", ").count() == 4;
        if got.contains("W1") || !all_refused {
            return Err(format!("chrome-2's raw listens: {listen}; {got}"));
        }
        Ok(format!("chrome-2's raw listens all refused by the ACL ({listen}); it heard nothing of window 1 ({got})"))
    }

    /// Round 2 finding 2: the picker is bound to its tab's window. Held right before it is put in place,
    /// the front window moves (so the move's cancel finds nothing to cancel); once in place it must close
    /// with CHANGED and send its names nowhere. Control keyemit: round 1 (names to the front window).
    fn mw_pick_owner(&self, a1: u32) -> Result<String, String> {
        use crate::mac::fill::{self, test as ft};
        crate::passwords::TEST_HTTP.store(true, Ordering::SeqCst);
        let out = (|| {
            self.mw_focus(1)?;
            tabs::switch(&self.app, a1)?;
            wait(|| tabs::active_id(&self.app) == Some(a1));
            // Positive: window 1 stays in front, its picker goes to window 1 only.
            ft::PICKED.lock().unwrap().clear();
            let app = self.app.clone();
            let h = std::thread::spawn(move || ft::pick_probe(&app, a1));
            let opened = wait_for(Duration::from_secs(10), || fill::pick_open().is_some()).is_some();
            sleep(Duration::from_millis(300));
            let first = ft::PICKED.lock().unwrap().clone();
            // Ali's pick, through chrome-1's own pw_pick (the owner check on the real path).
            let pid = fill::pick_open().unwrap_or(0);
            let picked = self.mw_read(ipc_guard::CHROME, &format!("window.__TAURI_INTERNALS__.invoke('pw_pick', {{ id: {pid}, index: 1 }}).then(() => 'ok', e => 'refused: ' + e)"))?;
            fill::pick_cancel_open();
            let r1 = h.join().map_err(|_| "the picker panicked")?;
            if !opened || first != [1] || picked != "ok" || r1 != Ok(1) {
                return Err(format!("with window 1 in front: picker open {opened}, names sent to {first:?} (want [1]), chrome-1's pick {picked:?}, result {r1:?} (want Ok(1))"));
            }
            // The race: KEY moves to window 2 while the picker is about to be put in place.
            ft::PICKED.lock().unwrap().clear();
            ft::GO.store(false, Ordering::SeqCst);
            ft::HOLD_AT.store(6, Ordering::SeqCst);
            let app = self.app.clone();
            let h = std::thread::spawn(move || ft::pick_probe(&app, a1));
            if wait_for(Duration::from_secs(10), || ft::HELD.load(Ordering::SeqCst) == 6).is_none() {
                ft::HOLD_AT.store(0, Ordering::SeqCst);
                let _ = h.join();
                return Err("the picker never reached its hold".into());
            }
            self.mw_focus(2)?;
            sleep(Duration::from_millis(500)); // front_moved's cancel runs now and finds no picker
            ft::GO.store(true, Ordering::SeqCst);
            wait_for(Duration::from_secs(2), || h.is_finished());
            let second = ft::PICKED.lock().unwrap().clone();
            fill::pick_cancel_open();
            let r2 = h.join().map_err(|_| "the picker panicked")?;
            self.mw_focus(1)?;
            if !second.is_empty() || r2 != Err(crate::passwords::CHANGED) {
                return Err(format!("window 2 came to the front before window 1's picker was in place: names sent to {second:?} (want none), result {r2:?}"));
            }
            Ok(format!("window 1 in front: names to {first:?}, chrome-1's pick gave {r1:?}; front moved to window 2 before it was in place: sent nowhere, {r2:?}"))
        })();
        ft::HOLD_AT.store(0, Ordering::SeqCst);
        crate::passwords::TEST_HTTP.store(false, Ordering::SeqCst);
        out
    }

    /// What WindowEvent::Focused(true) of window `slot` runs (main.rs), on the main thread.
    fn mw_focus(&self, slot: u8) -> Result<(), String> {
        let (app, label) = (self.app.clone(), crate::wins::window_label(slot));
        self.on_main(move || crate::wins::focused(&app, &label))?;
        if crate::wins::key() == slot {
            Ok(())
        } else {
            Err(format!("Focused(true) of window {slot} left KEY at {}", crate::wins::key()))
        }
    }

    /// The tab ids each chrome's strip shows (its DOM, from its own tabs-changed events).
    fn mw_strip(&self, slot: u8) -> Result<String, String> {
        self.mw_read(&ipc_guard::chrome_label(slot), "document.querySelectorAll('.tab').length")
    }

    fn mw_strips(&self) -> Result<String, String> {
        let want = |s: u8| tabs::snapshot_win(&self.app, s).tabs.len().to_string();
        let ok = || self.mw_strip(1).ok() == Some(want(1)) && self.mw_strip(2).ok() == Some(want(2));
        let same = wait_for(Duration::from_secs(5), ok).is_some();
        let got = (self.mw_strip(1)?, self.mw_strip(2)?);
        if !same {
            return Err(format!("chrome-1 shows {} tabs (window 1 has {}), chrome-2 {} (window 2 has {})", got.0, want(1), got.1, want(2)));
        }
        // A tab list over Tauri's 8 KB direct limit goes on the channel by fetch, not eval: still delivered.
        let pad = "p".repeat(2000);
        let mut big = vec![];
        for k in 0..5 {
            big.push(tabs::open_in(&self.app, Url::parse(&self.fx.url("127.0.0.1", &format!("/page?n=mwbig{k}&pad={pad}"))).unwrap(), 1)?);
        }
        let bytes = serde_json::to_string(&tabs::snapshot_win(&self.app, 1)).map(|j| j.len()).unwrap_or(0);
        let big_ok = wait_for(Duration::from_secs(10), ok).is_some();
        let big_got = self.mw_strip(1)?;
        for id in &big {
            let _ = tabs::close(&self.app, *id);
        }
        // A lost channel message would stall every later one (Tauri orders them by index). Closed tabs
        // stay in the DOM while their slide-out waits for an animation frame a hidden window never gets,
        // so the next tab's arrival is what shows the channel still flows.
        let after = self.mw_tab_in("mwafter", 1)?;
        let title = tabs::snapshot_win(&self.app, 1).tabs.iter().find(|t| t.id == after).map(|t| t.title.replace('\'', "")).unwrap_or_default();
        let probe = format!("Array.from(document.querySelectorAll('.tab')).some(e => e.textContent.includes('{title}'))");
        let flows = !title.is_empty() && wait_for(Duration::from_secs(10), || self.mw_read(ipc_guard::CHROME, &probe).ok().as_deref() == Some("true")).is_some();
        let _ = tabs::close(&self.app, after);
        if bytes <= 8192 || !big_ok || !flows {
            return Err(format!("window 1's list of {bytes} bytes: chrome-1 shows {big_got} (window 1 had {}); a later tab ({title:?}) showed in chrome-1: {flows}", big.len() + 1));
        }
        Ok(format!("chrome-1 shows {} tabs, chrome-2 {} (each its own window's); a {bytes}-byte list (fetch path) showed all {big_got} in chrome-1", got.0, got.1))
    }

    fn mw_tab_cmds(&self, a1: u32, b: u32) -> Result<String, String> {
        let call = |cmd: &str, args: &str| self.mw_read("chrome-2", &format!("window.__TAURI_INTERNALS__.invoke('{cmd}', {args}).then(() => 'ok', e => 'refused: ' + e)"));
        let mut bad = vec![];
        for (cmd, args) in [("site_info", format!("{{ tab: {a1} }}")), ("qr_code", format!("{{ tab: {a1} }}")), ("site_data_clear", format!("{{ tab: {a1}, token: 'x' }}")), ("site_perms", format!("{{ tab: {a1} }}"))] {
            let r = call(cmd, &args)?;
            if r != "refused: no such tab" {
                bad.push(format!("{cmd}(window 1's tab): {r}"));
            }
        }
        for (cmd, args) in [("site_info", format!("{{ tab: {b} }}")), ("qr_code", format!("{{ tab: {b} }}"))] {
            let r = call(cmd, &args)?;
            if r != "ok" {
                bad.push(format!("{cmd}(its own tab): {r}"));
            }
        }
        if bad.is_empty() {
            Ok("site_info, qr_code, site_data_clear and site_perms on window 1's tab: no such tab; site_info and qr_code on its own: ok".into())
        } else {
            Err(bad.join("; "))
        }
    }

    fn mw_find(&self, a1: u32, b: u32) -> Result<String, String> {
        let f = tabs::open_in(&self.app, Url::parse(&self.fx.url("127.0.0.1", "/findpage")).unwrap(), 2)?;
        let out = (|| {
            if !wait(|| self.sl_tab(f).is_some_and(|t| t.loaded) && tabs::active_in(&self.app, 2) == Some(f)) {
                return Err("the find page did not load in window 2".to_string());
            }
            tabs::switch(&self.app, a1)?;
            let q = "window.__TAURI_INTERNALS__.invoke('find', { text: 'quick', backwards: false }).then(o => String(o.found), e => 'refused: ' + e)";
            let two = self.mw_read("chrome-2", q)?;
            // On no answer, say whether chrome-1 still runs script and what Rust's own find in window 1 gives.
            let one = self.mw_read(ipc_guard::CHROME, q).map_err(|e| {
                format!("{e}; then chrome-1 '1+1': {:?}; Rust find in window 1: {:?}", self.mw_read(ipc_guard::CHROME, "1+1"), tabs::find_counted(&self.app, 1u8.into(), "quick", false, true).map(|o| o.found))
            })?;
            let closed = self.mw_read("chrome-2", "window.__TAURI_INTERNALS__.invoke('find_close').then(() => 'ok', e => 'refused: ' + e)")?;
            if two != "true" || one != "false" || closed != "ok" || crate::wins::key() != 1 {
                return Err(format!("find 'quick' from chrome-2 {two:?} (window 2 shows the find page), from chrome-1 {one:?} (window 1 shows 'ok'); find_close {closed:?}; KEY {}", crate::wins::key()));
            }
            Ok(format!("with window 1 in front: chrome-2 found 'quick' on its own page ({two}), chrome-1 did not on its ({one}); find_close ok"))
        })();
        let _ = tabs::close(&self.app, f);
        let _ = tabs::switch(&self.app, b);
        out
    }

    fn mw_reuse(&self, old: ipc_guard::Caller) -> Result<String, String> {
        let slot = self.mw_open()?;
        let new = ipc_guard::Caller::from(slot);
        if slot != 2 || old.gen == 0 || new.gen == old.gen {
            return Err(format!("reopened in slot {slot}, generations old {} new {}", old.gen, new.gen));
        }
        let n0 = tabs::snapshot_win(&self.app, 2).tabs.len();
        let stale_tab = tabs::open_in(&self.app, self.mw_url("mwreuse"), old);
        let stale_home = tabs::open_home_in(&self.app, old);
        let stale_pop = crate::overlay::show(&self.app, crate::overlay::Spec { kind: crate::overlay::Kind::Note, left: 10.0, top: 10.0, arrow: 10.0, tab: None, pair: None, pick: None, save: None, note: Some("old".into()) }, old);
        let n1 = tabs::snapshot_win(&self.app, 2).tabs.len();
        let fresh = self.mw_tab_in("mwreuse2", slot);
        if stale_tab.is_ok() || stale_home.is_ok() || stale_pop.is_ok() || n1 != n0 || fresh.is_err() {
            crate::overlay::hide(&self.app);
            return Err(format!("with the old generation: open {stale_tab:?}, Home {stale_home:?}, popover {stale_pop:?}, window 2 tabs {n0} -> {n1}; with the new one: {fresh:?}"));
        }
        Ok(format!("generation {} -> {}: open, Home and the popover with the old one said no window; a tab with the new one opened", old.gen, new.gen))
    }

    fn mw_closing_keeps_popover(&self) -> Result<String, String> {
        use crate::overlay::{Kind, Spec};
        let three = self.mw_open()?;
        let spec = Spec { kind: Kind::Note, left: 100.0, top: 100.0, arrow: 10.0, tab: None, pair: None, pick: None, save: None, note: Some("multiwin".into()) };
        // The view goes into window 2 and parks there; then the popover is for window 3 (a show whose
        // page has not reported its height yet). Window 2 closes.
        crate::overlay::show(&self.app, spec, 2)?;
        if wait_for(Duration::from_secs(15), crate::overlay::is_on).is_none() {
            crate::overlay::hide(&self.app);
            return Err("the popover did not show in window 2".into());
        }
        crate::overlay::hide(&self.app);
        crate::overlay::set_slot_for_test(three);
        crate::wins::window(&self.app, 2).ok_or("no window 2")?.close().map_err(|e| e.to_string())?;
        if !wait(|| crate::wins::window(&self.app, 2).is_none()) {
            return Err("window 2 did not close".into());
        }
        let (slot, view) = (crate::overlay::slot_for_test(), self.app.get_webview(ipc_guard::OVERLAY).map(|v| v.window().label().to_string()));
        let want = crate::wins::window_label(three);
        if slot != three || view.as_deref() != Some(want.as_str()) {
            return Err(format!("after window 2 closed the popover is for window {slot} (want {three}), its view in {view:?}"));
        }
        Ok(format!("the popover stayed for window {three} and its view moved there from the closing window"))
    }

    fn mw_chrome2(&self, a1: u32, b2: u32) -> Result<String, String> {
        let (row, passed, _) = self.mw_invoke("chrome-2", "ok")?;
        if !row || passed == 0 {
            return Err(format!("a plain add_bookmark from chrome-2: row {row}, passed {passed}"));
        }
        let other = self.mw_read("chrome-2", &format!("window.__TAURI_INTERNALS__.invoke('close_tab', {{ id: {a1} }}).then(() => 'closed', e => 'refused: ' + e)"))?;
        sleep(Duration::from_millis(300));
        let a1_open = self.sl_tab(a1).is_some();
        let own = self.mw_read("chrome-2", &format!("window.__TAURI_INTERNALS__.invoke('close_tab', {{ id: {b2} }}).then(() => 'closed', e => 'refused: ' + e)"))?;
        let b2_gone = wait(|| self.sl_tab(b2).is_none());
        if !other.starts_with("refused") || !a1_open || own != "closed" || !b2_gone {
            return Err(format!("close_tab of window 1's tab from chrome-2: {other:?} (still open {a1_open}); of its own tab: {own:?} (gone {b2_gone})"));
        }
        Ok(format!("add_bookmark passed the guard; close_tab({a1}) from chrome-2: {other}; close_tab({b2}), its own: closed"))
    }

    /// A raw hidden window with a webview called `chrome` on Iron's UI, never registered.
    fn mw_raw(&self, win: &str, chrome: &str) -> Result<(), String> {
        let w = WindowBuilder::new(&self.app, win).title("Iron test").inner_size(800.0, 600.0).visible(false).focused(false).build().map_err(|e| e.to_string())?;
        let origins = ipc_guard::app_origins(&self.app);
        let before = RAW_LOADED.load(Ordering::SeqCst);
        let b = WebviewBuilder::new(chrome, WebviewUrl::App("index.html".into()))
            .on_navigation(move |u| ipc_guard::is_app_origin(u, &origins))
            .on_new_window(|_, _| NewWindowResponse::Deny)
            .on_permission_request(|_, _| tauri::webview::PermissionResponse::Deny)
            .on_page_load(|_, p| {
                if matches!(p.event(), PageLoadEvent::Finished) {
                    RAW_LOADED.fetch_add(1, Ordering::SeqCst);
                }
            });
        w.add_child(b, LogicalPosition::new(0.0, 0.0), LogicalSize::new(800.0, 600.0)).map_err(|e| e.to_string())?;
        if !wait(|| RAW_LOADED.load(Ordering::SeqCst) > before) {
            return Err(format!("{chrome} did not load"));
        }
        sleep(Duration::from_millis(1500));
        Ok(())
    }

    fn mw_quiet(&self) {
        let sum = || ipc_guard::PASSED.load(Ordering::SeqCst) + ipc_guard::DENIED.load(Ordering::SeqCst);
        let mut last = (sum(), Instant::now());
        while last.1.elapsed() < Duration::from_millis(1200) {
            sleep(Duration::from_millis(100));
            if sum() != last.0 {
                last = (sum(), Instant::now());
            }
        }
    }

    /// Call `add_bookmark` from webview `label`: did the row arrive, and how did the guard counters move?
    fn mw_invoke(&self, label: &str, k: &str) -> Result<(bool, usize, usize), String> {
        self.mw_quiet();
        let (p0, d0) = (ipc_guard::PASSED.load(Ordering::SeqCst), ipc_guard::DENIED.load(Ordering::SeqCst));
        let url = format!("http://127.0.0.1:1/mw-{k}");
        let v = self.app.get_webview(label).ok_or("no such webview")?;
        v.eval(format!("window.__TAURI_INTERNALS__.invoke('add_bookmark', {{ url: '{url}', title: 'mw' }}).catch(() => {{}})")).map_err(|e| e.to_string())?;
        let db = self.app.state::<crate::db::Db>();
        let find = || db.run(crate::bookmarks::list).unwrap_or_default().into_iter().find(|b| b.url == url);
        wait_for(Duration::from_secs(4), || find().is_some() || ipc_guard::DENIED.load(Ordering::SeqCst) > d0);
        sleep(Duration::from_millis(500));
        let row = find();
        if let Some(b) = &row {
            let id = b.id;
            let _ = db.run(|c| crate::bookmarks::remove(c, id));
        }
        Ok((row.is_some(), ipc_guard::PASSED.load(Ordering::SeqCst) - p0, ipc_guard::DENIED.load(Ordering::SeqCst) - d0))
    }

    fn mw_bad_labels(&self) -> Result<String, String> {
        let out = (|| {
            self.mw_raw("mwx-3", "chrome-3")?;
            let (row3, p3, d3) = self.mw_invoke("chrome-3", "c3")?;
            self.mw_raw("mwx-9", "chrome-9")?;
            let (row9, p9, d9) = self.mw_invoke("chrome-9", "c9")?;
            if row3 || p3 != 0 || d3 == 0 || row9 || p9 != 0 || d9 != 0 {
                return Err(format!("chrome-3 (listed, not registered): row {row3}, passed {p3}, denied {d3} (want no row, 0, >=1); chrome-9 (not listed): row {row9}, passed {p9}, denied {d9} (want none: the ACL refuses first)"));
            }
            Ok(format!("chrome-3: no row, guard denied {d3}; chrome-9: no row, nothing reached the guard"))
        })();
        for w in ["mwx-3", "mwx-9"] {
            if let Some(w) = self.app.get_window(w) {
                let _ = w.destroy();
            }
        }
        sleep(Duration::from_millis(300));
        out
    }

    fn mw_tab_acl(&self) -> Result<String, String> {
        let victim = self.mw_tab_in("mwv", 1)?;
        let tab = self.mw_tab_in("mwacl0", 2)?;
        let n0 = tabs::snapshot_win(&self.app, 2).tabs.len();
        tabs::navigate(&self.app, tab, Url::parse(&self.fx.url("127.0.0.1", &format!("/attack?n=mwacl&victim={victim}"))).unwrap())?;
        if !wait(|| self.fx.report("mwacl").is_some()) {
            return Err("the attack page in window 2 never reported".into());
        }
        let rep = self.fx.report("mwacl").unwrap();
        let in_win = self.app.get_webview(&format!("tab-{tab}")).map(|v| v.window().label().to_string());
        let r = all_denied(&rep);
        let n1 = tabs::snapshot_win(&self.app, 2).tabs.len();
        let _ = (tabs::close(&self.app, tab), tabs::close(&self.app, victim));
        let msg = r?;
        if in_win.as_deref() != Some("win-2") || n1 != n0 {
            return Err(format!("tab view in {in_win:?}, window 2 tabs {n0} -> {n1}"));
        }
        Ok(format!("tab in {in_win:?}: {msg}; window 2 still has {n1} tabs"))
    }

    /// Main thread: a left press and release at window point `p` of window `slot`, through Iron's real event
    /// monitor only (the view never gets it). The window's content height, for points from the top.
    fn mw_press(&self, slot: u8, p: impl Fn(f64) -> NSPoint + Send + 'static) -> Result<(), String> {
        let win = crate::wins::window(&self.app, slot).ok_or("no window")?;
        let ptr = win.ns_window().map_err(|e| e.to_string())? as usize;
        self.on_main(move || -> Result<(), String> {
            // SAFETY: the live NSWindow of an open Iron window, on the main thread.
            let w: &objc2_app_kit::NSWindow = unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
            let h = w.contentView().ok_or("no content view")?.frame().size.height;
            let at = p(h);
            let ts = objc2_foundation::NSProcessInfo::processInfo().systemUptime();
            for (ty, pressure) in [(NSEventType::LeftMouseDown, 1.0), (NSEventType::LeftMouseUp, 0.0)] {
                let e = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(ty, at, NSEventModifierFlags::empty(), ts, w.windowNumber(), None, 0, 1, pressure).ok_or("no event")?;
                crate::mac::test_monitor(&e);
            }
            Ok(())
        })?
    }

    /// Main thread: the window point at (100, 100) of tab `id`'s view.
    fn mw_tab_point(&self, id: u32) -> Result<NSPoint, String> {
        let v = self.app.get_webview(&format!("tab-{id}")).ok_or("no view")?;
        let (tx, rx) = std::sync::mpsc::channel();
        v.with_webview(move |pw| {
            // SAFETY: the tab's live WKWebView, on the main thread.
            let p = unsafe { pw.inner().cast::<NSView>().as_ref() }.map(|view| view.convertPoint_toView(NSPoint::new(100.0, 100.0), None));
            let _ = tx.send(p.map(|p| (p.x, p.y)));
        })
        .map_err(|e| e.to_string())?;
        let (x, y) = rx.recv_timeout(Duration::from_secs(3)).map_err(|_| "no answer")?.ok_or("no view")?;
        Ok(NSPoint::new(x, y))
    }

    fn mw_click(&self, b: u32) -> Result<String, String> {
        tabs::switch(&self.app, b)?;
        wait(|| tabs::active_in(&self.app, 2) == Some(b));
        sleep(Duration::from_millis(500));
        let out = (|| {
            // Window 1 in front: a page click in window 2 credits no tab (not window 1's, not its own).
            let a1 = tabs::active_in(&self.app, 1).ok_or("no tab in window 1")?;
            let (act1, actb) = (tabs::act_of(&self.app, a1), tabs::act_of(&self.app, b));
            let at = self.mw_tab_point(b)?;
            self.mw_press(2, move |_| at)?;
            sleep(Duration::from_millis(200));
            if tabs::act_of(&self.app, a1) != act1 || tabs::act_of(&self.app, b) != actb {
                return Err("with window 1 in front, a page click in window 2 credited a tab".into());
            }
            self.mw_focus(2)?;
            let g0 = crate::mac::GESTURES_COUNTED.load(Ordering::SeqCst);
            // The tab strip of chrome-2: 300 pt in, 40 pt down from the top (above every tab view).
            self.mw_press(2, |h| NSPoint::new(300.0, h - 40.0))?;
            let g1 = crate::mac::GESTURES_COUNTED.load(Ordering::SeqCst);
            // Window 2's page: a real gesture there (the line's own positive control).
            let at = self.mw_tab_point(b)?;
            self.mw_press(2, move |_| at)?;
            let g2 = crate::mac::GESTURES_COUNTED.load(Ordering::SeqCst);
            let credited = tabs::act_of(&self.app, b) != actb;
            if g1 != g0 || g2 != g1 + 1 || !credited {
                return Err(format!("gestures counted: chrome-2 click +{}, page click in window 2 +{} (want +0 and +1); window 2's tab credited {credited}", g1 - g0, g2 - g1));
            }
            Ok("window 1 in front: a page click in window 2 credits nothing; window 2 in front: chrome-2 click +0 gestures, its page click +1 and credits its tab".to_string())
        })();
        let _ = self.mw_focus(1);
        out
    }

    fn mw_bar(&self, a1: u32) -> Result<String, String> {
        if tabs::win_of(&self.app, a1) != Some(1) {
            return Err(format!("the bar's tab {a1} is in window {:?}, not 1", tabs::win_of(&self.app, a1)));
        }
        let url = self.fx.url("127.0.0.1", "/cart?token=secret");
        // The usual test question, bound to window 1's tab.
        let bind = confirm::Binding { tab: a1, ..test_bind(&Url::parse(&url).unwrap()) };
        let (tx, rx) = channel();
        {
            let (app, req, seen) = (self.app.clone(), confirm::Request { bind: bind.clone(), ..test_req(&Url::parse(&url).unwrap(), confirm::Kind::Once, false) }, agent::stops());
            thread::spawn(move || {
                let _ = tx.send(confirm::ask_within(&app, req, seen, Duration::from_secs(60)));
            });
        }
        let (id, b, _, shown) = self.shown()?;
        self.armed(shown);
        let (ax, ay) = mid(&b, "allow");
        let mut bad = vec![];
        confirm::mouse(true, Some((2, (ax, ay))));
        confirm::mouse(false, Some((2, (ax, ay))));
        if !confirm::is_open(id) {
            bad.push("a press and release on Allow's spot in chrome-2 answered".to_string());
        }
        confirm::mouse(true, Some((2, (ax, ay))));
        confirm::mouse(false, Some((1, (ax, ay))));
        if !confirm::is_open(id) {
            bad.push("pressed in chrome-2, released on Allow in chrome-1: answered".to_string());
        }
        let deny = self.mw_read("chrome-2", &format!("window.__TAURI_INTERNALS__.invoke('agent_answer', {{ id: {id}, choice: 'deny' }}).then(() => 'ok', e => 'refused: ' + e)"))?;
        if !deny.starts_with("refused") || !confirm::is_open(id) {
            bad.push(format!("agent_answer deny from chrome-2: {deny:?}, open {}", confirm::is_open(id)));
        }
        // The good case: window 1's own press and release on Allow.
        click_at(ax, ay);
        let spent = rx.recv_timeout(Duration::from_secs(2)).map_err(|e| format!("tool thread: {e}")).and_then(|r: Asked| r.map_err(|e| format!("asked: {e}"))).and_then(|p| p.spend(&self.app, &bind).map_err(|e| format!("spend: {e}")));
        if spent.is_err() {
            bad.push(format!("window 1's click on Allow: {spent:?}"));
        }
        confirm::deny_all();
        if bad.is_empty() {
            Ok(format!("bar {id} stayed open through chrome-2's press, a cross-window drag and chrome-2's deny ({deny}); chrome-1's click allowed it"))
        } else {
            Err(bad.join("; "))
        }
    }

    fn mw_claude(&self, a1: u32) -> Result<String, String> {
        use crate::claude::{self, Event};
        let fake = self.fake();
        std::fs::create_dir_all(fake.parent().unwrap()).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&fake);
        std::os::unix::fs::symlink(std::env::current_exe().map_err(|e| e.to_string())?, &fake).map_err(|e| e.to_string())?;
        *claude::test::BIN.lock().unwrap() = Some(fake.clone());
        let out = (|| {
            tabs::switch(&self.app, a1)?;
            wait(|| tabs::active_id(&self.app) == Some(a1));
            sleep(Duration::from_millis(300));
            let ev = self.claude_start(a1, "What does this page say?", "hang")?;
            wait(|| !ev.lock().unwrap().is_empty());
            // Window 2 comes to the front: a1 is still shown in window 1.
            self.mw_focus(2)?;
            sleep(Duration::from_millis(1500));
            let alive = claude::test::busy() && !ev.lock().unwrap().iter().any(|e| matches!(e, Event::Error(_) | Event::Done));
            self.mw_focus(1)?;
            // Control: a switch away in window 1 itself stops it.
            let other = self.mw_tab_in("mwcl2", 1)?;
            tabs::switch(&self.app, other)?;
            let end = self.claude_end(&ev)?;
            let _ = tabs::close(&self.app, other);
            let stopped = matches!(end.last(), Some(Event::Error(e)) if e == claude::CHANGED);
            if alive && stopped {
                Ok("the answer for window 1's tab ran on with window 2 in front; a switch in window 1 stopped it".to_string())
            } else {
                Err(format!("alive with window 2 in front {alive}; after a switch in window 1: {:?}", end.last()))
            }
        })();
        *claude::test::BIN.lock().unwrap() = None;
        out
    }

    fn mw_close2(&self, a1: u32) -> Result<String, String> {
        let w2: Vec<tabs::Tab> = tabs::snapshot_win(&self.app, 2).tabs;
        let pages = w2.iter().filter(|t| !t.home && t.url.starts_with("http")).count();
        let w1: Vec<u32> = tabs::snapshot_win(&self.app, 1).tabs.iter().map(|t| t.id).collect();
        let closed0 = tabs::closed_len(&self.app);
        self.mw_focus(2)?;
        // The registry closes first: a chrome whose window is closing gets nothing (checked on its own,
        // then put back for the real close).
        ipc_guard::unregister(2);
        let (row, passed, denied) = self.mw_invoke("chrome-2", "closing")?;
        ipc_guard::register(2);
        // The red button's path: CloseRequested, then wins::close (main.rs).
        crate::wins::window(&self.app, 2).ok_or("no window 2")?.close().map_err(|e| e.to_string())?;
        let gone = wait(|| crate::wins::window(&self.app, 2).is_none() && tabs::snapshot_win(&self.app, 2).tabs.is_empty());
        sleep(Duration::from_millis(500));
        let left: Vec<u32> = tabs::snapshot_win(&self.app, 1).tabs.iter().map(|t| t.id).collect();
        let any_w2 = tabs::snapshot(&self.app).tabs.iter().any(|t| w2.iter().any(|x| x.id == t.id));
        let closed = tabs::closed_len(&self.app) - closed0;
        let key = crate::wins::key();
        if row || passed != 0 || denied == 0 || !gone || any_w2 || left != w1 || !left.contains(&a1) || closed != pages || key != 1 || ipc_guard::is_built(2) {
            return Err(format!("closing chrome-2: row {row}, passed {passed}, denied {denied}; window gone {gone}, a window 2 tab left {any_w2}; window 1 {w1:?} -> {left:?}; closed stack +{closed} (want +{pages}); KEY {key}; chrome-2 registered {}", ipc_guard::is_built(2)));
        }
        Ok(format!("chrome-2 refused once its close began (denied {denied}); {} tabs went with window 2, closed stack +{closed}; window 1 kept {left:?}; KEY 1", w2.len()))
    }

    fn mw_close1(&self) -> Result<String, String> {
        use crate::overlay::{Kind, Spec};
        let spec = || Spec { kind: Kind::Note, left: 100.0, top: 100.0, arrow: 10.0, tab: None, pair: None, pick: None, save: None, note: Some("multiwin".into()) };
        // The popover view is made in window 1 first, so the close has to move it.
        crate::overlay::show(&self.app, spec(), 1)?;
        if wait_for(Duration::from_secs(15), crate::overlay::is_on).is_none() {
            crate::overlay::hide(&self.app);
            return Err("the popover did not show in window 1".into());
        }
        crate::overlay::hide(&self.app);
        let slot = self.mw_open()?;
        let b = self.mw_tab_in("mwc1", slot)?;
        // A popover for the new window: window 1's chrome cannot put it away.
        crate::overlay::show(&self.app, spec(), slot)?;
        if wait_for(Duration::from_secs(15), crate::overlay::is_on).is_none() {
            crate::overlay::hide(&self.app);
            return Err(format!("the popover did not show in window {slot}"));
        }
        let hid = self.mw_read(ipc_guard::CHROME, "window.__TAURI_INTERNALS__.invoke('overlay_hide').then(() => 'ok', e => 'refused: ' + e)")?;
        sleep(Duration::from_millis(300));
        let kept = crate::overlay::is_on();
        crate::overlay::hide(&self.app);
        if !kept {
            return Err(format!("chrome-1's overlay_hide ({hid}) put away window {slot}'s popover"));
        }
        crate::wins::window(&self.app, 1).ok_or("no window 1")?.close().map_err(|e| e.to_string())?;
        if !wait(|| self.app.get_window("main").is_none() && !ipc_guard::is_built(1)) {
            return Err("window 1 did not close".into());
        }
        let key = crate::wins::key();
        let ov_win = self.app.get_webview(ipc_guard::OVERLAY).map(|v| v.window().label().to_string());
        // A click on chrome-2 and one on its page, through the real monitor.
        self.mw_press(slot, |h| NSPoint::new(300.0, h - 40.0))?;
        let at = self.mw_tab_point(b)?;
        self.mw_press(slot, move |_| at)?;
        crate::overlay::show(&self.app, spec(), slot)?;
        let on = wait_for(Duration::from_secs(15), crate::overlay::is_on).is_some();
        let ov_now = self.app.get_webview(ipc_guard::OVERLAY).map(|v| v.window().label().to_string());
        crate::overlay::hide(&self.app);
        let listed = self.mw_read(&ipc_guard::chrome_label(slot), "window.__TAURI_INTERNALS__.invoke('list_tabs').then(s => s.tabs.length)")?;
        let want = format!("win-{slot}");
        if key != slot || ov_win.as_deref() != Some(want.as_str()) || !on || ov_now.as_deref() != Some(want.as_str()) || listed == "0" || listed.starts_with("ERR") {
            return Err(format!("KEY {key}; popover view after the close in {ov_win:?}; shown {on} in {ov_now:?}; chrome-{slot} list_tabs {listed:?}"));
        }
        Ok(format!("chrome-1's overlay_hide left window {slot}'s popover; window 1 closed; KEY {key}; the parked popover moved to {want} and showed there; chrome-{slot} still lists {listed} tabs"))
    }

    /// The tab's WKWebView pointer (the same object after a move) and the window label it sits in.
    fn mw_view(&self, id: u32) -> Result<(usize, String), String> {
        let v = self.app.get_webview(&format!("tab-{id}")).ok_or("no view")?;
        let win = v.window().label().to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        v.with_webview(move |pw| {
            let _ = tx.send(pw.inner() as usize);
        })
        .map_err(|e| e.to_string())?;
        Ok((rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "no view pointer")?, win))
    }

    /// Every window slot in use.
    fn mw_slots(&self) -> Vec<u8> {
        (1..=8).filter(|&s| ipc_guard::is_built(s)).collect()
    }

    fn mw_move(&self, a1: u32) -> Result<(String, (u32, u8)), String> {
        let m = self.mw_tab_in("mvA", 1)?;
        let label = format!("tab-{m}");
        let next = self.mw_url("mvB");
        self.private_eval(&label, &format!("(location.href = '{next}', 'ok')"))?;
        if !wait(|| self.sl_tab(m).is_some_and(|t| t.loaded && t.url.contains("mvB"))) {
            return Err("the second page did not load".into());
        }
        self.private_eval(&label, "(window.__mvmark = 'kept', 'ok')")?;
        tabs::switch(&self.app, m)?;
        let order: Vec<u32> = tabs::snapshot_win(&self.app, 1).tabs.iter().map(|t| t.id).collect();
        let at = order.iter().position(|&t| t == m).ok_or("m not in window 1")?;
        let rest: Vec<u32> = order.iter().copied().filter(|&t| t != m).collect();
        let neighbour = rest[at.min(rest.len() - 1)];
        let (ptr0, win0) = self.mw_view(m)?;
        let before = self.mw_slots();
        let loaded = CHROME_LOADED.load(Ordering::SeqCst);
        // The Tabs menu's own path (the front window's tab; KEY is window 1).
        crate::menu::run(&self.app, crate::menu::MOVE_TAB_WINDOW)?;
        let new: Vec<u8> = self.mw_slots().into_iter().filter(|s| !before.contains(s)).collect();
        let [slot] = new[..] else { return Err(format!("windows before {before:?}, after {:?}", self.mw_slots())) };
        if !wait(|| CHROME_LOADED.load(Ordering::SeqCst) > loaded) {
            return Err(format!("chrome-{slot} did not load"));
        }
        sleep(Duration::from_millis(1500));
        let (ptr1, win1) = self.mw_view(m)?;
        let mark = self.private_eval(&label, "String(window.__mvmark)")?;
        let in_slot = tabs::win_of(&self.app, m);
        let w1_active = tabs::active_in(&self.app, 1);
        let w1_has = tabs::snapshot_win(&self.app, 1).tabs.iter().any(|t| t.id == m);
        let listed = self.mw_read(&ipc_guard::chrome_label(slot), "window.__TAURI_INTERNALS__.invoke('list_tabs').then(s => s.tabs.map(t => t.id).join(','))")?;
        self.private_eval(&label, "(history.back(), 'ok')")?;
        let back = wait(|| self.sl_tab(m).is_some_and(|t| t.loaded && t.url.contains("mvA")));
        let want = format!("win-{slot}");
        if ptr0 != ptr1 || win1 != want || mark != "kept" || in_slot != Some(slot) || w1_active != Some(neighbour) || w1_has || listed != m.to_string() || !back || crate::wins::key() != 1 {
            let _ = tabs::close(&self.app, m);
            return Err(format!("view {ptr0:#x} in {win0} -> {ptr1:#x} in {win1} (want {want}); page mark {mark:?}; tab in {in_slot:?}; window 1 active {w1_active:?} (want {neighbour}, a1 {a1}), still lists it {w1_has}; chrome-{slot} lists {listed:?}; back to mvA {back}; KEY {}", crate::wins::key()));
        }
        Ok((format!("same view {ptr1:#x} now in {win1}, page mark kept, back went to mvA; window 1 shows {neighbour}; chrome-{slot} lists only {m}; KEY stayed 1 (hidden run)"), (m, slot)))
    }

    fn mw_move_empty(&self, m: u32, from: u8) -> Result<String, String> {
        let (ptr0, _) = self.mw_view(m)?;
        let to = tabs::move_to_new_window(&self.app, m)?;
        let gone = wait(|| crate::wins::window(&self.app, from).is_none() && !ipc_guard::is_built(from));
        let (ptr1, win1) = self.mw_view(m)?;
        let in_slot = tabs::win_of(&self.app, m);
        let alive = self.sl_tab(m).is_some();
        // Clean up: the moved tab's window goes, so the later lines see windows 1 and 2 only.
        crate::wins::close(&self.app, to);
        let closed = wait(|| crate::wins::window(&self.app, to).is_none() && tabs::snapshot_win(&self.app, to).tabs.is_empty());
        if !gone || ptr0 != ptr1 || in_slot != Some(to) || !alive || win1 != format!("win-{to}") || !closed {
            return Err(format!("window {from} gone {gone}; view {ptr0:#x} -> {ptr1:#x} in {win1}; tab in {in_slot:?} (want {to}), still open {alive}; cleanup closed {closed}"));
        }
        Ok(format!("window {from} closed once its only tab moved to window {to}; same view {ptr1:#x}"))
    }

    fn mw_move_refused(&self) -> Result<String, String> {
        let shared = self.mw_tab_in("mvS", 1)?;
        let sealed = self.mw_tab_in("mvP", 1)?;
        let out = (|| {
            tabs::share(&self.app, shared, true)?;
            let (app, id) = (self.app.clone(), sealed);
            self.on_main(move || tabs::seal_for_test(&app, id))?;
            let before = self.mw_slots();
            let a = tabs::move_to_new_window(&self.app, shared);
            let b = tabs::move_to_new_window(&self.app, sealed);
            sleep(Duration::from_millis(500));
            let after = self.mw_slots();
            let stayed = [shared, sealed].iter().all(|&t| tabs::win_of(&self.app, t) == Some(1));
            let menu_on = [shared, sealed].map(|t| tabs::can_move(&self.app, t));
            let ok = a.as_ref().err().map(String::as_str) == Some(tabs::MOVE_SHARED) && b.as_ref().err().map(String::as_str) == Some(tabs::MOVE_REFUSED);
            // Whatever a broken check built is put away again.
            for s in after.iter().filter(|s| !before.contains(s)) {
                crate::wins::close(&self.app, *s);
            }
            if !ok || before != after || !stayed || menu_on != [false, false] {
                return Err(format!("shared: {a:?}; sealed: {b:?}; windows {before:?} -> {after:?}; both still in window 1 {stayed}; menu item on {menu_on:?}"));
            }
            Ok(format!("shared: {a:?}; sealed: {b:?}; no window built; the tab menu item is off for both"))
        })();
        let _ = tabs::share(&self.app, shared, false);
        let _ = tabs::close(&self.app, shared);
        let _ = tabs::close(&self.app, sealed);
        out
    }

    fn mw_move_wake(&self) -> Result<String, String> {
        let t = self.mw_tab_in("mvW", 1)?;
        tabs::switch(&self.app, tabs::snapshot_win(&self.app, 1).tabs.iter().find(|x| x.id != t && !x.home).map(|x| x.id).ok_or("no other tab")?)?;
        tabs::SLEEP_MIN_ID.store(t, Ordering::SeqCst);
        // Memory pressure: no idle wait (IRON's idle time is minutes outside the sleep lines).
        let n = crate::sleep::round_for_tests(&self.app, true);
        let slept = n == 1 && self.sl_tab(t).is_some_and(|x| x.asleep && x.lazy);
        tabs::SLEEP_MIN_ID.store(0, Ordering::SeqCst);
        if !slept {
            let _ = tabs::close(&self.app, t);
            return Err(format!("the tab did not sleep (round slept {n})"));
        }
        let before = self.mw_slots();
        tabs::FORCE_WAKE.store(1, Ordering::SeqCst);
        let r = tabs::move_to_new_window(&self.app, t);
        tabs::FORCE_WAKE.store(0, Ordering::SeqCst);
        sleep(Duration::from_millis(500));
        let new: Vec<u8> = self.mw_slots().into_iter().filter(|s| !before.contains(s)).collect();
        let tab = self.sl_tab(t);
        let in_slot = tabs::win_of(&self.app, t);
        for s in &new {
            crate::wins::close(&self.app, *s);
        }
        let _ = tabs::close(&self.app, t);
        let cleaned = wait(|| new.iter().all(|&s| crate::wins::window(&self.app, s).is_none()));
        match (&r, &new[..]) {
            (Ok(to), [s]) if to == s && tab.is_some() && in_slot == Some(*s) && cleaned => Ok(format!("the wake failed on the move (forced); window {to} was kept and the tab is still open in it")),
            _ => Err(format!("move {r:?}; new windows {new:?}; tab open {} in {in_slot:?}; cleanup {cleaned}", tab.is_some())),
        }
    }

    /// The IRON_SECOND_WINDOW prelude: window 2 with one page tab, hidden, KEY left on window 1.
    pub(super) fn mw_second_window(&self) -> Result<String, String> {
        // Window 1 gets its first tab first (as a real start does), so tab 1 stays in window 1: older
        // lines bind questions to tab id 1 and expect them in window 1.
        if tabs::snapshot_win(&self.app, 1).tabs.is_empty() {
            tabs::open_home_in(&self.app, 1)?;
        }
        let slot = self.mw_open()?;
        let t = self.mw_tab_in("second", slot)?;
        let key = crate::wins::key();
        let mine = tabs::snapshot_win(&self.app, slot).tabs.iter().any(|x| x.id == t);
        if key != 1 || !mine || tabs::win_of(&self.app, t) != Some(slot) {
            return Err(format!("window {slot}, tab {t} in it {mine}; KEY {key}"));
        }
        Ok(format!("window {slot} with tab {t}; KEY 1; windows {:?}", self.mw_slots()))
    }

    /// Window `slot`'s inner size in points.
    fn mw_inner(&self, slot: u8) -> Result<(f64, f64), String> {
        let w = crate::wins::window(&self.app, slot).ok_or("no window")?;
        let s = w.inner_size().map_err(|e| e.to_string())?.to_logical::<f64>(w.scale_factor().map_err(|e| e.to_string())?);
        Ok((s.width.round(), s.height.round()))
    }

    fn mw_resize(&self, b: u32) -> Result<String, String> {
        tabs::share(&self.app, b, true)?;
        let out = (|| {
            let (w1, w2) = (self.mw_inner(1)?, self.mw_inner(2)?);
            let seen = crate::agent::mark(0);
            let call = |w: f64, h: f64| crate::agent_tools::call("resize_window", Some(&serde_json::json!({"width": w, "height": h, "tabId": b})), seen);
            let want = if w2 == (820.0, 560.0) { (840.0, 580.0) } else { (820.0, 560.0) };
            let r = call(want.0, want.1);
            let (n1, n2) = (self.mw_inner(1)?, self.mw_inner(2)?);
            let _ = call(w2.0, w2.1);
            if r.error || n2 != want || n1 != w1 {
                return Err(format!("{}; window 2 {w2:?} -> {n2:?} (want {want:?}); window 1 {w1:?} -> {n1:?}", r.text));
            }
            Ok(format!("window 2 {w2:?} -> {n2:?}; window 1 stayed {n1:?}"))
        })();
        let _ = tabs::share(&self.app, b, false);
        out
    }

    fn mw_move_fail(&self) -> Result<String, String> {
        let m = self.mw_tab_in("mvF", 1)?;
        tabs::switch(&self.app, m)?;
        let (ptr0, _) = self.mw_view(m)?;
        let before = self.mw_slots();
        tabs::MOVE_FAIL.store(true, Ordering::SeqCst);
        let r = tabs::move_to_new_window(&self.app, m);
        tabs::MOVE_FAIL.store(false, Ordering::SeqCst);
        let gone = wait(|| self.mw_slots() == before);
        let (ptr1, win1) = self.mw_view(m)?;
        let (in_slot, active) = (tabs::win_of(&self.app, m), tabs::active_in(&self.app, 1));
        let _ = tabs::close(&self.app, m);
        let want = crate::wins::window_label(1);
        if r.is_ok() || !gone || ptr0 != ptr1 || win1 != want || in_slot != Some(1) || active != Some(m) {
            return Err(format!("move {r:?}; windows back to {before:?} {gone}; view {ptr0:#x} -> {ptr1:#x} in {win1} (want {want}); tab in {in_slot:?}, window 1 active {active:?} (want {m})"));
        }
        Ok(format!("move refused ({}); same view {ptr1:#x} in {win1}, active in window 1; windows {before:?}", r.unwrap_err()))
    }

    fn mw_move_bar(&self) -> Result<String, String> {
        let m = self.mw_tab_in("mvQ", 1)?;
        tabs::switch(&self.app, m)?;
        let url = self.mw_url("mvQ");
        let mut req = test_req(&url, crate::confirm::Kind::Once, false);
        req.bind.tab = m;
        let (tx, rx) = std::sync::mpsc::channel();
        let (app, seen) = (self.app.clone(), agent::stops());
        std::thread::spawn(move || {
            let _ = tx.send(crate::confirm::ask_within(&app, req, seen, Duration::from_secs(8)).map(|_| ()));
        });
        let asked = wait(|| crate::confirm::head_id().is_some());
        let before = self.mw_slots();
        let to = tabs::move_to_new_window(&self.app, m);
        let got = rx.recv_timeout(Duration::from_secs(12)).map_err(|e| e.to_string())?;
        crate::confirm::deny_all();
        for s in self.mw_slots().into_iter().filter(|s| !before.contains(s)) {
            crate::wins::close(&self.app, s);
        }
        let cleaned = wait(|| self.mw_slots() == before && self.sl_tab(m).is_none());
        if !asked || to.is_err() || got != Err(crate::confirm::TAB_MOVED) || !cleaned {
            return Err(format!("bar raised {asked}; move {to:?}; the question got {got:?} (want {:?}); cleanup {cleaned}", crate::confirm::TAB_MOVED));
        }
        Ok(format!("the bar for tab {m} was answered {:?} when it moved to window {}", crate::confirm::TAB_MOVED, to.unwrap_or_default()))
    }
}
