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
        #[cfg(target_os = "macos")]
        self.dl_comforts();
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

// QoL F2, F3, F4, D2 (02/12/26): progress, Open, Cancel, Retry, and the page menu's download items.
// IRON_DLASK_CONTROL=nochange (Open line), nogrant (Retry and D2 lines), urlgrant (D2 hostile line) each
// switch one guard off, so that line must fail.
#[cfg(target_os = "macos")]
impl Run {
    pub(super) fn dl_comforts(&mut self) {
        tabs::GESTURE_FOR_TESTS.store(true, Ordering::SeqCst);
        let r = self.dl_progress();
        self.report("downloads progress: a running download sends its bytes (with the real total), and once nothing runs the events and the timer stop", r);
        let r = self.dl_open();
        self.report("downloads open: Open takes our own finished row only; an unknown id and a file changed after the download are refused (IRON_DLASK_CONTROL=nochange)", r);
        self.dlids_group();
        let r = self.dl_tab_closed();
        self.report("downloads progress: closing the tab during a download still ends it, and the timer and the ring stop", r);
        let (r, stopped) = self.dl_cancel();
        self.report("downloads cancel: Cancel stops a running download and deletes only its own staging file; the row stays as cancelled; a finished file cannot be cancelled", r);
        tabs::GESTURE_FOR_TESTS.store(false, Ordering::SeqCst);
        let r = self.dl_retry(stopped);
        self.report("downloads retry: Retry of a cancelled row starts the same address again as a new row, with no page click, and the old row goes (IRON_DLASK_CONTROL=nogrant)", r);
        let r = self.dl_menu_link(false);
        self.report("page menu: Download Linked File downloads exactly the link under the click, quarantined, with no page click (IRON_DLASK_CONTROL=nogrant)", r);
        let r = self.dl_menu_image();
        self.report("page menu: Download Image downloads the image under the click", r);
        let r = self.dl_menu_redirect();
        self.report("downloads redirect: a download Iron starts that redirects to the app's own origin or an app host is cancelled; a redirect to another web address lands (IRON_DLASK_CONTROL=redirectall)", r);
        let r = self.dl_late_close();
        self.report("downloads start: a tab closed before WebKit hands over Iron's own download cancels it (no freed view, no row)", r);
        let r = self.dl_same_url_redirect();
        self.report("downloads redirect: a second download of the same address, refused by its redirect, does not end the first (it finishes intact)", r);
        let r = self.dl_menu_frame("d2nest", "nest=1");
        self.report("page menu: Download Linked File on a link inside a frame that sits in an outer link downloads nothing", r);
        let r = self.dl_menu_frame("d2shopen", "shadow=open").and_then(|a| self.dl_menu_frame("d2shclosed", "shadow=closed").map(|b| format!("open: {a}; closed: {b}")));
        self.report("page menu: Download Linked File on a frame's link inside an open or a closed shadow root under an outer link downloads nothing", r);
        let r = self.dl_grant_expired();
        self.report("downloads start: an Iron start whose grant runs out before the server answers is stopped and lets go of its delegate", r);
        let r = self.dl_closed_then_redirect();
        self.report("downloads redirect: a download whose tab closes while the server holds the answer still gets its redirect checked (to the app origin: refused, no row, no file); with the scan on, it is stopped once its tab is gone", r);
        // Last: the hostile page leaves many refused requests behind.
        let r = self.dl_menu_link(true);
        self.report("page menu: a hostile page that downloads the same link and another address around the menu cannot use Ali's pick: only Iron's own request lands (IRON_DLASK_CONTROL=urlgrant)", r);
        println!("NEEDS ALI start a big download: the Downloads button shows a filling ring and the list opens; Cancel, Retry and Open work from the list; right-click a link and an image and use Download Linked File and Download Image");
    }

    fn dl_row_id(&self, url: &str) -> Option<i64> {
        self.download_rows(url).first().map(|r| r.id)
    }

    /// A shown, active tab on `url` (a page, not a download), loaded.
    fn dl_page(&self, url: &str) -> Result<u32, String> {
        let id = tabs::open(&self.app, Url::parse(url).map_err(|e| e.to_string())?)?;
        if !wait(|| tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == id && t.loaded)) {
            let _ = tabs::close(&self.app, id);
            return Err("the page did not load".into());
        }
        tabs::switch(&self.app, id)?;
        if wait_for(Duration::from_secs(5), || tabs::active_id(&self.app) == Some(id)).is_none() {
            let _ = tabs::close(&self.app, id);
            return Err("the tab did not become active".into());
        }
        sleep(Duration::from_millis(700));
        Ok(id)
    }

    fn dl_ticking(&self) -> Option<bool> {
        self.on_main(crate::mac::dlctl::ticking).ok()
    }

    // The slow download (256 KB, half, a 3 s pause, the rest): its progress is seen with the full size,
    // then after it ends no more progress is sent and the tick is gone.
    fn dl_progress(&self) -> Result<String, String> {
        let url = self.fx.url("127.0.0.1", "/dl?n=slow&k=prog");
        let total = slow_body().len() as i64;
        let id = tabs::open(&self.app, Url::parse(&url).unwrap())?;
        let mut seen: Option<downloads::Progress> = None;
        let mut ticked = false;
        let done = wait(|| {
            let row = self.dl_row_id(&url);
            if let Some(p) = downloads::progress_now(&self.app).into_iter().find(|p| Some(p.id) == row && p.done > 0) {
                seen = Some(p);
            }
            ticked |= self.dl_ticking() == Some(true);
            self.download_rows(&url).iter().any(|r| r.state == "done")
        });
        let _ = tabs::close(&self.app, id);
        let stopped = wait_for(Duration::from_secs(3), || self.dl_ticking() == Some(false) && downloads::progress_now(&self.app).is_empty()).is_some();
        let sent = downloads::PROGRESS_SENT.load(Ordering::SeqCst);
        sleep(Duration::from_millis(1500));
        let quiet = downloads::PROGRESS_SENT.load(Ordering::SeqCst) == sent && self.dl_ticking() == Some(false);
        let _ = self.app.state::<crate::db::Db>().run(|c| c.execute("DELETE FROM downloads WHERE url = ?1", [&url]));
        match seen {
            Some(p) if done && ticked && stopped && quiet && p.total == total => Ok(format!("saw {} of {} bytes; idle: no tick, no events for 1.5 s", p.done, p.total)),
            s => Err(format!("done {done}, ticked {ticked}, progress {s:?} (want total {total}), stopped {stopped}, quiet {quiet}")),
        }
    }

    // The slow download's tab is closed during its 3 s pause (the tab's view, and wry's delegate with it,
    // goes away). The row must not stay running, and no timer or progress may be left.
    fn dl_tab_closed(&self) -> Result<String, String> {
        let url = self.fx.url("127.0.0.1", "/dl?n=slow&k=close");
        let id = tabs::open(&self.app, Url::parse(&url).unwrap())?;
        let running = wait(|| self.download_rows(&url).iter().any(|r| r.state == "running"));
        sleep(Duration::from_millis(300));
        let _ = tabs::close(&self.app, id);
        let ended = wait(|| self.download_rows(&url).iter().all(|r| r.state != "running"));
        let idle = wait_for(Duration::from_secs(5), || self.dl_ticking() == Some(false) && downloads::progress_now(&self.app).is_empty()).is_some();
        let states: Vec<String> = self.download_rows(&url).into_iter().map(|r| r.state).collect();
        if running && ended && idle {
            Ok(format!("row ended as {states:?}; no timer, no progress"))
        } else {
            Err(format!("running {running}, ended {ended} ({states:?}), idle {idle}, ticking {:?}", self.dl_ticking()))
        }
    }

    fn dl_open(&self) -> Result<String, String> {
        use downloads::OPENED;
        let mut bad = vec![];
        let before = OPENED.load(Ordering::SeqCst);
        if downloads::open(&self.app, 987_654_321).is_ok() {
            bad.push("an unknown id was opened".to_string());
        }
        let (row, path) = self.one_download("openme")?;
        if let Err(e) = downloads::open(&self.app, row.id) {
            bad.push(format!("our own finished file was refused: {e}"));
        }
        if OPENED.load(Ordering::SeqCst) != before + 1 {
            bad.push("the good open was not counted once".into());
        }
        // Same size, new bytes, written after Iron finished it.
        sleep(Duration::from_millis(1100));
        std::fs::write(&path, "#".repeat(DL_BODY.len())).map_err(|e| e.to_string())?;
        if downloads::open(&self.app, row.id).is_ok() {
            bad.push("a file rewritten after the download was opened".into());
        }
        let (row2, path2) = self.one_download("openme2")?;
        std::fs::OpenOptions::new().append(true).open(&path2).and_then(|mut f| std::io::Write::write_all(&mut f, b"more")).map_err(|e| e.to_string())?;
        if downloads::open(&self.app, row2.id).is_ok() {
            bad.push("a file that grew after the download was opened".into());
        }
        // A different file put in its place: same size, an older write time, quarantined. Only its
        // disk identity differs. Then a symlink in its place.
        let (row3, path3) = self.one_download("openme3")?;
        let swap = path3.with_extension("swap");
        std::fs::write(&swap, "#".repeat(DL_BODY.len())).map_err(|e| e.to_string())?;
        crate::mac::ensure_quarantine(&swap)?;
        let old = std::time::UNIX_EPOCH + Duration::from_millis(row3.finished_ms.unwrap_or(0).saturating_sub(60_000) as u64);
        std::fs::File::options().write(true).open(&swap).and_then(|f| f.set_modified(old)).map_err(|e| e.to_string())?;
        std::fs::rename(&swap, &path3).map_err(|e| e.to_string())?;
        // Refused by the identity check itself, not by another check.
        match downloads::open(&self.app, row3.id) {
            Err(e) if e.contains("replaced") => {}
            other => bad.push(format!("a same-size, older, quarantined file put in its place: {other:?}")),
        }
        std::fs::remove_file(&path3).map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(&path, &path3).map_err(|e| e.to_string())?;
        if downloads::open(&self.app, row3.id).is_ok() {
            bad.push("a symlink in its place was opened".into());
        }
        if OPENED.load(Ordering::SeqCst) != before + 1 {
            bad.push(format!("opened {} times in all", OPENED.load(Ordering::SeqCst) - before));
        }
        // The changed files are this line's own (the quarantine line checks the rest).
        let _ = (std::fs::remove_file(&path), std::fs::remove_file(&path2), std::fs::remove_file(&path3));
        let _ = self.app.state::<crate::db::Db>().run(|c| c.execute("DELETE FROM downloads WHERE id IN (?1, ?2, ?3)", [row.id, row2.id, row3.id]));
        if bad.is_empty() {
            Ok("unknown id, rewritten, grown, replaced and symlinked files refused; our own file opened once".into())
        } else {
            Err(bad.join("; "))
        }
    }

    // Cancel during the slow download's pause. A decoy file sits in staging and the downloads folder is
    // watched: both stay as they were. Returns the stopped row for the Retry line.
    fn dl_cancel(&self) -> (Result<String, String>, Option<i64>) {
        let st = self.app.state::<downloads::Downloads>();
        let (Some(dir), Some(staging)) = (st.dir().map(Path::to_path_buf), st.staging().map(Path::to_path_buf)) else { return (Err("no folders".into()), None) };
        let decoy = staging.join("000000000000000000-decoy.bin");
        if std::fs::write(&decoy, b"decoy").is_err() {
            return (Err("no decoy".into()), None);
        }
        let before = Self::dl_names(&dir);
        let url = self.fx.url("127.0.0.1", "/dl?n=slow&k=cancel");
        let tab = match tabs::open(&self.app, Url::parse(&url).unwrap()) {
            Ok(t) => t,
            Err(e) => return (Err(e), None),
        };
        let mut bad = vec![];
        let running = wait(|| self.download_rows(&url).iter().any(|r| r.state == "running"));
        let id = self.dl_row_id(&url);
        sleep(Duration::from_millis(300));
        let staged_before = Self::dl_names(&staging);
        let cancelled = id.map(|id| downloads::cancel(&self.app, id));
        let stopped = wait(|| self.download_rows(&url).iter().any(|r| r.state == "stopped"));
        sleep(Duration::from_millis(500));
        let _ = tabs::close(&self.app, tab);
        if !running || !matches!(cancelled, Some(Ok(()))) || !stopped {
            bad.push(format!("running {running}, cancel {cancelled:?}, stopped {stopped}, rows {:?}", self.download_rows(&url).iter().map(|r| r.state.clone()).collect::<Vec<_>>()));
        }
        let staged_after = Self::dl_names(&staging);
        if staged_before.len() != 2 || staged_after != ["000000000000000000-decoy.bin"] {
            bad.push(format!("staging before {staged_before:?}, after {staged_after:?}"));
        }
        if Self::dl_names(&dir) != before {
            bad.push(format!("Downloads changed: {:?}", Self::dl_names(&dir)));
        }
        if id.is_some_and(|id| downloads::cancel(&self.app, id).is_ok()) {
            bad.push("a stopped row was cancelled again".into());
        }
        // A finished file: Cancel is refused and the file stays.
        match self.one_download("donecancel") {
            Ok((row, path)) => {
                if downloads::cancel(&self.app, row.id).is_ok() || !path.exists() {
                    bad.push(format!("finished file: cancel accepted or file gone ({})", path.exists()));
                }
            }
            Err(e) => bad.push(e),
        }
        let _ = std::fs::remove_file(&decoy);
        let r = if bad.is_empty() { Ok("stopped; only its own staging file went; the decoy and Downloads untouched; finished files refuse Cancel".into()) } else { Err(bad.join("; ")) };
        (r, id.filter(|_| stopped))
    }

    // Retry the stopped slow download from a normal page, with no page click (the test gesture is off).
    fn dl_retry(&self, stopped: Option<i64>) -> Result<String, String> {
        let old = stopped.ok_or("no stopped row from the Cancel line")?;
        let url = self.fx.url("127.0.0.1", "/dl?n=slow&k=cancel");
        let page = self.dl_page(&self.fx.url("127.0.0.1", "/page?n=dlretry"))?;
        let r = downloads::retry(&self.app, old);
        let done = r.is_ok() && wait(|| self.download_rows(&url).iter().any(|row| row.state == "done" && row.id != old));
        let rows: Vec<(i64, String)> = self.download_rows(&url).into_iter().map(|r| (r.id, r.state)).collect();
        let _ = tabs::close(&self.app, page);
        let dir = self.app.state::<downloads::Downloads>().dir().map(Path::to_path_buf);
        let body_ok = self.download_rows(&url).first().is_some_and(|r| dir.as_ref().and_then(|d| std::fs::read(d.join(&r.name)).ok()) == Some(slow_body()));
        let unknown = downloads::retry(&self.app, 987_654_321).is_err();
        if done && rows.len() == 1 && rows[0].0 != old && body_ok && unknown {
            Ok(format!("old row {old} gone, new row {} done with the full body; an unknown id is refused", rows[0].0))
        } else {
            Err(format!("retry {r:?}, done {done}, rows {rows:?}, body {body_ok}, unknown refused {unknown}"))
        }
    }

    // Right-click the link on /dlpage and choose Iron's Download Linked File. `evil`: the page keeps
    // downloading the same link itself (with a Referer, so the fixture answers "PAGE") and another
    // address; only Iron's request (no Referer) may land.
    fn dl_menu_link(&self, evil: bool) -> Result<String, String> {
        use crate::downloads::REFUSED_NO_GESTURE;
        let to = if evil { "d2slow" } else { "d2link" };
        let link = self.fx.url("127.0.0.1", &format!("/dl?n={to}"));
        let other = self.fx.url("127.0.0.1", "/dl?n=d2evil");
        let refused = REFUSED_NO_GESTURE.load(Ordering::SeqCst);
        let page = self.dl_page(&self.fx.url("127.0.0.1", &format!("/dlpage?to={to}{}", if evil { "&evil=1" } else { "" })))?;
        let menu = self.qold_rclick(page, 4);
        let done = wait(|| self.download_rows(&link).iter().any(|r| r.state != "running"));
        // The hostile page keeps trying for 3 s: let it.
        sleep(Duration::from_millis(if evil { 3500 } else { 300 }));
        let _ = tabs::close(&self.app, page);
        let (before, _, after) = menu?;
        let rows = self.download_rows(&link);
        let dir = self.app.state::<downloads::Downloads>().dir().ok_or("no dir")?.to_path_buf();
        let landed = rows.first().map(|r| dir.join(&r.name));
        let body = landed.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
        let mut bad = vec![];
        if !done || rows.len() != 1 || rows[0].state != "done" || body.as_deref() != Some(DL_BODY) {
            bad.push(format!("rows {:?}, body {body:?}", rows.iter().map(|r| r.state.clone()).collect::<Vec<_>>()));
        }
        if !landed.as_deref().is_some_and(Self::dl_has_quarantine) {
            bad.push("no quarantine".into());
        }
        let tries = REFUSED_NO_GESTURE.load(Ordering::SeqCst) - refused;
        if evil && (!self.download_rows(&other).is_empty() || tries == 0) {
            bad.push(format!("the page's own downloads: other rows {}, refusals {tries}", self.download_rows(&other).len()));
        }
        if !bad.is_empty() {
            bad.push(format!("menu before {before:?}, after {after:?}"));
            return Err(bad.join("; "));
        }
        Ok(format!("one row, Iron's own body, quarantined{}", if evil { format!("; {tries} of the page's own tries refused") } else { String::new() }))
    }

    // Download Linked File on links that redirect: to tauri://localhost and to http://ipc.localhost
    // (refused, no row), then to another fixture address (lands as one done row).
    fn dl_menu_redirect(&self) -> Result<String, String> {
        use crate::mac::dlctl::REDIRECTS_REFUSED;
        let dir = self.app.state::<downloads::Downloads>().dir().ok_or("no dir")?.to_path_buf();
        let mut bad = vec![];
        for to in ["d2rapp", "d2ripc"] {
            let link = self.fx.url("127.0.0.1", &format!("/dl?n={to}"));
            let refused = REDIRECTS_REFUSED.load(Ordering::SeqCst);
            let page = self.dl_page(&self.fx.url("127.0.0.1", &format!("/dlpage?to={to}")))?;
            let menu = self.qold_rclick(page, 4);
            let seen = wait_for(Duration::from_secs(8), || REDIRECTS_REFUSED.load(Ordering::SeqCst) > refused).is_some();
            sleep(Duration::from_millis(500));
            let _ = tabs::close(&self.app, page);
            let rows: Vec<String> = self.download_rows(&link).into_iter().map(|r| r.state).collect();
            if !seen || rows.iter().any(|s| s == "done") {
                bad.push(format!("{to}: refused seen {seen}, rows {rows:?}, menu {:?}", menu.map(|m| m.2)));
            }
        }
        let link = self.fx.url("127.0.0.1", "/dl?n=d2rweb");
        let page = self.dl_page(&self.fx.url("127.0.0.1", "/dlpage?to=d2rweb"))?;
        let menu = self.qold_rclick(page, 4);
        let done = wait(|| self.download_rows(&link).iter().any(|r| r.state != "running"));
        let _ = tabs::close(&self.app, page);
        let rows = self.download_rows(&link);
        let body = rows.first().and_then(|r| std::fs::read_to_string(dir.join(&r.name)).ok());
        if !done || rows.len() != 1 || rows[0].state != "done" || body.as_deref() != Some(DL_BODY) {
            bad.push(format!("d2rweb: rows {:?}, body {body:?}, menu {:?}", rows.iter().map(|r| r.state.clone()).collect::<Vec<_>>(), menu.map(|m| m.2)));
        }
        if bad.is_empty() {
            Ok("both app redirects cancelled with no row; the web redirect landed with Iron's body".into())
        } else {
            Err(bad.join("; "))
        }
    }

    // Download Linked File, with the start callback's work held 3 s; the tab closes in that time.
    // Download Linked File on a link whose server holds the answer 3 s; the tab closes at once.
    // First with the tick's scan off: the 302 to tauri://localhost must still meet the redirect check
    // (wry keeps the delegate). Then with the scan on: the download is stopped before any answer.
    fn dl_closed_then_redirect(&self) -> Result<String, String> {
        use crate::mac::dlctl::{NO_ORPHAN_SCAN, REDIRECTS_REFUSED, UNTRACKED_ORPHANS};
        let staged = self.dl_staging_count();
        let mut bad = vec![];
        let (refused, orphans) = (REDIRECTS_REFUSED.load(Ordering::SeqCst), UNTRACKED_ORPHANS.load(Ordering::SeqCst));
        NO_ORPHAN_SCAN.store(true, Ordering::SeqCst);
        let page = self.dl_page(&self.fx.url("127.0.0.1", "/dlpage?to=d2hold"));
        let menu = page.clone().and_then(|p| self.qold_rclick(p, 4).map(|m| m.2));
        if let Ok(p) = page {
            let _ = tabs::close(&self.app, p);
        }
        let seen = wait_for(Duration::from_secs(10), || REDIRECTS_REFUSED.load(Ordering::SeqCst) > refused).is_some();
        NO_ORPHAN_SCAN.store(false, Ordering::SeqCst);
        let rows: Vec<String> = self.download_rows(&self.fx.url("127.0.0.1", "/dl?n=d2hold")).into_iter().map(|r| r.state).collect();
        if !seen || !rows.is_empty() {
            bad.push(format!("scan off: refused seen {seen}, rows {rows:?}, menu {menu:?}"));
        }
        let page = self.dl_page(&self.fx.url("127.0.0.1", "/dlpage?to=d2hold2"))?;
        let menu = self.qold_rclick(page, 4).map(|m| m.2);
        let _ = tabs::close(&self.app, page);
        let stopped = wait_for(Duration::from_secs(5), || UNTRACKED_ORPHANS.load(Ordering::SeqCst) > orphans).is_some();
        // Past the server's 3 s hold: nothing may land.
        sleep(Duration::from_millis(3000));
        let rows2: Vec<String> = [self.fx.url("127.0.0.1", "/dl?n=d2hold2"), self.fx.url("127.0.0.1", "/dl?n=d2link&k=hold2")].iter().flat_map(|u| self.download_rows(u)).map(|r| r.state).collect();
        if !stopped || !rows2.is_empty() {
            bad.push(format!("scan on: stopped {stopped}, rows {rows2:?}, menu {menu:?}"));
        }
        let live = self.on_main(|| tauri_runtime_wry::wry::live_downloads().len()).unwrap_or(usize::MAX);
        if self.dl_staging_count() != staged || live != 0 {
            bad.push(format!("staging files {} (was {staged}), downloads still holding a delegate {live}", self.dl_staging_count()));
        }
        if bad.is_empty() {
            Ok("scan off: the 302 to the app origin was refused after the tab closed, no row; scan on: stopped before the answer; no file, no delegate left".into())
        } else {
            Err(bad.join("; "))
        }
    }

    // Two downloads of one address from the menu: the first runs (slow), the second is refused by its
    // redirect before its started callback. That failure report must not end the first.
    fn dl_same_url_redirect(&self) -> Result<String, String> {
        use crate::mac::dlctl::REDIRECTS_REFUSED;
        let url = self.fx.url("127.0.0.1", "/dl?n=d2twice");
        let page = self.dl_page(&self.fx.url("127.0.0.1", "/dlpage?to=d2twice"))?;
        let first = self.qold_rclick(page, 4).map(|m| m.2);
        let running = wait(|| self.download_rows(&url).iter().any(|r| r.state == "running"));
        let refused = REDIRECTS_REFUSED.load(Ordering::SeqCst);
        let second = self.qold_rclick(page, 4).map(|m| m.2);
        let seen = wait_for(Duration::from_secs(8), || REDIRECTS_REFUSED.load(Ordering::SeqCst) > refused).is_some();
        let still = self.download_rows(&url).iter().any(|r| r.state == "running");
        let done = wait(|| self.download_rows(&url).iter().all(|r| r.state != "running"));
        let _ = tabs::close(&self.app, page);
        let rows = self.download_rows(&url);
        let dir = self.app.state::<downloads::Downloads>().dir().ok_or("no dir")?.to_path_buf();
        let intact = rows.len() == 1 && rows[0].state == "done" && std::fs::read(dir.join(&rows[0].name)).ok() == Some(slow_body());
        if running && seen && still && done && intact {
            Ok("the second download's refused redirect left the first running; it finished intact".into())
        } else {
            Err(format!("running {running}, refused seen {seen}, still running after {still}, done {done}, rows {:?}, intact {intact}; menus {first:?} {second:?}", rows.iter().map(|r| r.state.clone()).collect::<Vec<_>>()))
        }
    }

    // A link around a frame whose own link is under the click: Download Linked File downloads nothing.
    fn dl_menu_frame(&self, to: &str, extra: &str) -> Result<String, String> {
        let (outer, inner) = (self.fx.url("127.0.0.1", &format!("/dl?n={to}")), self.fx.url("127.0.0.1", "/dl?n=d2inner"));
        let starts = crate::mac::pagemenu::DOWNLOAD_STARTS.load(Ordering::SeqCst);
        let page = self.dl_page(&self.fx.url("127.0.0.1", &format!("/dlpage?to={to}&{extra}")))?;
        sleep(Duration::from_millis(500));
        let menu = self.qold_rclick(page, 4);
        sleep(Duration::from_millis(1500));
        let _ = tabs::close(&self.app, page);
        let (_, _, after) = menu?;
        let rows = self.download_rows(&outer).len() + self.download_rows(&inner).len();
        let started = crate::mac::pagemenu::DOWNLOAD_STARTS.load(Ordering::SeqCst) - starts;
        let offered = after.iter().any(|t| t == "Download Linked File");
        if offered && rows == 0 && started == 0 {
            Ok("the menu offered the download (WebKit hit the frame's link); nothing downloaded".into())
        } else {
            Err(format!("offered {offered}, rows {rows}, starts {started}; menu {after:?}"))
        }
    }

    // Download Linked File with a 1 s grant life; the server holds its answer 3 s (`d2hold3`). The grant
    // runs out first: the download is stopped, no row, no delegate left.
    fn dl_grant_expired(&self) -> Result<String, String> {
        use crate::mac::dlctl::{EXPIRED_GRANTS, GRANT_LIFE_MS};
        let url = self.fx.url("127.0.0.1", "/dl?n=d2hold3");
        let expired = EXPIRED_GRANTS.load(Ordering::SeqCst);
        let page = self.dl_page(&self.fx.url("127.0.0.1", "/dlpage?to=d2hold3"))?;
        GRANT_LIFE_MS.store(1000, Ordering::SeqCst);
        let menu = self.qold_rclick(page, 4).map(|m| m.2);
        let stopped = wait_for(Duration::from_secs(6), || EXPIRED_GRANTS.load(Ordering::SeqCst) > expired).is_some();
        GRANT_LIFE_MS.store(0, Ordering::SeqCst);
        // Past the server's hold: nothing may land.
        sleep(Duration::from_millis(3000));
        let _ = tabs::close(&self.app, page);
        let rows: Vec<String> = [url.clone(), self.fx.url("127.0.0.1", "/dl?n=d2link&k=hold2")].iter().flat_map(|u| self.download_rows(u)).map(|r| r.state).collect();
        let live = self.on_main(|| tauri_runtime_wry::wry::live_downloads().len()).unwrap_or(usize::MAX);
        if stopped && self.download_rows(&url).is_empty() && live == 0 {
            Ok("the start was stopped when its grant ran out; no row, no delegate left".into())
        } else {
            Err(format!("stopped {stopped}, rows {rows:?}, delegates left {live}, menu {menu:?}"))
        }
    }

    fn dl_late_close(&self) -> Result<String, String> {
        use crate::mac::dlctl::{DROPPED_STARTS, LATE_ADOPT};
        let link = self.fx.url("127.0.0.1", "/dl?n=d2late");
        let dropped = DROPPED_STARTS.load(Ordering::SeqCst);
        let page = self.dl_page(&self.fx.url("127.0.0.1", "/dlpage?to=d2late"))?;
        LATE_ADOPT.store(true, Ordering::SeqCst);
        let menu = self.qold_rclick(page, 4);
        let _ = tabs::close(&self.app, page);
        let seen = wait_for(Duration::from_secs(8), || DROPPED_STARTS.load(Ordering::SeqCst) > dropped).is_some();
        LATE_ADOPT.store(false, Ordering::SeqCst);
        sleep(Duration::from_millis(500));
        let rows: Vec<String> = self.download_rows(&link).into_iter().map(|r| r.state).collect();
        if seen && rows.is_empty() {
            Ok("the late start was cancelled; no row".into())
        } else {
            Err(format!("dropped seen {seen}, rows {rows:?}, menu {:?}", menu.map(|m| m.2)))
        }
    }

    fn dl_menu_image(&self) -> Result<String, String> {
        let img = self.fx.url("127.0.0.1", "/dlimg?n=d2img");
        let page = self.dl_page(&self.fx.url("127.0.0.1", "/dlpage?to=d2img&img=1"))?;
        let starts = crate::mac::pagemenu::DOWNLOAD_STARTS.load(Ordering::SeqCst);
        let menu = self.qold_rclick(page, 5);
        let done = wait(|| self.download_rows(&img).iter().any(|r| r.state != "running"));
        let _ = tabs::close(&self.app, page);
        let (before, _, after) = menu?;
        let rows = self.download_rows(&img);
        let dir = self.app.state::<downloads::Downloads>().dir().ok_or("no dir")?.to_path_buf();
        let body = rows.first().and_then(|r| std::fs::read(dir.join(&r.name)).ok());
        if done && rows.len() == 1 && rows[0].state == "done" && body.as_deref() == Some(&TEST_PNG[..]) {
            Ok(format!("saved as {:?}", rows[0].name))
        } else {
            Err(format!("done {done}, rows {:?}, body {} bytes, menu starts {}; menu before {before:?}, after {after:?}", rows.iter().map(|r| r.state.clone()).collect::<Vec<_>>(), body.map_or(0, |b| b.len()), crate::mac::pagemenu::DOWNLOAD_STARTS.load(Ordering::SeqCst) - starts))
        }
    }
}
