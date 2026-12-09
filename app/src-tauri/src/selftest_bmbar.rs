// IRON_ONLY_BMBAR: the bookmarks bar (bmbar.rs, App.svelte, menu.rs bookmark_popup). Hidden: the chrome
// webview is driven through its own page script and IPC, the bar's right-click menu is never popped (the
// test arms it and sends its item ids, as the tab menu lines do), nothing takes focus.
// The page-cannot-call-it side is in the ACL attack group (IRON_ONLY_ATTACK).
use super::*;

impl Run {
    pub(super) fn bmbar_group(&mut self) {
        let was = crate::bmbar::is_on();
        let r = self.bm_toggle();
        self.report("bookmarks bar: the switch (IPC, as the Settings box sends it) saves a marker file, moves the View menu check mark, survives a re-read at start, and goes back off", r);
        let r = self.bm_inset();
        self.report("bookmarks bar: turning it on moves the tab views down by the bar height (28 px) and off gives it back", r);
        let r = self.bm_click();
        self.report("bookmarks bar: a click opens the bookmark in the current tab, Cmd+click and the menu's Open in New Tab open one right after it, Edit shows the rename box, Remove drops it", r);
        let _ = crate::bmbar::set(&self.app, was);
        crate::menu::sync_bmbar(&self.app);
        println!("NEEDS ALI View > Always Show Bookmarks Bar (Cmd+Shift+B): a slim row of bookmarks shows under the toolbar and the page moves down. Click, Cmd+click, middle click and right-click a bookmark.");
    }

    fn bm_set(&self, on: bool) -> Result<(), String> {
        self.chrome_eval(&format!("window.__TAURI_INTERNALS__.invoke('set_setting', {{ name: 'bmbar', on: {on} }})"))?;
        let mark = || crate::menu::check_item(&self.app, crate::menu::BMBAR).and_then(|c| c.is_checked().ok());
        if !wait(|| crate::bmbar::is_on() == on && mark() == Some(on)) {
            return Err(format!("bmbar to {on}: state {} and menu mark {:?}", crate::bmbar::is_on(), mark()));
        }
        Ok(())
    }

    fn bm_toggle(&self) -> Result<String, String> {
        let dir = self.app.state::<crate::db::DataDir>().0.clone();
        let marker = dir.join("bookmarks-bar");
        self.bm_set(false)?;
        self.bm_set(true)?;
        crate::bmbar::start(&dir); // what a restart does
        if !marker.is_file() || !crate::bmbar::is_on() {
            return Err("on: no marker file, or a re-read at start lost it".into());
        }
        self.bm_set(false)?;
        crate::bmbar::start(&dir);
        if marker.exists() || crate::bmbar::is_on() {
            return Err("off: the marker is still there, or a re-read at start turned it on".into());
        }
        Ok("on writes the marker, a start re-read keeps it, off removes it; menu mark followed each time".into())
    }

    fn bm_inset(&self) -> Result<String, String> {
        self.bm_set(false)?;
        let base = crate::tabs::inset_top(&self.app, 1);
        self.bm_set(true)?;
        if !wait(|| crate::tabs::inset_top(&self.app, 1) == base + 28.0) {
            return Err(format!("inset {} with the bar on, expected {}", crate::tabs::inset_top(&self.app, 1), base + 28.0));
        }
        if !wait(|| self.chrome_read("document.querySelector('.bmbar') ? '1' : '0'").is_ok_and(|s| s == "1")) {
            return Err("the bar is not in the chrome".into());
        }
        self.bm_set(false)?;
        if !wait(|| crate::tabs::inset_top(&self.app, 1) == base) {
            return Err(format!("inset {} after off, expected {base}", crate::tabs::inset_top(&self.app, 1)));
        }
        Ok(format!("inset {base} off, {} on, back to {base}", base + 28.0))
    }

    fn bm_click(&self) -> Result<String, String> {
        let a = self.basics_tab("bm-a", "/findcount")?;
        let db = self.app.state::<crate::db::Db>();
        let (u1, u2) = (self.fx.url("127.0.0.1", "/findcount?n=bm-one"), self.fx.url("127.0.0.1", "/findcount?n=bm-two"));
        let mut made: Vec<u32> = vec![];
        let result = (|| {
            tabs::switch(&self.app, a)?;
            if !wait(|| tabs::snapshot(&self.app).active == Some(a)) {
                return Err("tab a did not become active".to_string());
            }
            let ids = (db.run(|c| crate::bookmarks::add(c, &u1, "Bar one", 1))?, db.run(|c| crate::bookmarks::add(c, &u2, "Bar two", 2))?);
            self.bm_set(true)?;
            crate::card_changed(&self.app);
            let count = "document.querySelectorAll('.bmrow .bm').length + ''";
            if !wait(|| self.chrome_read(count).is_ok_and(|s| s.parse::<usize>().is_ok_and(|n| n >= 2))) {
                return Err(format!("the bar shows {:?} bookmarks", self.chrome_read(count)));
            }
            let nth = |t: &str| format!("[...document.querySelectorAll('.bmrow .bm')].find((b) => b.textContent.includes('{t}'))");
            // A plain click: the current tab goes there, no new tab.
            let before = tabs::snapshot(&self.app).tabs.len();
            self.chrome_eval(&format!("{}.click()", nth("Bar one")))?;
            if !wait(|| tabs::url_of(&self.app, a).is_some_and(|u| u.contains("n=bm-one"))) || tabs::snapshot(&self.app).tabs.len() != before {
                return Err(format!("plain click: tab a at {:?}, {} tabs (was {before})", tabs::url_of(&self.app, a), tabs::snapshot(&self.app).tabs.len()));
            }
            // Unknown ids are refused for open and for the menu (the menu is refused before it would pop).
            if crate::open_bookmark(&self.app, 1, 999_999, &u1).is_ok() || crate::menu::bookmark_popup(&self.app, 1, 999_999, &u1, 1.0, 1.0).is_ok() || crate::open_bookmark(&self.app, 1, 0, &u1).is_ok() {
                return Err("an unknown bookmark id was accepted by open or by the menu".into());
            }
            // A link tab opened from a first: a bookmark tab goes right after a, in front of it (not after
            // a's descendants), with no opener chain and no seal.
            let order = || tabs::snapshot(&self.app).tabs.iter().map(|t| t.id).collect::<Vec<u32>>();
            let link = Url::parse(&self.fx.url("127.0.0.1", "/findcount?n=bm-link")).unwrap();
            if !tabs::open_link(&self.app, a, &link, true) {
                return Err("the link tab was refused".into());
            }
            let before = tabs::snapshot(&self.app).tabs.len();
            let link_id = order()[order().iter().position(|&t| t == a).ok_or("tab a is gone")? + 1];
            made.push(link_id);
            // Cmd+click: a new tab right after a.
            self.chrome_eval(&format!("{}.dispatchEvent(new MouseEvent('click', {{ bubbles: true, metaKey: true }}))", nth("Bar two")))?;
            if !wait(|| order().len() == before + 1) {
                return Err("Cmd+click opened no tab".into());
            }
            let at = order().iter().position(|&t| t == a).ok_or("tab a is gone")?;
            let new1 = order()[at + 1];
            made.push(new1);
            if new1 == link_id || order()[at + 2] != link_id {
                return Err(format!("order {:?}: the bookmark tab is not directly after a, in front of the link tab {link_id}", order()));
            }
            if tabs::opener_chain_len(&self.app, new1) != Some(0) || tabs::is_sealed(&self.app, new1) {
                return Err(format!("the bookmark tab has an opener chain {:?} or a seal", tabs::opener_chain_len(&self.app, new1)));
            }
            if tabs::snapshot(&self.app).active != Some(new1) || !wait(|| tabs::url_of(&self.app, new1).is_some_and(|u| u.contains("n=bm-two"))) {
                return Err(format!("Cmd+click: tab after a is {new1}, url {:?}", tabs::url_of(&self.app, new1)));
            }
            // The menu's items (armed, never popped). Open in New Tab goes after the tab that is active now.
            let seq = crate::menu::arm_bookmark_popup(ids.0, &u1);
            crate::menu::run(&self.app, &format!("bmact:{seq}:{}:open", ids.0))?;
            if !wait(|| order().len() == before + 2) {
                return Err("menu Open in New Tab opened no tab".into());
            }
            let at = order().iter().position(|&t| t == new1).ok_or("the Cmd+click tab is gone")?;
            made.push(order()[at + 1]);
            // A stale or foreign item id does nothing.
            let stale = crate::menu::arm_bookmark_popup(ids.0, &u1);
            crate::menu::run(&self.app, &format!("bmact:{}:{}:remove", stale + 1, ids.0))?;
            let stale = crate::menu::arm_bookmark_popup(ids.0, &u1);
            crate::menu::run(&self.app, &format!("bmact:{stale}:{}:remove", ids.1))?;
            if db.run(crate::bookmarks::list)?.len() < 2 {
                return Err("a stale or foreign menu id removed a bookmark".into());
            }
            // A late event of an older popup does not use up the current popup's state.
            let old = crate::menu::arm_bookmark_popup(ids.0, &u1);
            let cur = crate::menu::arm_bookmark_popup(ids.1, &u2);
            crate::menu::run(&self.app, &format!("bmact:{old}:{}:remove", ids.0))?;
            if db.run(crate::bookmarks::list)?.len() < 2 {
                return Err("an older popup's event acted".into());
            }
            let n = order().len();
            crate::menu::run(&self.app, &format!("bmact:{cur}:{}:open", ids.1))?; // the current popup still works
            if !wait(|| order().len() == n + 1) {
                return Err("the current popup's choice did nothing after a stale event".into());
            }
            made.push(tabs::snapshot(&self.app).active.ok_or("no active tab")?);
            // Edit: the rename box shows; the rename keeps the id.
            let seq = crate::menu::arm_bookmark_popup(ids.1, &u2);
            crate::menu::run(&self.app, &format!("bmact:{seq}:{}:edit", ids.1))?;
            if !wait(|| self.chrome_read("document.querySelector('.bmedit') ? '1' : '0'").is_ok_and(|s| s == "1")) {
                return Err("Edit showed no rename box".into());
            }
            self.chrome_eval(&format!("window.__TAURI_INTERNALS__.invoke('bookmark_rename', {{ id: {}, url: '{}', title: 'Renamed' }})", ids.1, u2))?;
            if !wait(|| db.run(crate::bookmarks::list).is_ok_and(|l| l.iter().any(|b| b.id == ids.1 && b.title == "Renamed"))) {
                return Err("the rename did not reach the bookmark".into());
            }
            // Remove: gone from the list and, live, from the bar.
            let seq = crate::menu::arm_bookmark_popup(ids.0, &u1);
            crate::menu::run(&self.app, &format!("bmact:{seq}:{}:remove", ids.0))?;
            if db.run(crate::bookmarks::list)?.iter().any(|b| b.id == ids.0) {
                return Err("menu Remove left the bookmark".into());
            }
            if !wait(|| self.chrome_read(&format!("({}) ? '1' : '0'", nth("Bar one"))).is_ok_and(|s| s == "0")) {
                return Err("the bar still shows the removed bookmark".into());
            }
            // A removed id is refused for open, for the menu and for a menu event armed before the removal.
            let n = order().len();
            let seq = crate::menu::arm_bookmark_popup(ids.0, &u1);
            if crate::open_bookmark(&self.app, 1, ids.0, &u1).is_ok() || crate::menu::bookmark_popup(&self.app, 1, ids.0, &u1, 1.0, 1.0).is_ok() || crate::menu::run(&self.app, &format!("bmact:{seq}:{}:open", ids.0)).is_ok() || order().len() != n {
                return Err("a removed bookmark was opened or got a menu".into());
            }
            // An id that now names another address (a reused id) is refused for open, for the menu and for a menu event.
            let n = order().len();
            for act in ["open", "edit", "remove"] {
                let seq = crate::menu::arm_bookmark_popup(ids.1, &u1); // armed with an address the row no longer has
                if crate::menu::run(&self.app, &format!("bmact:{seq}:{}:{act}", ids.1)).is_ok() {
                    return Err(format!("a menu {act} on an id with the wrong address was accepted"));
                }
            }
            if crate::open_bookmark(&self.app, 1, ids.1, &u1).is_ok() || crate::menu::bookmark_popup(&self.app, 1, ids.1, &u1, 1.0, 1.0).is_ok() || order().len() != n || !db.run(crate::bookmarks::list)?.iter().any(|b| b.id == ids.1) {
                return Err("an id with the wrong address was opened, got a menu or was removed".into());
            }
            // A pinned active tab: the bookmark tab lands after the whole pinned group, the pinned count is unchanged.
            tabs::switch(&self.app, a)?;
            tabs::set_pinned(&self.app, a, true)?;
            let pins = || tabs::snapshot(&self.app).tabs.iter().filter(|t| t.pinned).count();
            let pinned_before = pins();
            let n = order().len();
            let pin_result = (|| {
                crate::open_bookmark(&self.app, 1, ids.1, &u2)?;
                if !wait(|| order().len() == n + 1) {
                    return Err("the bookmark tab did not open from a pinned tab".to_string());
                }
                let new = tabs::snapshot(&self.app).active.ok_or("no active tab")?;
                made.push(new);
                if pins() != pinned_before || order()[pinned_before] != new || tabs::snapshot(&self.app).tabs.iter().find(|t| t.id == new).is_some_and(|t| t.pinned) {
                    return Err(format!("pinned {pinned_before} then {}, order {:?}, new {new}", pins(), order()));
                }
                Ok(())
            })();
            let _ = tabs::set_pinned(&self.app, a, false);
            pin_result?;
            Ok("click navigates in place, Cmd+click and menu Open go right after the current tab, stale ids ignored, Edit shows the box and renames, Remove updates the bar live".into())
        })();
        for id in made.into_iter().chain([a]) {
            let _ = tabs::close(&self.app, id);
        }
        let _ = db.run(|c| {
            for b in crate::bookmarks::list(c)? {
                if b.url == u1 || b.url == u2 {
                    crate::bookmarks::remove(c, b.id)?;
                }
            }
            Ok(())
        });
        crate::card_changed(&self.app);
        result
    }
}
