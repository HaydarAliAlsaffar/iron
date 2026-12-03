// IRON_ONLY_SMALL: a link's new tab goes after its opener (tabs.rs), the bookmark card's rename and
// remove (main.rs card_*), and the downloads warning, Delete and Clear list (downloads.rs).
// Hidden: pages load in the selftest's own hidden tabs, no panel or menu opens, nothing takes focus.
// The Trash call is counted, never made (selftest build of downloads::trash).
use super::*;
use std::path::PathBuf;

impl Run {
    pub(super) fn small_group(&mut self) {
        let r = self.small_tab_place();
        self.report("new tab place: links open right after their opener and stack in order; a plain new tab (Cmd+T) goes to the end", r);
        let r = self.small_card();
        self.report("bookmark card: rename keeps the id, address and date; remove drops it; a page that is not bookmarked is refused", r);
        let r = self.small_overlay_acl();
        self.report("popover ACL: the 5 new commands pass Tauri's ACL for the popover and reach the guard", r);
        let r = self.small_downloads();
        self.report("downloads: risky types are flagged, Delete goes to the Trash path and drops the row, Clear list keeps running rows and never touches a file", r);
        println!("NEEDS ALI click the star on a page: a card opens with the name, Remove and Done. Download a .dmg or .sh: a warning with Keep and Delete shows. Try Clear list and the search box in Downloads.");
    }

    fn small_order(&self) -> Vec<u32> {
        tabs::snapshot(&self.app).tabs.iter().map(|t| t.id).collect()
    }

    fn small_tab_place(&self) -> Result<String, String> {
        let (a, b, c) = (self.basics_tab("place-a", "/findcount")?, self.basics_tab("place-b", "/findcount")?, self.basics_tab("place-c", "/findcount")?);
        let mut made = vec![];
        let result = (|| {
            tabs::switch(&self.app, a)?;
            if !wait(|| tabs::snapshot(&self.app).active == Some(a)) {
                return Err("tab a did not become active".to_string());
            }
            for n in ["l1", "l2"] {
                let url = Url::parse(&self.fx.url("127.0.0.1", &format!("/findcount?n=place-{n}"))).unwrap();
                if !tabs::open_link(&self.app, a, &url, true) {
                    return Err(format!("link {n} was refused"));
                }
                made = self.small_order().into_iter().filter(|t| ![a, b, c].contains(t)).collect();
            }
            let order = self.small_order();
            let at = order.iter().position(|&t| t == a).ok_or("tab a is gone")?;
            if made.len() != 2 || order[at + 1] != made[0] || order[at + 2] != made[1] || order[at + 3] != b || order.last() != Some(&c) {
                return Err(format!("order {order:?}, made {made:?}"));
            }
            // A plain new tab: the end.
            let plain = tabs::open(&self.app, Url::parse(&self.fx.url("127.0.0.1", "/findcount?n=place-t")).unwrap())?;
            made.push(plain);
            if self.small_order().last() != Some(&plain) {
                return Err(format!("a plain new tab is not last: {:?}", self.small_order()));
            }
            Ok("a, link 1, link 2, b, c; the plain tab last".to_string())
        })();
        for id in made.into_iter().chain([a, b, c]) {
            let _ = tabs::close(&self.app, id);
        }
        result
    }

    fn small_card(&self) -> Result<String, String> {
        let id = self.basics_tab("card", "/findcount")?;
        let result = (|| {
            let url = tabs::url_of(&self.app, id).ok_or("no address")?;
            if crate::card_rename(&self.app, id, 1, "x").is_ok() || crate::card_remove(&self.app, id, 1).is_ok() {
                return Err("a page that is not bookmarked was accepted".to_string());
            }
            let db = self.app.state::<crate::db::Db>();
            let first = db.run(|c| crate::bookmarks::add(c, &url, "Old name", 1234))?;
            if crate::card_rename(&self.app, id, first + 1, "Wrong").is_ok() || crate::card_remove(&self.app, id, first + 1).is_ok() {
                return Err("a card with another bookmark's id was accepted".into());
            }
            crate::card_rename(&self.app, id, first, "New name")?;
            let rows = db.run(crate::bookmarks::list)?;
            let row = rows.iter().find(|b| b.url == url).ok_or("the bookmark is gone after a rename")?;
            if row.id != first || row.title != "New name" || row.created_ms != 1234 {
                return Err(format!("after rename: {row:?}"));
            }
            crate::card_rename(&self.app, id, first, "  ")?;
            let blank = db.run(crate::bookmarks::list)?.into_iter().find(|b| b.url == url).map(|b| b.title);
            if blank.as_deref() != Some(url.as_str()) {
                return Err(format!("a blank name became {blank:?}"));
            }
            crate::card_remove(&self.app, id, first)?;
            if db.run(crate::bookmarks::list)?.iter().any(|b| b.url == url) {
                return Err("remove left the bookmark".into());
            }
            Ok("renamed in place (same id and date), blank name falls back to the address, removed, unbookmarked page refused".into())
        })();
        let _ = tabs::close(&self.app, id);
        result
    }

    fn small_downloads(&self) -> Result<String, String> {
        use crate::downloads::{self, TRASHED};
        let dir = self.app.state::<downloads::Downloads>().dir().ok_or("downloads folder not set")?.to_path_buf();
        let db = self.app.state::<crate::db::Db>();
        let add = |name: &str, state: &str| -> Result<(i64, PathBuf), String> {
            let path = dir.join(name);
            std::fs::write(&path, "x").map_err(|e| e.to_string())?;
            let id = db.run(|c| {
                c.execute("INSERT INTO downloads (url, path, state, bytes, started_ms, finished_ms) VALUES (?1, ?2, ?3, 1, 1, ?4)", rusqlite::params!["https://small.example/f", path.to_string_lossy(), state, crate::db::now_ms()])?;
                Ok(c.last_insert_rowid())
            })?;
            Ok((id, path))
        };
        let (risky, risky_path) = add("small-risky.command", "done")?;
        let (plain, plain_path) = add("small-plain.txt", "done")?;
        let (running, running_path) = add("small-running.sh", "running")?;
        let (failed, failed_path) = add("small-failed.txt", "failed")?;
        let (kept, kept_path) = add("small-kept.bin", "kept")?;
        let (recovered, recovered_path) = add("small-recovered.pkg", "recovered")?;
        let (newer, newer_path) = add("small-newer.sh", "done")?;
        let (rewrite, rewrite_path) = add("small-rewrite.sh", "done")?;
        let (noq, noq_path) = add("small-noq.bin", "no-quarantine")?;
        let (blocked, blocked_path) = add("small-blocked.bin", "blocked")?;
        let result = (|| {
            let rows = db.run(downloads::list)?;
            let flag = |id: i64| rows.iter().find(|r| r.id == id).map(|r| r.risky);
            if flag(risky) != Some(true) || flag(plain) != Some(false) || flag(running) != Some(true) {
                return Err(format!("risky flags: {:?} {:?} {:?}", flag(risky), flag(plain), flag(running)));
            }
            if downloads::trash(&self.app, running).is_ok() || downloads::trash(&self.app, failed).is_ok() || downloads::trash(&self.app, i64::MAX - 1).is_ok() {
                return Err("Delete took a download that is not finished, or an unknown id".into());
            }
            // The row says 1 byte; a different file under that name (an old row, a newer file) is refused.
            std::fs::write(&newer_path, "a different, longer file").map_err(|e| e.to_string())?;
            if downloads::trash(&self.app, newer).is_ok() {
                return Err("Delete took a file that is not the one the row recorded".into());
            }
            // Same size, written after Iron finished it: refused too.
            std::thread::sleep(Duration::from_millis(50));
            std::fs::write(&rewrite_path, "y").map_err(|e| e.to_string())?;
            if downloads::trash(&self.app, rewrite).is_ok() {
                return Err("Delete took a file rewritten at the same size after it finished".into());
            }
            if flag(recovered) != Some(true) {
                return Err("a recovered .pkg row is not flagged".into());
            }
            let before = TRASHED.load(Ordering::SeqCst);
            downloads::trash(&self.app, recovered)?;
            if TRASHED.load(Ordering::SeqCst) != before + 1 || db.run(downloads::list)?.iter().any(|r| r.id == recovered) {
                return Err("Delete refused or kept a recovered row".into());
            }
            let before = TRASHED.load(Ordering::SeqCst);
            downloads::trash(&self.app, risky)?;
            if TRASHED.load(Ordering::SeqCst) != before + 1 || db.run(downloads::list)?.iter().any(|r| r.id == risky) {
                return Err("Delete did not take the Trash path and drop the row".into());
            }
            downloads::clear(&self.app)?;
            let left: Vec<i64> = db.run(downloads::list)?.iter().map(|r| r.id).collect();
            if !left.contains(&running) || !left.contains(&kept) || left.contains(&plain) || left.contains(&failed) || left.contains(&newer) || left.contains(&rewrite) || !left.contains(&noq) || !left.contains(&blocked) {
                return Err(format!("after Clear list: {left:?}"));
            }
            if ![&plain_path, &running_path, &failed_path, &kept_path, &newer_path, &rewrite_path, &noq_path, &blocked_path].iter().all(|p| p.exists()) {
                return Err("Clear list removed a file".into());
            }
            Ok("flags right, Delete refused for unfinished, unknown and a changed file, one Trash call each for a done and a recovered row, Clear list kept the running and kept rows and every file".into())
        })();
        let _ = db.run(|c| c.execute("DELETE FROM downloads WHERE url = 'https://small.example/f'", []));
        for p in [&risky_path, &plain_path, &running_path, &failed_path, &kept_path, &recovered_path, &newer_path, &rewrite_path, &noq_path, &blocked_path] {
            let _ = std::fs::remove_file(p);
        }
        result
    }

    // The popover calls each new command through IPC: an ACL refusal never reaches the guard, so the
    // guard counter going up by 5 means all five were allowed for the popover.
    fn small_overlay_acl(&self) -> Result<String, String> {
        self.chrome_eval("window.__TAURI_INTERNALS__.invoke('overlay_show', { spec: { kind: 'downloads', left: 700, top: 79, arrow: 150, tab: null, pair: null, pick: null, note: null } })")?;
        if !wait_for(Duration::from_secs(15), || crate::overlay::is_on()).is_some() {
            return Err("the popover never came on screen".into());
        }
        let before = ipc_guard::PASSED.load(Ordering::SeqCst);
        self.overlay_eval("for (const [c, a] of [['delete_download', { id: 999999 }], ['clear_downloads', {}], ['bookmark_card', { tab: 999999 }], ['bookmark_card_rename', { tab: 999999, id: 1, title: 'x' }], ['bookmark_card_remove', { tab: 999999, id: 1 }]]) window.__TAURI_INTERNALS__.invoke(c, a).catch(() => {})")?;
        let ok = wait(|| ipc_guard::PASSED.load(Ordering::SeqCst) >= before + 5);
        let _ = self.chrome_eval("window.__TAURI_INTERNALS__.invoke('overlay_hide')");
        wait(|| !crate::overlay::is_on());
        if ok {
            Ok("delete_download, clear_downloads, bookmark_card, bookmark_card_rename and bookmark_card_remove all reached the guard from the popover".into())
        } else {
            Err(format!("only {} of 5 calls passed the ACL", ipc_guard::PASSED.load(Ordering::SeqCst) - before))
        }
    }
}
