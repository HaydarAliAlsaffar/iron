// IRON_ONLY_PASSKEY: File > Sign In with Passkey (mac/passkey.rs), hidden. Chrome is the fake
// (fake_chrome.rs: the pipe, a `Storage.getCookies` answer from its mode file, a marker file in the
// profile, an early exit). Cookies go to a fresh non-persistent store (cookies::test_store), never
// Ali's. The questions are answered by passkey::test::ANSWERS. Each line carries its own control.
// IRON_PASSKEY_CONTROL=hostrule|samesite|quitwait|noclose|noclear|nostrict|wideclear|nopending turns
// one rule off for the whole group: only the line for that rule may fail (siblings, nested suffix,
// quit, cancel, clear first, malformed cookie, clear scope, failed delete).
// IRON_REAL_CHROME=1 adds one real Chrome line (headless, a fixture page on 127.0.0.1 that sets a cookie).
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tauri::{Manager, Url};

use crate::mac::cookies;
use crate::mac::passkey::{self, test, End};

const URL: &str = "https://www.site.test/login";

struct Fake {
    exe: PathBuf,
    rec: PathBuf,
    mode: PathBuf,
}

impl Fake {
    fn new(data: &Path) -> Result<Fake, String> {
        let dir = data.join("pk-fake");
        let _ = std::fs::remove_dir_all(&dir);
        crate::db::make_private_dir(&dir).map_err(|e| e.to_string())?;
        let exe = dir.join(crate::fake_chrome::NAME);
        std::os::unix::fs::symlink(std::env::current_exe().map_err(|e| e.to_string())?, &exe).map_err(|e| e.to_string())?;
        Ok(Fake { rec: exe.with_extension("rec"), mode: exe.with_extension("mode"), exe })
    }
    fn set(&self, mode: Value) {
        let _ = std::fs::write(&self.mode, mode.to_string());
        let _ = std::fs::remove_file(&self.rec);
    }
    fn events(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.rec).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }
    fn calls(&self, m: &str) -> usize {
        self.events().iter().filter(|e| e["ev"] == "call" && e["method"] == m).count()
    }
    fn start(&self) -> Option<Value> {
        self.events().into_iter().find(|e| e["ev"] == "start")
    }
}

/// A cookie as Chrome's DevTools gives it. Value "v-<name>".
fn ck(name: &str, domain: &str, extra: Value) -> Value {
    let mut c = json!({"name": name, "value": format!("v-{name}"), "domain": domain, "path": "/", "expires": 4_000_000_000.0, "size": 10, "httpOnly": true, "secure": true, "session": false, "sameSite": "Lax", "priority": "Medium", "sourceScheme": "Secure", "sourcePort": 443});
    if let (Some(o), Some(x)) = (c.as_object_mut(), extra.as_object()) {
        o.extend(x.clone());
    }
    c
}

/// Three that www.site.test gets (host-only, .site.test, and a .www.site.test session cookie, last on
/// purpose: the read-back line drops the last set), then cookies that must stay out. other.test,
/// .notsite.test and site.test.evil.test pass every check but the site filter.
fn chrome_cookies() -> Value {
    json!([
        ck("iron_selftest_pk_host", "www.site.test", json!({})),
        ck("iron_selftest_pk_dom", ".site.test", json!({"httpOnly": false, "sameSite": "Strict"})),
        ck("iron_selftest_pk_www", ".www.site.test", json!({"session": true, "expires": -1})),
        ck("iron_selftest_pk_other", "other.test", json!({})),
        ck("iron_selftest_pk_look", ".notsite.test", json!({})),
        ck("iron_selftest_pk_evil", "site.test.evil.test", json!({})),
        ck("iron_selftest_pk_part", "www.site.test", json!({"partitionKey": {"topLevelSite": "https://other.test", "hasCrossSiteAncestor": true}})),
        ck("iron_selftest_pk_tld", ".test", json!({})),
        ck("iron_selftest_pk_old", "www.site.test", json!({"expires": 1000.0})),
    ])
}

const WANT: [(&str, &str); 3] = [("www.site.test", "iron_selftest_pk_host"), (".site.test", "iron_selftest_pk_dom"), (".www.site.test", "iron_selftest_pk_www")];
const OUTSIDE: [&str; 3] = ["iron_selftest_pk_other", "iron_selftest_pk_look", "iron_selftest_pk_evil"];

fn ours_left(data: &Path) -> Vec<String> {
    std::fs::read_dir(data).map(|rd| rd.flatten().filter_map(|e| e.file_name().to_str().map(str::to_string)).filter(|n| test::folder_name(n)).collect()).unwrap_or_default()
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the pid exists.
    pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}

impl super::Run {
    fn pk_data(&self) -> PathBuf {
        crate::profiles::part_dir("passkey", &self.app.state::<crate::db::DataDir>().0)
    }

    /// Seams back to normal, the fake as Chrome, a fresh test store, scripted answers.
    fn pk_begin(&self, fk: &Fake, answers: &[Option<bool>], mode: Value) {
        test::reset();
        cookies::FAIL_SET.store(false, Ordering::SeqCst);
        cookies::KEYS_ONLY.store(false, Ordering::SeqCst);
        *test::CHROME.lock().unwrap() = Some(fk.exe.clone());
        test::ANSWERS.lock().unwrap().extend(answers.iter().copied());
        fk.set(mode);
        cookies::test_store(&self.app, true);
    }

    fn pk_end(&self) {
        test::reset();
        cookies::FAIL_SET.store(false, Ordering::SeqCst);
        cookies::KEYS_ONLY.store(false, Ordering::SeqCst);
        cookies::test_store(&self.app, false);
    }

    fn pk_run(&self, url: &str) -> End {
        passkey::sign_in(&self.app, None, &Url::parse(url).unwrap())
    }

    /// (domain, name, value) in the test store.
    fn pk_store(&self) -> Vec<(String, String, String)> {
        cookies::test_store_list(&self.app).into_iter().map(|(d, n, _, v)| (d, n, v)).collect()
    }

    pub(super) fn passkey_lines(&mut self) {
        let data = self.pk_data();
        let fk = match Fake::new(&data) {
            Ok(f) => f,
            Err(e) => {
                self.report("passkey: fake Chrome set up", Err(e));
                return;
            }
        };
        let r = self.pk_only_site(&fk);
        self.report("passkey: only the asked site's cookies arrive (www.site.test asks for site.test); other.test, .notsite.test, site.test.evil.test, partitioned, .test and expired stay out", r);
        let r = self.pk_launch_and_limit(&fk, &data);
        self.report("passkey: Chrome starts over the pipe (no port, not headless, updater off, disclaimed, own group, HOME and LANG only) with a new 0700 profile; the 10 minute limit closes it, copies nothing and deletes the profile", r);
        let r = self.pk_cancel(&fk, &data);
        self.report("passkey: Cancel at either question copies nothing; at the first no Chrome starts; at the second Chrome gets Browser.close, its cookies are never read and the profile goes", r);
        let r = self.pk_chrome_quit(&fk, &data);
        self.report("passkey: Ali quits Chrome before Done: Iron ends at once, copies nothing, deletes the profile", r);
        let r = self.pk_read_back(&fk);
        self.report("passkey: a set that did not land over an old same-name cookie is caught (the read back compares values)", r);
        let r = self.pk_refusals(&fk, &data);
        self.report("passkey: Chrome missing, http, a public suffix, a user name in the address, local names, IPv6, a blank page: each its own message, no question or no Chrome, nothing copied", r);
        let r = self.pk_busy(&fk);
        self.report("passkey: one sign-in at a time", r);
        let r = self.pk_sweep(&fk, &data);
        self.report("passkey: the launch sweep kills a leftover Chrome on our profile and deletes our folders only", r);
        let r = self.pk_siblings(&fk);
        self.report("passkey: siblings stay out: on login.site.test only its own host-only cookie and .site.test arrive, never mail.site.test's or the site.test host-only one", r);
        let r = self.pk_nested(&fk);
        self.report("passkey: a nested public suffix is a boundary: x.s3.amazonaws.com never gets .amazonaws.com, www.amazonaws.com never gets a tenant's cookie", r);
        let r = self.pk_quit_waits(&fk, &data);
        self.report("passkey: quitting Iron while a stop is closing Chrome waits until Chrome is gone and the profile deleted", r);
        let r = self.pk_clear_first(&fk);
        self.report("passkey: the clear-first box (off by default) clears the site right before the copy, never on Cancel", r);
        let r = self.pk_partial(&fk);
        self.report("passkey: a malformed cookie for the site refuses the whole copy, before any removal", r);
        let r = self.pk_clear_scope(&fk);
        self.report("passkey: the remove-old-cookies box removes only the cookies the tab's host gets from the site; sibling hosts and other sites keep theirs", r);
        let r = self.pk_failed_delete(&fk, &data);
        self.report("passkey: a profile delete that fails is retried at quit, and the launch sweep deletes it too", r);
        if std::env::var_os("IRON_REAL_CHROME").is_some() {
            let r = self.pk_real_chrome(&data);
            self.report("passkey (real Chrome, headless): a cookie set by a 127.0.0.1 page reaches Iron's store, and only 127.0.0.1's; Chrome and its profile are gone after", r);
        }
        self.pk_end();
        let _ = std::fs::remove_dir_all(data.join("pk-fake"));
    }

    fn pk_only_site(&self, fk: &Fake) -> Result<String, String> {
        let one = |filter_off: bool| -> Result<Vec<(String, String, String)>, String> {
            let mut cooks = chrome_cookies();
            if filter_off {
                // .test would now refuse the whole copy (a bad host for this sign-in), so the control leaves it out.
                cooks.as_array_mut().unwrap().retain(|c| c["domain"] != ".test");
            }
            self.pk_begin(fk, &[Some(true), Some(true)], json!({"cookies": cooks, "mark": true}));
            test::NO_FILTER.store(filter_off, Ordering::SeqCst);
            let end = self.pk_run(URL);
            let got = self.pk_store();
            let reads = fk.calls("Storage.getCookies");
            self.pk_end();
            if reads != 1 {
                return Err(format!("Storage.getCookies called {reads} times"));
            }
            match end {
                End::Copied(n) if n == got.len() => Ok(got),
                e => Err(format!("ended {e:?}, store has {}", got.len())),
            }
        };
        let got = one(false)?;
        let want: Vec<(String, String, String)> = {
            let mut w: Vec<_> = WANT.iter().map(|(d, n)| (d.to_string(), n.to_string(), format!("v-{n}"))).collect();
            w.sort();
            w
        };
        if got != want {
            return Err(format!("store holds {:?}", got.iter().map(|g| (&g.0, &g.1)).collect::<Vec<_>>()));
        }
        // Control: with the site filter off the same run lets the three outside cookies in, so the
        // check above would see them. Partitioned, .test and expired stay out on other rules.
        let ctl = one(true)?;
        let names: Vec<&str> = ctl.iter().map(|g| g.1.as_str()).collect();
        if !OUTSIDE.iter().all(|o| names.contains(o)) || names.len() != 6 {
            return Err(format!("control (filter off) did not let the outside cookies in: {names:?}"));
        }
        Ok("3 of 9 copied with values; control with the filter off copies 6 (other.test, .notsite.test, site.test.evil.test too)".into())
    }

    fn pk_launch_and_limit(&self, fk: &Fake, data: &Path) -> Result<String, String> {
        let attempt = |keep: bool| -> Result<(End, Value, PathBuf, i32, Option<i32>, bool, Duration), String> {
            self.pk_begin(fk, &[Some(true), None], json!({"cookies": chrome_cookies(), "mark": true}));
            test::LIMIT_MS.store(2500, Ordering::SeqCst);
            test::KEEP_PROFILE.store(keep, Ordering::SeqCst);
            let app = self.app.clone();
            let t = Instant::now();
            let h = std::thread::spawn(move || passkey::sign_in(&app, None, &Url::parse(URL).unwrap()));
            if !super::wait(|| fk.start().is_some() && test::LAST_PID.load(Ordering::SeqCst) > 0) {
                return Err("the fake Chrome did not start".into());
            }
            let pid = test::LAST_PID.load(Ordering::SeqCst) as i32;
            let profile = test::LAST_PROFILE.lock().unwrap().clone().ok_or("no profile")?;
            let responsible = super::pw_responsible(pid);
            let marked = super::wait(|| profile.join("fake-chrome-was-here").is_file());
            let end = h.join().map_err(|_| "sign_in panicked")?;
            let took = t.elapsed();
            Ok((end, fk.start().unwrap_or_default(), profile, pid, responsible, marked, took))
        };
        let (end, st, profile, pid, responsible, marked, took) = attempt(false)?;
        let reads = fk.calls("Storage.getCookies");
        let store = self.pk_store();
        let ended = test::ENDED.load(Ordering::SeqCst);
        self.pk_end();
        let args: Vec<String> = st["args"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
        let has = |a: &str| args.iter().any(|x| x == a);
        let mut bad = vec![];
        if !has("--remote-debugging-pipe") || args.iter().any(|a| a.starts_with("--remote-debugging-port") || a.starts_with("--headless")) {
            bad.push(format!("pipe or port flags: {args:?}"));
        }
        if !has("--disable-updater-scheduler") {
            bad.push("no --disable-updater-scheduler".into());
        }
        if !has(&format!("--user-data-dir={}", profile.display())) || profile.parent() != Some(data) || !profile.file_name().and_then(|n| n.to_str()).is_some_and(test::folder_name) {
            bad.push(format!("profile flag: {}", profile.display()));
        }
        if args.last().map(String::as_str) != Some(URL) {
            bad.push(format!("the page is not last: {:?}", args.last()));
        }
        if st["profile_mode"] != 0o700 || !marked {
            bad.push(format!("profile mode {} marked {marked}", st["profile_mode"]));
        }
        if st["env"] != json!(["HOME", "LANG"]) || st["pgid"].as_i64() != Some(pid as i64) || st["fd3"] != true || st["fd4"] != true || st["extra_fds"] != json!([]) {
            bad.push(format!("spawn: env {} pgid {} fds {} {} extra {}", st["env"], st["pgid"], st["fd3"], st["fd4"], st["extra_fds"]));
        }
        if responsible.is_some_and(|r| r != pid) {
            bad.push(format!("responsible pid {responsible:?}, not Chrome's {pid}"));
        }
        if end != End::Msg(passkey::TIMED_OUT.into()) || ended != 1 || took < Duration::from_millis(2400) {
            bad.push(format!("limit: ended {end:?}, sheets closed {ended}, after {took:?}"));
        }
        if reads != 0 || !store.is_empty() {
            bad.push(format!("copied at the limit: {reads} reads, {} cookies", store.len()));
        }
        if profile.exists() || alive(pid) || !ours_left(data).is_empty() {
            bad.push(format!("left behind: profile {} pid {}", profile.exists(), alive(pid)));
        }
        if !bad.is_empty() {
            return Err(bad.join("; "));
        }
        // Control: with the delete turned off the same run leaves the folder, so the check sees it.
        let (_, _, kept, _, _, _, _) = attempt(true)?;
        self.pk_end();
        let seen = kept.join("fake-chrome-was-here").is_file();
        let _ = std::fs::remove_dir_all(&kept);
        if !seen {
            return Err("control: a kept profile was not found, so the deleted check proves nothing".into());
        }
        Ok(format!("args ok, profile 0700, responsible {responsible:?}, limit at {took:?}; control (no delete) leaves the folder"))
    }

    fn pk_cancel(&self, fk: &Fake, data: &Path) -> Result<String, String> {
        // At the first question: no Chrome.
        self.pk_begin(fk, &[Some(false)], json!({"cookies": chrome_cookies()}));
        let end = self.pk_run(URL);
        let (started, store) = (fk.start().is_some(), self.pk_store());
        self.pk_end();
        if end != End::Cancelled || started || !store.is_empty() || !ours_left(data).is_empty() {
            return Err(format!("first: {end:?} started {started} store {}", store.len()));
        }
        // At the second: Chrome ran and was asked to close (Browser.close once), nothing read, profile gone.
        let second = |no_close: bool| {
            self.pk_begin(fk, &[Some(true), Some(false)], json!({"cookies": chrome_cookies(), "mark": true}));
            if no_close {
                test::NO_CLOSE.store(true, Ordering::SeqCst);
            }
            let end = self.pk_run(URL);
            let r = (end, fk.start().is_some(), fk.calls("Storage.getCookies"), fk.calls("Browser.close"), self.pk_store(), test::LAST_PROFILE.lock().unwrap().clone(), test::LAST_PID.load(Ordering::SeqCst) as i32);
            self.pk_end();
            r
        };
        let (end, started, reads, closes, store, profile, pid) = second(false);
        if end != End::Cancelled || !started || reads != 0 || closes != 1 || !store.is_empty() || profile.is_none_or(|p| p.exists()) || alive(pid) {
            return Err(format!("second: {end:?} started {started} reads {reads} Browser.close {closes} store {}", store.len()));
        }
        // Control: without Browser.close the count sees 0 (the pipe EOF still ends Chrome).
        let (_, _, _, ctl_closes, _, _, _) = second(true);
        if ctl_closes != 0 {
            return Err(format!("control (no close): Browser.close {ctl_closes}"));
        }
        // Control: Done instead of Cancel reads and copies (the counters above can see a copy).
        self.pk_begin(fk, &[Some(true), Some(true)], json!({"cookies": chrome_cookies()}));
        let end = self.pk_run(URL);
        let (reads, n) = (fk.calls("Storage.getCookies"), self.pk_store().len());
        self.pk_end();
        if end != End::Copied(3) || reads != 1 || n != 3 {
            return Err(format!("control (Done): {end:?} reads {reads} store {n}"));
        }
        Ok("first: no Chrome; second: Browser.close sent once, 0 reads, 0 cookies, profile gone; controls: no close sends 0, Done reads 1 and copies 3".into())
    }

    fn pk_chrome_quit(&self, fk: &Fake, data: &Path) -> Result<String, String> {
        self.pk_begin(fk, &[Some(true), None], json!({"cookies": chrome_cookies(), "die_ms": 600}));
        test::LIMIT_MS.store(30_000, Ordering::SeqCst);
        let t = Instant::now();
        let end = self.pk_run(URL);
        let took = t.elapsed();
        let (store, ended, died) = (self.pk_store(), test::ENDED.load(Ordering::SeqCst), fk.events().iter().any(|e| e["ev"] == "died"));
        let profile = test::LAST_PROFILE.lock().unwrap().clone();
        self.pk_end();
        // Control in the same run: the 30 s limit did not end it (it ended well before).
        if end != End::Msg(passkey::CLOSED.into()) || !died || ended != 1 || took > Duration::from_secs(5) || !store.is_empty() || profile.is_none_or(|p| p.exists()) || !ours_left(data).is_empty() {
            return Err(format!("{end:?} died {died} sheets closed {ended} after {took:?} store {}", store.len()));
        }
        Ok(format!("ended after {took:?} (limit 30 s), nothing copied, profile gone"))
    }

    fn pk_read_back(&self, fk: &Fake) -> Result<String, String> {
        let attempt = |keys_only: bool| -> Result<End, String> {
            self.pk_begin(fk, &[Some(true), Some(true)], json!({"cookies": chrome_cookies()}));
            let old = crate::brave::Cookie { domain: ".www.site.test".into(), name: "iron_selftest_pk_www".into(), value: "old".into(), path: "/".into(), expires: None, secure: true, http_only: true, same_site: 1 };
            cookies::set_checked(&self.app, vec![old]).map_err(|_| "could not seed the old cookie")?;
            cookies::FAIL_SET.store(true, Ordering::SeqCst);
            cookies::KEYS_ONLY.store(keys_only, Ordering::SeqCst);
            let end = self.pk_run(URL);
            self.pk_end();
            Ok(end)
        };
        let end = attempt(false)?;
        if !matches!(&end, End::Msg(m) if m.starts_with("Iron could not save every cookie")) {
            return Err(format!("a dropped set passed: {end:?}"));
        }
        // Control: comparing names only (no values) lets the dropped set pass on the old cookie.
        let ctl = attempt(true)?;
        if ctl != End::Copied(3) {
            return Err(format!("control (names only) did not pass the dropped set: {ctl:?}"));
        }
        Ok("caught; control (names only) passes it as copied".into())
    }

    fn pk_refusals(&self, fk: &Fake, data: &Path) -> Result<String, String> {
        // Chrome missing: asked once, then the message; no folder, nothing copied.
        self.pk_begin(fk, &[Some(true)], json!({}));
        *test::CHROME.lock().unwrap() = Some(data.join("no-such-chrome"));
        let end = self.pk_run(URL);
        let (store, folders) = (self.pk_store(), ours_left(data));
        self.pk_end();
        if end != End::Msg(passkey::NO_CHROME.into()) || !store.is_empty() || !folders.is_empty() {
            return Err(format!("no Chrome: {end:?} {folders:?}"));
        }
        let bad_pages = [
            ("http://www.site.test/login", passkey::NOT_HTTPS),
            ("https://github.io/", passkey::SHARED),
            ("https://s3.amazonaws.com/", passkey::SHARED),
            ("https://ali:pw@www.site.test/", passkey::USER_IN_ADDRESS),
            ("http://localhost/", passkey::LOCAL),
            ("https://app.localhost/", passkey::LOCAL),
            ("https://[::1]/", passkey::BAD_HOST),
            ("about:blank", passkey::NO_PAGE),
        ];
        for (bad, why) in bad_pages {
            self.pk_begin(fk, &[Some(true), Some(true)], json!({"cookies": chrome_cookies()}));
            let end = self.pk_run(bad);
            let (asked, started) = (test::SHOWN.lock().unwrap().len(), fk.start().is_some());
            self.pk_end();
            if end != End::Msg(why.into()) || asked != 0 || started {
                return Err(format!("{bad}: {end:?} asked {asked} started {started}"));
            }
        }
        // Control: a good page gets the question, and it names the host and the site.
        self.pk_begin(fk, &[Some(false)], json!({}));
        let end = self.pk_run(URL);
        let shown = test::SHOWN.lock().unwrap().clone();
        self.pk_end();
        if end != End::Cancelled || shown.len() != 1 || !shown[0].contains("www.site.test") || !shown[0].contains("cookies for site.test only") {
            return Err(format!("control: {end:?} {shown:?}"));
        }
        Ok(format!("{} bad pages refused before any question, each with its own words; control: a good page is asked about", bad_pages.len()))
    }

    fn pk_busy(&self, fk: &Fake) -> Result<String, String> {
        self.pk_begin(fk, &[None], json!({}));
        test::LIMIT_MS.store(2000, Ordering::SeqCst);
        let app = self.app.clone();
        let h = std::thread::spawn(move || passkey::sign_in(&app, None, &Url::parse(URL).unwrap()));
        if !super::wait(|| test::SHOWN.lock().unwrap().len() == 1) {
            return Err("the first sign-in did not ask".into());
        }
        let second = self.pk_run(URL);
        let first = h.join().map_err(|_| "panicked")?;
        // Control: once the first ended, a new one is asked again (not busy).
        test::ANSWERS.lock().unwrap().push_back(Some(false));
        let third = self.pk_run(URL);
        self.pk_end();
        if second != End::Msg(passkey::BUSY.into()) || first != End::Cancelled || third != End::Cancelled {
            return Err(format!("second {second:?} first {first:?} third {third:?}"));
        }
        Ok("second refused while the first waited; control: after it, a new one asks".into())
    }

    fn pk_sweep(&self, fk: &Fake, data: &Path) -> Result<String, String> {
        test::reset();
        *test::CHROME.lock().unwrap() = Some(fk.exe.clone());
        let ours = data.join("passkey-chrome-901");
        let decoys = [data.join("passkey-chromex-1"), data.join("passkey-chrome-9x")];
        for d in std::iter::once(&ours).chain(decoys.iter()) {
            crate::db::make_private_dir(d).map_err(|e| e.to_string())?;
            std::fs::write(d.join("f"), b"x").map_err(|e| e.to_string())?;
        }
        let linger = |p: &Path| std::process::Command::new(&fk.exe).arg(format!("--user-data-dir={}", p.display())).arg("--iron-fake-linger").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
        let mut left = linger(&ours).map_err(|e| e.to_string())?;
        let mut decoy = linger(&decoys[0]).map_err(|e| e.to_string())?;
        std::thread::sleep(Duration::from_millis(300));
        test::sweep_now(data);
        let killed = super::wait(|| left.try_wait().ok().flatten().is_some());
        let decoy_alive = decoy.try_wait().ok().flatten().is_none();
        let _ = decoy.kill();
        let _ = decoy.wait();
        let (gone, kept) = (!ours.exists(), decoys.iter().all(|d| d.join("f").is_file()));
        for d in &decoys {
            let _ = std::fs::remove_dir_all(d);
        }
        test::reset();
        if !killed || !gone || !decoy_alive || !kept {
            let _ = left.kill();
            return Err(format!("killed {killed} folder gone {gone}; control: decoy alive {decoy_alive}, decoy folders kept {kept}"));
        }
        Ok("leftover killed, its folder gone; control: a look-alike flag lives and look-alike folders stay".into())
    }

    /// One Done run on `url` with Chrome holding `cooks` and `seams` set: (end, cookie names in the store).
    fn pk_names(&self, fk: &Fake, url: &str, cooks: Value, seams: &[(&std::sync::atomic::AtomicBool, bool)]) -> (End, Vec<String>) {
        self.pk_begin(fk, &[Some(true), Some(true)], json!({"cookies": cooks}));
        for (s, on) in seams {
            s.store(*on, Ordering::SeqCst);
        }
        let end = self.pk_run(url);
        let mut names: Vec<String> = self.pk_store().into_iter().map(|s| s.1).collect();
        names.sort();
        self.pk_end();
        (end, names)
    }

    fn pk_siblings(&self, fk: &Fake) -> Result<String, String> {
        let cooks = json!([
            ck("iron_selftest_pk_login", "login.site.test", json!({})),
            ck("iron_selftest_pk_dom", ".site.test", json!({})),
            ck("iron_selftest_pk_mail", "mail.site.test", json!({})),
            ck("iron_selftest_pk_maildom", ".mail.site.test", json!({})),
            ck("iron_selftest_pk_apex", "site.test", json!({})),
        ]);
        let url = "https://login.site.test/";
        let (end, names) = self.pk_names(fk, url, cooks.clone(), &[]);
        if end != End::Copied(2) || names != ["iron_selftest_pk_dom", "iron_selftest_pk_login"] {
            return Err(format!("{end:?} {names:?}"));
        }
        // Control: the first build's key-wide rule copies the siblings and the apex too.
        let (end, ctl) = self.pk_names(fk, url, cooks, &[(&test::NO_HOST_RULE, true)]);
        if end != End::Copied(5) {
            return Err(format!("control (key-wide rule): {end:?} {ctl:?}"));
        }
        Ok("login.site.test gets its own and .site.test; mail.site.test, .mail.site.test and the site.test host-only stay out; control (key-wide rule) copies all 5".into())
    }

    fn pk_nested(&self, fk: &Fake) -> Result<String, String> {
        // s3.amazonaws.com is a public suffix: .amazonaws.com is another site's cookie even though
        // WebKit would send it to x.s3.amazonaws.com.
        let on_x = json!([ck("iron_selftest_pk_x", "x.s3.amazonaws.com", json!({})), ck("iron_selftest_pk_aws", ".amazonaws.com", json!({})), ck("iron_selftest_pk_s3", ".s3.amazonaws.com", json!({}))]);
        let (end, names) = self.pk_names(fk, "https://x.s3.amazonaws.com/", on_x.clone(), &[]);
        if end != End::Copied(1) || names != ["iron_selftest_pk_x"] {
            return Err(format!("x.s3.amazonaws.com: {end:?} {names:?}"));
        }
        // The other way: a sign-in on www.amazonaws.com never takes a tenant's cookie.
        let on_www = json!([ck("iron_selftest_pk_aws", ".amazonaws.com", json!({})), ck("iron_selftest_pk_victim", "victim.s3.amazonaws.com", json!({})), ck("iron_selftest_pk_victimdom", ".victim.s3.amazonaws.com", json!({}))]);
        let (end, names) = self.pk_names(fk, "https://www.amazonaws.com/", on_www, &[]);
        if end != End::Copied(1) || names != ["iron_selftest_pk_aws"] {
            return Err(format!("www.amazonaws.com: {end:?} {names:?}"));
        }
        // Control: without the registrable-domain check (and with the host rule, which sends it)
        // .amazonaws.com reaches x.s3.amazonaws.com's run.
        let (end, ctl) = self.pk_names(fk, "https://x.s3.amazonaws.com/", on_x, &[(&test::NO_SAME_SITE, true), (&test::NO_HOST_RULE, false)]);
        if !ctl.iter().any(|n| n == "iron_selftest_pk_aws") {
            return Err(format!("control (no same-site check): {end:?} {ctl:?}"));
        }
        Ok("x.s3.amazonaws.com takes only its own; www.amazonaws.com takes no tenant's; control (no same-site check) lets .amazonaws.com in".into())
    }

    /// A stop held right after it took the run (as Done or Cancel can be while Chrome closes), then
    /// Iron quits: quit must wait until Chrome is gone and the profile deleted.
    fn pk_quit_waits(&self, fk: &Fake, data: &Path) -> Result<String, String> {
        let attempt = |no_wait: bool| -> Result<(bool, bool, bool, End, bool), String> {
            self.pk_begin(fk, &[Some(true), None], json!({"cookies": chrome_cookies(), "mark": true}));
            test::LIMIT_MS.store(30_000, Ordering::SeqCst);
            if no_wait {
                test::NO_QUIT_WAIT.store(true, Ordering::SeqCst);
            }
            let app = self.app.clone();
            let run = std::thread::spawn(move || passkey::sign_in(&app, None, &Url::parse(URL).unwrap()));
            if !super::wait(|| test::LAST_PID.load(Ordering::SeqCst) > 0 && test::SHOWN.lock().unwrap().len() == 2) {
                return Err("the run did not reach Done".into());
            }
            let pid = test::LAST_PID.load(Ordering::SeqCst) as i32;
            let profile = test::LAST_PROFILE.lock().unwrap().clone().ok_or("no profile")?;
            test::HOLD_STOP.store(true, Ordering::SeqCst);
            let first = std::thread::spawn(test::stop_any);
            if !super::wait(|| test::STOP_HELD.load(Ordering::SeqCst)) {
                test::HOLD_STOP.store(false, Ordering::SeqCst);
                return Err("the first stop did not get the run".into());
            }
            let (p2, quit_done) = (profile.clone(), std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
            let qd = quit_done.clone();
            // At the moment quit returns: is anything left?
            let q = std::thread::spawn(move || {
                passkey::quit();
                qd.store(true, Ordering::SeqCst);
                p2.exists() || alive(pid)
            });
            std::thread::sleep(Duration::from_millis(600));
            let waited = !quit_done.load(Ordering::SeqCst);
            test::HOLD_STOP.store(false, Ordering::SeqCst);
            let left_at_quit = q.join().map_err(|_| "quit panicked")?;
            first.join().map_err(|_| "stop panicked")?;
            let end = run.join().map_err(|_| "sign_in panicked")?;
            let clean = !profile.exists() && !alive(pid) && ours_left(data).is_empty();
            self.pk_end();
            Ok((waited, left_at_quit, clean, end, profile.exists()))
        };
        let (waited, left, clean, end, _) = attempt(false)?;
        if !waited || left || !clean || end != End::Msg(passkey::CLOSED.into()) {
            return Err(format!("quit waited {waited}, left at quit {left}, clean after {clean}, run ended {end:?}"));
        }
        // Control: a quit that does not take LIFE returns while the stop is held, with the profile there.
        let (ctl_waited, ctl_left, _, _, _) = attempt(true)?;
        if ctl_waited || !ctl_left {
            return Err(format!("control (quit without LIFE): waited {ctl_waited}, left at quit {ctl_left}"));
        }
        Ok("quit waited for the held stop and returned with Chrome and the profile gone; control (no LIFE) returns at once with the profile still there".into())
    }

    fn pk_clear_first(&self, fk: &Fake) -> Result<String, String> {
        let run = |answers: &[Option<bool>], check: bool| {
            self.pk_begin(fk, answers, json!({"cookies": chrome_cookies()}));
            test::CHECK.store(check, Ordering::SeqCst);
            let end = self.pk_run(URL);
            let (events, shown) = (test::EVENTS.lock().unwrap().clone(), test::SHOWN.lock().unwrap().clone());
            self.pk_end();
            (end, events, shown)
        };
        let (end, events, shown) = run(&[Some(true), Some(true)], true);
        let boxes: Vec<bool> = shown.iter().map(|s| !s.ends_with(" | ")).collect();
        if end != End::Copied(3) || events != ["clear", "set"] || boxes != [true, false] {
            return Err(format!("box on: {end:?} {events:?} checkbox shown {boxes:?}"));
        }
        // Cancel at Done with the box on: nothing cleared (a Cancel never signs Ali out).
        let (end, events, _) = run(&[Some(true), Some(false)], true);
        if end != End::Cancelled || !events.is_empty() {
            return Err(format!("box on, Cancel: {end:?} {events:?}"));
        }
        // Control: the box off (its default) sets without a clear.
        let (end, events, _) = run(&[Some(true), Some(true)], false);
        if end != End::Copied(3) || events != ["set"] {
            return Err(format!("control (box off): {end:?} {events:?}"));
        }
        Ok("box on: clear then set, the box only on the first question; Cancel clears nothing; control (box off): set only".into())
    }

    /// Seed the test store with (domain, name, value) cookies, as Iron had them before the sign-in.
    fn pk_seed(&self, seed: &[(&str, &str, &str)]) -> Result<(), String> {
        let cs = seed.iter().map(|(d, n, v)| crate::brave::Cookie { domain: d.to_string(), name: n.to_string(), value: v.to_string(), path: "/".into(), expires: Some(4_000_000_000.0), secure: true, http_only: true, same_site: 1 }).collect();
        cookies::set_checked(&self.app, cs).map(|_| ()).map_err(|_| "could not seed the store".to_string())
    }

    /// A Done run with the remove-old-cookies box on: (end, events, the store as (domain, name, value)).
    fn pk_boxed(&self, fk: &Fake, cooks: Value, seed: &[(&str, &str, &str)], check: bool) -> Result<(End, Vec<&'static str>, Vec<(String, String, String)>), String> {
        self.pk_begin(fk, &[Some(true), Some(true)], json!({"cookies": cooks}));
        self.pk_seed(seed)?;
        test::CHECK.store(check, Ordering::SeqCst);
        test::NO_CLEAR_BOX.store(false, Ordering::SeqCst); // these lines test what the box removes, not that it is read
        let end = self.pk_run(URL);
        let (events, store) = (test::EVENTS.lock().unwrap().clone(), self.pk_store());
        self.pk_end();
        Ok((end, events, store))
    }

    fn pk_partial(&self, fk: &Fake) -> Result<String, String> {
        let seed = [("www.site.test", "iron_selftest_pk_host", "old")];
        let with_bad = |bad: bool| {
            let mut c = chrome_cookies();
            if bad {
                // A session cookie with no expiry field: Iron cannot copy it as it is.
                c.as_array_mut().unwrap().push(ck("iron_selftest_pk_badsess", ".www.site.test", json!({"session": true, "expires": null})));
            }
            c
        };
        let (end, events, store) = self.pk_boxed(fk, with_bad(true), &seed, true)?;
        let untouched = store == [("www.site.test".to_string(), "iron_selftest_pk_host".to_string(), "old".to_string())];
        if end != End::Msg(passkey::PARTIAL.into()) || !events.is_empty() || !untouched {
            return Err(format!("{end:?} events {events:?} store {store:?}"));
        }
        // Control: the same run without the bad record removes the old cookie and copies 3.
        let (end, events, store) = self.pk_boxed(fk, with_bad(false), &seed, true)?;
        if end != End::Copied(3) || events != ["clear", "set"] || store.iter().any(|s| s.2 == "old") {
            return Err(format!("control (no bad record): {end:?} {events:?} {store:?}"));
        }
        Ok("a malformed session cookie: nothing removed, nothing copied, the old cookie stays; control (no bad record): old removed, 3 copied".into())
    }

    fn pk_clear_scope(&self, fk: &Fake) -> Result<String, String> {
        let seed = [
            ("www.site.test", "iron_selftest_pk_oldhost", "old"),
            (".site.test", "iron_selftest_pk_olddom", "old"),
            ("mail.site.test", "iron_selftest_pk_mail", "keep"),
            (".mail.site.test", "iron_selftest_pk_maildom", "keep"),
            ("other.test", "iron_selftest_pk_other2", "keep"),
        ];
        let kept = |store: &[(String, String, String)]| -> Vec<String> {
            let mut v: Vec<String> = store.iter().filter(|s| s.2 == "keep" || s.2 == "old").map(|s| s.1.clone()).collect();
            v.sort();
            v
        };
        let (end, events, store) = self.pk_boxed(fk, chrome_cookies(), &seed, true)?;
        let left = kept(&store);
        if end != End::Copied(3) || events != ["clear", "set"] || left != ["iron_selftest_pk_mail", "iron_selftest_pk_maildom", "iron_selftest_pk_other2"] {
            return Err(format!("{end:?} {events:?} old or kept: {left:?}"));
        }
        // Control: with the box off, the old www and .site.test cookies stay (the removal above was the box's).
        let (end, _, store) = self.pk_boxed(fk, chrome_cookies(), &seed, false)?;
        if end != End::Copied(3) || kept(&store).len() != 5 {
            return Err(format!("control (box off): {end:?} {:?}", kept(&store)));
        }
        Ok("removed only www.site.test's and .site.test's old cookies; mail.site.test, .mail.site.test and other.test stay; control (box off) keeps all 5".into())
    }

    /// The profile delete fails once: the folder waits in the pending list; quit deletes it, and so
    /// does the launch sweep.
    fn pk_failed_delete(&self, fk: &Fake, data: &Path) -> Result<String, String> {
        let attempt = || -> Result<(PathBuf, bool, usize), String> {
            self.pk_begin(fk, &[Some(true), None], json!({"cookies": chrome_cookies(), "mark": true}));
            test::LIMIT_MS.store(30_000, Ordering::SeqCst);
            let app = self.app.clone();
            let run = std::thread::spawn(move || passkey::sign_in(&app, None, &Url::parse(URL).unwrap()));
            if !super::wait(|| test::LAST_PID.load(Ordering::SeqCst) > 0 && test::SHOWN.lock().unwrap().len() == 2) {
                return Err("the run did not reach Done".into());
            }
            let profile = test::LAST_PROFILE.lock().unwrap().clone().ok_or("no profile")?;
            test::FAIL_REMOVE.store(true, Ordering::SeqCst);
            test::stop_any();
            let _ = run.join();
            Ok((profile.clone(), profile.exists(), test::pending()))
        };
        // Quit retries it.
        let (profile, left, pending) = attempt()?;
        passkey::quit();
        let gone_at_quit = !profile.exists();
        self.pk_end();
        let _ = std::fs::remove_dir_all(&profile);
        // Control (the forced failure is real): the folder was there and pending before the quit.
        if !left || pending != 1 {
            return Err(format!("control: the failed delete left nothing to retry (left {left}, pending {pending})"));
        }
        if !gone_at_quit {
            return Err("quit did not delete the pending folder".into());
        }
        // The launch sweep deletes one too.
        let (profile, left, _) = attempt()?;
        test::sweep_now(data);
        let swept = !profile.exists() && ours_left(data).is_empty();
        self.pk_end();
        let _ = std::fs::remove_dir_all(&profile);
        if !left || !swept {
            return Err(format!("sweep: left before {left}, gone after {swept}"));
        }
        Ok("a failed delete stays pending (control: folder there, 1 pending); quit deletes it; the launch sweep deletes it".into())
    }

    fn pk_real_chrome(&self, data: &Path) -> Result<String, String> {
        if !Path::new(crate::mac::apw::CHROME).is_file() {
            return Err("Google Chrome is not installed".into());
        }
        test::reset();
        cookies::test_store(&self.app, true);
        test::HEADLESS.store(true, Ordering::SeqCst);
        test::ANSWER_AFTER_MS.store(4000, Ordering::SeqCst);
        test::ANSWERS.lock().unwrap().extend([Some(true), Some(true)]);
        let url = self.fx.url("127.0.0.1", "/pkset");
        let end = self.pk_run(&url);
        let store = self.pk_store();
        let pid = test::LAST_PID.load(Ordering::SeqCst) as i32;
        let profile = test::LAST_PROFILE.lock().unwrap().clone();
        self.pk_end();
        let names: Vec<&str> = store.iter().map(|s| s.1.as_str()).collect();
        // Only 127.0.0.1's own cookies: whatever else Chrome kept (the image's localhost cookie, if it
        // kept it) is not in Iron's store.
        let ok = matches!(end, End::Copied(_)) && store.iter().any(|s| s.0 == "127.0.0.1" && s.1 == "iron_selftest_pk" && s.2 == "1") && store.iter().all(|s| s.0 == "127.0.0.1");
        let gone = profile.as_ref().is_some_and(|p| !p.exists()) && super::wait(|| !alive(pid)) && ours_left(data).is_empty();
        if !ok || !gone {
            return Err(format!("{end:?} store {names:?} gone {gone}"));
        }
        Ok(format!("{end:?}, only 127.0.0.1 cookies in the store, Chrome and profile gone"))
    }
}
