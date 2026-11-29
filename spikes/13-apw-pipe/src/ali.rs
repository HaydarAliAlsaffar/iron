//! `apw13 ali`: checks p, q, r (paired), s and t with Ali at the keyboard (about 5 minutes).
//! The supervisor makes the canary and never prints it; the stand-in saves it (helper cmd 6),
//! reads it back (cmd 5) and fills the fixture; the fixture reports a hash only. The pairing
//! code goes from /dev/tty straight into the stand-in and is never logged.
use crate::search;
use crate::sys::{self, HELPER};
use crate::{chrome_tree, fixture, say, StandIn};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

fn pause(msg: &str) -> bool {
    say(format!("\n>> {msg}"));
    print!("   Press Enter to go on (or type q then Enter to stop): ");
    let _ = std::io::stdout().flush();
    let mut l = String::new();
    // Fail closed: end of input or a read error means stop, never "go on".
    matches!(std::io::stdin().lock().read_line(&mut l), Ok(n) if n > 0) && l.trim() != "q"
}

/// The spike's own WebKit folders (a bare binary named apw13). Removed at the end, after the last search.
fn own_webkit_dirs() -> Vec<PathBuf> {
    let h = PathBuf::from(std::env::var("HOME").unwrap());
    vec![h.join("Library/WebKit/apw13"), h.join("Library/Caches/apw13"), h.join("Library/HTTPStorages/apw13"), h.join("Library/HTTPStorages/apw13.binarycookies")]
}

struct Moment {
    name: String,
    f: search::Found,
    file_ctl: bool,
    log_ctl: bool,
    note: String,
}

/// One search moment. Positive control: a separate random token (never a vault password) written
/// to a file in a new 0700 folder (an existing folder is refused) and to the unified log. The canary
/// and the token are searched for apart; the canary itself is never written anywhere by us.
fn moment(name: &str, canary: &str, since: SystemTime, rundir: &Path) -> Moment {
    let h = PathBuf::from(std::env::var("HOME").unwrap());
    let dir = h.join(format!("Library/Caches/iron-spike13-control-{}", sys::random_text(12).to_lowercase()));
    let tok = format!("iron13ctl{}", sys::random_text(24));
    let made = std::fs::DirBuilder::new().mode(0o700).create(&dir).and_then(|_| {
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(dir.join("control.bin")).and_then(|mut f| f.write_all(tok.as_bytes()))
    });
    let note = match &made {
        Ok(_) => String::new(),
        Err(e) => format!("control folder not made ({e}), file control missing"),
    };
    search::log_token(&tok);
    let t = Instant::now();
    let f = search::search(&[canary, &tok], since, rundir);
    let ctl_s = dir.join("control.bin").display().to_string();
    let file_ctl = made.is_ok() && f.hits.iter().any(|(i, p)| *i == 1 && *p == ctl_s);
    let log_ctl = f.log_ran && f.log_hits.get(1) == Some(&true);
    if made.is_ok() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    let canary_files: Vec<&String> = f.hits.iter().filter(|h| h.0 == 0).map(|h| &h.1).collect();
    say(format!(
        "  disk search \"{name}\": {} files read ({:.0} MB, changed since the canary was made), {} unreadable, {} over {} MB not read, {} links or other non-regular entries not followed, {} roots not found; canary in files: {:?}; log show {} lines, ran ok {}, canary in log: {}; controls found: file {file_ctl}, log {log_ctl} ({:.0} s){}",
        f.files_read,
        f.bytes_read as f64 / 1e6,
        f.unreadable.len(),
        f.too_big.len(),
        search::MAX_FILE >> 20,
        f.not_regular.len(),
        f.root_errors.len(),
        canary_files,
        f.log_lines,
        f.log_ran,
        f.log_hits.first() == Some(&true),
        t.elapsed().as_secs_f64(),
        if note.is_empty() { String::new() } else { format!("; {note}") }
    ));
    Moment { name: name.to_string(), f, file_ctl, log_ctl, note }
}

/// FAIL if the canary was found anywhere; UNRESOLVED if any moment is missing, a control was not
/// found, any path was unreadable, too big, a link or not regular, a root was not found, or the run
/// did not really save, read back, fill and restart (`gaps`); PASS only when none of that happened.
fn s_verdict(ms: &[Moment], rundir: &Path, gaps: &[String]) -> (&'static str, String) {
    let hit = ms.iter().any(|m| m.f.hits.iter().any(|h| h.0 == 0) || m.f.log_hits.first() == Some(&true));
    let unread: BTreeSet<&String> = ms.iter().flat_map(|m| m.f.unreadable.iter()).collect();
    let big: BTreeSet<&String> = ms.iter().flat_map(|m| m.f.too_big.iter()).collect();
    let odd: BTreeSet<&String> = ms.iter().flat_map(|m| m.f.not_regular.iter()).collect();
    let links = odd.iter().filter(|p| p.ends_with(" (link)")).count();
    let rooterr: BTreeSet<&String> = ms.iter().flat_map(|m| m.f.root_errors.iter()).collect();
    let ctl_bad: Vec<&str> = ms.iter().filter(|m| !m.file_ctl || !m.log_ctl).map(|m| m.name.as_str()).collect();
    let per = ms
        .iter()
        .map(|m| {
            let c: Vec<&String> = m.f.hits.iter().filter(|h| h.0 == 0).map(|h| &h.1).collect();
            format!(
                "{}: canary {} in files, {} in log show; controls file {} log {}; {} unreadable, {} too big{}",
                m.name,
                if c.is_empty() { "not found".to_string() } else { format!("FOUND {c:?}") },
                if m.f.log_hits.first() == Some(&true) { "FOUND" } else { "not found" },
                m.file_ctl,
                m.log_ctl,
                m.f.unreadable.len(),
                m.f.too_big.len(),
                if m.note.is_empty() { String::new() } else { format!(" ({})", m.note) }
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let list = |set: &BTreeSet<&String>| {
        let mut v: Vec<String> = set.iter().take(25).map(|s| s.to_string()).collect();
        if set.len() > 25 {
            v.push(format!("and {} more", set.len() - 25));
        }
        v
    };
    let verdict = if hit {
        "FAIL"
    } else if ms.len() != 4 || !ctl_bad.is_empty() || !unread.is_empty() || !big.is_empty() || !odd.is_empty() || !rooterr.is_empty() || !gaps.is_empty() {
        "UNRESOLVED"
    } else {
        "PASS"
    };
    (
        verdict,
        format!(
            "{} of 4 moments. Run gaps (save, read back, fill, restart): {gaps:?}. {per}. Distinct unreadable paths: {} {:?}. Too big to read: {} {:?}. Links and other non-regular entries, not followed: {} ({links} links, {} other) {:?}. Roots not found: {} {:?}. Controls missing at: {ctl_bad:?}. The canary is saved to Passwords on purpose; the only claim is \"not found in the tested paths and encodings (UTF-8, UTF-16LE), outside the vault\". Tested paths: {}. Skipped on purpose (Ali's profiles): {:?}",
            ms.len(),
            unread.len(),
            list(&unread),
            big.len(),
            list(&big),
            odd.len(),
            odd.len() - links,
            list(&odd),
            rooterr.len(),
            rooterr,
            search::roots(rundir).0.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "),
            search::SKIP
        ),
    )
}

fn watch_gone(pids: &[i32], secs: f64) -> (f64, Vec<i32>) {
    let t = Instant::now();
    let mut last = 0.0;
    while t.elapsed().as_secs_f64() < secs {
        if pids.iter().all(|p| !sys::alive(*p)) {
            return (t.elapsed().as_secs_f64(), vec![]);
        }
        last = t.elapsed().as_secs_f64();
        std::thread::sleep(Duration::from_millis(20));
    }
    (last, pids.iter().copied().filter(|p| sys::alive(*p)).collect())
}

/// One pairing with up to `tries` codes. Returns the results in order.
fn pair(s: &mut StandIn, tries: usize) -> Vec<String> {
    let mut out = vec![];
    for _ in 0..tries {
        let r = s.ask(json!({"op": "pair"}), "pair", 200.0);
        let res = r.as_ref().and_then(|v| v["result"].as_str()).unwrap_or("no answer").to_string();
        say(format!("  pairing try: {res} ({})", r.map(|v| format!("code ready {:.1} s, answer {:.1} s after the code", v["secs_to_code_ready"].as_f64().unwrap_or(-1.0), v["secs_after_code"].as_f64().unwrap_or(-1.0))).unwrap_or_default()));
        out.push(res.clone());
        if res != "wrong" && res != "timeout" {
            break; // paired, cancel, error, no terminal, echo failure: never ask again
        }
    }
    out
}

pub fn run() -> i32 {
    // It makes macOS show pairing codes, so refuse piped or scripted input. A tty does not prove a
    // person is there; it only stops the runs that are certainly not Ali typing.
    if unsafe { libc::isatty(0) != 1 || libc::isatty(1) != 1 } || std::fs::File::open("/dev/tty").is_err() {
        say("ali must be run by Ali in Terminal: stdin and stdout must be a terminal (piped or scripted input is refused; this check cannot prove a person is there).");
        return 2;
    }
    say("Spike 13, Ali's part: p (pairing), q (canary save, read back, fill, stop), r (kill -9 while paired),");
    say("s (disk search), t (Touch ID). About 5 minutes. macOS will show 6-digit codes; type them here.");
    say("One throwaway login is saved to your Passwords. Its exact site and username are printed before it is saved.");
    let cache = crate::cache_path();
    if crx::load_cache(&cache).is_err() {
        say("No checked CRX in build/cache yet: run ./run.sh measure first.");
        return 2;
    }
    if !pause("Ready?") {
        return 1;
    }
    // A host and a username no other login can have, so the read-back and the cleanup name one login.
    let host = format!("iron-canary-{}.example.com", sys::random_text(10).to_lowercase());
    let site = format!("https://{host}");
    let user = format!("iron-canary-{}", sys::random_text(8).to_lowercase());
    say(format!("\nThis run saves exactly one throwaway login:\n  site:     {host}\n  username: {user}\nIf the run stops early, delete exactly that login (steps at the end of a run)."));
    // The bridge decrypts the whole helper reply before it filters by username, so any login Apple
    // matches for this host (or a parent like example.com) is read inside the worker. Never sent out.
    if !pause("If you have any saved login for example.com, stop now (q).") {
        return 1;
    }
    let rundir = sys::tempdir("ali").unwrap();
    let marker = rundir.display().to_string();
    let mut canary = sys::random_text(28);
    let since = SystemTime::now() - Duration::from_secs(2);
    let want_hash = crx::hex(&Sha256::digest(canary.as_bytes()));
    let fx = fixture::start();
    let mut r: BTreeMap<&str, (&str, String)> = BTreeMap::new();
    let mut found: Vec<Moment> = vec![];
    let mut n = 0;
    let mut next = || {
        n += 1;
        let d = rundir.join(format!("run{n}"));
        std::fs::create_dir(&d).unwrap();
        d
    };

    // ---- p and q ----
    say("\n== p: pairing ==");
    let mut s = match StandIn::start(&next(), &cache) {
        Ok(s) => s,
        Err((e, _)) => {
            say(format!("stand-in did not start: {e}"));
            let _ = std::fs::remove_dir_all(&rundir);
            return 1;
        }
    };
    say(format!("  helper ready in {:.2} s", s.ready["secs_total"].as_f64().unwrap_or(-1.0)));
    say("  p1: macOS shows a code. Type a WRONG code on purpose: 000000 (if macOS shows 000000, type 111111).");
    let wrong = pair(&mut s, 1);
    let wrong_ok = wrong.first().is_some_and(|x| x == "wrong");
    say("  p2: macOS shows a new code. Type the code it shows.");
    let good = pair(&mut s, 3);
    let paired = good.last().is_some_and(|x| x == "paired");
    r.insert("p", (if wrong_ok && paired { "PASS" } else { "FAIL" }, format!("wrong code -> {wrong:?} (must be \"wrong\", not a hang), then right code -> {good:?}")));

    say("\n== q: canary save, read back, fill, stop ==");
    let mut q_txt = String::new();
    let mut q_ok = paired;
    let mut gaps: Vec<String> = vec![];
    if paired {
        let sv = s.ask(json!({"op": "save", "url": site, "user": user, "pass": canary}), "save", 40.0);
        say(format!("  save (cmd 6) for {site}, user {user}: {sv:?}"));
        let save_ok = sv.as_ref().is_some_and(|v| v["ok"] == true && v["status"] == 0);
        found.push(moment("while paired, after the save", &canary, since, &rundir));
        let gt = s.ask(json!({"op": "get", "url": site, "user": user, "expect": canary}), "get", 40.0);
        say(format!("  read back (cmd 5): {gt:?}"));
        // The bridge keeps only entries with exactly this username; others are dropped inside the worker.
        let get_ok = gt.as_ref().is_some_and(|v| v["match"] == true && v["entries"] == 1 && v["foreign"] == 0);
        let fl = s.ask(json!({"op": "fill", "url": fx.url}), "fill", 40.0);
        let seen = fx.wait_hash(5.0);
        let hash_ok = seen.reports.iter().any(|x| x["h"] == want_hash.as_str() && x["user"] == user.as_str() && x["top"] == true);
        say(format!("  fill: {fl:?}; fixture: {} page loads, {} reports, hash matches the canary: {hash_ok}, submits: {}", seen.gets, seen.reports.len(), seen.submits));
        found.push(moment("after the fill", &canary, since, &rundir));
        let tr: Vec<i32> = chrome_tree(s.chrome_pid()).iter().map(|p| p.pid).collect();
        let had_helper = chrome_tree(s.chrome_pid()).iter().any(|p| p.cmd.contains(HELPER));
        let t = Instant::now();
        let st = s.stop();
        let (secs, left) = watch_gone(&tr, 5.0);
        say(format!("  clean stop: {st:?}; whole tree incl. Apple's helper ({had_helper}) gone after {:.2} s, left {left:?}", t.elapsed().as_secs_f64().min(secs + 0.0)));
        for (ok, what) in [(save_ok, "save failed"), (get_ok, "read back failed"), (hash_ok, "fill failed")] {
            if !ok {
                gaps.push(what.into());
            }
        }
        q_ok &= save_ok && get_ok && hash_ok && seen.submits == 0 && left.is_empty() && secs <= 2.0 && had_helper;
        q_txt = format!("save ok {save_ok}, read back matches {get_ok}, fill hash matches {hash_ok}, submits {}, stop: tree gone in {secs:.2} s (limit 2 s), left {left:?}", seen.submits);
    } else {
        s.stop();
        q_txt += "not run: pairing failed";
        gaps.push("no save, read back or fill: pairing failed".into());
    }
    r.insert("q", (if q_ok { "PASS" } else { "FAIL" }, q_txt));

    // ---- r paired ----
    say("\n== r: kill -9 while paired ==");
    let r_res = match StandIn::start(&next(), &cache) {
        Ok(mut s) => {
            say("  macOS shows a new code. Type it.");
            let pr = pair(&mut s, 3);
            if pr.last().is_some_and(|x| x == "paired") {
                let snap = chrome_tree(s.chrome_pid());
                let pids: Vec<i32> = snap.iter().map(|p| p.pid).collect();
                let helper = snap.iter().any(|p| p.cmd.contains(HELPER));
                unsafe { libc::kill(s.pid(), libc::SIGKILL) };
                let _ = s.child.wait();
                let (secs, left) = watch_gone(&pids, 10.0);
                say(format!("  after kill -9: {} processes (Apple's helper in them: {helper}), all gone at {secs:.2} s, left after 10 s: {left:?}", pids.len()));
                found.push(moment("right after the kill -9", &canary, since, &rundir));
                sys::sweep(&marker);
                for p in &snap {
                    if p.cmd.contains(HELPER) && sys::ps().iter().any(|q| q.pid == p.pid && q.cmd.contains(HELPER)) {
                        unsafe { libc::kill(p.pid, libc::SIGKILL) };
                    }
                }
                (if helper && left.is_empty() && secs <= 2.0 { "PASS" } else { "FAIL" }, format!("paired, kill -9 of the stand-in: {} processes gone in {secs:.2} s (limit 2 s), left {left:?}", pids.len()))
            } else {
                s.stop();
                ("FAIL", format!("unresolved: pairing failed {pr:?}"))
            }
        }
        Err((e, _)) => ("FAIL", format!("unresolved: stand-in did not start ({e})")),
    };
    r.insert("r", r_res);

    say("\n== restart (no pairing) ==");
    match StandIn::start(&next(), &cache) {
        Ok(s) => {
            let st = s.stop();
            say(format!("  restart: helper started, stop: {st:?}"));
            if st.is_none() {
                gaps.push("restart: stop got no reply".into());
            }
        }
        Err((e, _)) => gaps.push(format!("restart did not happen: {e}")),
    }
    found.push(moment("after a restart", &canary, since, &rundir));
    wipe_canary(&mut canary);
    r.insert("s", s_verdict(&found, &rundir, &gaps));

    // ---- t ----
    say("\n== t: Touch ID from an ad-hoc signed .app ==");
    let t_res = touch_id();
    r.insert("t", t_res);
    // (touch_id removes its /tmp .app folder itself)

    // ---- cleanup ----
    sys::sweep(&marker);
    let _ = std::fs::remove_dir_all(&rundir);
    for d in own_webkit_dirs() {
        let _ = std::fs::remove_dir_all(&d).or_else(|_| std::fs::remove_file(&d));
    }
    let left = sys::tree(&[], Some(&marker));
    say(format!("\ncleanup: throwaway folder removed {}, processes left {}", !rundir.exists(), left.len()));
    say("\n== RESULT ==");
    for k in ["p", "q", "r", "s", "t"] {
        let (v, t) = r.get(k).cloned().unwrap_or(("UNRESOLVED", "did not run".into()));
        say(format!("{k} {v}: {t}"));
    }
    say("The canary login is in Passwords on purpose. s claims only: not found in the tested paths and encodings, outside the vault.");
    say("Gate rule: UNRESOLVED counts as FAIL unless Ali rules on it.");
    say(format!(
        "\nNow delete the one throwaway login this run made (about 30 s). Delete only this login:\n  site:     {host}\n  username: {user}\n  1. Open the Passwords app and unlock it.\n  2. In its search field, type the full site: {host}\n  3. Open the login whose site is exactly {host} and whose username is exactly {user}. Check both, then choose Delete.\n  4. Open Recently Deleted, find that same login (same site and username), and delete it there too.\nDo not delete any other login."
    ));
    // Exit 0 only when every gate passed; FAIL and UNRESOLVED both exit 1.
    i32::from(["p", "q", "r", "s", "t"].iter().any(|k| r.get(k).map_or(true, |v| v.0 != "PASS")))
}

fn wipe_canary(c: &mut String) {
    crate::standin::wipe(c);
}

use crate::crx;

/// Build an ad-hoc signed LSUIElement .app around this binary and run touchid in it. In /tmp:
/// iCloud adds Finder attributes inside Documents, and codesign refuses a bundle that has them.
fn app() -> Option<PathBuf> {
    let app = sys::tempdir("app").ok()?.join("Probe13.app");
    let exe = app.join("Contents/MacOS/apw13");
    std::fs::create_dir_all(exe.parent()?).ok()?;
    std::fs::copy(std::env::current_exe().ok()?, &exe).ok()?;
    std::fs::write(
        app.join("Contents/Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>app.iron.spike13probe</string><key>CFBundleName</key><string>Iron spike 13</string>
<key>CFBundleExecutable</key><string>apw13</string><key>CFBundlePackageType</key><string>APPL</string><key>LSUIElement</key><true/></dict></plist>"#,
    )
    .ok()?;
    Command::new("/usr/bin/codesign").args(["-s", "-", "--force"]).arg(&app).output().ok()?.status.success().then_some(app)
}

fn run_app(app: &Path, mode: &str, background: bool) -> String {
    let o = app.parent().unwrap().join("touchid.out");
    let _ = std::fs::remove_file(&o);
    let mut c = Command::new("/usr/bin/open");
    if background {
        c.args(["-g", "-j"]);
    }
    let _ = c.args(["-n", "-W", "-a"]).arg(app).arg("--stdout").arg(&o).arg("--stderr").arg(&o).args(["--args", "touchid", mode]).status();
    std::fs::read_to_string(&o).unwrap_or_default().trim().to_string()
}

fn touch_id() -> (&'static str, String) {
    let Some(app) = app() else { return ("UNRESOLVED", "could not build or sign the .app".into()) };
    let can = run_app(&app, "can", true);
    say(format!("  {can}"));
    if !pause("t1: a Touch ID sheet appears. Touch the sensor.") {
        let _ = std::fs::remove_dir_all(app.parent().unwrap());
        return ("UNRESOLVED", "touch case skipped (and cancel, lid not run)".into());
    }
    let yes = run_app(&app, "ask", false);
    say(format!("  {yes}"));
    if !pause("t2: the sheet appears again. Press Cancel this time (do not touch the sensor).") {
        let _ = std::fs::remove_dir_all(app.parent().unwrap());
        return ("UNRESOLVED", format!("cancel case skipped (lid not run); touch -> {yes}"));
    }
    let no = run_app(&app, "ask", false);
    say(format!("  {no}"));
    let lid = if pause("t3 (optional, needs an external display): close the lid, then press Enter here. Type q to skip.") {
        let x = run_app(&app, "can", true);
        say(format!("  lid closed: {x}"));
        Some(x)
    } else {
        None
    };
    let _ = std::fs::remove_dir_all(app.parent().unwrap());
    let yes_ok = yes.contains("success=true");
    let no_ok = no.contains("success=false") && no.contains("Some(-2)");
    let lid_ok = lid.as_ref().map(|x| x.contains("can=false"));
    let verdict = if !yes_ok || !no_ok || lid_ok == Some(false) {
        "FAIL"
    } else if lid_ok.is_none() {
        "UNRESOLVED"
    } else {
        "PASS"
    };
    let detail = format!("ad-hoc .app opened with `open`: before: {can}; touch -> {yes} ({yes_ok}); cancel -> {no} ({no_ok}); lid closed -> {}", lid.unwrap_or("skipped".into()));
    (verdict, if verdict == "UNRESOLVED" { format!("unresolved (lid case skipped). {detail}") } else { detail })
}

/// `apw13 filltest`: the WKWebView fill into the fixture with a random value. No Apple code runs.
pub fn filltest() -> i32 {
    let fx = fixture::start();
    let mut val = sys::random_text(28);
    let want = crx::hex(&Sha256::digest(val.as_bytes()));
    let front0 = sys::front_pid();
    let r = crate::web::fill(&fx.url, "iron-filltest", &val);
    crate::standin::wipe(&mut val);
    let seen = fx.wait_hash(5.0);
    let hash_ok = seen.reports.iter().any(|x| x["h"] == want.as_str() && x["user"] == "iron-filltest" && x["top"] == true);
    let front1 = sys::front_pid();
    let reg = sys::ls_type(std::process::id() as i32);
    say(format!("filltest: fill -> {r:?}; fixture loads {}, reports {:?}, hash matches {hash_ok}, submits {}; frontmost before {front0:?} after {front1:?}; this process registered as {reg}", seen.gets, seen.reports, seen.submits));
    for d in own_webkit_dirs() {
        let _ = std::fs::remove_dir_all(&d).or_else(|_| std::fs::remove_file(&d));
    }
    if r.is_ok() && hash_ok && seen.submits == 0 && front0 == front1 {
        say("filltest PASS");
        0
    } else {
        say("filltest FAIL");
        1
    }
}

/// `apw13 searchtest`: one search moment with a random stand-in token and both controls (no canary exists).
pub fn searchtest() -> i32 {
    let rundir = sys::tempdir("searchtest").unwrap();
    let tok = sys::random_text(28);
    let m = moment("searchtest", &tok, SystemTime::now() - Duration::from_secs(2), &rundir);
    let _ = std::fs::remove_dir_all(&rundir);
    let clean = !m.f.hits.iter().any(|h| h.0 == 0) && m.f.log_hits.first() != Some(&true);
    let ok = clean && m.file_ctl && m.log_ctl;
    say(format!("searchtest {} (unreadable {}, too big {}: in `ali` these make s UNRESOLVED)", if ok { "PASS" } else { "FAIL" }, m.f.unreadable.len(), m.f.too_big.len()));
    if ok {
        0
    } else {
        1
    }
}
