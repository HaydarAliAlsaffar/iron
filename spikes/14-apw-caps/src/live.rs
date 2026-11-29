//! Spike 14 b, c, d (Phase 6 step 0). One plan, used by both modes, so `dry` prints exactly what
//! `live` sends.
//!   b  paired: save a random canary login (cmd 6 ACT 4), read the names back (cmd 4 ACT 5), save
//!      again with a new password, count logins (update or duplicate), optional cmd 5 hash check.
//!   c  cmd 16 for a site the operator types (optional), then cmd 17 only if he confirms.
//!   d  every native message in and out during the run, names and keys only.
//! Secrets (canary passwords, pairing code, codes) are never printed, logged or written: the plan
//! shows SHA-256 prefixes, and the bridge returns only shapes, counts, STATUS and hash prefixes.
use crate::{crx, sec, tty, Worker};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const BRIDGE: &str = include_str!("bridge.js");
const SAVE_MS: u64 = 60_000; // a save may wait on a dialog or Touch ID
const READ_MS: u64 = 20_000;
const AUTH_MS: u64 = 90_000; // cmd 5 and 17 may wait on Touch ID
const LISTEN_S: u64 = 60;

/// The throwaway login. Host and username are printed; the passwords never are.
pub struct Canary {
    pub host: String,
    pub user: String,
    pw1: String,
    pw2: String,
}

impl Canary {
    pub fn new() -> Result<Canary, String> {
        let hex = |n| sec::random(n).map(|b| crx::hex(&b));
        // example.com is reserved for documentation (RFC 2606), so no real login lives there, and it
        // is a normal registrable domain, so the helper treats it like any site. Apple's content
        // script sends NURL as the bare hostname (background.js g_theURL = url.hostname).
        Ok(Canary { host: format!("iron-spike-{}.example.com", hex(6)?), user: format!("iron-spike-{}", hex(4)?), pw1: password()?, pw2: password()? })
    }
}

impl Drop for Canary {
    fn drop(&mut self) {
        tty::wipe(&mut self.pw1);
        tty::wipe(&mut self.pw2);
    }
}

/// 24 letters and digits from SecRandomCopyBytes, by rejection sampling (no modulo bias).
fn password() -> Result<String, String> {
    const A: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut s = String::new();
    while s.len() < 24 {
        for b in sec::random(64)? {
            if (b as usize) < 256 - 256 % A.len() && s.len() < 24 {
                s.push(A[b as usize % A.len()] as char);
            }
        }
    }
    Ok(s)
}

/// SHA-256 prefix (12 hex), the same length the bridge returns.
pub fn h(s: &str) -> String {
    crx::hex(&Sha256::digest(s.as_bytes()))[..12].to_string()
}

pub enum Gate {
    Always,
    /// Sent only if the operator says y to this question first.
    Ask(&'static str),
}

pub struct Step {
    pub id: &'static str,
    pub title: &'static str,
    pub cmd: u64,
    pub body: Value,
    pub wait_ms: u64,
    pub gate: Gate,
    /// Ask "dialog or Touch ID?" after it.
    pub dialog: bool,
}

pub fn qid(cmd: u64) -> &'static str {
    match cmd {
        4 => "CmdGetLoginNames4URL",
        5 => "CmdGetPassword4LoginName",
        6 => "CmdSetPassword4LoginName_URL",
        16 => "CmdGetOneTimeCodes",
        _ => "CmdDidFillOneTimeCode",
    }
}

pub fn plan(c: &Canary, code_host: Option<&str>) -> Vec<Step> {
    let save = |pw: &str| json!({"ACT": 4, "URL": "", "USR": "", "PWD": "", "NURL": c.host, "NUSR": c.user, "NPWD": pw});
    let names = json!({"ACT": 5, "URL": c.host});
    let mut v = vec![
        // Required 0 before anything is saved: a fresh random host must have no logins.
        Step { id: "b0", title: "check the canary host has no logins yet", cmd: 4, body: names.clone(), wait_ms: READ_MS, gate: Gate::Always, dialog: false },
        Step { id: "b1", title: "save the canary, password 1", cmd: 6, body: save(&c.pw1), wait_ms: SAVE_MS, gate: Gate::Always, dialog: true },
        Step { id: "b2", title: "read the names back", cmd: 4, body: names.clone(), wait_ms: READ_MS, gate: Gate::Always, dialog: false },
        Step { id: "b3", title: "save again, password 2", cmd: 6, body: save(&c.pw2), wait_ms: SAVE_MS, gate: Gate::Always, dialog: true },
        Step { id: "b4", title: "read the names again (update or duplicate)", cmd: 4, body: names, wait_ms: READ_MS, gate: Gate::Always, dialog: false },
        Step {
            id: "b5",
            title: "which password is stored (hash compared inside the worker)",
            cmd: 5,
            body: json!({"ACT": 2, "URL": c.host, "USR": c.user}),
            wait_ms: AUTH_MS,
            gate: Gate::Ask("b5: check which password is stored now? This may ask Touch ID once."),
            dialog: true,
        },
    ];
    if let Some(ch) = code_host {
        let frames = json!([format!("https://{ch}/")]);
        v.push(Step { id: "c1", title: "list verification codes", cmd: 16, body: json!({"ACT": 5, "TYPE": "oneTimeCodes", "frameURLs": frames}), wait_ms: READ_MS, gate: Gate::Always, dialog: true });
        v.push(Step {
            id: "c2",
            title: "did-fill code for the first totp entry (username added inside the worker)",
            cmd: 17,
            body: json!({"ACT": 2, "TYPE": "oneTimeCodes", "frameURLs": frames}),
            wait_ms: AUTH_MS,
            gate: Gate::Ask("c2: send cmd 17 for this site? It may ask Touch ID, and the helper may treat the code as used. The code is never shown."),
            dialog: true,
        });
    }
    v
}

/// The body as printed: any non-empty PWD or NPWD becomes "sha256:<prefix>".
fn redact(b: &Value) -> Value {
    let mut b = b.clone();
    if let Some(o) = b.as_object_mut() {
        for k in ["PWD", "NPWD"] {
            if let Some(s) = o.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(|s| format!("sha256:{}", h(s))) {
                o.insert(k.into(), json!(s));
            }
        }
    }
    b
}

pub fn render(c: &Canary, steps: &[Step], code_host: Option<&str>) -> String {
    let mut o = format!(
        "This run writes exactly one throwaway login to your Passwords (it syncs like any login):\n  site:       {}\n  username:   {}\n  password 1: sha256:{} (random, never shown)\n  password 2: sha256:{} (random, replaces or adds to password 1; that is what b4 measures)\n",
        c.host,
        c.user,
        h(&c.pw1),
        h(&c.pw2)
    );
    o += &format!("Verification codes (c): {}\n", code_host.map_or("skipped (no site typed)".to_string(), |s| format!("site {s}, read only; cmd 17 only if you say y")));
    o += "Planned sends, in order (each is {cmd, tabId:0, frameId:0, payload:{QID, SMSG: encrypted body}}, as Apple's own extension sends them):\n";
    for s in steps {
        let gate = match s.gate {
            Gate::Always => String::new(),
            Gate::Ask(q) => format!("\n      only if you answer y to: \"{q}\""),
        };
        let url = if s.cmd == 4 || s.cmd == 5 { format!(", url \"{}\"", s.body["URL"].as_str().unwrap_or("")) } else { String::new() };
        o += &format!(
            "  {} {} (cmd {}, QID {}{url})\n      body {}\n      waits up to {} s for the reply{}{gate}\n",
            s.id,
            s.title,
            s.cmd,
            qid(s.cmd),
            redact(&s.body),
            s.wait_ms / 1000,
            if s.dialog { ", then asks you: dialog or Touch ID? (y/n)" } else { "" }
        );
    }
    o += &format!("  d  listen: every message in and out is logged as names and keys only; at the end you may let it listen {LISTEN_S} s more.\n");
    o
}

/// A typed site: lowercase host name with a dot, letters, digits and hyphens, optional :port.
pub fn valid_host(s: &str) -> bool {
    let (host, port) = s.split_once(':').unwrap_or((s, ""));
    let port_ok = port.is_empty() && !s.contains(':') || (!port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit()));
    port_ok
        && host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
}

// ---------- results ----------

struct Res {
    id: &'static str,
    verdict: &'static str,
    text: String,
}

fn n(v: &Value, k: &str) -> i64 {
    v[k].as_i64().unwrap_or(-1)
}

fn base(r: &Value) -> Option<Res> {
    if r["ok"] != true {
        return Some(Res { id: "", verdict: "FAIL", text: format!("not sent or not read: {}", r["error"].as_str().unwrap_or("?")) });
    }
    if r["got"] != true {
        return Some(Res { id: "", verdict: "UNKNOWN", text: format!("no reply within {} s", n(r, "ms") / 1000) });
    }
    if r["ambiguous"] == true {
        return Some(Res { id: "", verdict: "UNKNOWN", text: "Apple's own code sent the same command while this one waited, so the reply may be Apple's".into() });
    }
    if r["decrypted"] != true {
        return Some(Res { id: "", verdict: "UNKNOWN", text: format!("reply did not decrypt; reply keys {}", r["replyKeys"]) });
    }
    None
}

fn shape(r: &Value) -> String {
    format!("reply in {} ms, STATUS {}, reply keys {}, decrypted keys {}, entries {}, entry keys {}", n(r, "ms"), r["status"], r["replyKeys"], r["smsg"], r["entries"], r["entryKeys"])
}

fn judge(s: &Step, r: &Value, c: &Canary, dialog: Option<bool>) -> Res {
    let dia = match dialog {
        Some(true) => "; dialog or Touch ID: YES",
        Some(false) => "; dialog or Touch ID: no",
        None => "",
    };
    let mk = |verdict, text: String| Res { id: s.id, verdict, text: format!("{text}{dia}") };
    if let Some(b) = base(r) {
        return mk(b.verdict, b.text);
    }
    let st = n(r, "status");
    let has = |k: &str, want: &str| r[k].as_array().is_some_and(|a| a.iter().any(|x| x == want));
    match s.cmd {
        6 => mk(if st == 0 { "PASS" } else { "FAIL" }, shape(r)),
        4 if s.id == "b0" => {
            let (host, same) = (n(r, "forHost"), n(r, "sameUser"));
            if st == 3 || (st == 0 && host == 0 && same == 0) {
                mk("PASS", format!("0 logins for the canary host before the save; {}", shape(r)))
            } else {
                mk("FAIL", format!("the canary host is not empty (logins for the host {host}, with the canary name {same}); nothing will be saved; {}", shape(r)))
            }
        }
        4 => {
            let (mine, host, same) = (n(r, "sameUserForHost"), n(r, "forHost"), n(r, "sameUser"));
            let detail = format!(
                "canary name (sha256:{}) {} in the reply; logins for the host {host}, with the canary name {same}, both {mine}; site forms {}; PWD field present {}; {}",
                h(&c.user),
                if has("userHashes", &h(&c.user)) { "found" } else { "NOT found" },
                r["siteForms"],
                r["pwdField"],
                shape(r)
            );
            match (s.id, mine) {
                (_, 0) | (_, -1) => mk("FAIL", detail),
                ("b4", 1) => mk("PASS", format!("UPDATE: still one login for the canary. {detail}")),
                ("b4", k) => mk("PASS", format!("DUPLICATE: {k} logins for the canary. {detail}")),
                _ => mk("PASS", detail),
            }
        }
        5 => {
            let (a, b) = (has("pwdHashes", &h(&c.pw1)), has("pwdHashes", &h(&c.pw2)));
            let what = match (a, b) {
                (false, true) => "stored password is password 2 (the second save replaced it)",
                (true, false) => "stored password is still password 1 (the second save did not change it)",
                (true, true) => "both passwords are stored (two logins)",
                _ => "neither canary password came back",
            };
            mk(if a || b { "PASS" } else { "FAIL" }, format!("{what}; {} password hashes for the canary name; {}", r["pwdHashes"].as_array().map_or(0, Vec::len), shape(r)))
        }
        _ => {
            let codes = n(r, "codePresent");
            mk(
                if st == 0 || st == 3 { "PASS" } else { "FAIL" },
                format!(
                    "RequiresUserAuthenticationToFill {}; a code value present in {codes} of {} entries{}; sources {}; {}",
                    if r.get("auth").is_some() { r["auth"].to_string() } else { "not sent".into() },
                    r["entries"],
                    if s.cmd == 16 { " (before any auth)" } else { "" },
                    r["sources"],
                    shape(r)
                ),
            )
        }
    }
}

/// Part d from the bridge log: what came in unprompted, and what Apple's own code sent.
fn part_d(log: &Value) -> (Res, Vec<String>) {
    let all = log.as_array().cloned().unwrap_or_default();
    let line = |e: &Value| {
        let mut s = format!("{:>6} ms {:<9} cmd {}", e["t"], e["dir"].as_str().unwrap_or("?"), e["cmd"]);
        for k in ["qid", "keys", "payload", "smsg", "status", "entries", "entryKeys", "pending"] {
            if !e[k].is_null() {
                s += &format!(" {k}={}", e[k]);
            }
        }
        s
    };
    let lines: Vec<String> = all.iter().map(line).collect();
    // Unprompted: in, not a reply to our own waiting request, not pairing (2) or the hello (14).
    let unprompted: Vec<&Value> = all.iter().filter(|e| e["dir"] == "in" && e["pending"] != e["cmd"] && e["cmd"] != 2 && e["cmd"] != 14).collect();
    let apple: Vec<&Value> = all.iter().filter(|e| e["dir"] == "apple-out").collect();
    let p15: Vec<&Value> = unprompted.iter().copied().filter(|e| e["cmd"] == 15).collect();
    let after15: Vec<String> = match p15.first() {
        Some(f) => apple.iter().filter(|e| e["t"].as_i64() >= f["t"].as_i64()).map(|e| format!("cmd {} {}", e["cmd"], e["qid"])).collect(),
        None => vec![],
    };
    let cmds = |v: &[&Value]| v.iter().map(|e| e["cmd"].to_string()).collect::<Vec<_>>().join(",");
    let text = format!(
        "{} messages logged; unprompted in: [{}]; Apple's own sends: [{}]; cmd 15 pushes: {}; Apple sent after the first push: {:?}",
        all.len(),
        cmds(&unprompted),
        cmds(&apple),
        p15.len(),
        after15
    );
    (Res { id: "d", verdict: if p15.is_empty() { "UNKNOWN" } else { "PASS" }, text: if p15.is_empty() { format!("no cmd 15 push during the run. {text}") } else { text } }, lines)
}

fn report(rs: &[Res]) {
    println!("\n== RESULT ==");
    for r in rs {
        println!("{} {}: {}", r.id, r.verdict, r.text);
    }
}

fn delete_steps(c: &Canary) -> String {
    format!(
        "\nDelete the canary now (about 30 s). Delete only this login:\n  site:     {}\n  username: {}\n  1. Open the Passwords app and unlock it.\n  2. Search for: iron-spike\n  3. Open the login whose site is exactly {} and whose username is exactly {}. Check both, then Delete.\n     If b4 said DUPLICATE, there are two such logins: delete both.\n  4. Open Recently Deleted and delete the same login(s) there too.\nDo not delete any other login.",
        c.host, c.user, c.host, c.user
    )
}

// ---------- modes ----------

pub fn dry() -> i32 {
    let c = match Canary::new() {
        Ok(c) => c,
        Err(e) => {
            println!("FAIL: {e}");
            return 1;
        }
    };
    let host = "code-site.example";
    let steps = plan(&c, Some(host));
    println!("DRY RUN: nothing is started or sent. Each live run makes a new canary; this one is a sample.\n");
    let text = render(&c, &steps, Some(host));
    println!("{text}");
    let mut rs: Vec<Res> = steps.iter().map(|s| Res { id: s.id, verdict: "UNKNOWN", text: format!("dry run, not sent ({})", s.title) }).collect();
    rs.push(Res { id: "d", verdict: "UNKNOWN", text: "dry run, nothing logged".into() });
    report(&rs);
    // Self-check: the printed plan holds neither password, and shows both hashes.
    let leak = text.contains(&c.pw1) || text.contains(&c.pw2);
    let hashed = text.contains(&h(&c.pw1)) && text.contains(&h(&c.pw2));
    println!("\nself-check: plan holds no password {}, shows both hashes {}", if leak { "FAIL" } else { "PASS" }, if hashed { "PASS" } else { "FAIL" });
    i32::from(leak || !hashed)
}

pub fn live() -> i32 {
    if !tty::is_terminal() {
        println!("live must be run by a person in Terminal: stdin and stdout must be a terminal (piped or scripted input is refused). Nothing was started.");
        return 2;
    }
    println!("Spike 14 live (b, c, d). About 5 minutes. Nothing starts until you type yes.");
    println!("macOS will show a 6-digit pairing code; you type it here (it stays hidden).\n");
    let code_host = loop {
        let Some(l) = tty::line("(c) Optional: type a site that has a verification code set up in Passwords (for example github.com), or press Enter to skip: ") else {
            println!("Stopped. Nothing was started or sent.");
            return 1;
        };
        let l = l.to_lowercase();
        if l.is_empty() {
            break None;
        }
        if valid_host(&l) {
            break Some(l);
        }
        println!("   Type just the site name, like github.com (no https://, no path).");
    };
    let c = match Canary::new() {
        Ok(c) => c,
        Err(e) => {
            println!("FAIL: {e}. Nothing was started.");
            return 1;
        }
    };
    let steps = plan(&c, code_host.as_deref());
    println!("\n{}", render(&c, &steps, code_host.as_deref()));
    println!("Before you go on: if you have any saved login for example.com, answer no (the helper may return it inside the worker).");
    if tty::line("Type yes to start, anything else stops (nothing has been sent yet): ").as_deref() != Some("yes") {
        println!("Stopped. Nothing was started or sent.");
        return 1;
    }
    let (rs, saved) = run(&c, steps);
    report(&rs);
    if saved {
        println!("{}", delete_steps(&c));
    } else {
        println!("\nNo save was sent, so there is nothing to delete.");
    }
    i32::from(rs.iter().any(|r| r.verdict == "FAIL"))
}

fn info(w: &Worker) -> Value {
    w.c.call_fn(&w.sess, "function(){ return this.__iron14.info(); }", Value::Null, Duration::from_secs(5)).unwrap_or(json!({"error": "no bridge"}))
}

fn wait_state(w: &Worker, want: &[&str], secs: f64) -> String {
    let t = Instant::now();
    loop {
        let s = info(w)["state"].as_str().unwrap_or("?").to_string();
        if want.contains(&s.as_str()) || t.elapsed().as_secs_f64() > secs {
            return s;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Up to 3 codes. Ok when paired; Err with the reason otherwise.
fn pair(w: &Worker) -> Result<(), String> {
    for i in 1..=3 {
        let r = w.c.call_fn(&w.sess, "function(){ return this.__iron14.challenge(); }", Value::Null, Duration::from_secs(5))?;
        if r["ok"] != true {
            return Err(format!("challenge: {}", r["error"]));
        }
        if wait_state(w, &["MSG1Set"], 10.0) != "MSG1Set" {
            return Err("the challenge did not reach MSG1Set".into());
        }
        println!("\n>> Pairing, try {i} of 3. macOS now shows a 6-digit code in a notification or dialog.");
        let mut code = tty::read_code().map_err(|e| format!("code prompt: {e}"))?;
        let r = w.c.call_fn(&w.sess, "function(c){ return this.__iron14.pin(c); }", json!(code), Duration::from_secs(5));
        tty::wipe(&mut code);
        if r?["ok"] != true {
            return Err("the code step failed".into());
        }
        match wait_state(w, &["SessionKeySet", "NotInSession"], 20.0).as_str() {
            "SessionKeySet" => return Ok(()),
            "NotInSession" => println!("   That code was not accepted. macOS will show a new one."),
            s => return Err(format!("no answer to the code (state {s})")),
        }
    }
    Err("3 codes not accepted".into())
}

fn send(w: &Worker, s: &mut Step, c: &Canary) -> Value {
    let body = std::mem::take(&mut s.body); // moved into the call; cdp wipes its strings after sending
    let arg = json!({"cmd": s.cmd, "body": body, "wait": s.wait_ms, "host": c.host, "user": c.user});
    w.c.call_fn(&w.sess, "function(a){ return this.__iron14.send(a); }", arg, Duration::from_millis(s.wait_ms + 15_000)).unwrap_or_else(|e| json!({"ok": false, "error": e}))
}

/// Start, pair, run the steps. Returns the results and whether any save went out.
fn run(c: &Canary, steps: Vec<Step>) -> (Vec<Res>, bool) {
    let mut rs = vec![];
    let fail = |rs: &mut Vec<Res>, id, t: String| rs.push(Res { id, verdict: "FAIL", text: t });
    println!("\nStarting the hidden helper (no window, no Dock icon)...");
    let w = match Worker::start() {
        Ok(w) => w,
        Err(e) => {
            fail(&mut rs, "start", e);
            return (rs, false);
        }
    };
    // An idle MV3 worker drops a half-done handshake within seconds (apwlib's finding); poke it.
    {
        let (cc, ss) = (w.c.clone(), w.sess.clone());
        std::thread::spawn(move || {
            while !cc.dead.load(Ordering::SeqCst) {
                let _ = cc.call("Runtime.evaluate", json!({"expression": "0"}), Some(&ss), Duration::from_secs(5));
                std::thread::sleep(Duration::from_secs(2));
            }
        });
    }
    let added = w.c.call("Runtime.evaluate", json!({"expression": BRIDGE, "returnByValue": true, "silent": true}), Some(&w.sess), Duration::from_secs(15));
    if added.map(|a| a["result"]["value"] != "ok").unwrap_or(true) {
        fail(&mut rs, "start", "the bridge did not load".into());
        return (rs, false);
    }
    let t = Instant::now();
    let mut i = info(&w);
    while (i["hello"] != true || i["port"] != true) && t.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(100));
        i = info(&w);
    }
    if i["hello"] != true || i["port"] != true {
        fail(&mut rs, "start", format!("no hello from Apple's helper within 10 s ({i})"));
        return (rs, false);
    }
    if let Err(e) = pair(&w) {
        fail(&mut rs, "pair", e);
        return (rs, false);
    }
    println!("   Paired.");
    std::thread::sleep(Duration::from_secs(1)); // let Apple's own after-pairing traffic go first
    let mut saved = false;
    let mut totp = false;
    let mut stopped: Option<&'static str> = None;
    for mut s in steps {
        if let Some(why) = stopped {
            rs.push(Res { id: s.id, verdict: "UNKNOWN", text: format!("not run: stopped after {why}") });
            continue;
        }
        if s.id == "c2" && !totp {
            rs.push(Res { id: "c2", verdict: "UNKNOWN", text: "not sent: c1 found no totp entry (Apple sends cmd 17 for totp only)".into() });
            continue;
        }
        if let Gate::Ask(q) = s.gate {
            match tty::yes_no(q) {
                Some(true) => {}
                Some(false) => {
                    rs.push(Res { id: s.id, verdict: "UNKNOWN", text: "skipped by the operator".into() });
                    continue;
                }
                None => break,
            }
        }
        println!("\n>> {} {}: sending cmd {}. If macOS shows a dialog or Touch ID, approve it. Waiting up to {} s...", s.id, s.title, s.cmd, s.wait_ms / 1000);
        if s.cmd == 6 && !saved {
            saved = true;
            crate::guard::set_note(Some(delete_steps(c))); // printed if the run is killed from here on
        }
        let r = send(&w, &mut s, c);
        let dialog = if s.dialog {
            match tty::yes_no("Did a dialog or Touch ID appear just now?") {
                Some(d) => Some(d),
                None => {
                    rs.push(judge(&s, &r, c, None));
                    break;
                }
            }
        } else {
            None
        };
        if s.cmd == 16 {
            totp = r["sources"].as_array().is_some_and(|a| a.iter().any(|x| x == "totp"));
        }
        let res = judge(&s, &r, c, dialog);
        println!("   {} {}", res.verdict, res.text);
        // b0 must pass before any save; a FAIL or an ambiguous reply in b1 to b3 ends the run.
        let early = matches!(s.id, "b1" | "b2" | "b3") && (res.verdict == "FAIL" || r["ambiguous"] == true);
        if (s.id == "b0" && res.verdict != "PASS") || early {
            stopped = Some(s.id);
            println!("   Stopping here: the remaining steps are skipped.");
        }
        rs.push(res);
    }
    if stopped.is_none() && tty::yes_no(&format!("d: listen {LISTEN_S} s more for messages the helper sends on its own? (y to wait; you can ask a site to text you a code now)")) == Some(true) {
        println!("   Listening {LISTEN_S} s...");
        std::thread::sleep(Duration::from_secs(LISTEN_S));
    }
    let log = w.c.call_fn(&w.sess, "function(){ return this.__iron14.log(); }", Value::Null, Duration::from_secs(5)).unwrap_or(Value::Null);
    let (d, lines) = part_d(&log);
    println!("\n== d log (names and keys only) ==");
    lines.iter().for_each(|l| println!("  {l}"));
    rs.push(d);
    let left = w.c.pid;
    drop(w); // closes Chrome and deletes the temp profile
    println!("\nHelper stopped; Chrome group {left} gone: {}", !crate::sys::alive(left));
    (rs, saved)
}

/// `apw14 sigtest pair|b1`, for test/sigint.py only: arms the guard with a stand-in for Chrome
/// (/bin/sleep in its own process group) and a real temp folder, then waits where live waits: at the
/// hidden code prompt (pair) or in a helper wait after a save went out (b1). No Chrome, no helper.
pub fn sigtest(stage: &str) -> i32 {
    if !matches!(stage, "pair" | "b1") {
        println!("usage: apw14 sigtest pair|b1");
        return 2;
    }
    let root = match crate::sys::tempdir("apw14") {
        Ok(r) => r,
        Err(e) => {
            println!("FAIL: {e}");
            return 1;
        }
    };
    crate::guard::set_root(Some(root.clone()));
    use std::os::unix::process::CommandExt;
    let child = match std::process::Command::new("/bin/sleep").arg("600").process_group(0).spawn() {
        Ok(c) => c,
        Err(e) => {
            println!("FAIL: {e}");
            crate::guard::cleanup();
            return 1;
        }
    };
    crate::guard::set_chrome(Some(child.id() as i32));
    println!("sigtest ready root={} chrome={}", root.display(), child.id());
    if stage == "pair" {
        let r = tty::read_code();
        println!("sigtest: code prompt ended ({})", if r.is_ok() { "a code" } else { "no code" });
    } else {
        crate::guard::set_note(Some("sigtest: delete steps would print here".into()));
        println!(">> b1 save: waiting for the helper (stand-in)");
        std::thread::sleep(Duration::from_secs(600));
    }
    crate::guard::cleanup();
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_never_prints_a_password_and_matches_apple_shapes() {
        let c = Canary::new().unwrap();
        let steps = plan(&c, Some("github.com"));
        let text = render(&c, &steps, Some("github.com"));
        assert!(!text.contains(&c.pw1) && !text.contains(&c.pw2));
        assert!(text.contains(&h(&c.pw1)) && text.contains(&h(&c.pw2)));
        let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(",");
        assert_eq!((steps[0].id, steps[0].cmd), ("b0", 4)); // the empty-host check comes before any save
        assert_eq!(keys(&steps[1].body), "ACT,NPWD,NURL,NUSR,PWD,URL,USR");
        assert_eq!(steps[1].body["ACT"], 4);
        assert_eq!(steps[1].body["NURL"], c.host.as_str()); // bare host, as Apple's content script sends it
        assert_eq!(keys(&steps[6].body), "ACT,TYPE,frameURLs");
        assert_eq!(steps[6].body["ACT"], 5);
        assert_eq!(steps[7].body["ACT"], 2);
        assert_ne!(c.pw1, c.pw2);
        assert!(c.host.ends_with(".example.com") && c.pw1.len() == 24);
    }

    #[test]
    fn typed_hosts() {
        for ok in ["github.com", "a.b.co", "x.example:8443"] {
            assert!(valid_host(ok), "{ok}");
        }
        for bad in ["", "github", "https://github.com", "github.com/login", "-a.com", "a..com", "GitHub.com", "a.com:", "a.com:123456", "a b.com", "a.com:80:1"] {
            assert!(!valid_host(bad), "{bad}");
        }
    }

    #[test]
    fn judging_replies() {
        let c = Canary::new().unwrap();
        let mut st = plan(&c, None);
        let ok = |extra: Value| {
            let mut v = json!({"ok": true, "got": true, "decrypted": true, "ambiguous": false, "ms": 5, "status": 0});
            v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            v
        };
        assert_eq!(judge(&st[1], &ok(json!({})), &c, Some(false)).verdict, "PASS");
        assert_eq!(judge(&st[1], &json!({"ok": true, "got": false, "ms": 60000}), &c, None).verdict, "UNKNOWN");
        assert_eq!(judge(&st[1], &ok(json!({"ambiguous": true})), &c, None).verdict, "UNKNOWN");
        let names = |k: i64| ok(json!({"sameUserForHost": k, "forHost": k, "sameUser": k, "userHashes": [h(&c.user)]}));
        assert!(judge(&st[4], &names(1), &c, None).text.starts_with("UPDATE"));
        assert!(judge(&st[4], &names(2), &c, None).text.starts_with("DUPLICATE"));
        assert_eq!(judge(&st[2], &names(0), &c, None).verdict, "FAIL");
        let r5 = ok(json!({"pwdHashes": [h(&c.pw2)]}));
        assert!(judge(&st[5], &r5, &c, Some(true)).text.contains("password 2"));
        // b0: an empty host passes, any login there stops the run before a save.
        assert_eq!(judge(&st[0], &ok(json!({"status": 3})), &c, None).verdict, "PASS");
        assert_eq!(judge(&st[0], &names(0), &c, None).verdict, "PASS");
        assert_eq!(judge(&st[0], &names(1), &c, None).verdict, "FAIL");
        assert_eq!(judge(&st[0], &ok(json!({"ambiguous": true})), &c, None).verdict, "UNKNOWN");
        st.clear();
    }

    #[test]
    fn part_d_finds_pushes_and_apple_sends() {
        let log = json!([
            {"t": 1, "dir": "in", "cmd": 14, "pending": null},
            {"t": 5, "dir": "out", "cmd": 6, "pending": null},
            {"t": 9, "dir": "in", "cmd": 6, "pending": 6},
            {"t": 20, "dir": "in", "cmd": 15, "pending": null},
            {"t": 21, "dir": "apple-out", "cmd": 16, "qid": "CmdGetOneTimeCodes", "pending": null}
        ]);
        let (r, lines) = part_d(&log);
        assert_eq!(r.verdict, "PASS");
        assert!(r.text.contains("unprompted in: [15]") && r.text.contains("cmd 16"));
        assert_eq!(lines.len(), 5);
        assert_eq!(part_d(&json!([])).0.verdict, "UNKNOWN");
    }
}
