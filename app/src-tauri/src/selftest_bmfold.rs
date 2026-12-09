// IRON_ONLY_BMFOLDERS: bookmark folders (bookmarks.rs, menu.rs folder menus, App.svelte bar, sync.rs format 2).
// Hidden: the chrome is driven through its own IPC and page script, the native menus are never popped (the
// test arms them and sends their item ids), sync runs between two data dirs in a temp folder in this process.
// IRON_BMFOLD_CONTROL=<rename|digest|popup> turns one guard off; each fails its own line.
// The page-cannot-call-it side is in the ACL attack group (IRON_ONLY_ATTACK).
use super::*;

use super::sync_group::Peer;
use crate::sync::{self, Status};

fn path(p: &[&str]) -> Vec<String> {
    p.iter().map(|s| s.to_string()).collect()
}

/// Names of every folder in the test database that starts with "Bmf", as `A/B` paths.
fn bmf_names(db: &crate::db::Db) -> Vec<String> {
    let mut v: Vec<String> = db
        .run(|c| Ok(crate::bookmarks::list_folders(c)?.iter().map(|f| crate::bookmarks::folder_path(c, f.id).unwrap_or_default().join("/")).collect::<Vec<_>>()))
        .unwrap_or_default()
        .into_iter()
        .filter(|n| n.starts_with("Bmf"))
        .collect();
    v.sort();
    v
}

impl Run {
    pub(super) fn bmfold_group(&mut self) {
        let was = crate::bmbar::is_on();
        let r = self.bf_names();
        self.report("bookmark folders: add and rename through the chrome's IPC (names cleaned; a duplicate, a stale old name, an empty and a long name are refused)", r);
        let r = self.bf_dropdown();
        self.report("bookmark folders: the armed dropdown opens a nested bookmark in the current tab; a stale, foreign or reused-id item does nothing", r);
        let r = self.bf_stale_delete();
        self.report("bookmark folders: a delete with a stale digest is refused and removes nothing", r);
        let r = self.bf_fresh_delete();
        self.report("bookmark folders: a delete with the fresh digest removes the folder and everything in it", r);
        let r = self.bf_sync();
        self.report("bookmark folders: a fake sync folder carries no folders: the bookmark arrives at the top level, a local move makes no op, and an incoming rename keeps the local folder", r);
        let r = self.bf_card();
        self.report("bookmark folders: the star card's folder box works from the popover webview (list and move pass the guard; a wrong folder or bookmark id changes nothing)", r);
        let r = self.bf_bar();
        self.report("bookmark folders: the bar shows folders first; the right-click items rename and ask before a delete (Cancel focused), and OK deletes", r);
        let _ = crate::bmbar::set(&self.app, was);
        crate::menu::sync_bmbar(&self.app);
        println!("NEEDS ALI View > Always Show Bookmarks Bar: click a folder (a menu with its bookmarks and subfolders opens under it), right-click it (Rename, Delete), and in the star card pick a Folder.");
    }

    /// Call a chrome command through its own IPC and return "ok:<json>" or "err:<text>".
    fn bf_invoke(&self, cmd: &str, args: &str) -> Result<String, String> {
        self.chrome_eval(&format!("window.__bfr = 'pending'; window.__TAURI_INTERNALS__.invoke('{cmd}', {args}).then((v) => {{ window.__bfr = 'ok:' + JSON.stringify(v); }}, (e) => {{ window.__bfr = 'err:' + e; }})"))?;
        for _ in 0..30 {
            let got = self.chrome_read("window.__bfr")?;
            if got != "pending" {
                return Ok(got);
            }
        }
        Err(format!("{cmd} never answered"))
    }

    fn bf_folder(&self, name: &str) -> Option<crate::bookmarks::Folder> {
        let db = self.app.state::<crate::db::Db>();
        db.run(crate::bookmarks::list_folders).unwrap_or_default().into_iter().find(|f| f.name == name)
    }

    /// A folder at `p` with `marks` bookmarks (url, title) in it, made straight in the database.
    fn bf_make(&self, p: &[&str], marks: &[(&str, &str)]) -> Result<Vec<i64>, String> {
        let db = self.app.state::<crate::db::Db>();
        let p = path(p);
        let ids = db.run(|c| {
            let f = crate::bookmarks::ensure_path(c, &p, 1)?;
            marks.iter().map(|(u, t)| crate::bookmarks::add_in(c, u, t, 5, f)).collect::<Result<Vec<_>, _>>()
        })?;
        crate::card_changed(&self.app);
        Ok(ids)
    }

    fn bf_clean(&self) {
        let db = self.app.state::<crate::db::Db>();
        let _ = db.run(|c| {
            for b in crate::bookmarks::list(c)? {
                if b.url.contains("bmf-") {
                    crate::bookmarks::remove(c, b.id)?;
                }
            }
            // Bottom-up: children have higher ids.
            let mut fs = crate::bookmarks::list_folders(c)?;
            fs.sort_by_key(|f| std::cmp::Reverse(f.id));
            for f in fs.iter().filter(|f| f.name.starts_with("Bmf") || f.name == "Untitled folder") {
                let _ = c.execute("DELETE FROM bookmark_folders WHERE id = ?1", [f.id]);
            }
            Ok(())
        });
        crate::card_changed(&self.app);
    }

    fn bf_names(&self) -> Result<String, String> {
        let db = self.app.state::<crate::db::Db>();
        let r = (|| {
            // The name is cleaned (a bidi control and the spaces go), and the chrome gets the new id back.
            let a = self.bf_invoke("add_bookmark_folder", r#"{ parent: null, name: "  Bmf"+String.fromCharCode(8238)+" Top " }"#)?;
            let top = self.bf_folder("Bmf Top").ok_or(format!("no cleaned folder after add: {a}"))?;
            if !a.starts_with("ok:") || a != format!("ok:{}", top.id) {
                return Err(format!("add answered {a}"));
            }
            let b = self.bf_invoke("add_bookmark_folder", &format!("{{ parent: {}, name: 'Bmf Inner' }}", top.id))?;
            let inner = self.bf_folder("Bmf Inner").ok_or(format!("no nested folder: {b}"))?;
            if inner.parent_id != Some(top.id) {
                return Err(format!("nested folder has parent {:?}", inner.parent_id));
            }
            for (what, cmd, args, want) in [
                ("a duplicate sibling", "add_bookmark_folder", format!("{{ parent: {}, name: ' Bmf Inner ' }}", top.id), "already here"),
                ("an empty name", "add_bookmark_folder", "{ parent: null, name: ' \\u202E ' }".to_string(), "needs a name"),
                ("a 101 character name", "add_bookmark_folder", format!("{{ parent: null, name: 'Bmf{}' }}", "x".repeat(98)), "too long"),
                ("an unknown parent", "add_bookmark_folder", "{ parent: 999999, name: 'Bmf Lost' }".to_string(), "changed"),
                ("a bad parent id", "add_bookmark_folder", "{ parent: 0, name: 'Bmf Zero' }".to_string(), "bad id"),
            ] {
                let got = self.bf_invoke(cmd, &args)?;
                if !got.starts_with("err:") || !got.contains(want) {
                    return Err(format!("{what} answered {got}"));
                }
            }
            if self.bf_folder("Bmf Lost").is_some() || self.bf_folder("Bmf Zero").is_some() || bmf_names(&db).len() != 2 {
                return Err(format!("a refused add made a folder: {:?}", bmf_names(&db)));
            }
            // Rename: a stale old name is refused, the right one works, a sibling's name is refused.
            let stale = self.bf_invoke("rename_bookmark_folder", &format!("{{ id: {}, oldName: 'Not its name', name: 'Bmf Renamed' }}", inner.id))?;
            if !stale.starts_with("err:") || self.bf_folder("Bmf Inner").is_none() || self.bf_folder("Bmf Renamed").is_some() {
                return Err(format!("a rename from a stale name answered {stale}, folders {:?}", bmf_names(&db)));
            }
            self.bf_invoke("add_bookmark_folder", &format!("{{ parent: {}, name: 'Bmf Sibling' }}", top.id))?;
            let clash = self.bf_invoke("rename_bookmark_folder", &format!("{{ id: {}, oldName: 'Bmf Inner', name: 'Bmf Sibling' }}", inner.id))?;
            if !clash.starts_with("err:") || self.bf_folder("Bmf Inner").is_none() {
                return Err(format!("a rename onto a sibling answered {clash}"));
            }
            let ok = self.bf_invoke("rename_bookmark_folder", &format!("{{ id: {}, oldName: 'Bmf Inner', name: ' Bmf Renamed ' }}", inner.id))?;
            if ok != "ok:null" || self.bf_folder("Bmf Renamed").is_none() || self.bf_folder("Bmf Inner").is_some() {
                return Err(format!("the rename answered {ok}, folders {:?}", bmf_names(&db)));
            }
            Ok(format!("folders {:?}", bmf_names(&db)))
        })();
        self.bf_clean();
        r
    }

    fn bf_dropdown(&self) -> Result<String, String> {
        let db = self.app.state::<crate::db::Db>();
        let a = self.basics_tab("bf-a", "/findcount")?;
        let (u1, u2, u3) = (self.fx.url("127.0.0.1", "/findcount?n=bmf-one"), self.fx.url("127.0.0.1", "/findcount?n=bmf-two"), self.fx.url("127.0.0.1", "/findcount?n=bmf-three"));
        let r = (|| {
            tabs::switch(&self.app, a)?;
            let inner = self.bf_make(&["Bmf Drop", "Bmf Sub"], &[(&u1, "Nested one")])?[0];
            let outer = self.bf_make(&["Bmf Drop"], &[(&u2, "Outer two")])?[0];
            let f = self.bf_folder("Bmf Drop").ok_or("no folder")?;
            // A folder that is gone, or has another name, gets no dropdown (and no native menu is built).
            if crate::menu::arm_folder_popup(&self.app, 999_999, "Bmf Drop").is_ok() || crate::menu::arm_folder_popup(&self.app, f.id, "Bmf Other").is_ok() || crate::menu::folder_popup(&self.app, 1, f.id, "Bmf Drop", f64::NAN, 1.0).is_ok() {
                return Err("a dropdown was made for a missing folder, a wrong name or a bad position".into());
            }
            // The nested bookmark opens in the current tab, through the chrome, as a bar click does.
            let seq = crate::menu::arm_folder_popup(&self.app, f.id, "Bmf Drop")?;
            crate::menu::run(&self.app, &format!("bmfold:{seq}:{inner}"))?;
            if !wait(|| tabs::url_of(&self.app, a).is_some_and(|u| u.contains("n=bmf-one"))) {
                return Err(format!("the nested item did not open: tab at {:?}", tabs::url_of(&self.app, a)));
            }
            // One choice per dropdown.
            let tabs_now = tabs::snapshot(&self.app).tabs.len();
            crate::menu::run(&self.app, &format!("bmfold:{seq}:{outer}"))?;
            sleep(Duration::from_millis(400));
            if tabs::url_of(&self.app, a).is_some_and(|u| u.contains("n=bmf-two")) {
                return Err("a used-up dropdown opened another item".into());
            }
            // An older dropdown's item (stale number) does nothing, even for a real bookmark.
            let old = crate::menu::arm_folder_popup(&self.app, f.id, "Bmf Drop")?;
            let _cur = crate::menu::arm_folder_popup(&self.app, f.id, "Bmf Drop")?;
            crate::menu::run(&self.app, &format!("bmfold:{old}:{outer}"))?;
            sleep(Duration::from_millis(400));
            if tabs::url_of(&self.app, a).is_some_and(|u| u.contains("n=bmf-two")) {
                return Err("an older dropdown's item opened a bookmark".into());
            }
            // A bookmark that is not in this dropdown does nothing.
            let other = db.run(|c| crate::bookmarks::add(c, &u3, "Not in it", 6))?;
            let seq = crate::menu::arm_folder_popup(&self.app, f.id, "Bmf Drop")?;
            crate::menu::run(&self.app, &format!("bmfold:{seq}:{other}"))?;
            sleep(Duration::from_millis(400));
            if tabs::url_of(&self.app, a).is_some_and(|u| u.contains("n=bmf-three")) {
                return Err("an item that was not in the dropdown opened".into());
            }
            // A reused id: the bookmark is deleted and another takes its id; the address no longer matches.
            let seq = crate::menu::arm_folder_popup(&self.app, f.id, "Bmf Drop")?;
            db.run(|c| crate::bookmarks::remove(c, other))?; // the newest row, so its id is free again
            db.run(|c| crate::bookmarks::remove(c, outer))?;
            let again = db.run(|c| crate::bookmarks::add(c, &u3, "Same id, new address", 7))?;
            let reused = again == outer;
            crate::menu::run(&self.app, &format!("bmfold:{seq}:{outer}")).ok();
            sleep(Duration::from_millis(400));
            if tabs::url_of(&self.app, a).is_some_and(|u| u.contains("n=bmf-two") || (reused && u.contains("n=bmf-three"))) {
                return Err(format!("a deleted or reused bookmark id opened (reused {reused})"));
            }
            let _ = tabs_now;
            Ok(format!("nested bookmark opened in tab {a}; stale, used-up, foreign and removed items did nothing (id reused: {reused})"))
        })();
        self.bf_clean();
        let _ = tabs::close(&self.app, a);
        r
    }

    fn bf_stale_delete(&self) -> Result<String, String> {
        let db = self.app.state::<crate::db::Db>();
        let (u1, u2, u3) = (self.fx.url("127.0.0.1", "/findcount?n=bmf-d1"), self.fx.url("127.0.0.1", "/findcount?n=bmf-d2"), self.fx.url("127.0.0.1", "/findcount?n=bmf-d3"));
        let r = (|| {
            self.bf_make(&["Bmf Stale"], &[(&u1, "One"), (&u2, "Two")])?;
            let f = self.bf_folder("Bmf Stale").ok_or("no folder")?;
            let (b, s) = (f.bookmarks, f.digest.clone());
            // A bookmark arrives after the screen was drawn: the old digest is refused.
            self.bf_make(&["Bmf Stale"], &[(&u3, "Three")])?;
            let got = self.bf_invoke("delete_bookmark_folder", &format!("{{ id: {}, name: 'Bmf Stale', digest: '{s}' }}", f.id))?;
            let left = db.run(crate::bookmarks::list)?.iter().filter(|x| x.url.contains("bmf-d")).count();
            if !got.starts_with("err:") || !got.contains("changed") || left != b + 1 || self.bf_folder("Bmf Stale").is_none() {
                return Err(format!("the stale delete answered {got}; {left} bookmarks left, folder {:?}", self.bf_folder("Bmf Stale").map(|f| f.id)));
            }
            // A wrong name and a malformed digest are refused too.
            let fresh = self.bf_folder("Bmf Stale").ok_or("no folder")?.digest;
            for args in [format!("{{ id: {}, name: 'Other', digest: '{fresh}' }}", f.id), format!("{{ id: {}, name: 'Bmf Stale', digest: 'abc' }}", f.id)] {
                let got = self.bf_invoke("delete_bookmark_folder", &args)?;
                if !got.starts_with("err:") || self.bf_folder("Bmf Stale").is_none() {
                    return Err(format!("{args} answered {got}"));
                }
            }
            Ok(format!("{b} bookmarks listed, {left} after the new one; the stale digest, a wrong name and a bad digest removed nothing"))
        })();
        self.bf_clean();
        r
    }

    fn bf_fresh_delete(&self) -> Result<String, String> {
        let db = self.app.state::<crate::db::Db>();
        let (u1, u2, u3) = (self.fx.url("127.0.0.1", "/findcount?n=bmf-f1"), self.fx.url("127.0.0.1", "/findcount?n=bmf-f2"), self.fx.url("127.0.0.1", "/findcount?n=bmf-keep"));
        let r = (|| {
            self.bf_make(&["Bmf Fresh"], &[(&u1, "One")])?;
            self.bf_make(&["Bmf Fresh", "Bmf Deep"], &[(&u2, "Two")])?;
            self.bf_make(&["Bmf Keep"], &[(&u3, "Kept")])?;
            let f = self.bf_folder("Bmf Fresh").ok_or("no folder")?;
            if (f.bookmarks, f.folders) != (2, 1) {
                return Err(format!("the folder lists {} bookmarks and {} folders, not 2 and 1", f.bookmarks, f.folders));
            }
            let got = self.bf_invoke("delete_bookmark_folder", &format!("{{ id: {}, name: 'Bmf Fresh', digest: '{}' }}", f.id, f.digest))?;
            let left: Vec<String> = db.run(crate::bookmarks::list)?.into_iter().filter(|b| b.url.contains("bmf-")).map(|b| b.url).collect();
            if got != "ok:null" || left.len() != 1 || !left[0].contains("bmf-keep") || bmf_names(&db) != ["Bmf Keep"] {
                return Err(format!("the delete answered {got}; bookmarks left {left:?}, folders {:?}", bmf_names(&db)));
            }
            Ok("the folder, its subfolder and both bookmarks went; the other folder stayed".into())
        })();
        self.bf_clean();
        r
    }

    fn bf_sync(&self) -> Result<String, String> {
        let root = std::env::temp_dir().join(format!("iron-bf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let shared = root.join("shared");
        std::fs::create_dir_all(&shared).map_err(|e| e.to_string())?;
        let r = (|| {
            let (a, b) = (Peer::open(&root.join("a"), &shared), Peer::open(&root.join("b"), &shared));
            let url = "https://bmf-sync.test/one";
            if sync::enable(&a.env(), &shared, "A")? != (sync::Started::Created { flagged: 0 }) {
                return Err("A did not make the group".into());
            }
            let p = path(&["Bmf Work", "Bmf Docs"]);
            a.db.run(|c| {
                let f = crate::bookmarks::ensure_path(c, &p, 1)?;
                crate::bookmarks::add_in(c, url, "In a folder", 1, f)
            })?;
            if !matches!(a.tick()?, Status::Synced(_)) {
                return Err("A did not sync".into());
            }
            b.join()?;
            let at = |peer: &Peer| peer.db.run(|c| crate::bookmarks::path_of(c, url));
            if !at(&b)?.is_empty() || !bmf_names(&b.db).is_empty() {
                return Err(format!("B has the bookmark at {:?}, folders {:?}: folders must not sync", at(&b)?, bmf_names(&b.db)));
            }
            // B files it locally: no sync op. A renames it: B takes the title and keeps its folder.
            let ops = |peer: &Peer| peer.db.run(|c| c.query_row("SELECT count(*) FROM sync_ops", [], |r| r.get::<_, i64>(0)));
            let before = ops(&b)?;
            let id: i64 = b.db.run(|c| c.query_row("SELECT id FROM bookmarks WHERE url = ?1", [url], |r| r.get(0)))?;
            let f = b.db.run(|c| crate::bookmarks::add_folder(c, None, "Bmf Mine", 1))?.map_err(String::from)?;
            b.db.run(|c| crate::bookmarks::move_to(c, id, url, Some(f)))?.map_err(String::from)?;
            if ops(&b)? != before {
                return Err("a local move made a sync op".into());
            }
            a.db.run(|c| crate::bookmarks::add(c, url, "Renamed on A", 2))?;
            let (s, t) = (a.tick()?, b.tick()?);
            if !matches!((&s, &t), (Status::Synced(_), Status::Synced(_))) {
                return Err(format!("A {s:?}, B {t:?}"));
            }
            let title: String = b.db.run(|c| c.query_row("SELECT title FROM bookmarks WHERE url = ?1", [url], |r| r.get(0)))?;
            if title != "Renamed on A" || at(&b)? != ["Bmf Mine"] || at(&a)? != p {
                return Err(format!("B title {title:?}, B folder {:?}, A folder {:?}", at(&b)?, at(&a)?));
            }
            Ok("a folder did not sync (B got the bookmark at the top level); B's move made no op; A's rename reached B and B kept its folder".to_string())
        })();
        let _ = std::fs::remove_dir_all(&root);
        r
    }

    fn bf_card(&self) -> Result<String, String> {
        let db = self.app.state::<crate::db::Db>();
        let a = self.basics_tab("bf-card", "/findcount")?;
        let r = (|| {
            let url = tabs::url_of(&self.app, a).ok_or("the tab has no address")?;
            let id = db.run(|c| crate::bookmarks::add(c, &url, "Card page", 3))?;
            self.bf_make(&["Bmf Card"], &[])?;
            let f = self.bf_folder("Bmf Card").ok_or("no folder")?.id;
            self.chrome_eval("window.__TAURI_INTERNALS__.invoke('overlay_show', { spec: { kind: 'downloads', left: 700, top: 79, arrow: 150, tab: null, pair: null, pick: null, note: null } })")?;
            if wait_for(Duration::from_secs(15), || crate::overlay::is_on()).is_none() {
                return Err("the popover never came on screen".into());
            }
            let folder_of = || db.run(crate::bookmarks::list).ok().and_then(|l| l.into_iter().find(|b| b.id == id)).map(|b| b.folder_id);
            let before = ipc_guard::PASSED.load(Ordering::SeqCst);
            self.overlay_eval("window.__TAURI_INTERNALS__.invoke('list_bookmark_folders')")?;
            if !wait(|| ipc_guard::PASSED.load(Ordering::SeqCst) > before) {
                return Err("the popover could not list folders (no permission, or the guard refused)".into());
            }
            self.overlay_eval(&format!("window.__TAURI_INTERNALS__.invoke('bookmark_card_move', {{ tab: {a}, id: {id}, folder: {f} }})"))?;
            if !wait(|| folder_of() == Some(Some(f))) {
                return Err(format!("the move did not reach the bookmark: folder {:?}", folder_of()));
            }
            // A folder that is not there, and a bookmark id the tab is not on, change nothing.
            self.overlay_eval(&format!("window.__TAURI_INTERNALS__.invoke('bookmark_card_move', {{ tab: {a}, id: {id}, folder: 999999 }}).catch(() => {{}}); window.__TAURI_INTERNALS__.invoke('bookmark_card_move', {{ tab: {a}, id: {}, folder: null }}).catch(() => {{}})", id + 1000))?;
            sleep(Duration::from_millis(600));
            if folder_of() != Some(Some(f)) {
                return Err(format!("a wrong folder or bookmark id moved it: folder {:?}", folder_of()));
            }
            self.overlay_eval(&format!("window.__TAURI_INTERNALS__.invoke('bookmark_card_move', {{ tab: {a}, id: {id}, folder: null }})"))?;
            if !wait(|| folder_of() == Some(None)) {
                return Err("the move back to the bar did not happen".into());
            }
            Ok("the popover listed folders and moved the bookmark in, refused two wrong ids, and moved it back".into())
        })();
        let _ = self.chrome_eval("window.__TAURI_INTERNALS__.invoke('overlay_hide')");
        wait(|| !crate::overlay::is_on());
        let _ = db.run(|c| crate::bookmarks::list(c)?.into_iter().filter(|b| b.title == "Card page").try_for_each(|b| crate::bookmarks::remove(c, b.id).map(|_| ())));
        self.bf_clean();
        let _ = tabs::close(&self.app, a);
        r
    }

    fn bf_bar(&self) -> Result<String, String> {
        let db = self.app.state::<crate::db::Db>();
        let (u1, u2, u3) = (self.fx.url("127.0.0.1", "/findcount?n=bmf-b1"), self.fx.url("127.0.0.1", "/findcount?n=bmf-b2"), self.fx.url("127.0.0.1", "/findcount?n=bmf-b3"));
        let r = (|| {
            self.chrome_eval("window.__TAURI_INTERNALS__.invoke('set_setting', { name: 'bmbar', on: true })")?;
            if !wait(|| crate::bmbar::is_on()) {
                return Err("the bar did not turn on".into());
            }
            self.bf_make(&["Bmf Bar"], &[(&u1, "Inside one")])?;
            self.bf_make(&["Bmf Bar", "Bmf Under"], &[(&u2, "Inside two")])?;
            db.run(|c| crate::bookmarks::add(c, &u3, "Top one", 9))?;
            crate::card_changed(&self.app);
            let q = |js: &str| self.chrome_read(js);
            // Folders first, then the top-level bookmarks; bookmarks in a folder are not in the bar.
            let first = "(() => { const k = [...document.querySelectorAll('.bmrow > button')].map((b) => (b.classList.contains('bmf') ? 'F:' : 'B:') + b.textContent.trim()); return k.filter((x) => x.includes('Bmf Bar') || x.includes('Top one') || x.includes('Inside')).join('|'); })()";
            if !wait(|| q(first).is_ok_and(|s| s.contains("Top one"))) {
                return Err(format!("the bar shows {:?}", q(first)));
            }
            let shown = q(first)?;
            if !shown.starts_with("F:Bmf Bar|") || !shown.contains("B:Top one") || shown.contains("Inside") {
                return Err(format!("the bar shows {shown}"));
            }
            let f = self.bf_folder("Bmf Bar").ok_or("no folder")?;
            // Rename: the right-click item asks the chrome, which shows the box; Enter sends it.
            let seq = crate::menu::arm_folder_ctx(f.id, "Bmf Bar");
            crate::menu::run(&self.app, &format!("bmfctx:{}:{}:rename", seq + 1, f.id))?; // a stale number does nothing
            sleep(Duration::from_millis(300));
            if q("document.querySelector('.bmfedit') ? '1' : '0'")? == "1" {
                return Err("a stale right-click item showed the rename box".into());
            }
            crate::menu::run(&self.app, &format!("bmfctx:{seq}:{}:rename", f.id))?;
            if !wait(|| q("document.querySelector('.bmfedit') ? '1' : '0'").is_ok_and(|s| s == "1")) {
                return Err("Rename showed no box".into());
            }
            self.chrome_eval("{ const i = document.querySelector('.bmfedit'); i.value = 'Bmf Bar 2'; i.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); }")?;
            if !wait(|| self.bf_folder("Bmf Bar 2").is_some()) {
                return Err("the rename box changed nothing".into());
            }
            // Delete: a folder that holds something asks first, with Cancel focused; nothing goes yet.
            let f = self.bf_folder("Bmf Bar 2").ok_or("no folder")?;
            // The chrome must show the new name before Delete asks about it.
            if !wait(|| q("[...document.querySelectorAll('.bmrow .bmf')].map((b) => b.textContent.trim()).join('|')").is_ok_and(|s| s.contains("Bmf Bar 2"))) {
                return Err("the bar never showed the new folder name".into());
            }
            let seq = crate::menu::arm_folder_ctx(f.id, "Bmf Bar 2");
            crate::menu::run(&self.app, &format!("bmfctx:{seq}:{}:delete", f.id))?;
            let ask = "(document.querySelector('.bmask .bt') || {}).textContent || ''";
            if !wait(|| q(ask).is_ok_and(|s| s.contains("go too"))) {
                return Err(format!("Delete asked {:?}", q(ask)));
            }
            let text = q(ask)?;
            if text != "Delete \"Bmf Bar 2\"? Its 2 bookmarks and 1 folder go too." {
                return Err(format!("the question reads {text:?}"));
            }
            let on_cancel = "(document.activeElement && document.activeElement.classList.contains('bmcancel')) ? 'cancel' : String(document.activeElement && document.activeElement.className)";
            if q(on_cancel)? != "cancel" {
                return Err(format!("the focus is on {:?}, not Cancel", q(on_cancel)));
            }
            if self.bf_folder("Bmf Bar 2").is_none() {
                return Err("the folder went before OK".into());
            }
            self.chrome_eval("document.querySelector('.bmcancel').click()")?;
            if !wait(|| q("document.querySelector('.bmask') ? '1' : '0'").is_ok_and(|s| s == "0")) || self.bf_folder("Bmf Bar 2").is_none() {
                return Err("Cancel did not close the question and keep the folder".into());
            }
            let seq = crate::menu::arm_folder_ctx(f.id, "Bmf Bar 2");
            crate::menu::run(&self.app, &format!("bmfctx:{seq}:{}:delete", f.id))?;
            if !wait(|| q("document.querySelector('.bmdelete') ? '1' : '0'").is_ok_and(|s| s == "1")) {
                return Err("the question did not come back".into());
            }
            self.chrome_eval("document.querySelector('.bmdelete').click()")?;
            if !wait(|| self.bf_folder("Bmf Bar 2").is_none()) {
                return Err("OK did not delete the folder".into());
            }
            let left: Vec<String> = db.run(crate::bookmarks::list)?.into_iter().filter(|b| b.url.contains("bmf-b")).map(|b| b.url).collect();
            if left.len() != 1 || !left[0].contains("bmf-b3") {
                return Err(format!("bookmarks left {left:?}"));
            }
            Ok(format!("bar {shown}; rename box, question \"{text}\" with Cancel focused, then OK deleted the folder and its two bookmarks"))
        })();
        self.bf_clean();
        let _ = self.chrome_eval("window.__TAURI_INTERNALS__.invoke('set_setting', { name: 'bmbar', on: false })");
        r
    }
}
