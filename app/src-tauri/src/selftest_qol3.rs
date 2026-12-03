// IRON_ONLY_QOL3: View Source, the Web Inspector switch, Picture in Picture, tab drag auto scroll and
// Cmd/middle click on a link (menu.rs, mac/devtools.rs, mac/pagemenu.rs, tabs.rs, App.svelte).
// Hidden: no menu is popped and no window shown. Page menu items are built into an NSMenu that is never
// shown and chosen by sending their action (as the QoL 2 lines do). Clicks are native events sent to the
// tab's own view. Pages are the selftest's own fixtures; the one video is muted.
use super::*;
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSView};

impl Run {
    pub(super) fn qol3_group(&mut self) {
        let r = self.qol3_menus();
        self.report("menus: View Page Source (Cmd+Alt+U), Inspect (Cmd+Alt+I, enabled), Developer Tools and Picture in Picture items exist; the table matches STUDY.md", r);
        let r = self.qol3_source();
        self.report("view source: a new tab right after the page shows the markup as text (a script and an image tag stay text, no element made), under a no-script policy; nothing is kept for Reopen; a home tab refuses", r);
        let r = self.qol3_source_menu();
        self.report("view source: the page menu item sits after a separator, opens the source only for the shown tab", r);
        let r = self.qol3_inspectable();
        self.report("developer tools: isInspectable is off by default, on for every tab (old and new) after the toggle, off again after", r);
        let r = self.qol3_pip();
        self.report("picture in picture: the View menu's script answers without error ('unsupported' on a video with no media, 'none' with no video); entry itself is a SKIP", r);
        let r = self.qol3_video_menu();
        self.report("picture in picture: a real page menu over a bare video has WebKit's own item; under a transparent layer Iron adds its own one at the top; no video, neither", r);
        let r = self.qol3_drag();
        self.report("tab strip: a drag at the right edge scrolls it, at the left edge scrolls back, over the pinned group does nothing, and a drag end stops it", r);
        let r = self.qol3_synthetic();
        self.report("links: a script's own click on a link, made while Ali Cmd+presses a plain layer, opens nothing new (the action carries no Cmd)", r);
        let r = self.qol3_clicks();
        self.report("links: Cmd+click and middle click open a tab behind the page, Cmd+Shift+click one in front, a plain click and a stale press navigate in place", r);
        println!("NEEDS ALI View > View Page Source (Cmd+Alt+U) and right-click a page > View Page Source show the page as text. View > Developer Tools, then Cmd+Alt+I names Safari's Develop menu, and Safari lists Iron's tabs. Play a video on a real site: right-click it for Enter Picture in Picture (WebKit's own item), and View > Picture in Picture. Drag a tab to either edge of a long tab strip: it scrolls. Cmd+click, Cmd+Shift+click and middle click a link.");
    }

    /// The dragged tab's view of the strip: a script that runs in the chrome.
    fn qol3_chrome_num(&self, expr: &str) -> f64 {
        self.chrome_read(expr).ok().and_then(|s| s.parse().ok()).unwrap_or(-1.0)
    }

    fn qol3_menus(&self) -> Result<String, String> {
        self.menu_table()?;
        let menu = self.app.menu().ok_or("no menu set")?;
        let subs: Vec<_> = menu.items().map_err(|e| e.to_string())?.into_iter().filter_map(|k| k.as_submenu().cloned()).collect();
        let item = |id: &str| subs.iter().find_map(|m| m.get(id));
        for id in ["view_source", "inspect", crate::menu::DEV_TOOLS, crate::menu::PIP_PAGE] {
            let it = item(id).ok_or_else(|| format!("no menu item {id}"))?;
            if !it.as_menuitem().is_some_and(|m| m.is_enabled().unwrap_or(false)) && !it.as_check_menuitem().is_some_and(|m| m.is_enabled().unwrap_or(false)) {
                return Err(format!("{id} is disabled"));
            }
        }
        if crate::menu::check_item(&self.app, crate::menu::DEV_TOOLS).is_none_or(|c| c.is_checked().unwrap_or(true)) {
            return Err("Developer Tools is not an unchecked check item at the start".into());
        }
        Ok("4 items, all enabled; Developer Tools starts unchecked".into())
    }

    pub(super) fn qol3_new_after(&self, opener: u32, before: &[u32]) -> Result<u32, String> {
        if !wait(|| tabs::snapshot(&self.app).tabs.len() == before.len() + 1) {
            return Err("no new tab".into());
        }
        let s = tabs::snapshot(&self.app);
        let order: Vec<u32> = s.tabs.iter().map(|t| t.id).collect();
        let new = *order.iter().find(|i| !before.contains(i)).ok_or("no new id")?;
        let at = order.iter().position(|&t| t == opener).ok_or("the opener is gone")?;
        if order.get(at + 1) != Some(&new) {
            return Err(format!("the new tab {new} is not right after {opener}: {order:?}"));
        }
        Ok(new)
    }

    fn qol3_source(&self) -> Result<String, String> {
        let a = self.basics_tab("qol3s", "/qol3src")?;
        let mut made = vec![a];
        let result = (|| {
            tabs::switch(&self.app, a)?;
            if !wait(|| tabs::snapshot(&self.app).active == Some(a)) {
                return Err("the page did not become active".to_string());
            }
            let before: Vec<u32> = tabs::snapshot(&self.app).tabs.iter().map(|t| t.id).collect();
            let closed = tabs::closed_len(&self.app);
            crate::menu::run(&self.app, "view_source")?;
            let new = self.qol3_new_after(a, &before)?;
            made.push(new);
            if !wait(|| tabs::snapshot(&self.app).active == Some(new)) {
                return Err("the source tab did not become active".into());
            }
            if !wait(|| tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == new && t.loaded && t.title.starts_with("view-source: http://127.0.0.1"))) {
                return Err(format!("the source tab has no title: {:?}", tabs::snapshot(&self.app).tabs.iter().find(|t| t.id == new).map(|t| t.title.clone())));
            }
            let read = r#"JSON.stringify({made: document.querySelectorAll('script,img,b,p,a').length, csp: (document.querySelector('meta[http-equiv]') || {}).content || '', text: document.body.innerText, pre: document.querySelectorAll('pre').length})"#;
            let v: serde_json::Value = serde_json::from_str(&self.private_eval(&format!("tab-{new}"), read)?).map_err(|e| e.to_string())?;
            let text = v["text"].as_str().unwrap_or("");
            for want in ["<script>window.__qol3ran=1</script>", "<b>bold</b>", "onerror=\"window.__qol3img=1\"", "<title>qol3 source</title>"] {
                if !text.contains(want) {
                    return Err(format!("the source text lacks {want}: {text:?}"));
                }
            }
            if v["made"] != 0 || v["pre"] != 1 || !v["csp"].as_str().unwrap_or("").contains("default-src 'none'") {
                return Err(format!("the source page made elements or has no policy: {v}"));
            }
            // The page it came from is untouched.
            if tabs::snapshot(&self.app).tabs.iter().find(|t| t.id == a).is_none_or(|t| !t.url.contains("/qol3src")) {
                return Err("the opener changed".into());
            }
            tabs::close(&self.app, new)?;
            made.pop();
            if tabs::closed_len(&self.app) != closed {
                return Err("closing the source tab left an entry for Reopen Closed Tab".into());
            }
            // No page to read: the home tab refuses and opens nothing.
            let home = tabs::open_home(&self.app)?;
            made.push(home);
            let n = tabs::snapshot(&self.app).tabs.len();
            if crate::menu::run(&self.app, "view_source").is_ok() {
                return Err("View Page Source worked on the home screen".into());
            }
            sleep(Duration::from_millis(400));
            if tabs::snapshot(&self.app).tabs.len() != n {
                return Err("the home screen opened a tab".into());
            }
            Ok("the source tab sat right after the page, was active, titled view-source: <address>; 4 markup strings showed as text, 0 elements made, policy default-src 'none'; no Reopen entry; the home screen refused".to_string())
        })();
        for id in made {
            let _ = tabs::close(&self.app, id);
        }
        result
    }

    fn qol3_source_menu(&self) -> Result<String, String> {
        let a = self.basics_tab("qol3m", "/qol3src")?;
        let b = self.basics_tab("qol3o", "/qol3src")?;
        let mut made = vec![a, b];
        let result = (|| {
            tabs::switch(&self.app, b)?;
            if !wait(|| tabs::snapshot(&self.app).active == Some(b)) {
                return Err("tab b did not become active".to_string());
            }
            let (va, vb) = (self.qol2_view(a)?, self.qol2_view(b)?);
            let mk = move |app: &AppHandle, view: usize| {
                let m = Self::qol2_menu(app, view, &[("Back", "WKMenuItemIdentifierGoBack"), ("Reload", "WKMenuItemIdentifierReload")]);
                crate::mac::pagemenu::add_dev_items(app, &m, view);
                m
            };
            // A menu made for the tab that is not shown does nothing when chosen.
            let count = tabs::snapshot(&self.app).tabs.len();
            let app = self.app.clone();
            let (titles, behind) = self.on_main(move || {
                let titles = Self::qol2_titles(&mk(&app, vb));
                (titles, crate::mac::pagemenu::press(&mk(&app, va), "View Page Source"))
            })?;
            if titles != ["Back", "Reload", "", "Translate Page with Claude", "View Page Source"] || !behind {
                return Err(format!("the page menu is {titles:?}, pressed {behind}"));
            }
            sleep(Duration::from_millis(1200));
            let before: Vec<u32> = tabs::snapshot(&self.app).tabs.iter().map(|t| t.id).collect();
            if before.len() != count {
                return Err("a menu from the tab behind opened a source tab".into());
            }
            let app = self.app.clone();
            self.on_main(move || crate::mac::pagemenu::press(&mk(&app, vb), "View Page Source"))?;
            let new = self.qol3_new_after(b, &before)?;
            made.push(new);
            if !wait(|| tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == new && t.loaded && t.title.starts_with("view-source: "))) {
                return Err("the source tab did not load".into());
            }
            Ok("Back, Reload, a separator, Translate Page with Claude, View Page Source; chosen for the shown tab it opened a source tab right after it; chosen for a tab behind it did nothing".to_string())
        })();
        for id in made {
            let _ = tabs::close(&self.app, id);
        }
        result
    }

    fn qol3_inspectable(&self) -> Result<String, String> {
        let read = |id: u32| -> Result<Option<bool>, String> {
            let (tx, rx) = std::sync::mpsc::channel();
            let w = self.app.get_webview(&format!("tab-{id}")).ok_or("no view")?;
            w.with_webview(move |pw| {
                let _ = tx.send(crate::mac::devtools::is_inspectable(pw.inner()));
            })
            .map_err(|e| e.to_string())?;
            rx.recv_timeout(Duration::from_secs(3)).map_err(|_| "no answer".to_string())
        };
        let a = self.basics_tab("qol3i", "/page")?;
        let mut made = vec![a];
        let result = (|| {
            let Some(first) = read(a)? else { return Err("this macOS has no isInspectable: the switch cannot be tested".to_string()) };
            if first {
                return Err("a new tab is inspectable before the switch is on".into());
            }
            crate::menu::run(&self.app, crate::menu::DEV_TOOLS)?;
            if !crate::mac::devtools::inspector_on() || crate::menu::check_item(&self.app, crate::menu::DEV_TOOLS).is_none_or(|c| !c.is_checked().unwrap_or(false)) {
                return Err("the switch or its check mark did not turn on".into());
            }
            if !wait(|| read(a).ok().flatten() == Some(true)) {
                return Err("the old tab did not become inspectable".into());
            }
            let b = self.basics_tab("qol3j", "/page")?;
            made.push(b);
            if read(b)? != Some(true) {
                return Err("a tab built while the switch is on is not inspectable".into());
            }
            crate::menu::run(&self.app, crate::menu::DEV_TOOLS)?;
            let off = wait(|| read(a).ok().flatten() == Some(false) && read(b).ok().flatten() == Some(false));
            if !off || crate::mac::devtools::inspector_on() {
                return Err("the switch did not turn both tabs off again".into());
            }
            Ok("off by default (this debug build's wry turns it on and Iron turns it back off), on for an old and a new tab after the toggle, off for both after".to_string())
        })();
        if crate::mac::devtools::inspector_on() {
            let _ = crate::menu::run(&self.app, crate::menu::DEV_TOOLS);
        }
        for id in made {
            let _ = tabs::close(&self.app, id);
        }
        result
    }

    fn qol3_pip(&mut self) -> Result<String, String> {
        // Entering Picture in Picture opens a real floating window, even from a hidden run (seen in 3 dev runs), and
        // leaving it did not finish in 15 s there. So the lines run the script where it has nothing to present:
        // a video with no media ('unsupported') and a page with no video ('none'). Entering is a hand check.
        let run = |path: &str, want: &str| -> Result<(), String> {
            let id = self.basics_tab("qol3p", path)?;
            let r = (|| {
                tabs::switch(&self.app, id)?;
                let view = self.qol2_view(id)?;
                let (tx, rx) = std::sync::mpsc::channel::<String>();
                self.on_main(move || crate::mac::devtools::pip(view, None, move |w| drop(tx.send(w))))?;
                let word = rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "no answer from the script".to_string())?;
                if word == want { Ok(()) } else { Err(format!("{path} answered {word:?}, wanted {want:?}")) }
            })();
            let _ = tabs::close(&self.app, id);
            r
        };
        run("/qol3vid", "unsupported")?;
        run("/page", "none")?;
        println!("SKIP picture in picture entry: entering opens a real floating window and the hidden run's enter and leave were unreliable; Ali checks View > Picture in Picture and the page menu's item by hand (enter, leave, enter again)");
        Ok("a video with no media answered 'unsupported' and a page with no video 'none', both with no script error; entering is not run here".to_string())
    }

    /// A temp folder with a page holding one muted system clip, covered by a transparent full-page layer; None if the clip is not on this Mac.
    fn qol3_video_dir(&self, layer: bool) -> Option<std::path::PathBuf> {
        let clip = std::path::Path::new("/System/Library/PrivateFrameworks/SiriSetup.framework/Versions/A/Resources/Speak to Siri - 480 x 250 (Dark).mp4");
        let dir = std::fs::canonicalize(std::env::temp_dir()).ok()?.join(format!("iron-qol3-{}-{}", std::process::id(), if layer { "layer" } else { "bare" }));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::copy(clip, dir.join("v.mp4")).ok()?;
        let html = "<!doctype html><title>qol3 video</title><style>html,body{margin:0;height:100%}video{display:block;width:100vw;height:100vh}.cover{position:fixed;inset:0}</style><video id=\"v\" src=\"v.mp4\" muted loop playsinline preload=\"auto\"></video>{}";
        std::fs::write(dir.join("page.html"), html.replace("{}", if layer { "<div class=\"cover\"></div>" } else { "" })).ok()?;
        Some(dir)
    }

    /// Real page menus (never shown to a person: the menu closes itself 600 ms after it opens) over a video, bare and
    /// under a transparent layer, and over a page with no video.
    fn qol3_video_menu(&self) -> Result<String, String> {
        let one = |path: Option<&std::path::Path>, plain: &str| -> Result<(Vec<(String, String)>, Vec<(String, String)>), String> {
            let id = match path {
                Some(p) => tabs::open_file(&self.app, &Url::from_file_path(p.join("page.html")).map_err(|_| "no file address")?)?,
                None => self.basics_tab(plain, "/page")?,
            };
            let r = (|| {
                if !wait(|| tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == id && t.loaded)) {
                    return Err("the page did not load".to_string());
                }
                tabs::switch(&self.app, id)?;
                if path.is_some() && !wait(|| self.private_eval(&format!("tab-{id}"), "(document.getElementById('v').readyState >= 1) + ''").is_ok_and(|s| s == "true")) {
                    return Err("the video never loaded its first frame".into());
                }
                crate::mac::pagemenu::LATE.lock().unwrap().clear();
                let (before, _, _) = self.qold_rclick(id, 6)?;
                let late = crate::mac::pagemenu::LATE.lock().unwrap().clone();
                Ok((before, late))
            })();
            let _ = tabs::close(&self.app, id);
            r
        };
        let (Some(bare), Some(layered)) = (self.qol3_video_dir(false), self.qol3_video_dir(true)) else {
            println!("SKIP picture in picture menu: the system clip for the fixture video is not on this Mac");
            return Ok("skipped (no clip)".into());
        };
        let result = (|| {
            let stock = |l: &[(String, String)]| l.iter().any(|(_, i)| i == "WKMenuItemIdentifierTogglePictureInPicture");
            let ours = |l: &[(String, String)]| l.iter().position(|(t, _)| t == "Picture in Picture");
            let (b_before, b_late) = one(Some(&bare), "")?;
            if !stock(&b_before) || ours(&b_late).is_some() {
                return Err(format!("a bare video: WebKit's item {}, Iron's item at {:?}: {b_before:?}", stock(&b_before), ours(&b_late)));
            }
            let (l_before, l_late) = one(Some(&layered), "")?;
            if stock(&l_before) || ours(&l_late) != Some(0) || l_late.get(1).is_none_or(|(t, _)| !t.is_empty()) {
                return Err(format!("a video under a layer: WebKit's item {}; menu {l_before:?} then {l_late:?}", stock(&l_before)));
            }
            let (n_before, n_late) = one(None, "qol3n")?;
            if ours(&n_late).is_some() || stock(&n_before) {
                return Err(format!("a page with no video got a Picture in Picture item: {n_late:?}"));
            }
            Ok("a bare video: WebKit's own Enter Picture in Picture and none of Iron's; under a transparent layer WebKit has none and Iron's Picture in Picture and a separator came first within 600 ms; no video: neither".to_string())
        })();
        let _ = std::fs::remove_dir_all(&bare);
        let _ = std::fs::remove_dir_all(&layered);
        result
    }

    fn qol3_drag(&self) -> Result<String, String> {
        let mut made = vec![];
        let result = (|| {
            for _ in 0..40 {
                made.push(tabs::open_home(&self.app)?);
            }
            let nav = "document.querySelector('nav.tabbar')";
            sleep(Duration::from_millis(500));
            self.chrome_eval("document.querySelectorAll('nav.tabbar > .tab:not([inert])').forEach(t => t.getAnimations().forEach(a => a.cancel()))")?;
            if !wait(|| self.qol3_chrome_num(&format!("{nav}.scrollWidth - {nav}.clientWidth")) > 300.0) {
                return Err("the strip does not overflow with 40 tabs".to_string());
            }
            // A drag starts on an unpinned tab; the pointer is then put at `x` pixels from the strip's left edge.
            let start = "(function(){var n=document.querySelector('nav.tabbar');var t=n.querySelector('.tab:not(.pinned):not([inert])');t.dispatchEvent(new DragEvent('dragstart',{bubbles:true,dataTransfer:new DataTransfer()}));window.__qol3t=t;return 'ok'})()";
            let over = |x: &str| format!("(function(){{var n=document.querySelector('nav.tabbar');var r=n.getBoundingClientRect();n.dispatchEvent(new DragEvent('dragover',{{bubbles:true,cancelable:true,clientX:r.left+{x},clientY:r.top+10,dataTransfer:new DataTransfer()}}));return n.scrollLeft}})()");
            let end = "window.__qol3t.dispatchEvent(new DragEvent('dragend',{bubbles:true,dataTransfer:new DataTransfer()}))";
            let at = || self.qol3_chrome_num(&format!("{nav}.scrollLeft"));
            self.chrome_eval(&format!("{nav}.scrollLeft = 0"))?;
            self.chrome_read(start)?;
            // Right edge: one step at once, then the frame loop (if frames run in this hidden window) goes on.
            let width = self.qol3_chrome_num(&format!("{nav}.clientWidth"));
            self.chrome_eval(&over(&format!("({width} - 8)")))?;
            let first = at();
            if first <= 0.0 {
                return Err(format!("the first step did not scroll: {first}"));
            }
            let frames = wait(|| at() > first * 3.0);
            self.chrome_eval(end)?;
            sleep(Duration::from_millis(150));
            let stopped = at();
            sleep(Duration::from_millis(500));
            if at() != stopped {
                return Err(format!("the strip kept scrolling after the drag ended ({stopped} then {})", at()));
            }
            // Left edge: back toward 0 from a scrolled strip, starting past the 78 px of window buttons.
            self.chrome_eval(&format!("{nav}.scrollLeft = 600"))?;
            self.chrome_read(start)?;
            self.chrome_eval(&over("(78 + 12)"))?;
            let left = at();
            self.chrome_eval(end)?;
            if left >= 600.0 {
                return Err(format!("the left edge did not scroll back: {left}"));
            }
            // Over the window buttons' gap and the pinned group: nothing. Two pinned tabs end at 78 + 72 = 150.
            for p in &made[..2] {
                tabs::set_pinned(&self.app, *p, true)?;
            }
            wait(|| self.chrome_read("document.querySelectorAll('nav.tabbar > .tab.pinned:not([inert])').length").is_ok_and(|s| s == "2"));
            self.chrome_eval(&format!("{nav}.scrollLeft = 600"))?;
            self.chrome_read(start)?;
            self.chrome_eval(&over("(78 + 30)"))?;
            let over_pins = at();
            self.chrome_eval(&over("(78 + 72 + 12)"))?;
            let past_pins = at();
            self.chrome_eval(end)?;
            for p in &made[..2] {
                let _ = tabs::set_pinned(&self.app, *p, false);
            }
            if over_pins != 600.0 || past_pins >= 600.0 {
                return Err(format!("over the pinned group the strip is at {over_pins} (wanted 600), just past it {past_pins} (wanted less)"));
            }
            Ok(format!("first step {first} px at the right edge, the frame loop {}; stopped at drag end; left edge went from 600 to {left}; over 2 pinned tabs the strip stayed at {over_pins}, just past them it moved to {past_pins}", if frames { "went on" } else { "did not tick in this hidden window (the first step is what ran)" }))
        })();
        for id in made {
            let _ = tabs::close(&self.app, id);
        }
        result
    }

    /// A native press and release at (100, 100) of the tab's view. The press first goes through Iron's own
    /// event monitor (as a real one does), then to the view. `button`: 0 left, 2 middle. `feed` false skips the monitor, `send` false skips the view.
    fn qol3_click(&self, id: u32, button: u8, mods: NSEventModifierFlags, feed: bool, send: bool) -> Result<(), String> {
        let w = self.app.get_webview(&format!("tab-{id}")).ok_or("no view")?;
        w.with_webview(move |pw| {
            let Some(view) = (unsafe { pw.inner().cast::<NSView>().as_ref() }) else { return };
            let Some(win) = view.window() else { return };
            let p = view.convertPoint_toView(objc2_foundation::NSPoint::new(100.0, 100.0), None);
            let (down, up) = if button == 0 { (NSEventType::LeftMouseDown, NSEventType::LeftMouseUp) } else { (NSEventType::OtherMouseDown, NSEventType::OtherMouseUp) };
            let make = |ty| NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(ty, p, mods, 0.0, win.windowNumber(), None, 1, 1, 1.0);
            let (Some(d), Some(u)) = (make(down), make(up)) else { return };
            if feed {
                crate::mac::test_monitor(&d);
            }
            if !send {
                return;
            }
            // SAFETY: main thread; plain events for this window, sent to the view the way AppKit does.
            unsafe {
                if button == 0 {
                    let () = objc2::msg_send![view, mouseDown: &*d];
                    let () = objc2::msg_send![view, mouseUp: &*u];
                } else {
                    let () = objc2::msg_send![view, otherMouseDown: &*d];
                    let () = objc2::msg_send![view, otherMouseUp: &*u];
                }
            }
        })
        .map_err(|e| e.to_string())
    }

    fn qol3_synthetic(&self) -> Result<String, String> {
        let id = self.basics_tab("qol3syn0", "/qol3syn")?;
        let r = (|| {
            tabs::switch(&self.app, id)?;
            let before = tabs::snapshot(&self.app).tabs.len();
            *tabs::LAST_ACTION.lock().unwrap() = None;
            self.qol3_click(id, 0, NSEventModifierFlags::Command, true, true)?;
            sleep(Duration::from_millis(2000));
            let seen = *tabs::LAST_ACTION.lock().unwrap();
            let s = tabs::snapshot(&self.app);
            eprintln!("MEASURE synthetic click while Cmd is down: action (flags, button) {seen:?}, tabs {before} -> {}, hits {}", s.tabs.len(), self.fx.hits("qol3syn"));
            if seen != Some((0, 0)) {
                return Err(format!("WebKit copied the press onto the script's click: action {seen:?}"));
            }
            let page = s.tabs.iter().find(|t| t.id == id).map(|t| t.url.clone()).unwrap_or_default();
            if s.tabs.len() != before || !page.contains("/page?n=qol3syn") {
                return Err(format!("the script's click opened a tab or did not navigate in place: tabs {before} -> {}, page {page}", s.tabs.len()));
            }
            Ok(format!("WebKit's action for the script's click carried flags 0 and button 0 (it does not copy the Cmd press); no tab opened, the page navigated in place"))
        })();
        let _ = tabs::close(&self.app, id);
        r
    }

    fn qol3_clicks(&self) -> Result<String, String> {
        let mut made = vec![];
        let result = (|| {
            let middle_as;
            // Which button does WebKit make of the native "other" mouse event the middle-click cases send?
            let probe = self.basics_tab("qol3b", "/qol3btn")?;
            made.push(probe);
            tabs::switch(&self.app, probe)?;
            self.qol3_click(probe, 2, NSEventModifierFlags::empty(), false, true)?;
            let seen = self.private_eval(&format!("tab-{probe}"), "document.body.getAttribute('data-ev') || ''")?;
            eprintln!("MEASURE middle probe: the page saw {seen:?}");
            // AppKit gives a made "other" mouse event button 0 (a mouse press of the left kind to WebKit), so this
            // line proves the monitor path (a middle press seen by the monitor, then a link click); a real middle
            // button is a hand check.
            middle_as = seen;
            let none = NSEventModifierFlags::empty();
            let cmd = NSEventModifierFlags::Command;            let none = NSEventModifierFlags::empty();
            let cmd = NSEventModifierFlags::Command;
            // (what, button, flags, feed the monitor first, opens a tab, in front)
            let cases = [
                ("plain click", 0u8, none, true, false, false),
                ("Cmd+click", 0, cmd, true, true, false),
                ("Cmd+Shift+click", 0, cmd | NSEventModifierFlags::Shift, true, true, true),
                ("middle click", 2, none, true, true, false),
                ("Cmd flags the monitor never saw", 0, cmd, false, false, false),
            ];
            let mut said = vec![];
            for (what, button, mods, feed, opens, front) in cases {
                let to = format!("qol3c{}", made.len());
                let opener = self.qold_tab(&mut made, &format!("to={to}"))?;
                let before: Vec<u32> = tabs::snapshot(&self.app).tabs.iter().map(|t| t.id).collect();
                tabs::FORCE_MIDDLE.store(button == 2, Ordering::SeqCst);
                self.qol3_click(opener, button, mods, feed, true)?;
                if opens {
                    let new = self.qol3_new_after(opener, &before).map_err(|e| format!("{what}: {e}"))?;
                    made.push(new);
                    if !wait(|| self.fx.hits(&to) == 1) {
                        return Err(format!("{what}: the link was loaded {} times", self.fx.hits(&to)));
                    }
                    let s = tabs::snapshot(&self.app);
                    let shown = s.active;
                    let page = s.tabs.iter().find(|t| t.id == opener).map(|t| t.url.clone()).unwrap_or_default();
                    if page.contains(&format!("/page?n={to}")) || shown != Some(if front { new } else { opener }) {
                        return Err(format!("{what}: the page is at {page}, shown tab {shown:?} (new {new}, opener {opener})"));
                    }
                } else {
                    // Navigates in place, opens nothing.
                    if !wait(|| tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == opener && t.url.contains(&format!("/page?n={to}")))) {
                        return Err(format!("{what}: the page did not navigate in place"));
                    }
                    sleep(Duration::from_millis(500));
                    if tabs::snapshot(&self.app).tabs.len() != before.len() {
                        return Err(format!("{what}: a tab opened"));
                    }
                }
                said.push(what);
            }
            tabs::FORCE_MIDDLE.store(false, Ordering::SeqCst);
            // A press that is too old is not used: the monitor saw a Cmd press, 1.8 s pass, then a plain click arrives
            // that the monitor never saw (so it cannot have replaced the old press).
            let to = format!("qol3c{}", made.len());
            let opener = self.qold_tab(&mut made, &format!("to={to}"))?;
            let n = tabs::snapshot(&self.app).tabs.len();
            self.qol3_click(opener, 0, cmd, true, false)?;
            sleep(Duration::from_millis(1800));
            self.qol3_click(opener, 0, none, false, true)?;
            if !wait(|| tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == opener && t.url.contains(&format!("/page?n={to}")))) || tabs::snapshot(&self.app).tabs.len() != n {
                return Err("an old Cmd press changed what a later plain click did".into());
            }
            said.push("a Cmd press older than 1.5 s");
            Ok(format!("{} (the made middle event reached the page as {middle_as:?}, so a real middle button is a hand check)", said.join(", ")))
        })();
        for id in made {
            let _ = tabs::close(&self.app, id);
        }
        result
    }
}
