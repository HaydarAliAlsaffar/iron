//! The Iron stand-in: verify the cached CRX, unpack into a fresh 0700 folder, start Chrome over
//! the pipe, load the folder, attach to Apple's worker, add the bridge. Then line commands on
//! stdin (JSON), events on stdout (JSON). It never prints a password or a code.
//! The supervisor sends secrets over stdin; the pairing code comes from /dev/tty (echo off).
use crate::cdp::Chrome;
use crate::crx::{self, EXT_ID};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const APPLE_MANIFEST: &str = "/Library/Google/Chrome/NativeMessagingHosts/com.apple.passwordmanager.json";
const BRIDGE: &str = include_str!("bridge.js");

fn ev(v: Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{v}");
    let _ = o.flush();
}

fn fail(msg: &str) -> ! {
    ev(json!({"ev": "error", "msg": msg}));
    std::process::exit(3);
}

/// Overwrite a String in place (best effort: copies inside serde_json, CDP and WebKit are not ours).
pub fn wipe(s: &mut String) {
    unsafe { s.as_bytes_mut().fill(0) };
    s.clear();
}

struct Ctx {
    c: Arc<Chrome>,
    sess: String,
}

impl Ctx {
    fn info(&self) -> Value {
        self.c.call_fn(&self.sess, "function(){ return this.__iron13.info(); }", Value::Null, Duration::from_secs(5)).unwrap_or(json!({"error": "no bridge"}))
    }
    fn state(&self) -> String {
        self.info()["state"].as_str().unwrap_or("?").to_string()
    }
    fn wait_state(&self, want: &[&str], secs: f64) -> String {
        let t = Instant::now();
        loop {
            let s = self.state();
            if want.contains(&s.as_str()) || t.elapsed().as_secs_f64() > secs {
                return s;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    fn request(&self, cmd: u64, url: &str, body: Value) -> Value {
        self.c
            .call_fn(&self.sess, "function(a){ return this.__iron13.request(a); }", json!({"cmd": cmd, "url": url, "body": body}), Duration::from_secs(30))
            .unwrap_or_else(|e| json!({"ok": false, "error": e}))
    }
}

pub fn run(rundir: &Path, cache: &Path) -> i32 {
    let t0 = Instant::now();
    // m: check again before every load; these same bytes in memory are what gets unpacked.
    let (bytes, v) = crx::load_cache(cache).unwrap_or_else(|e| fail(&format!("Iron could not check Apple's extension. ({e})")));
    let ext = rundir.join(format!("ext-{}", crate::sys::random_text(8)));
    let st = crate::zip::unpack(&bytes[v.zip_start..], &ext).unwrap_or_else(|e| fail(&format!("Iron could not check Apple's extension. (unpack: {e})")));
    drop(bytes);
    let profile = rundir.join("profile");
    let mut db = std::fs::DirBuilder::new();
    db.mode(0o700);
    db.create(&profile).unwrap_or_else(|e| fail(&format!("profile: {e}")));
    db.create(profile.join("NativeMessagingHosts")).unwrap();
    let manifest = std::fs::read(APPLE_MANIFEST).unwrap_or_else(|_| fail("Turn on Passwords in iCloud settings. (no Apple manifest)"));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(profile.join("NativeMessagingHosts/com.apple.passwordmanager.json"))
        .and_then(|mut f| f.write_all(&manifest))
        .unwrap();
    let err = std::fs::OpenOptions::new().append(true).create(true).mode(0o600).open(rundir.join("chrome.err")).unwrap();
    let t_spawn = Instant::now();
    let c = Arc::new(Chrome::spawn(&profile, err).unwrap_or_else(|e| fail(&format!("Passwords need Google Chrome. ({e})"))));
    let s15 = Duration::from_secs(15);
    let ver = c.call("Browser.getVersion", json!({}), None, s15).unwrap_or_else(|e| fail(&e));
    let t_chrome = t_spawn.elapsed().as_secs_f64();
    // Narrow the check-to-load window: hash every unpacked file again right before the load.
    let t_re = Instant::now();
    crate::zip::recheck(&ext, &st).unwrap_or_else(|e| fail(&format!("Iron could not check Apple's extension. (unpacked folder: {e})")));
    let recheck_ms = t_re.elapsed().as_secs_f64() * 1000.0;
    let loaded = c.call("Extensions.loadUnpacked", json!({"path": ext.to_str().unwrap()}), None, s15).unwrap_or_else(|e| fail(&e));
    let id = loaded["id"].as_str().unwrap_or("").to_string();
    if id != EXT_ID {
        fail(&format!("loaded id {id} is not Apple's"));
    }
    let prefix = format!("chrome-extension://{EXT_ID}/");
    let mut sess = None;
    let t = Instant::now();
    while sess.is_none() && t.elapsed() < Duration::from_secs(10) {
        let ts = c.call("Target.getTargets", json!({}), None, s15).unwrap_or_default();
        if let Some(w) = ts["targetInfos"].as_array().into_iter().flatten().find(|t| t["type"] == "service_worker" && t["url"].as_str().is_some_and(|u| u.starts_with(&prefix))) {
            sess = c.call("Target.attachToTarget", json!({"targetId": w["targetId"], "flatten": true}), None, s15).ok().and_then(|r| r["sessionId"].as_str().map(String::from));
        }
        if sess.is_none() {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let sess = sess.unwrap_or_else(|| fail("Apple's worker did not start"));
    let added = c.call("Runtime.evaluate", json!({"expression": BRIDGE, "returnByValue": true, "silent": true}), Some(&sess), s15).unwrap_or_else(|e| fail(&e));
    if added["result"]["value"] != "ok" {
        fail("the bridge did not load");
    }
    let x = Ctx { c: c.clone(), sess: sess.clone() };
    let t = Instant::now();
    let mut info = x.info();
    while info["hello"] != true && t.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(100));
        info = x.info();
    }
    // An idle MV3 worker drops a half-done handshake within seconds (apwlib's finding); poke it.
    {
        let (c, s) = (c.clone(), sess.clone());
        std::thread::spawn(move || {
            while !c.dead.load(Ordering::SeqCst) {
                let _ = c.call("Runtime.evaluate", json!({"expression": "0"}), Some(&s), Duration::from_secs(5));
                std::thread::sleep(Duration::from_secs(2));
            }
        });
    }
    let mode = |p: &Path| std::fs::metadata(p).map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777).unwrap_or(0);
    ev(json!({
        "ev": "ready", "pid": std::process::id(), "chrome_pid": c.child.id(), "chrome": ver["product"],
        "secs_total": t0.elapsed().as_secs_f64(), "secs_chrome": t_chrome, "secs_ready_after_spawn": t_spawn.elapsed().as_secs_f64(),
        "ext_id": id, "proofs": v.proofs, "crx_sha256": v.sha256, "unpacked": {"files": st.files, "dirs": st.dirs, "bytes": st.bytes, "recheck_ms": recheck_ms, "mode": format!("{:o}", mode(&ext)), "dir": ext},
        "profile_mode": format!("{:o}", mode(&profile)), "info": info,
    }));

    let mut held: Option<(String, String)> = None; // (user, password) read back for the fill
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(mut line) = line else { break };
        let mut m: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        wipe(&mut line);
        match m["op"].as_str().unwrap_or("") {
            "info" => ev(json!({"ev": "info", "info": x.info()})),
            "targets" => {
                let t = c.call("Target.getTargets", json!({}), None, Duration::from_secs(10)).unwrap_or_default();
                let list: Vec<Value> = t["targetInfos"].as_array().into_iter().flatten().map(|t| json!({"type": t["type"], "url": t["url"]})).collect();
                ev(json!({"ev": "targets", "targets": list}));
            }
            "pair" => ev(pair(&x)),
            "save" => {
                let mut pass = m["pass"].as_str().unwrap_or("").to_string();
                let body = json!({"ACT": 4, "URL": "", "USR": "", "PWD": "", "NURL": m["url"], "NUSR": m["user"], "NPWD": pass});
                wipe(&mut pass);
                let r = x.request(6, "", body);
                ev(json!({"ev": "save", "ok": r["ok"], "status": r["data"]["STATUS"], "error": r["error"]}));
            }
            "get" => {
                // Ask for the exact username; the bridge drops every other entry inside the worker.
                let user = m["user"].as_str().unwrap_or("").to_string();
                let mut r = x.request(5, m["url"].as_str().unwrap_or(""), json!({"ACT": 2, "URL": m["url"], "USR": user}));
                let ents = r["data"]["Entries"].as_array().cloned().unwrap_or_default();
                let expect = m["expect"].as_str().unwrap_or("\u{0}");
                // Check again here: anything not for exactly this username is a failure, never used.
                let all_ours = ents.iter().all(|e| e["USR"] == user.as_str());
                let hit = if all_ours { ents.iter().find(|e| e["PWD"].as_str() == Some(expect)) } else { None };
                held = hit.map(|e| (user.clone(), e["PWD"].as_str().unwrap().to_string()));
                ev(json!({"ev": "get", "ok": r["ok"], "status": r["data"]["STATUS"], "error": r["error"], "entries": ents.len(), "foreign": r["data"]["foreign"], "all_ours": all_ours, "match": hit.is_some()}));
                if let Some(o) = r.as_object_mut() {
                    o.clear();
                }
            }
            "fill" => {
                let r = match held.take() {
                    Some((u, mut p)) => {
                        let r = crate::web::fill(m["url"].as_str().unwrap_or(""), &u, &p);
                        wipe(&mut p);
                        r
                    }
                    None => Err("nothing to fill".into()),
                };
                ev(json!({"ev": "fill", "ok": r.is_ok(), "result": r.unwrap_or_else(|e| e)}));
            }
            "stop" => break,
            _ => ev(json!({"ev": "error", "msg": "unknown op"})),
        }
        if let Some(o) = m.as_object_mut() {
            o.clear();
        }
    }
    stop(&c, &ext, &profile);
    0
}

/// One pairing try: challenge, wait for MSG1Set, read the code from the terminal, send it, wait.
fn pair(x: &Ctx) -> Value {
    let t = Instant::now();
    let r = x.c.call_fn(&x.sess, "function(){ return this.__iron13.challenge(); }", Value::Null, Duration::from_secs(5));
    if r.as_ref().map(|v| v["ok"] != true).unwrap_or(true) {
        return json!({"ev": "pair", "result": "error", "why": r.map(|v| v["error"].clone()).unwrap_or_else(|e| json!(e))});
    }
    let s = x.wait_state(&["MSG1Set"], 10.0);
    if s != "MSG1Set" {
        return json!({"ev": "pair", "result": "error", "why": format!("challenge did not reach MSG1Set (state {s})")});
    }
    let shown = t.elapsed().as_secs_f64();
    let mut code = match read_code() {
        Ok(c) => c,
        Err(e) => return json!({"ev": "pair", "result": e}),
    };
    let t2 = Instant::now();
    let r = x.c.call_fn(&x.sess, "function(c){ return this.__iron13.pin(c); }", json!(code), Duration::from_secs(5));
    wipe(&mut code);
    if r.as_ref().map(|v| v["ok"] != true).unwrap_or(true) {
        return json!({"ev": "pair", "result": "error", "why": r.map(|v| v["error"].clone()).unwrap_or_else(|e| json!(e))});
    }
    let s = x.wait_state(&["SessionKeySet", "NotInSession"], 20.0);
    let result = match s.as_str() {
        "SessionKeySet" => "paired",
        "NotInSession" => "wrong",
        _ => "timeout",
    };
    json!({"ev": "pair", "result": result, "state": s, "secs_to_code_ready": shown, "secs_after_code": t2.elapsed().as_secs_f64()})
}

/// Exactly 6 ASCII digits from /dev/tty, echo off, 120 s. Empty line = cancel. Never logged.
fn read_code() -> Result<String, &'static str> {
    use std::os::fd::AsRawFd;
    let tty = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty").map_err(|_| "no terminal")?;
    let fd = tty.as_raw_fd();
    let old = echo_off(fd)?;
    let restore = || unsafe { libc::tcsetattr(fd, libc::TCSANOW, &old) };
    let mut w = &tty;
    let deadline = Instant::now() + Duration::from_secs(120);
    let out = loop {
        let _ = write!(w, "  Type the 6-digit code macOS is showing, then Enter (it will not show; empty = cancel): ");
        let _ = w.flush();
        let left = deadline.saturating_duration_since(Instant::now()).as_millis() as i32;
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        if left <= 0 || unsafe { libc::poll(&mut p, 1, left) } <= 0 {
            break Err("timeout");
        }
        let mut line = String::new();
        let _ = std::io::BufReader::new(&tty).read_line(&mut line);
        let _ = writeln!(w);
        let t = line.trim_end_matches(['\n', '\r']).to_string();
        wipe(&mut line);
        if t.is_empty() {
            break Err("cancel");
        }
        if t.len() == 6 && t.bytes().all(|b| b.is_ascii_digit()) {
            break Ok(t);
        }
        let mut t = t;
        wipe(&mut t);
        let _ = writeln!(w, "  That is not 6 digits. Try again.");
    };
    restore();
    out
}

/// Turn echo off and read it back. Any failure stops the prompt (fail closed): the code must
/// never show on screen. Returns the old settings to restore.
fn echo_off(fd: i32) -> Result<libc::termios, &'static str> {
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut old) } != 0 {
        return Err("no terminal");
    }
    let mut new = old;
    new.c_lflag &= !(libc::ECHO as libc::tcflag_t);
    let mut now: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &new) } != 0 || unsafe { libc::tcgetattr(fd, &mut now) } != 0 || now.c_lflag & (libc::ECHO as libc::tcflag_t) != 0 {
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &old) };
        return Err("echo could not be turned off");
    }
    Ok(old)
}

fn stop(c: &Chrome, ext: &Path, profile: &Path) {
    let t = Instant::now();
    let _ = c.call("Browser.close", json!({}), None, Duration::from_secs(5));
    let pid = c.child.id() as i32;
    while crate::sys::alive(pid) && t.elapsed() < Duration::from_secs(5) {
        let mut st = 0;
        unsafe { libc::waitpid(pid, &mut st, libc::WNOHANG) };
        std::thread::sleep(Duration::from_millis(20));
    }
    let forced = crate::sys::alive(pid);
    if forced {
        unsafe { libc::killpg(pid, libc::SIGKILL) };
    }
    let _ = std::fs::remove_dir_all(ext);
    let _ = std::fs::remove_dir_all(profile);
    ev(json!({"ev": "stopped", "secs": t.elapsed().as_secs_f64(), "forced": forced}));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn echo_off_works_on_a_pty_and_fails_closed_elsewhere() {
        let (mut m, mut sl) = (0, 0);
        assert_eq!(unsafe { libc::openpty(&mut m, &mut sl, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, 0);
        let old = echo_off(sl).expect("pty");
        assert!(old.c_lflag & (libc::ECHO as libc::tcflag_t) != 0, "echo was on before");
        let mut now: libc::termios = unsafe { std::mem::zeroed() };
        unsafe { libc::tcgetattr(sl, &mut now) };
        assert_eq!(now.c_lflag & (libc::ECHO as libc::tcflag_t), 0);
        unsafe {
            libc::close(m);
            libc::close(sl);
        }
        let (r, w) = std::io::pipe().unwrap();
        use std::os::fd::AsRawFd;
        assert!(echo_off(r.as_raw_fd()).is_err(), "a pipe is not a terminal: refuse");
        drop(w);
    }
}
