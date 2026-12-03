// IRON_ONLY_QOL2: Open File, Cmd+K and Cmd+Shift+J, the page menu's address and search items, the tab
// strip with many tabs, and the load line (menu.rs, mac/pagemenu.rs, mac/pagetools.rs, App.svelte).
// Hidden: no menu or panel is ever shown. The page menu items are built into an NSMenu that is never
// popped, and chosen by sending their action (the way the existing page menu lines press items). The open
// panel is answered by a seam. Pages are the selftest's own fixtures.
use super::*;
use objc2::rc::Retained;
use objc2_app_kit::{NSMenu, NSMenuItem};
use objc2_foundation::{MainThreadMarker, NSString};

const STOCK_LINK: &str = "WKMenuItemIdentifierOpenLinkInNewWindow";
const STOCK_DL_IMAGE: &str = "WKMenuItemIdentifierDownloadImage";

thread_local! {
    // The menu the navigation line keeps between building it and pressing it (main thread only).
    static MENU_HELD: std::cell::RefCell<Option<Retained<NSMenu>>> = const { std::cell::RefCell::new(None) };
}

impl Run {
    pub(super) fn qol2_group(&mut self) {
        let r = self.qol2_keys();
        self.report("shortcuts: Cmd+K focuses the address bar like Cmd+L, Cmd+Shift+J opens Downloads and Cmd+Alt+L still does, Cmd+O is Open File", r);
        let r = self.menu_table();
        self.report("menu accelerators match the STUDY.md table (the full run's line, now with the right Edit menu count)", r);
        let r = self.qol2_open_file();
        self.report("Open File: a picked local page opens in a new tab; a cancel, a text file and a missing file open nothing", r);
        let r = self.qol2_copy();
        self.report("page menu: Copy Link Address and Copy Image Address copy http, https and mailto, and refuse javascript:, data:, file: and tauri: addresses", r);
        let r = self.qol2_open_image();
        self.report("page menu: Open Image in New Tab opens a web address next to the page, and refuses javascript:, data:, file: and tauri: ones", r);
        let r = self.qol2_search();
        self.report("page menu: the search item reads the page's selection, has a fixed title, reads the selection when chosen, and refuses after the page navigated", r);
        let r = self.qol2_strip();
        self.report("tab strip: 40 tabs scroll sideways, the active tab is brought into view from either end, the wheel scrolls it, pinned tabs stay at the left", r);
        let r = self.qol2_progress();
        self.report("load line: shows under the toolbar while the page loads, and goes when it has loaded", r);
        println!("NEEDS ALI File > Open File (Cmd+O) picks a .html file. Cmd+K selects the address bar. Cmd+Shift+J opens Downloads. Right-click a link, an image and some selected text: Copy Link Address, Copy Image Address, Open Image in New Tab and Search Google for \"...\" show up and work. Open 40 tabs: the strip scrolls with the trackpad and the active tab stays in view. Load a slow page: a thin line shows under the toolbar.");
    }

    pub(super) fn qol2_view(&self, id: u32) -> Result<usize, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let w = self.app.get_webview(&format!("tab-{id}")).ok_or("no view")?;
        w.with_webview(move |pw| {
            let _ = tx.send(pw.inner() as usize);
        })
        .map_err(|e| e.to_string())?;
        rx.recv_timeout(Duration::from_secs(3)).map_err(|_| "no view pointer".to_string())
    }

    fn qol2_keys(&self) -> Result<String, String> {
        let acc = |id: &str| crate::menu::SHORTCUTS.iter().find(|s| s.0 == id).map(|s| s.2);
        let want = [("focus_address", "CmdOrCtrl+L"), ("focus_address_k", "CmdOrCtrl+K"), ("downloads", "CmdOrCtrl+Alt+L"), ("downloads_alt", "CmdOrCtrl+Shift+J"), ("open_file", "CmdOrCtrl+O")];
        for (id, a) in want {
            if acc(id) != Some(a) {
                return Err(format!("{id} has {:?}, wanted {a}", acc(id)));
            }
        }
        // Each is a real item in the built menu bar.
        let menu = self.app.menu().ok_or("no menu set")?;
        let subs: Vec<_> = menu.items().map_err(|e| e.to_string())?.into_iter().filter_map(|k| k.as_submenu().cloned()).collect();
        if let Some((id, _)) = want.iter().find(|(id, _)| !subs.iter().any(|m| m.get(*id).is_some())) {
            return Err(format!("no menu item for {id}"));
        }
        // Cmd+K: the address field gives up focus, the menu item takes it back.
        let focused = "(document.activeElement === document.querySelector('input[aria-label=\"Address\"]')) + ''";
        self.chrome_eval("document.activeElement && document.activeElement.blur()")?;
        if self.chrome_read(focused)? == "true" {
            return Err("the address field would not give up focus".into());
        }
        crate::menu::run(&self.app, "focus_address_k")?;
        if !wait(|| self.chrome_read(focused).is_ok_and(|s| s == "true")) {
            return Err(format!("Cmd+K did not focus the address field: {:?}", self.chrome_read("[document.activeElement && document.activeElement.tagName, document.activeElement && document.activeElement.getAttribute('aria-label'), document.hasFocus(), !!document.querySelector('input[aria-label=\"Address\"]')].join()")));
        }
        // Cmd+Shift+J and Cmd+Alt+L both ask for the Downloads list.
        let open = "(document.querySelector('button.dl')?.getAttribute('aria-expanded')) + ''";
        let toggle = "document.querySelector('button.dl').click()";
        for id in ["downloads_alt", "downloads"] {
            if self.chrome_read(open)? == "true" {
                self.chrome_eval(toggle)?;
                wait(|| self.chrome_read(open).is_ok_and(|s| s != "true"));
            }
            crate::menu::run(&self.app, id)?;
            if !wait(|| self.chrome_read(open).is_ok_and(|s| s == "true")) {
                return Err(format!("{id} did not open Downloads"));
            }
            self.chrome_eval(toggle)?;
            wait(|| self.chrome_read(open).is_ok_and(|s| s != "true"));
        }
        Ok("Cmd+K focused the address field; Cmd+Shift+J and Cmd+Alt+L both opened Downloads; Cmd+O is on Open File".into())
    }

    fn qol2_open_file(&self) -> Result<String, String> {
        let dir = std::fs::canonicalize(std::env::temp_dir()).map_err(|e| e.to_string())?.join(format!("iron-qol2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("page.html"), "<!doctype html><title>qol2 file</title><p>QOL2_FILE</p>").map_err(|e| e.to_string())?;
        std::fs::write(dir.join("note.txt"), "plain").map_err(|e| e.to_string())?;
        let count = || tabs::snapshot(&self.app).tabs.len();
        let pick = |p: Option<std::path::PathBuf>| *crate::mac::pagetools::TEST_OPEN.lock().unwrap() = Some(p);
        let result = (|| {
            let before = count();
            // Cancel, a text file and a missing file: nothing opens.
            for (what, p) in [("cancel", None), ("a text file", Some(dir.join("note.txt"))), ("a missing file", Some(dir.join("gone.html")))] {
                pick(p);
                crate::menu::run(&self.app, "open_file")?;
                sleep(Duration::from_millis(800));
                if count() != before {
                    return Err(format!("{what} opened a tab"));
                }
            }
            pick(Some(dir.join("page.html")));
            crate::menu::run(&self.app, "open_file")?;
            let want = Url::from_file_path(dir.join("page.html")).map_err(|_| "no file url")?.to_string();
            if !wait(|| tabs::snapshot(&self.app).tabs.iter().any(|t| t.url == want || t.target == want)) {
                return Err(format!("no tab for {want}"));
            }
            let id = tabs::snapshot(&self.app).tabs.iter().find(|t| t.url == want || t.target == want).map(|t| t.id).ok_or("gone")?;
            let loaded = wait(|| tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == id && t.loaded && t.title == "qol2 file"));
            let _ = tabs::close(&self.app, id);
            if !loaded {
                return Err("the page did not load with its title".into());
            }
            Ok("cancel, a .txt file and a missing file opened nothing; page.html opened in a new tab and loaded".to_string())
        })();
        *crate::mac::pagetools::TEST_OPEN.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    // The page menu's items, built the way WebKit builds them but never shown.
    pub(super) fn qol2_menu(app: &AppHandle, view: usize, ids: &[(&str, &str)]) -> Retained<NSMenu> {
        let mtm = MainThreadMarker::new().expect("main thread");
        let menu = NSMenu::new(mtm);
        for (title, id) in ids {
            let it = NSMenuItem::new(mtm);
            it.setTitle(&NSString::from_str(title));
            // SAFETY: NSUserInterfaceItemIdentification's setter, an NSString.
            let () = unsafe { objc2::msg_send![&*it, setIdentifier: &*NSString::from_str(id)] };
            menu.addItem(&it);
        }
        let _ = (app, view);
        menu
    }

    pub(super) fn qol2_titles(menu: &NSMenu) -> Vec<String> {
        menu.itemArray().iter().map(|i| i.title().to_string()).collect()
    }

    fn qol2_copy(&self) -> Result<String, String> {
        let id = self.basics_tab("qol2c", "/findcount")?;
        let view = self.qol2_view(id)?;
        let app = self.app.clone();
        let out = self.on_main(move || -> Result<String, String> {
            let menu = Self::qol2_menu(&app, view, &[("Open Link in New Window", STOCK_LINK), ("Download Image", STOCK_DL_IMAGE)]);
            if !crate::mac::pagemenu::customise(&app, &menu, view) {
                return Err("customise changed nothing".into());
            }
            let titles = Self::qol2_titles(&menu);
            let at = |t: &str| titles.iter().position(|x| x == t);
            let (Some(open), Some(dl), Some(cimg), Some(clink)) = (at("Open Image in New Tab"), at("Download Image"), at("Copy Image Address"), at("Copy Link Address")) else {
                return Err(format!("items are {titles:?}"));
            };
            if !(open + 1 == dl && dl + 1 == cimg) || at("Open Link in Background Tab").map(|b| b + 1) != Some(clink) {
                return Err(format!("order is {titles:?}"));
            }
            // (title, link, image, what must land on the pasteboard)
            let cases: [(&str, Option<&str>, Option<&str>, Option<&str>); 9] = [
                ("Copy Link Address", Some("https://a.test/x?y=1"), None, Some("https://a.test/x?y=1")),
                ("Copy Link Address", Some("http://a.test/"), None, Some("http://a.test/")),
                ("Copy Link Address", Some("mailto:a@b.test"), None, Some("mailto:a@b.test")),
                ("Copy Link Address", Some("javascript:alert(1)"), None, None),
                ("Copy Link Address", Some("data:text/html,x"), None, None),
                ("Copy Link Address", Some("file:///etc/passwd"), None, None),
                ("Copy Image Address", None, Some("https://a.test/i.png"), Some("https://a.test/i.png")),
                ("Copy Image Address", None, Some("data:image/png;base64,AAAA"), None),
                ("Copy Image Address", None, Some("tauri://localhost/x"), None),
            ];
            for (title, link, image, want) in cases {
                crate::mac::pagemenu::pasteboard_set("sentinel");
                crate::mac::pagemenu::set_read_for_test(view, link, image);
                if !crate::mac::pagemenu::press(&menu, title) {
                    return Err(format!("{title} could not be pressed"));
                }
                let got = crate::mac::pagemenu::pasteboard_get();
                let ok = match want {
                    Some(w) => got.as_deref() == Some(w),
                    None => got.as_deref() == Some("sentinel"),
                };
                if !ok {
                    return Err(format!("{title} with link {link:?} image {image:?}: pasteboard {got:?}, wanted {want:?}"));
                }
            }
            Ok("image items sit around Download Image; 3 addresses copied exactly, 6 refused (the pasteboard kept its old text)".into())
        });
        let _ = tabs::close(&self.app, id);
        out?
    }

    fn qol2_open_image(&self) -> Result<String, String> {
        let a = self.basics_tab("qol2i", "/findcount")?;
        let view = self.qol2_view(a)?;
        let good = self.fx.url("127.0.0.1", "/findcount?n=qol2-img");
        let mut made: Vec<u32> = vec![];
        let result = (|| {
            tabs::switch(&self.app, a)?;
            if !wait(|| tabs::snapshot(&self.app).active == Some(a)) {
                return Err("tab a did not become active".to_string());
            }
            let press = |image: Option<String>| {
                let (app, g) = (self.app.clone(), image);
                self.on_main(move || {
                    let menu = Self::qol2_menu(&app, view, &[("Download Image", STOCK_DL_IMAGE)]);
                    crate::mac::pagemenu::customise(&app, &menu, view);
                    crate::mac::pagemenu::set_read_for_test(view, None, g.as_deref());
                    crate::mac::pagemenu::press(&menu, "Open Image in New Tab")
                })
            };
            // Refused addresses first: the tab count must not move.
            let n = tabs::snapshot(&self.app).tabs.len();
            for bad in ["javascript:alert(1)", "data:image/png;base64,AAAA", "file:///etc/passwd", "tauri://localhost/", "http://tauri.localhost/x"] {
                press(Some(bad.to_string()))?;
                sleep(Duration::from_millis(500));
                if tabs::snapshot(&self.app).tabs.len() != n {
                    return Err(format!("{bad} opened a tab"));
                }
            }
            press(Some(good.clone()))?;
            if !wait(|| tabs::snapshot(&self.app).tabs.len() == n + 1) {
                return Err("the image address did not open a tab".into());
            }
            let s = tabs::snapshot(&self.app);
            let order: Vec<u32> = s.tabs.iter().map(|t| t.id).collect();
            let new = s.tabs.iter().find(|t| t.target == good || t.url == good).map(|t| t.id).ok_or_else(|| format!("no tab at {good}: {:?}", s.tabs.iter().map(|t| &t.url).collect::<Vec<_>>()))?;
            made.push(new);
            let at = order.iter().position(|&t| t == a).ok_or("tab a is gone")?;
            if order.get(at + 1) != Some(&new) || s.active != Some(new) {
                return Err(format!("order {order:?}, new {new}, active {:?}", s.active));
            }
            Ok("5 bad addresses opened nothing; the web address opened right after the page and is active".to_string())
        })();
        for id in made.into_iter().chain([a]) {
            let _ = tabs::close(&self.app, id);
        }
        result
    }

    fn qol2_search(&self) -> Result<String, String> {
        use crate::mac::pagemenu::{clean_selection, search_url};
        // The address rules: control and bidi characters out, the whole text searched.
        let long = "word ".repeat(20);
        let url = search_url(&format!("  {long}\u{202e}evil\u{0}\n\tx ")).ok_or("no address for long text")?;
        if url.host_str() != Some("www.google.com") || url.path() != "/search" || url.as_str().contains("%E2%80%AE") || url.as_str().contains("%00") || !url.as_str().contains("evil+x") {
            return Err(format!("address {url}"));
        }
        if search_url("cats").map(|u| u.as_str().to_string()).as_deref() != Some("https://www.google.com/search?q=cats") {
            return Err("cats address".into());
        }
        if search_url("\u{202e}\u{0}\n ").is_some() || search_url("").is_some() || clean_selection("a\u{2066}b\u{061c}\nc") != "ab c" {
            return Err("empty or hidden-only text was not refused".into());
        }
        let id = self.basics_tab("qol2s", "/findcount")?;
        let result = (|| {
            let view = self.qol2_view(id)?;
            tabs::switch(&self.app, id)?;
            let select = || self.private_eval(&format!("tab-{id}"), "(function(){var w=document.createTreeWalker(document.body,4),n;while((n=w.nextNode())){var i=n.data.indexOf('gamma');if(i>=0){var r=document.createRange();r.setStart(n,i);r.setEnd(n,i+5);var s=getSelection();s.removeAllRanges();s.addRange(r);return 'ok'}}return 'none'})()");
            // The item: fixed title, right after Copy, only in a menu that has WebKit's Copy.
            let app = self.app.clone();
            let shown = self.on_main(move || {
                let with_copy = Self::qol2_menu(&app, view, &[("Look Up", "WKMenuItemIdentifierLookUp"), ("Copy", "WKMenuItemIdentifierCopy"), ("Share", "x")]);
                crate::mac::pagemenu::prepare(&app, &with_copy, view, 0);
                let without = Self::qol2_menu(&app, view, &[("Look Up", "WKMenuItemIdentifierLookUp"), ("Share", "x")]);
                crate::mac::pagemenu::prepare(&app, &without, view, 0);
                let plain = Self::qol2_menu(&app, view, &[("Back", "WKMenuItemIdentifierGoBack"), ("Reload", "WKMenuItemIdentifierReload")]);
                let changed = crate::mac::pagemenu::prepare(&app, &plain, view, 0);
                (Self::qol2_titles(&with_copy), Self::qol2_titles(&without), Self::qol2_titles(&plain), changed)
            })?;
            let want = ["Look Up", "Copy", "Search Google for selected text", "Share"];
            if shown.0 != want || shown.1.len() != 2 || shown.2.len() != 2 || shown.3 {
                return Err(format!("menus: {shown:?}"));
            }
            // Choose it: the selection is read now and the search opens next to the page.
            select()?;
            let n = tabs::snapshot(&self.app).tabs.len();
            let app = self.app.clone();
            let pressed = self.on_main(move || {
                let menu = Self::qol2_menu(&app, view, &[("Copy", "WKMenuItemIdentifierCopy")]);
                crate::mac::pagemenu::add_search_for_test(&app, &menu, view, 1);
                crate::mac::pagemenu::press(&menu, "Search Google for selected text")
            })?;
            let is_search = |t: &tabs::Tab| t.target.starts_with("https://www.google.com/search?q=gamma") || t.url.starts_with("https://www.google.com/search?q=gamma");
            if !pressed || !wait(|| tabs::snapshot(&self.app).tabs.len() == n + 1) {
                return Err("choosing the search item did not open a tab".into());
            }
            let found = tabs::snapshot(&self.app).tabs.iter().find(|t| is_search(t)).map(|t| t.id);
            if let Some(f) = found {
                let _ = tabs::close(&self.app, f);
            }
            found.ok_or("the new tab is not the search for gamma")?;
            // A page that committed again since the menu opened: refused.
            tabs::switch(&self.app, id)?;
            select()?;
            let app = self.app.clone();
            let menu_for = move |app: AppHandle| {
                let menu = Self::qol2_menu(&app, view, &[("Copy", "WKMenuItemIdentifierCopy")]);
                crate::mac::pagemenu::add_search_for_test(&app, &menu, view, 1);
                menu
            };
            // The menu is built (and records the page count) on the main thread, kept there until the press.
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            let (tx2, rx2) = std::sync::mpsc::channel::<bool>();
            let a2 = app.clone();
            self.app.run_on_main_thread(move || {
                let menu = menu_for(a2);
                let _ = tx.send(());
                MENU_HELD.with(|h| *h.borrow_mut() = Some(menu));
                let _ = tx2.send(true);
            }).map_err(|e| e.to_string())?;
            rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "menu not built")?;
            rx2.recv_timeout(Duration::from_secs(5)).map_err(|_| "menu not held")?;
            tabs::navigate(&self.app, id, Url::parse(&self.fx.url("127.0.0.1", "/findcount?n=qol2nav")).unwrap())?;
            if !wait(|| tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == id && t.loaded && t.url.contains("qol2nav"))) {
                return Err("the page did not navigate".into());
            }
            self.private_eval(&format!("tab-{id}"), "(function(){var w=document.createTreeWalker(document.body,4),n;while((n=w.nextNode())){var i=n.data.indexOf('gamma');if(i>=0){var r=document.createRange();r.setStart(n,i);r.setEnd(n,i+5);var s=getSelection();s.removeAllRanges();s.addRange(r);return 'ok'}}return 'none'})()")?;
            let n = tabs::snapshot(&self.app).tabs.len();
            self.on_main(move || MENU_HELD.with(|h| h.borrow().as_ref().map(|m| crate::mac::pagemenu::press(m, "Search Google for selected text"))))?;
            sleep(Duration::from_millis(1500));
            let after = tabs::snapshot(&self.app).tabs;
            if after.len() != n {
                for t in after.iter().filter(|t| is_search(t)) {
                    let _ = tabs::close(&self.app, t.id);
                }
                return Err("a menu from the old page still opened a search after the page changed".into());
            }
            Ok("a fixed title right after Copy, none without Copy; choosing it searched for the page's own selection (gamma); after the page navigated the old menu opened nothing".into())
        })();
        let _ = tabs::close(&self.app, id);
        MENU_HELD.with(|h| *h.borrow_mut() = None);
        result
    }

    fn qol2_strip(&self) -> Result<String, String> {
        let mut made = vec![];
        let result = (|| {
            for _ in 0..40 {
                made.push(tabs::open_home(&self.app)?);
            }
            // A hidden window runs no animations: each new tab's slide-in would stay at its first frame (width 0), so the tabs get it cancelled.
            let settle = || self.chrome_eval("document.querySelectorAll('nav.tabbar > .tab:not([inert])').forEach(t => t.getAnimations().forEach(a => a.cancel()))");
            let nav = "document.querySelector('nav.tabbar')";
            sleep(Duration::from_millis(500));
            settle()?;
            let overflow = format!("({nav}.scrollWidth > {nav}.clientWidth) + ''");
            if !wait(|| self.chrome_read(&overflow).is_ok_and(|s| s == "true")) {
                return Err(format!("the strip does not overflow with 40 tabs: {:?}", self.chrome_read(&format!("[{nav}.scrollWidth, {nav}.clientWidth, document.querySelectorAll('nav.tabbar > .tab').length, getComputedStyle({nav}).overflowX, [...document.querySelectorAll('nav.tabbar > .tab')].slice(0,4).map(t=>t.getBoundingClientRect().width+'/'+getComputedStyle(t).minWidth+'/'+getComputedStyle(t).flex).join(';'), document.querySelector('nav.tabbar > .tab').parentElement.className, document.getAnimations().length, document.visibilityState, document.querySelector('nav.tabbar > .tab').getAttribute('style')].join()"))));
            }
            // Inside the strip, clear of the 78 px of window buttons on the left and the new tab button on the right.
            let inside = format!("(function(){{var n={nav}.getBoundingClientRect(),a=document.querySelector('nav.tabbar > .tab.active');if(!a)return 'none';var r=a.getBoundingClientRect();return (r.left>=n.left+77&&r.right<=n.right-30)+''}})()");
            let (first, last, mid) = (made[0], made[39], made[20]);
            let show = |id: u32| -> Result<(), String> {
                tabs::switch(&self.app, id)?;
                if !wait(|| tabs::snapshot(&self.app).active == Some(id)) {
                    return Err(format!("tab {id} did not become active"));
                }
                if !wait(|| self.chrome_read(&inside).is_ok_and(|s| s == "true")) {
                    return Err(format!("active tab {id} is not in view: {:?}, scrollLeft {:?}", self.chrome_read(&inside), self.chrome_read(&format!("{nav}.scrollLeft"))));
                }
                Ok(())
            };
            // The new tabs were added while their slide-in was stuck, so start from a real switch on the settled strip.
            show(first)?;
            show(last)?;
            let at_end: f64 = self.chrome_read(&format!("{nav}.scrollLeft"))?.parse().unwrap_or(0.0);
            if at_end < 100.0 {
                return Err(format!("the last tab is in view but the strip did not scroll ({at_end})"));
            }
            show(first)?;
            show(mid)?;
            show(first)?;
            // The wheel: a vertical mouse wheel turns the strip sideways.
            self.chrome_eval(&format!("{nav}.scrollLeft = 0; {nav}.dispatchEvent(new WheelEvent('wheel', {{ deltaY: 240, bubbles: true }}))"))?;
            if !wait(|| self.chrome_read(&format!("{nav}.scrollLeft")).ok().and_then(|s| s.parse::<f64>().ok()).is_some_and(|v| (v - 240.0).abs() < 2.0)) {
                return Err(format!("the wheel did not scroll by 240: {:?}", self.chrome_read(&format!("{nav}.scrollLeft"))));
            }
            // Three pinned tabs stay clear of the window buttons (78 px) while the rest scroll under them,
            // in a narrow window too (measured from the rects).
            let win = self.app.get_window("main").ok_or("no window")?;
            let old = win.inner_size().map_err(|e| e.to_string())?;
            let scale = win.scale_factor().map_err(|e| e.to_string())?;
            win.set_size(tauri::LogicalSize::new(560.0, f64::from(old.height) / scale)).map_err(|e| e.to_string())?;
            let restore = || win.set_size(tauri::PhysicalSize::new(old.width, old.height));
            let pins = [first, made[1], made[2]];
            let narrow = (|| {
                for p in pins {
                    tabs::set_pinned(&self.app, p, true)?;
                }
                let lefts = "[...document.querySelectorAll('nav.tabbar > .tab.pinned:not([inert])')].map(p => Math.round(p.getBoundingClientRect().left)).join()";
                if !wait(|| self.chrome_read(lefts).is_ok_and(|s| s.split(',').count() >= 3)) {
                    return Err("fewer than 3 pinned tabs in the strip".to_string());
                }
                self.chrome_eval("document.querySelectorAll('nav.tabbar > .tab:not([inert])').forEach(t => t.getAnimations().forEach(a => a.cancel()))")?;
                self.chrome_eval(&format!("{nav}.scrollLeft = 1500"))?;
                sleep(Duration::from_millis(300));
                let at_rest = self.chrome_read(lefts)?;
                show(last)?;
                let after = self.chrome_read(lefts)?;
                let narrow_ok = self.chrome_read(&format!("({nav}.clientWidth < 700) + ''"))? == "true";
                if at_rest != "78,114,150" || after != "78,114,150" || !narrow_ok {
                    return Err(format!("pinned lefts {at_rest} then {after} (wanted 78,114,150), narrow window {narrow_ok}"));
                }
                Ok(())
            })();
            for p in pins {
                let _ = tabs::set_pinned(&self.app, p, false);
            }
            let _ = restore();
            narrow?;
            Ok("40 tabs overflow; the first, middle and last tab each came into view; the wheel moved the strip 240 px; three pinned tabs stayed at 78, 114 and 150 px in a 560 px window".to_string())
        })();
        for id in made {
            let _ = tabs::close(&self.app, id);
        }
        result
    }

    fn qol2_progress(&self) -> Result<String, String> {
        let id = self.basics_tab("qol2p", "/findcount")?;
        let line = "(!!document.querySelector('.prog:not([inert])')) + ''";
        let result = (|| {
            tabs::switch(&self.app, id)?;
            if !wait(|| self.chrome_read(line).is_ok_and(|s| s == "false")) {
                return Err("the line shows with no load".to_string());
            }
            // The page commits at once and finishes 1.5 s later (a slow picture); `navigate` may wait, so it runs on its own thread.
            let (app, url) = (self.app.clone(), Url::parse(&self.fx.url("127.0.0.1", "/slowimg?n=qol2p")).unwrap());
            let go = std::thread::spawn(move || tabs::navigate(&app, id, url));
            let start = Instant::now();
            let mut shown = false;
            let mut trace = vec![];
            while start.elapsed() < Duration::from_millis(1400) && !shown {
                shown = self.chrome_read(line).is_ok_and(|s| s == "true");
                trace.push((start.elapsed().as_millis(), tabs::snapshot(&self.app).tabs.iter().find(|t| t.id == id).map(|t| t.loaded), self.chrome_read("document.querySelectorAll('.prog').length + '/' + document.querySelectorAll('.prog[inert]').length").unwrap_or_default()));
            }
            if !shown {
                return Err(format!("the line never showed during a 1.5 s load: {trace:?}"));
            }
            let _ = go.join();
            if !wait(|| tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == id && t.loaded)) {
                return Err("the slow page did not finish".into());
            }
            if !wait(|| self.chrome_read(line).is_ok_and(|s| s == "false")) {
                return Err("the line stayed after the load finished".into());
            }
            Ok("hidden at rest, shown while the 1.5 s page loaded, gone after".to_string())
        })();
        let _ = tabs::close(&self.app, id);
        result
    }
}
