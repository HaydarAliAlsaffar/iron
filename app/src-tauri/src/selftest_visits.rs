// IRON_ONLY_VISITS: per-visit history (history.rs `visits`, tabs.rs transition hints, the chrome's list_visits
// and delete_visit). Hidden: pages come from the local fixture server only (selftests share Ali's cookie store),
// the chrome is driven through its own IPC, no menu or window is shown. The "last hour" line also checks that
// the old database backups in the test data folder go. The page-cannot-call-it side is in IRON_ONLY_ATTACK.
use super::*;

const HOST: &str = "https://selftest-visits.example";

/// The data root must be exactly `<temp>/iron-selftest-<this pid>` (what a plain --selftest creates), and
/// no --data-dir may be on the command line.
fn vis_temp_root(dir: &std::path::Path, mut args: impl Iterator<Item = String>) -> Result<String, String> {
    if args.any(|a| a == "--data-dir" || a.starts_with("--data-dir=")) {
        return Err("--data-dir was given: refusing to delete history there".into());
    }
    let want = std::env::temp_dir().join(format!("iron-selftest-{}", std::process::id()));
    let same = |a: &std::path::Path, b: &std::path::Path| match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    };
    if same(dir, &want) {
        Ok(format!("{}", dir.display()))
    } else {
        Err(format!("the data folder {} is not {}", dir.display(), want.display()))
    }
}

impl Run {
    pub(super) fn visits_group(&mut self) {
        // These lines delete history and backups: run only on the fresh temp root a plain --selftest makes
        // (main.rs `data_root`), never on a --data-dir. Checked before anything is deleted.
        let r = vis_temp_root(&self.app.state::<crate::db::DataDir>().0, std::env::args());
        let refused = r.is_err();
        self.report("visits: the data folder is this run's own fresh temp folder (no --data-dir)", r);
        if refused {
            return;
        }
        let _ = self.app.state::<crate::db::Db>().run(|c| crate::history::delete_range(c, 0, i64::MAX).map(|_| ()));
        let r = self.vis_transitions();
        self.report("visits: a first page is a link, an address bar load is typed, a reload is a reload, back is back_forward", r);
        let r = self.vis_list();
        self.report("visits: list_visits through the chrome returns the same visits as the database, newest first; a half range or a bad id is refused", r);
        let r = self.vis_delete();
        self.report("visits: delete_visit through the chrome removes only the one visit (a wrong time removes nothing), and the page row follows", r);
        let r = self.vis_last_hour();
        self.report("visits: Last hour is exact: a visit 59 minutes old goes, one 61 minutes old stays with its page row, the old database backups go, a note file stays", r);
    }

    fn vis_kinds(&self, n: &str) -> Vec<String> {
        let like = format!("%n={n}");
        self.app
            .state::<crate::db::Db>()
            .run(|c| {
                let mut st = c.prepare("SELECT v.transition FROM visits v JOIN history h ON h.id = v.url_id WHERE h.url LIKE ?1 ORDER BY v.id")?;
                let rows = st.query_map([&like], |r| r.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default()
    }

    /// Run a chrome promise that gives a string, and read the string back (it answers by adding a bookmark).
    fn vis_chrome(&self, promise: &str) -> Result<String, String> {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let url = format!("http://127.0.0.1:1/visread-{}", N.fetch_add(1, Ordering::SeqCst));
        self.chrome_eval(&format!("{promise}.then((s) => window.__TAURI_INTERNALS__.invoke('add_bookmark', {{ url: '{url}', title: String(s) }}))"))?;
        let db = self.app.state::<crate::db::Db>();
        let find = || db.run(crate::bookmarks::list).unwrap_or_default().into_iter().find(|b| b.url == url);
        if !wait(|| find().is_some()) {
            return Err("the chrome did not answer".into());
        }
        let b = find().ok_or("gone")?;
        let _ = db.run(|c| crate::bookmarks::remove(c, b.id));
        Ok(b.title)
    }

    fn vis_transitions(&self) -> Result<String, String> {
        let u = |n: &str| Url::parse(&self.fx.url("127.0.0.1", &format!("/page?n={n}"))).unwrap();
        let loaded = |id: u32| tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == id && t.loaded);
        let id = tabs::open(&self.app, u("visa1"))?;
        let result = (|| {
            let want = |n: &str, kinds: &[&str]| -> Result<(), String> {
                if wait(|| loaded(id) && self.vis_kinds(n) == kinds) {
                    Ok(())
                } else {
                    Err(format!("{n}: {:?}, expected {kinds:?}", self.vis_kinds(n)))
                }
            };
            want("visa1", &["link"])?;
            tabs::navigate(&self.app, id, u("visa2"))?;
            want("visa2", &["typed"])?;
            tabs::reload(&self.app, id)?;
            want("visa2", &["typed", "reload"])?;
            tabs::back(&self.app, id)?;
            want("visa1", &["link", "back_forward"])
        })();
        let _ = tabs::close(&self.app, id);
        result?;
        Ok("link, typed, reload and back_forward were each stored for the right page".into())
    }

    fn vis_list(&self) -> Result<String, String> {
        let db = self.app.state::<crate::db::Db>();
        let rows = db.run(|c| crate::history::list_visits(c, None))?;
        if rows.len() < 4 {
            return Err(format!("only {} visits to list", rows.len()));
        }
        let key = |v: &crate::history::VisitEntry| format!("{}{}", v.id, &v.transition[..1]);
        let want = rows.iter().filter(|v| v.url.contains("n=visa")).map(key).collect::<Vec<_>>().join(",");
        let got = self.vis_chrome("window.__TAURI_INTERNALS__.invoke('list_visits', {}).then((r) => r.filter((v) => v.url.includes('n=visa')).map((v) => v.id + v.transition[0]).join(','))")?;
        if got != want || want.is_empty() {
            return Err(format!("chrome saw {got:?}, database {want:?}"));
        }
        let refuse = |args: &str| self.vis_chrome(&format!("window.__TAURI_INTERNALS__.invoke('list_visits', {args}).then(() => 'accepted', (e) => 'refused')"));
        for bad in ["{ beforeMs: 5 }", "{ beforeId: 5 }", "{ beforeMs: -1, beforeId: 5 }", "{ beforeMs: 5, beforeId: 0 }"] {
            if refuse(bad)? != "refused" {
                return Err(format!("list_visits accepted {bad}"));
            }
        }
        // A page after the newest visit: nothing newer, so the rest, one fewer.
        let first = &rows[0];
        let rest = self.vis_chrome(&format!("window.__TAURI_INTERNALS__.invoke('list_visits', {{ beforeMs: {}, beforeId: {} }}).then((r) => r.length)", first.at_ms, first.id))?;
        if rest != (rows.len() - 1).to_string() {
            return Err(format!("the next page had {rest}, expected {}", rows.len() - 1));
        }
        Ok(format!("{} visits match the database; 4 bad ranges refused; the next page skips the newest", rows.len()))
    }

    fn vis_delete(&self) -> Result<String, String> {
        let db = self.app.state::<crate::db::Db>();
        let url = format!("{HOST}/d");
        let now = crate::db::now_ms();
        let rec = |t: i64, k: &str| db.run(|c| crate::history::record_as(c, &url, "d", t, k));
        let (t1, t2, t3) = (now - 300_000, now - 200_000, now - 100_000);
        rec(t1, "link")?;
        rec(t2, "typed")?;
        rec(t3, "reload")?;
        let ids = || db.run(|c| c.prepare("SELECT v.id, v.url_id, v.at_ms FROM visits v JOIN history h ON h.id = v.url_id WHERE h.url = ?1 ORDER BY v.at_ms")?.query_map([&url], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()).unwrap_or_default();
        let page = || db.run(|c| crate::history::list(c, "selftest-visits")).unwrap_or_default();
        let del = |id: i64, url_id: i64, at: i64| self.vis_chrome(&format!("window.__TAURI_INTERNALS__.invoke('delete_visit', {{ id: {id}, urlId: {url_id}, atMs: {at} }}).then(() => 'ok', (e) => 'refused')"));
        let v = ids();
        if v.len() != 3 || page().len() != 1 {
            return Err(format!("setup: {v:?}"));
        }
        if del(v[1].0, v[1].1, v[1].2 + 1)? != "ok" || ids() != v {
            return Err("a wrong time removed a visit".into());
        }
        if del(0, v[1].1, v[1].2)? != "refused" || del(v[1].0, -1, v[1].2)? != "refused" || del(v[1].0, v[1].1, -1)? != "refused" || ids() != v {
            return Err("a bad id or time was accepted".into());
        }
        del(v[1].0, v[1].1, v[1].2)?;
        let after = ids();
        let p = page();
        if after != [v[0], v[2]] || p[0].visit_count != 2 || p[0].last_visit_ms != t3 {
            return Err(format!("middle visit: {after:?}, page {:?}", p.first()));
        }
        del(v[2].0, v[2].1, v[2].2)?;
        let p = page();
        if ids() != [v[0]] || p.len() != 1 || p[0].last_visit_ms != t1 || p[0].visit_count != 1 {
            return Err(format!("newest visit: {:?}, page {:?}", ids(), p.first()));
        }
        del(v[0].0, v[0].1, v[0].2)?;
        if !ids().is_empty() || !page().is_empty() {
            return Err("the last visit left the page row".into());
        }
        Ok("a wrong time or bad id removed nothing; middle, newest and last visit each removed only themselves; the page row followed and went with the last".into())
    }

    fn vis_last_hour(&self) -> Result<String, String> {
        let db = self.app.state::<crate::db::Db>();
        let (m, now) = (60_000, crate::db::now_ms());
        let a = format!("{HOST}/a"); // visited 3 h ago and 59 min ago
        let b = format!("{HOST}/b"); // visited 59 min ago only
        let c2 = format!("{HOST}/c"); // visited 61 min ago only
        db.run(|c| {
            crate::history::record(c, &a, "a", now - 180 * m)?;
            crate::history::record(c, &a, "a", now - 59 * m)?;
            crate::history::record(c, &b, "b", now - 59 * m)?;
            crate::history::record(c, &c2, "c", now - 61 * m)
        })?;
        let dir = self.app.state::<crate::db::DataDir>().0.clone();
        let (bak, tmp, note) = (dir.join("browser.db.v5.bak"), dir.join("browser.db.v5.bak.tmp"), dir.join("browser.db.notes"));
        for f in [&bak, &tmp, &note] {
            std::fs::write(f, b"x").map_err(|e| e.to_string())?;
        }
        crate::cleardata::run(&self.app, "hour", true, false, false)?;
        let rows = db.run(|c| crate::history::list(c, "selftest-visits"))?;
        let by = |u: &str| rows.iter().find(|r| r.url == u);
        let a_row = by(&a).ok_or("page a is gone")?;
        let c_row = by(&c2).ok_or("page c (61 minutes) is gone")?;
        if by(&b).is_some() {
            return Err("page b (59 minutes) stayed".into());
        }
        if (a_row.last_visit_ms, a_row.visit_count) != (now - 180 * m, 1) || c_row.last_visit_ms != now - 61 * m {
            return Err(format!("page a is {a_row:?}"));
        }
        let left: i64 = db.run(|c| c.query_row("SELECT count(*) FROM visits v JOIN history h ON h.id = v.url_id WHERE h.url LIKE ?1", [format!("{HOST}%")], |r| r.get(0)))?;
        if left != 2 {
            return Err(format!("{left} visits left, expected 2"));
        }
        if bak.exists() || tmp.exists() || !note.exists() {
            return Err(format!("backup {}, half backup {}, note file {}", bak.exists(), tmp.exists(), note.exists()));
        }
        let _ = std::fs::remove_file(&note);
        Ok("a visit 59 minutes old went, 61 minutes old stayed; page a kept its 3 hour visit; backups removed, other files kept".into())
    }
}
