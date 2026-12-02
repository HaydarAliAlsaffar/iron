//! Selftest only: a stand-in for Google Chrome that speaks the DevTools pipe (fd 3 in, fd 4 out,
//! JSON plus a NUL) the way mac/apw.rs uses it, with Apple's worker and Iron's bridge faked. The
//! selftest links the Iron binary under the name `iron-fake-chrome` and points mac/apw.rs at it.
//! `<name>.mode` (JSON, written by the selftest): {"code": "123456", "id": "<extension id to
//! answer>", "logins": [{"sites": [..], "USR": .., "PWD": ..}], "delay": {"<method or bridge
//! function>": ms}, "popup": true (Apple's popup page is open too), "refuse": "<bridge error word>" (every
//! password call gets it, as when Apple's helper gives no password), "auth": true (the names reply
//! says Apple's helper asks Touch ID; else false), "strong": true (the hello says it can open the Passwords
//! app's New Password sheet; else false), "save_refuse": "<bridge error word>" (every save gets it), "codes_cap": true (the hello says
//! canFillOneTimeCodes), "codes": [{"source", "domain", "username", "code"}] (Apple's code entries,
//! filtered as the bridge does), "code_raw": true (the code call passes the entry's code on unchecked,
//! for Rust's own digit check), "code_refuse": "<bridge error word>" (every code call gets it), "code_status": <n> (that refusal
//! also carries the bridge's "status": n, as for Apple's odd STATUS)}. A save
//! (Phase 6 step 2) adds the login to this fake's memory, so a names read-back finds it; its
//! bridge_call line has SHA-256 prefixes of the username and password, never them. `<name>.rec` gets one JSON line per
//! event: how it was started (pid, process group, environment names, fds) and each call, never a
//! password or a code. It exits at EOF on fd 3, like Chrome (spike 13 r).
//! Sign In with Passkey (mac/passkey.rs) adds: "cookies": [..] (the `Storage.getCookies` answer, as
//! Chrome's DevTools gives it), "mark": true (write a file in the profile folder at start, so a
//! deleted folder is not an empty one), "die_ms": n (exit on its own after n ms, as when Ali quits Chrome).
use serde_json::{json, Value};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};

pub const NAME: &str = "iron-fake-chrome";

pub fn run_if_named() -> bool {
    let Some(me) = std::env::args_os().next().map(PathBuf::from) else { return false };
    if me.file_name() != Some(std::ffi::OsStr::new(NAME)) {
        return false;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    // A leftover for the launch sweep line: it only waits to be killed.
    if args.iter().any(|a| a == "--iron-fake-linger") {
        std::thread::sleep(std::time::Duration::from_secs(30));
        return true;
    }
    let mode: Value = std::fs::read(me.with_extension("mode")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    let rec = me.with_extension("rec");
    let profile = args.iter().find_map(|a| a.strip_prefix("--user-data-dir=")).map(PathBuf::from);
    // SAFETY: fcntl F_GETFD only reads a descriptor's flags.
    let open = |fd: i32| unsafe { libc::fcntl(fd, libc::F_GETFD) } >= 0;
    let mode_of = |p: &Path| std::fs::symlink_metadata(p).map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777).unwrap_or(0);
    let manifest = profile.as_ref().map(|p| p.join("NativeMessagingHosts/com.apple.passwordmanager.json"));
    note(
        &rec,
        json!({
            "ev": "start",
            "pid": std::process::id(),
            // SAFETY: getpgrp has no preconditions.
            "pgid": unsafe { libc::getpgrp() },
            // From the exec-time block, not std::env: CoreFoundation adds __CF_USER_TEXT_ENCODING to
            // its own copy when it loads, which says nothing about what Iron passed.
            "env": exec_env(),
            "args": args,
            "fd3": open(3),
            "fd4": open(4),
            "extra_fds": (5..1024).filter(|&fd| open(fd)).collect::<Vec<i32>>(),
            "profile_mode": profile.as_deref().map(mode_of),
            "manifest_mode": manifest.as_deref().map(mode_of),
        }),
    );
    if mode["mark"] == true {
        if let Some(p) = &profile {
            let _ = std::fs::write(p.join("fake-chrome-was-here"), b"x");
        }
    }
    if let Some(ms) = mode["die_ms"].as_u64() {
        let rec = rec.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            note(&rec, json!({"ev": "died"}));
            std::process::exit(0);
        });
    }
    if !open(3) || !open(4) {
        return true;
    }
    // SAFETY: fds 3 and 4 were checked open above, and nothing else in this process uses them.
    let (mut rd, mut wr) = unsafe { (File::from_raw_fd(3), File::from_raw_fd(4)) };
    let mut fake = Fake { mode, rec: rec.clone(), state: "NotInSession" };
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 65536]);
    loop {
        let n = match rd.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        buf.extend_from_slice(&chunk[..n]);
        while let Some(i) = buf.iter().position(|&b| b == 0) {
            let msg: Vec<u8> = buf.drain(..=i).collect();
            let Ok(m) = serde_json::from_slice::<Value>(&msg[..msg.len() - 1]) else { continue };
            let (reply, quit) = fake.answer(&m);
            let mut out = serde_json::to_vec(&reply).unwrap_or_default();
            out.push(0);
            if wr.write_all(&out).is_err() || quit {
                note(&rec, json!({"ev": "exit"}));
                return true;
            }
        }
    }
    note(&rec, json!({"ev": "eof"}));
    true
}

/// The names of the environment this process was exec'd with (KERN_PROCARGS2: argc, the exec
/// path, NUL padding, argc arguments, then the environment until an empty string).
fn exec_env() -> Vec<String> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, std::process::id() as i32];
    let mut size: libc::size_t = 1 << 20;
    let mut buf = vec![0u8; size];
    // SAFETY: the buffer is valid for `size` bytes; sysctl writes at most that many.
    if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) } != 0 || size < 4 {
        return vec!["<unreadable>".into()];
    }
    buf.truncate(size);
    let argc = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]).max(0) as usize;
    let rest = &buf[4..];
    let mut i = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    while rest.get(i) == Some(&0) {
        i += 1;
    }
    rest[i..].split(|&b| b == 0).skip(argc).take_while(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).split('=').next().unwrap_or("").to_string()).collect()
}

/// The first 6 bytes of SHA-256, as hex (the selftest compares them; the value is never written).
pub fn sha_prefix(s: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(s.as_bytes())[..6].iter().map(|b| format!("{b:02x}")).collect()
}

fn note(rec: &Path, v: Value) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(rec) {
        let _ = writeln!(f, "{v}");
    }
}

struct Fake {
    mode: Value,
    rec: PathBuf,
    state: &'static str,
}

/// Same rule as the bridge: a site ("host", "host:port" or an https address) is the asked host.
fn site_host(s: &str) -> Option<String> {
    let u = tauri::Url::parse(&if s.contains("://") { s.to_string() } else { format!("https://{s}") }).ok()?;
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() {
        return None;
    }
    let h = u.host_str()?;
    Some(match u.port() {
        Some(p) => format!("{h}:{p}"),
        None => h.to_string(),
    })
}

impl Fake {
    /// The mode's totp code entries for `host` (step 4).
    fn code_entries(&self, host: Option<&str>) -> Vec<Value> {
        let all = self.mode["codes"].as_array().cloned().unwrap_or_default();
        all.into_iter().filter(|e| e["source"] == "totp" && e["domain"].as_str().and_then(site_host).is_some_and(|d| Some(d.as_str()) == host)).collect()
    }

    fn answer(&mut self, m: &Value) -> (Value, bool) {
        let id = m["id"].clone();
        let method = m["method"].as_str().unwrap_or("");
        let sess = m.get("sessionId").cloned();
        let p = &m["params"];
        note(&self.rec, json!({"ev": "call", "method": method, "session": sess.is_some()}));
        if let Some(ms) = self.mode["delay"][method].as_u64() {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        let ok = |r: Value| {
            let mut v = json!({"id": id, "result": r});
            if let Some(s) = &sess {
                v["sessionId"] = s.clone();
            }
            v
        };
        let worker = format!("chrome-extension://{}/background.js", crate::crxzip::EXT_ID);
        match method {
            "Browser.getVersion" => (ok(json!({"product": "IronFakeChrome/1"})), false),
            "Browser.close" => (ok(json!({})), true),
            "Storage.getCookies" => (ok(json!({"cookies": self.mode["cookies"].as_array().cloned().unwrap_or_default()})), false),
            "Extensions.loadUnpacked" => {
                let path = Path::new(p["path"].as_str().unwrap_or(""));
                note(&self.rec, json!({"ev": "load", "manifest": path.join("manifest.json").is_file(), "background": path.join("background.js").is_file()}));
                let ext = self.mode["id"].as_str().unwrap_or(crate::crxzip::EXT_ID);
                (ok(json!({"id": ext})), false)
            }
            "Target.getTargets" => {
                let mut t = vec![
                    json!({"targetId": "PAGE", "type": "page", "url": "about:blank"}),
                    json!({"targetId": "DECOY", "type": "service_worker", "url": "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/bg.js"}),
                    json!({"targetId": "APPLE", "type": "service_worker", "url": worker}),
                ];
                if self.mode["popup"] == true {
                    t.insert(1, json!({"targetId": "POPUP", "type": "page", "url": format!("chrome-extension://{}/popup.html", crate::crxzip::EXT_ID)}));
                }
                (ok(json!({"targetInfos": t})), false)
            }
            "Target.attachToTarget" => {
                let t = p["targetId"].as_str().unwrap_or("");
                note(&self.rec, json!({"ev": "attach", "target": t}));
                (ok(json!({"sessionId": format!("S-{t}")})), false)
            }
            "Runtime.evaluate" => {
                let e = p["expression"].as_str().unwrap_or("");
                if e == "globalThis" {
                    (ok(json!({"result": {"type": "object", "objectId": "G1"}})), false)
                } else if e.contains("__ironpw") {
                    note(&self.rec, json!({"ev": "bridge", "len": e.len()}));
                    (ok(json!({"result": {"type": "string", "value": "ok"}})), false)
                } else {
                    (ok(json!({"result": {"type": "number", "value": 0}})), false)
                }
            }
            "Runtime.callFunctionOn" => {
                let v = self.bridge(p["functionDeclaration"].as_str().unwrap_or(""), &p["arguments"][0]["value"]);
                (ok(json!({"result": {"type": "object", "value": v}})), false)
            }
            _ => (json!({"id": id, "error": {"code": -32601, "message": "not here"}}), false),
        }
    }

    /// Iron's bridge, faked: the pairing states and the usernames-first reads.
    fn bridge(&mut self, decl: &str, a: &Value) -> Value {
        let f = ["info", "challenge", "pin", "usernames", "password", "strong", "save", "codes", "code"].into_iter().find(|f| decl.contains(&format!(".{f}("))).unwrap_or("?");
        if f == "code" {
            note(&self.rec, json!({"ev": "bridge_call", "f": f, "origin": a["origin"], "user": sha_prefix(a["username"].as_str().unwrap_or("")), "keys": a.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>())}));
        } else if f == "save" {
            let h = |k: &str| sha_prefix(a[k].as_str().unwrap_or(""));
            note(&self.rec, json!({"ev": "bridge_call", "f": f, "origin": a["origin"], "user": h("username"), "pw": h("password"), "keys": a.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>())}));
        } else if f != "info" {
            note(&self.rec, json!({"ev": "bridge_call", "f": f, "origin": a["origin"], "slow": a["slow"] == true}));
        }
        if let Some(ms) = self.mode["delay"][f].as_u64() {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        // `<name>.reject` (made while this fake runs): Apple's helper drops the session. The next
        // request gets Apple's error STATUS ("helper error") while the worker still says SessionKeySet.
        if !["info", "challenge", "pin"].contains(&f) && std::fs::remove_file(self.rec.with_extension("reject")).is_ok() {
            note(&self.rec, json!({"ev": "rejected"}));
            return json!({"ok": false, "error": "helper error"});
        }
        let logins = self.mode["logins"].as_array().cloned().unwrap_or_default();
        // The selftest's fill lines ask for the fixture's http://127.0.0.1:<port> (passwords::TEST_HTTP).
        let host = a["origin"].as_str().and_then(|o| o.strip_prefix("https://").or_else(|| o.strip_prefix("http://127.0.0.1:").map(|_| &o[7..]))).map(str::to_string);
        let ours = |e: &Value| e["sites"].as_array().is_some_and(|s| s.iter().filter_map(Value::as_str).filter_map(site_host).any(|h| Some(h) == host));
        match f {
            "info" => json!({"state": self.state, "port": true, "hello": true, "strong": self.mode["strong"] == true, "codes": self.mode["codes_cap"] == true, "busy": false}),
            "challenge" => {
                self.state = "MSG1Set";
                json!({"ok": true})
            }
            "pin" => {
                if self.state != "MSG1Set" {
                    return json!({"ok": false, "error": "not waiting for a code"});
                }
                let right = a.as_str().is_some() && a.as_str() == self.mode["code"].as_str();
                note(&self.rec, json!({"ev": "pin", "right": right}));
                self.state = if right { "SessionKeySet" } else { "NotInSession" };
                json!({"ok": true})
            }
            _ if self.state != "SessionKeySet" => json!({"ok": false, "error": "unpaired"}),
            "usernames" => {
                let mut names: Vec<Value> = vec![];
                for e in logins.iter().filter(|e| ours(e)) {
                    if !names.contains(&e["USR"]) {
                        names.push(e["USR"].clone());
                    }
                }
                // As the bridge: no login for the origin is a refusal, not an empty list.
                if names.is_empty() {
                    return json!({"ok": false, "error": "none for this site"});
                }
                json!({"ok": true, "names": names, "auth": self.mode["auth"] == true})
            }
            // Step 3: cmd 13 is only recorded (the bridge_call line has the origin), as the bridge sends it.
            "strong" if self.mode["strong"] == true && a["origin"].as_str().is_some_and(|o| o.starts_with("https://")) => json!({"ok": true}),
            "strong" => json!({"ok": false, "error": "not ready"}),
            // Step 2: as the bridge, a save sends and answers at once (Apple's helper never replies).
            "save" if self.mode["save_refuse"].is_string() => json!({"ok": false, "error": self.mode["save_refuse"]}),
            "save" => {
                let (Some(h), Some(u), Some(p)) = (host.clone(), a["username"].as_str(), a["password"].as_str()) else { return json!({"ok": false, "error": "malformed"}) };
                if p.is_empty() {
                    return json!({"ok": false, "error": "malformed"});
                }
                // The helper decides add or update: one login per site and username.
                if let Some(l) = self.mode["logins"].as_array_mut() {
                    l.retain(|e| !(e["USR"] == u && e["sites"].as_array().is_some_and(|s| s.iter().filter_map(Value::as_str).filter_map(site_host).any(|x| x == h))));
                    l.push(json!({"sites": [h], "USR": u, "PWD": p}));
                }
                json!({"ok": true})
            }
            // Step 4, as the bridge: only totp entries whose domain is the asked host, names only.
            "codes" | "code" if self.mode["codes_cap"] != true => json!({"ok": false, "error": "not ready"}),
            "codes" => {
                let mut names: Vec<Value> = vec![];
                for e in self.code_entries(host.as_deref()) {
                    if !names.contains(&e["username"]) {
                        names.push(e["username"].clone());
                    }
                }
                json!({"ok": true, "names": names, "auth": self.mode["auth"] == true})
            }
            "code" if self.mode["code_refuse"].is_string() => match self.mode.get("code_status") {
                Some(n) if n.is_number() => json!({"ok": false, "error": self.mode["code_refuse"], "status": n}),
                _ => json!({"ok": false, "error": self.mode["code_refuse"]}),
            },
            "code" => {
                let hit = self.code_entries(host.as_deref()).into_iter().find(|e| e["username"] == a["username"]);
                let c = hit.and_then(|e| e["code"].as_str().map(str::to_string));
                match c {
                    Some(c) if self.mode["code_raw"] == true || ((4..=10).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_digit())) => json!({"ok": true, "code": c}),
                    _ => json!({"ok": false, "error": "no code"}),
                }
            }
            // Same rule as the bridge: one distinct password, or "ambiguous".
            "password" if self.mode["refuse"].is_string() => json!({"ok": false, "error": self.mode["refuse"]}),
            "password" => {
                let mut found: Vec<&Value> = vec![];
                for e in logins.iter().filter(|e| ours(e) && e["USR"] == a["username"]) {
                    if !found.contains(&&e["PWD"]) {
                        found.push(&e["PWD"]);
                    }
                }
                match found.as_slice() {
                    [] => json!({"ok": false, "error": "no login"}),
                    [p] => json!({"ok": true, "password": p}),
                    _ => json!({"ok": false, "error": "ambiguous"}),
                }
            }
            _ => json!({"ok": false, "error": "malformed"}),
        }
    }
}
