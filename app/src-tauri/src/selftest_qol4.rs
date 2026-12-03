// IRON_ONLY_QOL4: comfort batch 4: the address bar calculator, trackpad pinch zoom, Translate Page with Claude
// in the page menu, Bookmark All Tabs, bookmarks HTML export and import, and dragging a download out of the
// list (suggest.rs, calc.rs, mac/pinch.rs, mac/pagemenu.rs, bmtools.rs, bmhtml.rs, downloads.rs).
// Hidden: no window shown, no panel, no drag session. The Save and Open panels are answered by the
// selftest seams, a pinch is a call of the same function the `magnifyWithEvent:` method calls, and the
// drag counts at the point where the native session would start. Pages are the selftest's own fixtures.
use super::*;
use crate::mac::{pagemenu, pinch};
use objc2::runtime::AnyObject;
use tauri::Listener;

impl Run {
    pub(super) fn qol4_group(&mut self) {
        tabs::GESTURE_FOR_TESTS.store(true, Ordering::SeqCst);
        let r = self.qol4_calc();
        self.report("calculator: \"2+3*4\" gives a top row \"= 14\"; \"2+\", \"1/0\", \"3.14\", plain words and a 300 character sum give none", r);
        let r = self.qol4_pinch();
        self.report("pinch: the view's class has Iron's gesture-not-handled override (magnifyWithEvent: is left to WebKit); the Settings switch turns it off; a simulated pinch steps the tab's zoom and the stored site zoom like Cmd+plus and Cmd+minus, and a tab behind does nothing", r);
        let r = self.qol4_translate();
        self.report("translate: the page menu item (and the View item's new title) sends the fixed translate question to the chrome for the shown tab only", r);
        let r = self.qol4_all_tabs();
        self.report("bookmark all tabs: the menu action makes one folder named with the date holding the open tabs; a second press adds nothing and makes no folder", r);
        let r = self.qol4_export_import();
        self.report("bookmarks HTML: export through the Save seam escapes a <script> title, nests folders, parses back with the right count; import of it adds only the missing ones into one new folder; a 17 MB file and a folder are refused", r);
        let r = self.qol4_drag();
        self.report("drag out: a finished download passes the file id checks and is counted once; a swapped file, an unknown row and a stored no-id marker are refused", r);
        println!("NEEDS ALI Type 2+3*4 in the address bar: the top row says = 14, Enter still searches, clicking the row or arrowing to it and Enter copies 14. Pinch on a trackpad over a page: the zoom steps like Cmd+plus and the pill shows it; reload keeps it for the site. Right-click a page: Translate Page with Claude opens the sidebar and asks. Cmd+Shift+D with a few tabs open: a folder named Tabs <date> in Bookmarks. File > Export Bookmarks saves an .html file; Import Bookmarks from HTML brings it into Imported bookmarks. Finish a download, then drag its row from the downloads list onto the Desktop or a Finder window: a copy lands there and the original stays.");
    }

    fn qol4_zoom(&self, id: u32) -> f64 {
        tabs::snapshot(&self.app).tabs.iter().find(|t| t.id == id).map_or(-1.0, |t| t.zoom)
    }

    fn qol4_calc(&self) -> Result<String, String> {
        let top = |q: &str| -> Result<Option<(String, String)>, String> {
            Ok(crate::suggest::run(&self.app, q)?.into_iter().find(|s| s.kind == "calc").map(|s| (s.title, s.url)))
        };
        let first = crate::suggest::run(&self.app, "2+3*4")?;
        if first.first().map(|s| (s.kind, s.title.as_str(), s.url.as_str())) != Some(("calc", "= 14", "2+3*4")) {
            return Err(format!("2+3*4 gave {:?}", first.first()));
        }
        if top("(2+3)*4 - 1")?.map(|t| t.0) != Some("= 19".into()) || top("2 + 3 * (4 - 1) ^ 2")?.map(|t| t.0) != Some("= 29".into()) {
            return Err("a sum with brackets or a power gave the wrong row".into());
        }
        for q in ["2+", "1/0", "3.14", "rust", "7", "(((", "2**3", "12-25-26", "10-4", &format!("1{}", "+1".repeat(150))] {
            if let Some(t) = top(q)? {
                return Err(format!("{q:?} gave a calc row {t:?}"));
            }
        }
        Ok("2+3*4 = 14 first; brackets and power right; 8 non-sums gave no calc row".into())
    }

    fn qol4_pinch(&self) -> Result<String, String> {
        let a = self.basics_tab("qol4pa", "/page")?;
        let mut made = vec![a];
        let result = (|| {
            tabs::switch(&self.app, a)?;
            if !wait(|| tabs::active_id(&self.app) == Some(a)) {
                return Err("the page did not become active".to_string());
            }
            tabs::zoom_reset(&self.app, a)?;
            let view = self.qol2_view(a)?;
            let hooked = self.on_main(move || pinch::installed(view as *mut AnyObject))?;
            if hooked.is_empty() {
                return Err("the view's class has no gesture-not-handled override of Iron's (the private selector is gone?)".into());
            }
            println!("INFO   pinch hook on {hooked:?}");
            let url = tabs::snapshot(&self.app).tabs.iter().find(|t| t.id == a).map(|t| t.url.clone()).ok_or("no tab")?;
            let feed = |d: f64, began: bool, tab: u32| {
                let app = self.app.clone();
                self.on_main(move || pinch::feed(&app, tab, d, began))
            };
            // Out: 0.25 is one step (100% to 110%), stored for the site.
            let n = feed(0.25, true, a)?;
            let (z, stored) = (self.qol4_zoom(a), crate::sitezoom::level_for(&self.app, &url));
            if n != 1 || (z - 1.1).abs() > 1e-6 || (stored - 1.1).abs() > 1e-6 {
                return Err(format!("pinch out: steps {n}, tab zoom {z}, stored {stored}"));
            }
            // Two small events of one gesture add up to one step down, and a new gesture drops the rest.
            let (n1, n2) = (feed(-0.15, true, a)?, feed(-0.15, false, a)?);
            let (z, stored) = (self.qol4_zoom(a), crate::sitezoom::level_for(&self.app, &url));
            if (n1, n2) != (0, -1) || (z - 1.0).abs() > 1e-6 || (stored - 1.0).abs() > 1e-6 {
                return Err(format!("pinch in: steps {n1},{n2}, tab zoom {z}, stored {stored}"));
            }
            if feed(f64::NAN, true, a)? != 0 || feed(0.15, true, a)? != 0 || feed(0.1, false, a)? != 1 || feed(0.0, true, a)? != 0 {
                return Err("a bad value, or the leftover of an older gesture, moved the zoom".into());
            }
            tabs::zoom_reset(&self.app, a)?;
            // The Settings switch: off, a pinch does nothing; the saved choice is a marker file; on again.
            let app = self.app.clone();
            self.on_main(move || pinch::set(&app, false))??;
            let (off_steps, marker) = (feed(0.5, true, a)?, self.app.state::<crate::db::DataDir>().0.join("pinch-off").is_file());
            let app = self.app.clone();
            self.on_main(move || pinch::set(&app, true))??;
            let marker_gone = !self.app.state::<crate::db::DataDir>().0.join("pinch-off").exists();
            let settings = crate::settings::get().pinch;
            if off_steps != 0 || !marker || !marker_gone || settings != Some(true) || (self.qol4_zoom(a) - 1.0).abs() > 1e-6 {
                return Err(format!("switch: off steps {off_steps}, marker {marker}, removed {marker_gone}, settings {settings:?}"));
            }
            // A tab that is not shown does nothing.
            let b = self.basics_tab("qol4pb", "/page")?;
            made.push(b);
            tabs::switch(&self.app, b)?;
            wait(|| tabs::active_id(&self.app) == Some(b));
            let behind = feed(0.9, true, a)?;
            if behind != 0 || (self.qol4_zoom(a) - 1.0).abs() > 1e-6 {
                return Err(format!("a tab behind took {behind} steps, zoom {}", self.qol4_zoom(a)));
            }
            Ok(format!("class hooked on {hooked:?}; switch off did nothing; 0.25 = one step to 110% and stored; two 0.15 events = one step back to 100%; NaN, leftovers and a hidden tab did nothing"))
        })();
        for id in made {
            let _ = tabs::zoom_reset(&self.app, id);
            let _ = tabs::close(&self.app, id);
        }
        result
    }

    fn qol4_translate(&self) -> Result<String, String> {
        // The chrome asks through claude_ask, so the fake `claude` must be in place first (never the real one).
        let fake = self.ensure_fake()?;
        *crate::claude::test::BIN.lock().unwrap() = Some(fake.clone());
        let result = self.qol4_translate_with(&fake);
        crate::claude::test::BIN.lock().unwrap().take();
        result
    }

    fn qol4_translate_with(&self, fake: &std::path::Path) -> Result<String, String> {
        let a = tabs::open(&self.app, Url::parse(&self.fx.url("127.0.0.1", "/claude")).unwrap())?;
        let b = self.basics_tab("qol4tb", "/page")?;
        let got = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
        let g = got.clone();
        let handler = self.app.listen_any("translate-page", move |e| g.lock().unwrap().push(e.payload().to_string()));
        let result = (|| {
            if !wait(|| tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == a && t.loaded)) {
                return Err("the claude fixture did not load".to_string());
            }
            tabs::switch(&self.app, a)?;
            if !wait(|| tabs::active_id(&self.app) == Some(a)) {
                return Err("tab a did not become active".to_string());
            }
            sleep(Duration::from_millis(500));
            if !wait(|| !crate::claude::test::busy()) {
                return Err("a job was still running".into());
            }
            std::fs::write(fake.with_extension("mode"), "stream").map_err(|e| e.to_string())?;
            let _ = std::fs::remove_file(fake.with_extension("rec"));
            let (va, vb) = (self.qol2_view(a)?, self.qol2_view(b)?);
            let mk = move |app: &AppHandle, view: usize| {
                let m = Self::qol2_menu(app, view, &[("Back", "WKMenuItemIdentifierGoBack")]);
                pagemenu::add_dev_items(app, &m, view);
                m
            };
            // A menu made for the tab behind: no event, no job.
            let app = self.app.clone();
            let (titles, behind) = self.on_main(move || (Self::qol2_titles(&mk(&app, va)), pagemenu::press(&mk(&app, vb), "Translate Page with Claude")))?;
            if titles != ["Back", "", "Translate Page with Claude", "View Page Source"] || !behind {
                return Err(format!("the page menu is {titles:?}, pressed behind {behind}"));
            }
            sleep(Duration::from_millis(800));
            if !got.lock().unwrap().is_empty() || fake.with_extension("rec").exists() {
                return Err("a menu made for the tab behind sent a question or started a job".into());
            }
            // The shown tab: the chrome opens the sidebar and asks; the fake records what it was sent.
            let texts = text_requests();
            let app = self.app.clone();
            if !self.on_main(move || pagemenu::press(&mk(&app, va), "Translate Page with Claude"))? {
                return Err("the item has no action".into());
            }
            let question = crate::claude::translate_question(&crate::menu::preferred_language());
            let want = serde_json::to_string(&question).map_err(|e| e.to_string())?;
            let rec = self.claude_rec().map_err(|e| format!("{e}; event {:?}; sidebar {:?}; chrome says {:?}", got.lock().unwrap(), self.chrome_read(SIDEBAR_STATE), self.chrome_read("document.querySelector('aside')?.innerText?.slice(0, 300) ?? 'no aside'")))?;
            let done = wait(|| !crate::claude::test::busy());
            let stdin = rec["stdin"].as_str().unwrap_or("");
            let page = stdin.split("</page>").next().unwrap_or("");
            let sidebar = wait(|| self.chrome_read(SIDEBAR_STATE).is_ok_and(|s| s == "open"));
            let seen = got.lock().unwrap().clone();
            if seen != [want.clone()] || !sidebar || !done || !stdin.ends_with(&format!("<question>\n{question}\n</question>\n")) || !page.contains("Iron claude fixture") || text_requests() != texts + 1 {
                return Err(format!("event {seen:?} (wanted {want}), sidebar open {sidebar}, job done {done}, stdin {stdin:?}, text requests {texts} -> {}", text_requests()));
            }
            let menu = self.app.menu().ok_or("no menu set")?;
            let title = menu.items().map_err(|e| e.to_string())?.into_iter().filter_map(|k| k.as_submenu().cloned()).find_map(|m| m.get(crate::menu::TRANSLATE_PAGE)).and_then(|i| i.as_menuitem().and_then(|m| m.text().ok()));
            if title.as_deref() != Some("Translate Page with Claude") {
                return Err(format!("the View item is titled {title:?}"));
            }
            self.claude_gone(&rec)?;
            // A source tab (about:blank with text) is not a web page: the item does nothing there.
            let before: Vec<u32> = tabs::snapshot(&self.app).tabs.iter().map(|t| t.id).collect();
            crate::menu::run(&self.app, "view_source")?;
            let src = self.qol3_new_after(a, &before)?;
            let shown = wait(|| tabs::snapshot(&self.app).active == Some(src));
            crate::menu::run(&self.app, crate::menu::TRANSLATE_PAGE)?;
            let vs = self.qol2_view(src)?;
            let app = self.app.clone();
            self.on_main(move || pagemenu::press(&mk(&app, vs), "Translate Page with Claude"))?;
            sleep(Duration::from_millis(800));
            let _ = tabs::close(&self.app, src);
            if !shown || got.lock().unwrap().len() != 1 {
                return Err(format!("a source tab (shown {shown}) sent {} events in all", got.lock().unwrap().len()));
            }
            Ok(format!("page menu: Back, separator, Translate Page with Claude, View Page Source; chosen for a tab behind it or on a source tab it did nothing; for the shown tab the chrome got {want}, the sidebar opened and the fake claude was sent \"{question}\" after the page part, one text request; View item retitled"))
        })();
        self.app.unlisten(handler);
        for id in [a, b] {
            let _ = tabs::close(&self.app, id);
        }
        result
    }

    fn qol4_folder(&self, name: &str, parent: Option<i64>) -> Option<crate::bookmarks::Folder> {
        self.app.state::<crate::db::Db>().run(crate::bookmarks::list_folders).ok()?.into_iter().find(|f| f.name == name && f.parent_id == parent)
    }

    fn qol4_all_tabs(&self) -> Result<String, String> {
        let a = self.basics_tab("qol4ba", "/page")?;
        let b = self.basics_tab("qol4bb", "/page")?;
        let db = self.app.state::<crate::db::Db>();
        let name = format!("Tabs {}", crate::sync::today());
        let result = (|| {
            let marks = db.run(crate::bookmarks::list)?;
            let urls: Vec<String> = tabs::snapshot(&self.app).tabs.iter().filter(|t| t.url.starts_with("http")).map(|t| t.url.clone()).collect();
            let want: Vec<&String> = urls.iter().filter(|u| !marks.iter().any(|m| &m.url == *u)).collect();
            let (folders0, marks0) = (db.run(crate::bookmarks::list_folders)?.len(), marks.len());
            if self.qol4_folder(&name, None).is_some() {
                return Err("a folder of today already existed".into());
            }
            let done = crate::bmtools::ALL_DONE.load(Ordering::SeqCst);
            crate::menu::run(&self.app, "bookmark_all")?;
            if !wait(|| crate::bmtools::ALL_DONE.load(Ordering::SeqCst) > done) {
                return Err("the first press did not finish".into());
            }
            let f = self.qol4_folder(&name, None).ok_or("no folder named with the date")?;
            let inside: Vec<String> = db.run(crate::bookmarks::list)?.into_iter().filter(|m| m.folder_id == Some(f.id)).map(|m| m.url).collect();
            let mut inside_sorted = inside.clone();
            inside_sorted.sort();
            let mut want_sorted: Vec<String> = want.iter().map(|u| (*u).clone()).collect();
            want_sorted.sort();
            if inside_sorted != want_sorted || !want_sorted.iter().any(|u| u.contains("qol4ba")) || !want_sorted.iter().any(|u| u.contains("qol4bb")) {
                return Err(format!("the folder holds {inside_sorted:?}, wanted {want_sorted:?}"));
            }
            let (folders1, marks1) = (db.run(crate::bookmarks::list_folders)?.len(), db.run(crate::bookmarks::list)?.len());
            if folders1 != folders0 + 1 || marks1 != marks0 + want_sorted.len() {
                return Err(format!("folders {folders0} -> {folders1}, bookmarks {marks0} -> {marks1}"));
            }
            crate::menu::run(&self.app, "bookmark_all")?;
            if !wait(|| crate::bmtools::ALL_DONE.load(Ordering::SeqCst) > done + 1) {
                return Err("the second press did not finish".into());
            }
            let (folders2, marks2) = (db.run(crate::bookmarks::list_folders)?.len(), db.run(crate::bookmarks::list)?.len());
            if (folders2, marks2) != (folders1, marks1) {
                return Err(format!("a second press changed things: folders {folders2}, bookmarks {marks2}"));
            }
            Ok(format!("one folder \"{name}\" with {} open tabs; a second press changed nothing", want_sorted.len()))
        })();
        let _ = db.run(|c| {
            c.execute("DELETE FROM bookmarks WHERE folder_id IN (SELECT id FROM bookmark_folders WHERE name LIKE 'Tabs %')", [])?;
            c.execute("DELETE FROM bookmark_folders WHERE name LIKE 'Tabs %'", [])
        });
        for id in [a, b] {
            let _ = tabs::close(&self.app, id);
        }
        result
    }

    fn qol4_export_import(&self) -> Result<String, String> {
        let db = self.app.state::<crate::db::Db>();
        let dir = std::env::temp_dir().join(format!("iron-qol4-{}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let file = dir.join("out.html");
        let now = crate::db::now_ms();
        let hostile = "<script>alert(1)</script>";
        let tidy = || {
            let _ = db.run(|c| {
                c.execute("DELETE FROM bookmarks WHERE url LIKE 'https://q4.test/%'", [])?;
                c.execute("DELETE FROM bookmark_folders WHERE name IN ('Q4 <b>top', 'Q4 \"deep\"', ?1)", [crate::bmtools::IMPORT_FOLDER])
            });
            *crate::mac::pagetools::TEST_PICK.lock().unwrap() = None;
        };
        let result = (|| {
            let top = db.run(|c| crate::bookmarks::add_folder(c, None, "Q4 <b>top", now))?.map_err(str::to_string)?;
            let deep = db.run(|c| crate::bookmarks::add_folder(c, Some(top), "Q4 \"deep\"", now))?.map_err(str::to_string)?;
            db.run(|c| {
                crate::bookmarks::add_in(c, "https://q4.test/a?x=1&y=2", hostile, now, Some(top))?;
                crate::bookmarks::add_in(c, "https://q4.test/b", "It's deep", now, Some(deep))?;
                crate::bookmarks::add_in(c, "https://q4.test/c", "Top level", now, None)
            })?;
            let total = db.run(crate::bookmarks::list)?.len();
            *crate::mac::pagetools::TEST_PICK.lock().unwrap() = Some(Some(file.clone()));
            crate::menu::run(&self.app, crate::menu::BM_EXPORT)?;
            if !wait(|| file.exists()) {
                return Err("no export file".into());
            }
            let html = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
            if html.contains("<script>") || !html.contains("&lt;script&gt;alert(1)&lt;/script&gt;") || !html.contains("Q4 &lt;b&gt;top") || !html.contains("x=1&amp;y=2") {
                return Err(format!("the file is not escaped: {html}"));
            }
            let crate::bmhtml::Parsed { items, folders, cut, .. } = crate::bmhtml::parse(&html, now);
            let q4 = |u: &str| items.iter().find(|i| i.0 == u).cloned();
            let (ia, ib, ic) = (q4("https://q4.test/a?x=1&y=2"), q4("https://q4.test/b"), q4("https://q4.test/c"));
            let ti = folders.iter().position(|f| f.name == "Q4 <b>top");
            let di = folders.iter().position(|f| f.name == "Q4 \"deep\"");
            if cut || items.len() != total || ti.is_none() || di.is_none() || folders[di.unwrap()].parent != ti {
                return Err(format!("parsed {} of {total} bookmarks, cut {cut}, folders {folders:?}", items.len()));
            }
            if ia.as_ref().map(|i| (i.1.as_str(), i.3)) != Some((hostile, ti)) || ib.as_ref().map(|i| (i.1.as_str(), i.3)) != Some(("It's deep", di)) || ic.map(|i| i.3) != Some(None) {
                return Err(format!("titles or folders did not round trip: {ia:?} {ib:?}"));
            }
            // Import: remove the three, bring the file back. The others in the file are known and skipped.
            tidy();
            let (added, skipped, cut) = crate::bmtools::import_file(&self.app, &file)?;
            let root = self.qol4_folder(crate::bmtools::IMPORT_FOLDER, None).ok_or("no import folder")?;
            let t = self.qol4_folder("Q4 <b>top", Some(root.id)).ok_or("no top folder under the import")?;
            let d = self.qol4_folder("Q4 \"deep\"", Some(t.id)).ok_or("no deep folder under it")?;
            let marks = db.run(crate::bookmarks::list)?;
            let at = |u: &str| marks.iter().find(|m| m.url == u).map(|m| (m.title.clone(), m.folder_id));
            if (added, skipped, cut) != (3, total - 3, false)
                || at("https://q4.test/a?x=1&y=2") != Some((hostile.into(), Some(t.id)))
                || at("https://q4.test/b") != Some(("It's deep".into(), Some(d.id)))
                || at("https://q4.test/c") != Some(("Top level".into(), Some(root.id)))
            {
                return Err(format!("import: added {added}, skipped {skipped} (total {total}), cut {cut}"));
            }
            // Refusals: a folder, and a file over the cap (a sparse file, so it costs nothing on disk).
            let big = dir.join("big.html");
            std::fs::File::create(&big).and_then(|f| f.set_len(crate::bmhtml::MAX_BYTES + 10)).map_err(|e| e.to_string())?;
            let (e1, e2) = (crate::bmtools::import_file(&self.app, &dir), crate::bmtools::import_file(&self.app, &big));
            if e1.is_ok() || !e2.as_ref().is_err_and(|e| e.contains("too big")) {
                return Err(format!("a folder gave {e1:?}, a 17 MB file gave {e2:?}"));
            }
            Ok(format!("exported {total} bookmarks escaped (script title as text), parsed back all {total} with nesting and titles; import added 3 and skipped {} known into \"{}\"; folder and 17 MB file refused", total - 3, crate::bmtools::IMPORT_FOLDER))
        })();
        tidy();
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    fn qol4_drag(&self) -> Result<String, String> {
        use downloads::DRAGGED;
        let db = self.app.state::<crate::db::Db>();
        let (row, path) = self.one_download("q4drag")?;
        let gone = |p: &std::path::Path, id: i64| {
            let _ = std::fs::remove_file(p);
            let _ = db.run(|c| c.execute("DELETE FROM downloads WHERE id = ?1", [id]));
        };
        let before = DRAGGED.load(Ordering::SeqCst);
        let good = downloads::drag_out(&self.app, "overlay", row.id);
        let after_good = DRAGGED.load(Ordering::SeqCst);
        let source = downloads::drag_source(&self.app, row.id);
        // A swapped file: same size, old write time, quarantined, a different file.
        let swap = path.with_extension("swap");
        let swapped = (|| -> Result<(), String> {
            std::fs::write(&swap, "#".repeat(DL_BODY.len())).map_err(|e| e.to_string())?;
            crate::mac::ensure_quarantine(&swap)?;
            let old = std::time::UNIX_EPOCH + Duration::from_millis(row.finished_ms.unwrap_or(0).saturating_sub(60_000) as u64);
            std::fs::File::options().write(true).open(&swap).and_then(|f| f.set_modified(old)).map_err(|e| e.to_string())?;
            std::fs::rename(&swap, &path).map_err(|e| e.to_string())
        })();
        let refused = downloads::drag_out(&self.app, "overlay", row.id);
        let unknown = downloads::drag_out(&self.app, "overlay", 999_999);
        // The no-id marker (0, 0) is refused too, even for a file that is still the real one.
        let marker = db.run(|c| c.execute("UPDATE downloads SET file_ino = 0, file_birth = 0 WHERE id = ?1", [row.id]));
        let nomark = downloads::drag_out(&self.app, "overlay", row.id);
        let counted = DRAGGED.load(Ordering::SeqCst) - before;
        gone(&path, row.id);
        let _ = std::fs::remove_file(&swap);
        swapped?;
        marker?;
        if good.is_err() || source.as_ref().ok() != Some(&path) || after_good != before + 1 {
            return Err(format!("a finished file: drag {good:?}, source {source:?}, counted {}", after_good - before));
        }
        if !refused.as_ref().is_err_and(|e| e.contains("replaced")) || !unknown.as_ref().is_err_and(|e| e.contains("no such")) || !nomark.as_ref().is_err_and(|e| e.contains("no recorded file id")) || counted != 1 {
            return Err(format!("swapped {refused:?}, unknown {unknown:?}, no-id {nomark:?}, counted {counted}"));
        }
        Ok("a finished file passed once (counted 1) and returned its own path; the swapped file said replaced; an unknown row said no such download; the no-id marker said no recorded file id; nothing more was counted".into())
    }
}
