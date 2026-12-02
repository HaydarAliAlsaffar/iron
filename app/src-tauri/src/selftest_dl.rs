// IRON_ONLY_DOWNLOADS: the downloads lines, and "Ask where to save each file".
// A real Save panel cannot be clicked here, so downloads::PANEL_HOOK answers it with a path or Cancel.
// IRON_DLASK_CONTROL=nopanel (lines 1 and 3), keep (line 2), parallel (line 3), always (line 4) is the
// negative control (also nofallback: gone folder, cancelfail: cancel then fail, holdqueue: fail while shown): each switches one guard off in downloads.rs, so its line must fail.
use super::*;
use std::path::{Path, PathBuf};

type DlPending = Arc<Mutex<Vec<(String, PathBuf, downloads::PanelReply)>>>;

impl Run {
    pub(super) fn downloads_group(&mut self) {
        let r = self.download_no_gesture();
        self.report("a download with no click or key press is refused", r);
        let r = self.download_one_credit();
        self.report("one recorded click allows one download, the next is refused", r);
        tabs::GESTURE_FOR_TESTS.store(true, Ordering::SeqCst);
        let r = self.download_lands_clean();
        self.report("hostile download name lands clean, quarantined and recorded", r);
        let r = self.download_same_url();
        self.report("a second download of a running URL is refused, the first completes intact", r);
        let r = self.dl_ask_pick();
        self.report("downloads ask: with the setting on, the panel gets the site's name and the file lands in the chosen folder, not Downloads", r);
        let r = self.dl_ask_cancel();
        self.report("downloads ask: Cancel drops the download (no file, nothing in staging, no row)", r);
        let r = self.dl_ask_two();
        self.report("downloads ask: two downloads at once show two panels one at a time, in order, and both land; the second starts in the first's folder", r);
        let r = self.dl_ask_gone();
        self.report("downloads ask: a chosen folder that is gone by the time the file is done: the file lands in Downloads, not in the bin", r);
        let r = self.dl_ask_cancel_fail();
        self.report("downloads ask: Cancel, then the download fails: the row and the staging file are still removed", r);
        let r = self.dl_ask_fail_shown();
        self.report("downloads ask: a download that fails while its panel is open closes that panel and the next one is shown", r);
        let r = self.dl_ask_off();
        self.report("downloads ask: with the setting off there is no panel and the file goes to Downloads", r);
        downloads::ask_set_for_tests(false);
        tabs::GESTURE_FOR_TESTS.store(false, Ordering::SeqCst);
        let r = self.downloads_all_quarantined();
        self.report("every file in the downloads folder has quarantine, staging is empty", r);
        println!("INFO   download ghosts left (refusals whose failure report never came): {}", self.app.state::<crate::downloads::Downloads>().ghost_total());
        println!("NEEDS ALI download a real file, check xattr -l shows com.apple.quarantine, and press Show in Finder (Finder is never opened here)");
        println!("NEEDS ALI with View > Ask Where to Save Each File on, download a file: the Save panel slides down from the window with the site's name, in the last folder you used");
    }

    fn dl_hook(&self) -> DlPending {
        let p: DlPending = Arc::default();
        let q = p.clone();
        *downloads::PANEL_HOOK.lock().unwrap() = Some(Arc::new(move |n, s, r| q.lock().unwrap().push((n.to_string(), s.to_path_buf(), r))));
        p
    }

    fn dl_unhook() {
        *downloads::PANEL_HOOK.lock().unwrap() = None;
    }

    // Wait for a panel, answer it with `to`, and return what it was asked (name, start folder).
    fn dl_answer(p: &DlPending, to: Option<PathBuf>) -> Result<(String, PathBuf), String> {
        if !wait(|| !p.lock().unwrap().is_empty()) {
            return Err("no panel was shown".into());
        }
        let (name, start, reply) = p.lock().unwrap().remove(0);
        reply(to);
        Ok((name, start))
    }

    fn dl_temp(tag: &str) -> Result<PathBuf, String> {
        let d = std::env::temp_dir().join(format!("iron-dlask-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        d.canonicalize().map_err(|e| e.to_string())
    }

    fn dl_names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        v.sort();
        v
    }

    fn dl_staging_count(&self) -> usize {
        let st = self.app.state::<downloads::Downloads>();
        st.staging().and_then(|s| std::fs::read_dir(s).ok()).map(|d| d.count()).unwrap_or(usize::MAX)
    }

    // Rows of `url` in the table whatever their state (the downloads view hides cancelled ones).
    fn dl_raw_rows(&self, url: &str) -> i64 {
        self.app.state::<crate::db::Db>().run(|c| c.query_row("SELECT count(*) FROM downloads WHERE url = ?1", [url], |r| r.get(0))).unwrap_or(-1)
    }

    fn dl_has_quarantine(path: &Path) -> bool {
        std::process::Command::new("/usr/bin/xattr").args(["-p", "com.apple.quarantine"]).arg(path).output().is_ok_and(|o| o.status.success())
    }

    // Setting on, one download: the hook sees the site's name and the downloads folder as the start, and picks
    // a temp folder. The file lands there with quarantine, and not in Downloads.
    fn dl_ask_pick(&self) -> Result<String, String> {
        let dir = self.app.state::<downloads::Downloads>().dir().ok_or("no dir")?.to_path_buf();
        let tmp = Self::dl_temp("pick")?;
        downloads::ask_forget_folder_for_tests();
        downloads::ask_set_for_tests(true);
        let before = Self::dl_names(&dir);
        let pending = self.dl_hook();
        let url = self.fx.url("127.0.0.1", "/dl?n=askpick");
        let id = tabs::open(&self.app, Url::parse(&url).unwrap())?;
        let answered = Self::dl_answer(&pending, Some(tmp.join("picked.bin")));
        let done = wait(|| self.download_rows(&url).iter().any(|r| r.state == "done"));
        let _ = tabs::close(&self.app, id);
        Self::dl_unhook();
        let (name, start) = answered?;
        let landed = tmp.join("picked.bin");
        let mut bad = vec![];
        if name != "probe.bin" || start != dir {
            bad.push(format!("panel asked {name:?} starting in {}", start.display()));
        }
        if !done || std::fs::read_to_string(&landed).ok().as_deref() != Some(DL_BODY) {
            bad.push(format!("done {done}, file in the chosen folder: {}", landed.exists()));
        }
        if !Self::dl_has_quarantine(&landed) {
            bad.push("no quarantine on the chosen file".into());
        }
        if Self::dl_names(&dir) != before || self.dl_staging_count() != 0 {
            bad.push(format!("Downloads changed ({:?}) or staging not empty", Self::dl_names(&dir)));
        }
        let _ = std::fs::remove_dir_all(&tmp);
        if bad.is_empty() {
            Ok("panel got probe.bin starting in Downloads; the file landed quarantined in the chosen folder only".into())
        } else {
            Err(bad.join("; "))
        }
    }

    // Cancel: the download runs to its end, then its staging file and its row are gone, and nothing is published.
    fn dl_ask_cancel(&self) -> Result<String, String> {
        let st = self.app.state::<downloads::Downloads>();
        let dir = st.dir().ok_or("no dir")?.to_path_buf();
        downloads::ask_set_for_tests(true);
        let before = Self::dl_names(&dir);
        let (ghosts, open) = (st.ghost_total(), st.asks_open());
        let pending = self.dl_hook();
        let url = self.fx.url("127.0.0.1", "/dl?n=askcancel");
        let id = tabs::open(&self.app, Url::parse(&url).unwrap())?;
        let seen = wait(|| !self.download_rows(&url).is_empty());
        let answered = Self::dl_answer(&pending, None);
        let ended = wait(|| self.dl_raw_rows(&url) == 0);
        sleep(Duration::from_millis(500));
        let _ = tabs::close(&self.app, id);
        Self::dl_unhook();
        answered?;
        let (rows, staged) = (self.download_rows(&url).len(), self.dl_staging_count());
        let mut bad = vec![];
        if !seen || !ended {
            bad.push(format!("row seen {seen}, ended {ended}"));
        }
        if rows != 0 || staged != 0 || Self::dl_names(&dir) != before {
            bad.push(format!("rows {rows}, in staging {staged}, Downloads now {:?}", Self::dl_names(&dir)));
        }
        if st.ghost_total() != ghosts || st.asks_open() != open {
            bad.push("a ghost or an unused answer was left".into());
        }
        if bad.is_empty() {
            Ok("cancelled: no row, nothing in staging, nothing published".into())
        } else {
            Err(bad.join("; "))
        }
    }

    // Two downloads at once. The second panel waits until the first is answered (the answer is held back
    // here), both files then land where they were sent, and the second panel starts in the first's folder.
    fn dl_ask_two(&self) -> Result<String, String> {
        let dir = self.app.state::<downloads::Downloads>().dir().ok_or("no dir")?.to_path_buf();
        let (a, b) = (Self::dl_temp("two-a")?, Self::dl_temp("two-b")?);
        downloads::ask_set_for_tests(true);
        let before = Self::dl_names(&dir);
        let pending = self.dl_hook();
        let (u1, u2) = (self.fx.url("127.0.0.1", "/dl?n=asktwo1"), self.fx.url("127.0.0.1", "/dl?n=asktwo2"));
        let t1 = tabs::open(&self.app, Url::parse(&u1).unwrap())?;
        let first_shown = wait(|| !pending.lock().unwrap().is_empty());
        let t2 = tabs::open(&self.app, Url::parse(&u2).unwrap())?;
        let second_started = wait(|| !self.download_rows(&u2).is_empty());
        sleep(Duration::from_millis(1000));
        let both_shown = pending.lock().unwrap().len();
        let first = Self::dl_answer(&pending, Some(a.join("first.bin")));
        let second = Self::dl_answer(&pending, Some(b.join("second.bin")));
        let done = wait(|| self.download_rows(&u1).iter().chain(&self.download_rows(&u2)).filter(|r| r.state == "done").count() == 2);
        let _ = tabs::close(&self.app, t1);
        let _ = tabs::close(&self.app, t2);
        Self::dl_unhook();
        let mut bad = vec![];
        if !first_shown || !second_started {
            bad.push(format!("first panel {first_shown}, second download started {second_started}"));
        }
        if both_shown != 1 {
            bad.push(format!("{both_shown} panels shown at once"));
        }
        match (first, second) {
            (Ok((n1, s1)), Ok((n2, s2))) => {
                if n1 != "probe.bin" || n2 != "probe.bin" || s1 != dir || s2 != a {
                    bad.push(format!("panels: {n1} from {}, {n2} from {}", s1.display(), s2.display()));
                }
            }
            (x, y) => bad.push(format!("answers: {:?} {:?}", x.err(), y.err())),
        }
        let ok = |p: PathBuf| std::fs::read_to_string(p).ok().as_deref() == Some(DL_BODY);
        if !done || !ok(a.join("first.bin")) || !ok(b.join("second.bin")) {
            bad.push(format!("done {done}, a {:?}, b {:?}", Self::dl_names(&a), Self::dl_names(&b)));
        }
        if Self::dl_names(&dir) != before || self.dl_staging_count() != 0 {
            bad.push("Downloads changed or staging not empty".into());
        }
        let _ = (std::fs::remove_dir_all(&a), std::fs::remove_dir_all(&b));
        if bad.is_empty() {
            Ok("second panel waited for the first; both files landed in their own folders".into())
        } else {
            Err(bad.join("; "))
        }
    }

    // The chosen folder is removed before the answer: the finished file goes to Downloads instead.
    fn dl_ask_gone(&self) -> Result<String, String> {
        let dir = self.app.state::<downloads::Downloads>().dir().ok_or("no dir")?.to_path_buf();
        let tmp = Self::dl_temp("gone")?;
        downloads::ask_set_for_tests(true);
        let before = Self::dl_names(&dir);
        let pending = self.dl_hook();
        let url = self.fx.url("127.0.0.1", "/dl?n=askgone");
        let id = tabs::open(&self.app, Url::parse(&url).unwrap())?;
        let shown = wait(|| !pending.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
        let answered = Self::dl_answer(&pending, Some(tmp.join("gone.bin")));
        let done = wait(|| self.download_rows(&url).iter().any(|r| r.state == "done"));
        let _ = tabs::close(&self.app, id);
        Self::dl_unhook();
        answered?;
        let after = Self::dl_names(&dir);
        let added: Vec<&String> = after.iter().filter(|n| !before.contains(n)).collect();
        let body_ok = added.first().is_some_and(|n| std::fs::read_to_string(dir.join(n)).ok().as_deref() == Some(DL_BODY));
        if shown && done && added.len() == 1 && body_ok && self.dl_staging_count() == 0 {
            Ok(format!("landed in Downloads as {:?}", added[0]))
        } else {
            Err(format!("shown {shown}, done {done}, new files in Downloads {added:?}, staging {}", self.dl_staging_count()))
        }
    }

    // Cancel while the file is still coming, then the server hangs up: Cancel still wins.
    fn dl_ask_cancel_fail(&self) -> Result<String, String> {
        let st = self.app.state::<downloads::Downloads>();
        let dir = st.dir().ok_or("no dir")?.to_path_buf();
        downloads::ask_set_for_tests(true);
        let before = Self::dl_names(&dir);
        let pending = self.dl_hook();
        let url = self.fx.url("127.0.0.1", "/dl?n=fail");
        let id = tabs::open(&self.app, Url::parse(&url).unwrap())?;
        let answered = Self::dl_answer(&pending, None);
        let gone = wait(|| self.dl_raw_rows(&url) == 0);
        sleep(Duration::from_millis(500));
        let rows = self.download_rows(&url).iter().map(|r| r.state.clone()).collect::<Vec<_>>();
        let _ = tabs::close(&self.app, id);
        Self::dl_unhook();
        answered?;
        if gone && rows.is_empty() && self.dl_staging_count() == 0 && Self::dl_names(&dir) == before && st.asks_open() == 0 {
            Ok("no row, nothing in staging, nothing published".into())
        } else {
            Err(format!("row gone {gone}, rows {rows:?}, staging {}", self.dl_staging_count()))
        }
    }

    // Download A fails while its panel is open (nobody answered it). Its panel closes and B's opens.
    fn dl_ask_fail_shown(&self) -> Result<String, String> {
        let dir = self.app.state::<downloads::Downloads>().dir().ok_or("no dir")?.to_path_buf();
        let tmp = Self::dl_temp("failshown")?;
        downloads::ask_set_for_tests(true);
        let pending = self.dl_hook();
        let (ua, ub) = (self.fx.url("127.0.0.1", "/dl?n=fail2"), self.fx.url("127.0.0.1", "/dl?n=askfs"));
        let ta = tabs::open(&self.app, Url::parse(&ua).unwrap())?;
        let a_shown = wait(|| pending.lock().unwrap().len() == 1);
        let tb = tabs::open(&self.app, Url::parse(&ub).unwrap())?;
        let b_started = wait(|| !self.download_rows(&ub).is_empty());
        // A hangs up after about 2 s; then B's panel must come up (A's own entry stays, never answered).
        let b_shown = wait(|| pending.lock().unwrap().len() == 2);
        if b_shown {
            let (_, _, reply) = pending.lock().unwrap().remove(1);
            reply(Some(tmp.join("b.bin")));
        }
        let done = wait(|| self.download_rows(&ub).iter().any(|r| r.state == "done"));
        let a_state: Vec<String> = self.download_rows(&ua).iter().map(|r| r.state.clone()).collect();
        let _ = tabs::close(&self.app, ta);
        let _ = tabs::close(&self.app, tb);
        Self::dl_unhook();
        let landed = std::fs::read_to_string(tmp.join("b.bin")).ok().as_deref() == Some(DL_BODY);
        let _ = std::fs::remove_dir_all(&tmp);
        if a_shown && b_started && b_shown && done && landed && self.dl_staging_count() == 0 && Self::dl_names(&dir).iter().all(|n| !n.starts_with("fail")) {
            Ok(format!("A failed ({a_state:?}), its panel closed, B's panel came up and B landed"))
        } else {
            Err(format!("A shown {a_shown}, B started {b_started}, B shown {b_shown}, B done {done}, landed {landed}, A {a_state:?}"))
        }
    }

    // Setting off: no panel at all, and the file goes to the (temp) downloads folder as before.
    fn dl_ask_off(&self) -> Result<String, String> {
        let dir = self.app.state::<downloads::Downloads>().dir().ok_or("no dir")?.to_path_buf();
        downloads::ask_set_for_tests(false);
        let pending = self.dl_hook();
        let (row, path) = self.one_download("askoff")?;
        sleep(Duration::from_millis(500));
        let shown = pending.lock().unwrap().len();
        Self::dl_unhook();
        if row.state == "done" && shown == 0 && path.parent() == Some(dir.as_path()) && Self::dl_has_quarantine(&path) {
            Ok("no panel; the file is in Downloads with quarantine".into())
        } else {
            Err(format!("state {}, panels {shown}, path {}", row.state, path.display()))
        }
    }
}
