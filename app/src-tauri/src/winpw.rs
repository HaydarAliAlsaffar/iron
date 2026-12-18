//! Passwords on Windows: Iron's own vault (Ali, 18/12/26: "it will not use icloud passwords").
//!
//! Where: `logins.json` in Iron's data folder. Each row has the site's exact https origin in clear
//! (so Iron can list names without unlocking anything) and the username and password each sealed
//! with Windows DPAPI for Ali's Windows account, with the origin as extra entropy (a row copied to
//! another origin does not open). Another Windows user, or the file copied to another PC, cannot
//! open them. A program running as Ali could (the same limit as Chrome and Edge on Windows).
//!
//! One Windows Hello check per action that shows a password: each fill, each copy, each delete.
//! Saving does not ask (it shows nothing). No Hello set up: those actions are refused with a note.
//!
//! Fill (the key button's Fill Password, a native menu item only Ali can click): the active tab is
//! recorded (tabs::fill_spot), fill.js (shared with the Mac) probes the field in Iron's private world
//! and pins it, the picker shows if the site has several logins, Hello asks, the tab is checked
//! again and sealed, then fill.js writes into the pinned field only.
//!
//! Save: winpw_cap.js runs at document start in a private world "iron-pw" and, on a real Enter or a
//! real press on a button, hands Iron the typed username and password through a DevTools binding that
//! only that world has. Iron keeps it only if its own input hook (winview.rs) saw a real press in the
//! active tab within 1.5 s, the origin Iron knows for the tab matches, and it is not what Iron just
//! filled. After 2.5 s, if the page no longer shows a password field (not a failed login), the bar
//! asks "Save login for <host>?" or "Update password for <name>?".
//!
//! Generate: Suggest Strong Password makes 20 characters (Apple's style, xxxxxx-xxxxxx-xxxxxx, with
//! a capital and a digit) from the system's random source, fills the password box (and its confirm
//! box) and saves it at once if that username is new, so a made password is never lost.
//!
//! No password or username is ever logged. Iron's own copies are wiped when dropped.
use crate::passwords::{self, Origin, Secret};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

const FILE: &str = "logins.json";
const MAX_LOGINS: usize = 10_000;
const MAX_FILE: u64 = 64 << 20;
const FILL_JS: &str = include_str!("mac/fill.js");
const GEN_JS: &str = include_str!("winpw_gen.js");
const CAP_JS: &str = include_str!("winpw_cap.js");
const BINDING: &str = "__ironPwSnap";
const WORLD: &str = "iron-pw";
/// A real press must be this recent for a snapshot to count.
const MARK_AGE: Duration = Duration::from_millis(1500);
/// How long after a submit the bar shows (the page has moved on, or shows its error).
const BAR_AFTER: Duration = Duration::from_millis(2500);
/// A kept snapshot lives at most this long.
const HOLD: Duration = Duration::from_secs(120);
/// A username typed alone (two-step sign-in) is kept this long for the password page.
const USER_HOLD: Duration = Duration::from_secs(300);
const PICK_LIMIT: Duration = Duration::from_secs(120);
/// A copied password leaves the clipboard after this, if nothing else was copied meanwhile.
const CLIP_FOR: Duration = Duration::from_secs(30);

pub const NONE_SAVED: &str = "No saved login for this site.";
pub const NO_HELLO: &str = "Set up Windows Hello (a PIN, face or fingerprint) in Windows Settings to use Iron passwords.";
pub const DENIED: &str = "Windows Hello did not pass. Nothing was filled.";
pub const NO_FIELD: &str = "Iron found no password field to fill on this page.";
pub const CHANGED: &str = passwords::CHANGED;
const NO_PICK: &str = "Nothing was filled.";

// ---- The vault ----

#[derive(Serialize, Deserialize, Clone)]
struct Row {
    id: u64,
    origin: String,
    /// DPAPI blobs, base64.
    user: String,
    pass: String,
    created: i64,
    changed: i64,
}

#[derive(Serialize, Deserialize, Default)]
struct File {
    v: u32,
    rows: Vec<Row>,
}

struct Vault {
    dir: Option<PathBuf>,
    rows: Vec<Row>,
}

static VAULT: Mutex<Vault> = Mutex::new(Vault { dir: None, rows: Vec::new() });

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Load the vault. Once, at start, with Iron's data folder.
pub fn start(app: &AppHandle, dir: &Path) {
    let rows = std::fs::metadata(dir.join(FILE))
        .ok()
        .filter(|m| m.len() <= MAX_FILE)
        .and_then(|_| std::fs::read(dir.join(FILE)).ok())
        .and_then(|b| serde_json::from_slice::<File>(&b).ok())
        .map(|f| f.rows)
        .unwrap_or_default();
    let mut v = lock(&VAULT);
    v.dir = Some(dir.to_path_buf());
    v.rows = rows.into_iter().filter(|r| passwords::origin(&r.origin).is_ok_and(|o| o.as_str() == r.origin)).take(MAX_LOGINS).collect();
    drop(v);
    let _ = app;
}

/// Temp file, flush, rename: a crash never leaves half a vault.
fn write(v: &Vault) -> Result<(), &'static str> {
    let dir = v.dir.as_ref().ok_or("Passwords are not ready.")?;
    let body = serde_json::to_vec(&File { v: 1, rows: v.rows.clone() }).map_err(|_| "Iron could not save the login.")?;
    let tmp = dir.join(format!("{FILE}.tmp"));
    let ok = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&body)?;
        f.sync_all()?;
        std::fs::rename(&tmp, dir.join(FILE))
    })();
    ok.map_err(|_| "Iron could not save the login.")
}

fn entropy(origin: &str) -> Vec<u8> {
    format!("iron-pw\0{origin}").into_bytes()
}

fn seal(text: &str, origin: &str) -> Option<String> {
    let blob = crate::win::protect(text.as_bytes(), &entropy(origin))?;
    Some(crate::upload::base64(&blob))
}

fn open(b64: &str, origin: &str) -> Option<Secret> {
    let blob = crate::winview::unbase64(b64)?;
    let mut bytes = crate::win::unprotect(&blob, &entropy(origin))?;
    let s = String::from_utf8(std::mem::take(&mut bytes)).ok();
    passwords::wipe_vec(&mut bytes);
    s.map(Secret::new)
}

/// The usernames saved for `origin` (row id, name), in the order they were saved.
fn names(origin: &str) -> Vec<(u64, Secret)> {
    let rows: Vec<Row> = lock(&VAULT).rows.iter().filter(|r| r.origin == origin).cloned().collect();
    rows.iter().filter_map(|r| open(&r.user, &r.origin).map(|u| (r.id, u))).collect()
}

fn pass_of(id: u64) -> Option<(String, Secret)> {
    let row = lock(&VAULT).rows.iter().find(|r| r.id == id).cloned()?;
    open(&row.pass, &row.origin).map(|p| (row.origin, p))
}

/// What a save did.
#[derive(Debug, PartialEq)]
enum Saved {
    New,
    Updated,
    Same,
}

/// Save a login: a username already saved for that origin gets the new password.
fn store(origin: &str, user: &str, pass: &str) -> Result<Saved, &'static str> {
    if pass.is_empty() || pass.len() > passwords::MAX_SECRET || user.len() > passwords::MAX_NAME {
        return Err("Iron could not save the login.");
    }
    let existing = names(origin).into_iter().find(|(_, u)| u.expose() == user).map(|(id, _)| id);
    if let Some(id) = existing {
        if pass_of(id).is_some_and(|(_, p)| p.expose() == pass) {
            return Ok(Saved::Same);
        }
    }
    let sealed_pass = seal(pass, origin).ok_or("Iron could not save the login.")?;
    let sealed_user = seal(user, origin).ok_or("Iron could not save the login.")?;
    let now = crate::db::now_ms();
    let mut v = lock(&VAULT);
    let saved = match existing.and_then(|id| v.rows.iter_mut().find(|r| r.id == id)) {
        Some(r) => {
            r.pass = sealed_pass;
            r.changed = now;
            Saved::Updated
        }
        None => {
            if v.rows.len() >= MAX_LOGINS {
                return Err("Iron keeps at most 10,000 logins.");
            }
            let id = v.rows.iter().map(|r| r.id).max().unwrap_or(0) + 1;
            v.rows.push(Row { id, origin: origin.to_string(), user: sealed_user, pass: sealed_pass, created: now, changed: now });
            Saved::New
        }
    };
    write(&v)?;
    Ok(saved)
}

/// A login saved with no username (a made password before the username was known) gets `user`.
fn name_blank(origin: &str, user: &str, pass: &str) -> bool {
    let Some(id) = names(origin).into_iter().find(|(id, u)| u.expose().is_empty() && pass_of(*id).is_some_and(|(_, p)| p.expose() == pass)).map(|(id, _)| id) else { return false };
    let Some(sealed) = seal(user, origin) else { return false };
    let mut v = lock(&VAULT);
    if let Some(r) = v.rows.iter_mut().find(|r| r.id == id) {
        r.user = sealed;
        r.changed = crate::db::now_ms();
    }
    write(&v).is_ok()
}

fn host_of(origin: &str) -> &str {
    origin.split_once("://").map_or(origin, |(_, h)| h)
}

// ---- Windows Hello ----

/// One Windows Hello check over Iron's front window, with `text` in its sheet. Never on the main
/// thread (it waits for Ali).
fn hello(app: &AppHandle, text: &str) -> Result<(), &'static str> {
    #[cfg(feature = "selftest")]
    if let Some(r) = TEST_HELLO.lock().unwrap_or_else(|e| e.into_inner()).take() {
        return r;
    }
    match crate::win::hello(front_hwnd(app), text) {
        Ok(true) => Ok(()),
        Ok(false) => Err(DENIED),
        Err(()) => Err(NO_HELLO),
    }
}

#[cfg(feature = "selftest")]
pub static TEST_HELLO: Mutex<Option<Result<(), &'static str>>> = Mutex::new(None);

fn front_hwnd(app: &AppHandle) -> Option<isize> {
    let ws = app.webview_windows();
    let w = ws.values().find(|w| w.is_focused().unwrap_or(false)).or_else(|| ws.values().next())?;
    w.hwnd().ok().map(|h| h.0 as isize)
}

// ---- Main-thread steps ----

/// Run `f` on the main thread and wait for its answer (5 s at most).
fn on_main<T: Send + 'static>(app: &AppHandle, f: impl FnOnce(&AppHandle) -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = mpsc::channel();
    let a = app.clone();
    app.run_on_main_thread(move || drop(tx.send(f(&a)))).ok()?;
    rx.recv_timeout(Duration::from_secs(5)).ok()
}

/// Run `js` in tab `tab`'s private world (the agent's "iron-bridge", where fill.js keeps its pins),
/// if the tab is still as `spot` recorded it. Main thread hop; waits 5 s.
fn in_world(app: &AppHandle, spot: &crate::tabs::FillSpot, js: String, seal: bool) -> Result<String, &'static str> {
    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    let spot2 = spot.clone();
    let label = format!("tab-{}", spot.id);
    let mut js = js;
    app.run_on_main_thread(move || {
        let a = crate::winview::app();
        let ok = match a {
            Some(a) if seal => crate::tabs::seal_if_same(&a, &spot2, crate::claude::job_tab()),
            Some(a) => crate::tabs::fill_same(&a, &spot2, crate::claude::job_tab()),
            None => false,
        };
        if !ok {
            passwords::wipe_string(&mut js);
            let _ = tx.send(Err("changed".into()));
            return;
        }
        crate::winview::agent_eval(&label, std::mem::take(&mut js), move |r| drop(tx.send(r)));
    })
    .map_err(|_| CHANGED)?;
    rx.recv_timeout(Duration::from_secs(5)).map_err(|_| CHANGED)?.map_err(|_| CHANGED)
}

/// fill.js with its arguments as JSON, built in one buffer (no grown copy of the password left).
fn fill_script(origin: &str, user: Option<&str>, pass: Option<&str>, key: Option<&str>) -> String {
    let mut s = String::with_capacity(FILL_JS.len() + 6 * (origin.len() + user.map_or(4, str::len) + pass.map_or(4, str::len)) + 96);
    s.push_str(FILL_JS);
    s.push('(');
    // SAFETY: serde_json writes only valid UTF-8, so `s` stays a valid String.
    let ok = unsafe {
        let v = s.as_mut_vec();
        let mut ok = serde_json::to_writer(&mut *v, origin).is_ok();
        v.push(b',');
        ok &= serde_json::to_writer(&mut *v, &user).is_ok();
        v.push(b',');
        ok &= serde_json::to_writer(&mut *v, &pass).is_ok();
        v.extend_from_slice(b",null,false,");
        ok &= serde_json::to_writer(&mut *v, &key).is_ok();
        ok
    };
    if !ok {
        passwords::wipe_string(&mut s);
        return String::new();
    }
    s.push(')');
    s
}

// ---- Fill ----

static BUSY: Mutex<bool> = Mutex::new(false);

/// The key menu's Fill Password for tab `tab` at `origin` (what the menu showed). Own thread.
pub fn start_fill(app: &AppHandle, tab: u32, origin: String) {
    let a = app.clone();
    std::thread::spawn(move || {
        {
            let mut b = lock(&BUSY);
            if *b {
                return;
            }
            *b = true;
        }
        let r = run_fill(&a, tab, &origin);
        *lock(&BUSY) = false;
        note(&a, match r {
            Ok(t) | Err(t) => t,
        });
    });
}

fn run_fill(app: &AppHandle, tab: u32, origin: &str) -> Result<&'static str, &'static str> {
    let spot = on_main(app, move |a| crate::tabs::fill_spot(a, tab, crate::claude::job_tab())).ok_or(CHANGED)??;
    let o = passwords::origin(&spot.url)?;
    if o.as_str() != origin {
        return Err(CHANGED);
    }
    // What the page shows, and the pin of the field fill.js would use (nothing is written).
    let probe = in_world(app, &spot, fill_script(origin, None, None, None), false)?;
    let (kind, key) = probe.split_once(':').unwrap_or((probe.as_str(), ""));
    if !matches!(kind, "pw" | "pwu" | "user") {
        return Err(NO_FIELD);
    }
    let list = names(origin);
    if list.is_empty() {
        return Err(NONE_SAVED);
    }
    let i = if list.len() == 1 { 0 } else { pick(app, &spot, origin, &list)? };
    let (id, user) = (list[i].0, &list[i].1);
    let user_only = kind == "user";
    let pass = if user_only {
        None
    } else {
        hello(app, &format!("Fill your password for {}", host_of(origin)))?;
        Some(pass_of(id).ok_or("Iron could not open that login.")?.1)
    };
    let js = fill_script(origin, Some(user.expose()).filter(|u| !u.is_empty()), pass.as_ref().map(|p| p.expose()), Some(key));
    let answer = in_world(app, &spot, js, !user_only)?;
    match answer.as_str() {
        "filled:1" | "filled:2" => {
            if let Some(p) = &pass {
                filled(tab, origin, user.expose(), p.expose());
            }
            Ok("Filled.")
        }
        "filled:u" => Ok("Filled the username."),
        "nofield" => Err(NO_FIELD),
        _ => Err(CHANGED),
    }
}

// The picker (several logins for one site), shown in the tab's window.

struct Pick {
    id: u64,
    n: usize,
    answer: Option<Option<usize>>,
}

static PICK: Mutex<Option<Pick>> = Mutex::new(None);
static PICK_ID: AtomicU64 = AtomicU64::new(0);
static PICK_SEQ: AtomicU64 = AtomicU64::new(0);

fn pick(app: &AppHandle, spot: &crate::tabs::FillSpot, origin: &str, list: &[(u64, Secret)]) -> Result<usize, &'static str> {
    let slot = crate::tabs::win_of(app, spot.id).ok_or(CHANGED)?;
    let id = PICK_ID.fetch_add(1, Ordering::SeqCst) + 1;
    *lock(&PICK) = Some(Pick { id, n: list.len(), answer: None });
    let shown: Vec<Value> = list.iter().map(|(_, u)| Value::String(if u.expose().is_empty() { "(no username)".into() } else { u.expose().chars().take(64).collect() })).collect();
    emit_pick(app, slot, json!({"id": id, "host": host_of(origin), "names": shown}));
    let end = Instant::now() + PICK_LIMIT;
    let r = loop {
        if let Some(a) = lock(&PICK).as_ref().filter(|p| p.id == id).and_then(|p| p.answer) {
            break a.ok_or(NO_PICK);
        }
        if Instant::now() > end {
            break Err(NO_PICK);
        }
        let s2 = spot.clone();
        if on_main(app, move |a| crate::tabs::fill_same(a, &s2, crate::claude::job_tab())) != Some(true) {
            break Err(CHANGED);
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    *lock(&PICK) = None;
    emit_pick(app, slot, Value::Null);
    r
}

fn emit_pick(app: &AppHandle, owner: u8, pick: Value) {
    let seq = PICK_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    for s in crate::ipc_guard::slots() {
        let p = if s == owner { pick.clone() } else { Value::Null };
        crate::ipc_guard::emit_win(app, s, "pw-pick", json!({"seq": seq, "pick": p}));
    }
}

/// The picker's answer: an index, or None (Cancel).
pub fn pick_answer(id: u64, index: Option<usize>) -> Result<(), String> {
    let mut g = lock(&PICK);
    match g.as_mut() {
        Some(p) if p.id == id && p.answer.is_none() && index.is_none_or(|i| i < p.n) => {
            p.answer = Some(index);
            Ok(())
        }
        _ => Err("That choice is closed.".into()),
    }
}

// ---- Generate ----

/// 20 characters in three groups of six (a-z), joined by "-", one of them a capital and one a
/// digit, at random places. From the system's random source (BCryptGenRandom).
pub fn strong() -> Option<Secret> {
    let mut r = [0u8; 64];
    crate::win::random(&mut r)?;
    let mut i = 0;
    let mut next = |n: u32| -> u32 {
        // Rejection sampling over two bytes, so every value is equally likely.
        loop {
            let v = u32::from(r[i % 64]) << 8 | u32::from(r[(i + 1) % 64]);
            i += 2;
            if i >= 62 {
                let _ = crate::win::random(&mut r);
                i = 0;
            }
            let lim = 65536 - (65536 % n);
            if v < lim {
                return v % n;
            }
        }
    };
    let mut chars: Vec<u8> = (0..18).map(|_| b'a' + next(26) as u8).collect();
    let cap = next(18) as usize;
    let mut dig = next(18) as usize;
    if dig == cap {
        dig = (dig + 1) % 18;
    }
    chars[cap] = chars[cap].to_ascii_uppercase();
    chars[dig] = b'0' + next(10) as u8;
    let mut s = String::with_capacity(20);
    for (n, c) in chars.iter().enumerate() {
        if n == 6 || n == 12 {
            s.push('-');
        }
        s.push(*c as char);
    }
    passwords::wipe_bytes(&mut chars);
    passwords::wipe_bytes(&mut r);
    Some(Secret::new(s))
}

/// The key menu's Suggest Strong Password. Own thread.
pub fn start_strong(app: &AppHandle, tab: u32, origin: String) {
    let a = app.clone();
    std::thread::spawn(move || {
        let r = run_strong(&a, tab, &origin);
        note(&a, match r {
            Ok(t) | Err(t) => t,
        });
    });
}

fn run_strong(app: &AppHandle, tab: u32, origin: &str) -> Result<&'static str, &'static str> {
    let spot = on_main(app, move |a| crate::tabs::fill_spot(a, tab, crate::claude::job_tab())).ok_or(CHANGED)??;
    if passwords::origin(&spot.url)?.as_str() != origin {
        return Err(CHANGED);
    }
    let pass = strong().ok_or("Iron could not make a password.")?;
    let mut js = String::with_capacity(GEN_JS.len() + 128);
    js.push_str(GEN_JS);
    js.push('(');
    js.push_str(&serde_json::to_string(origin).unwrap_or_default());
    js.push(',');
    js.push_str(&serde_json::to_string(pass.expose()).unwrap_or_default());
    js.push(')');
    let answer = in_world(app, &spot, js, true)?;
    let v: Value = serde_json::from_str(&answer).map_err(|_| CHANGED)?;
    match v["r"].as_str() {
        Some("ok") => {}
        Some("nofield") => return Err(NO_FIELD),
        _ => return Err(CHANGED),
    }
    let user = v["u"].as_str().unwrap_or("").chars().take(passwords::MAX_NAME).collect::<String>();
    // A username already saved here: a change of password, saved when Ali submits (the bar asks).
    if names(origin).iter().any(|(_, u)| u.expose() == user) {
        return Ok("Strong password filled. Iron asks to save it when you submit.");
    }
    store(origin, &user, pass.expose())?;
    Ok("Strong password filled and saved.")
}

// ---- Save ----

/// What Iron filled per tab (tab, origin, user, salted hash of the password), so a submit of it is not
/// offered again.
static FILLED: Mutex<Vec<(u32, String, String, [u8; 32])>> = Mutex::new(Vec::new());
/// A username typed alone (tab, origin, user, when).
static USERS: Mutex<Vec<(u32, String, Secret, Instant)>> = Mutex::new(Vec::new());
/// The last real press or Enter aimed at the active page (winview.rs input hook).
static MARK: Mutex<Option<(u32, Instant)>> = Mutex::new(None);

struct Pending {
    id: u64,
    tab: u32,
    origin: String,
    user: Secret,
    pass: Secret,
    update: bool,
    at: Instant,
    shown: bool,
}

static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
static SAVE_ID: AtomicU64 = AtomicU64::new(0);
static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);

fn salt() -> &'static [u8; 32] {
    static S: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    S.get_or_init(|| {
        let mut b = [0u8; 32];
        let _ = crate::win::random(&mut b);
        b
    })
}

fn hash(pw: &str) -> [u8; 32] {
    crate::upload::sha256(&[salt().as_slice(), pw.as_bytes()].concat())
}

fn filled(tab: u32, origin: &str, user: &str, pw: &str) {
    let mut g = lock(&FILLED);
    g.retain(|f| f.0 != tab);
    g.push((tab, origin.to_string(), user.to_string(), hash(pw)));
}

/// Main thread, from the input hook: Ali pressed or typed in the active page of tab `tab`.
pub fn mark(tab: u32) {
    *lock(&MARK) = Some((tab, Instant::now()));
}

/// A tab is gone: what Iron held for it goes too.
pub fn forget(tab: u32) {
    lock(&FILLED).retain(|f| f.0 != tab);
    lock(&USERS).retain(|u| u.0 != tab);
    lock(&PENDING).retain(|p| p.tab != tab);
}

/// Hook a new tab: the capture script in its own world at every document start (and the page
/// already there), and the binding only that world gets. Main thread.
pub fn attach(label: &str) {
    let l = label.to_string();
    let Some(view) = crate::winview::view_of(label) else { return };
    // SAFETY: COM calls on the view's own (main) thread; the handler lives as long as the view.
    unsafe {
        use windows::core::HSTRING;
        use windows::core::PWSTR;
        if let Ok(rx) = view.GetDevToolsProtocolEventReceiver(&HSTRING::from("Runtime.bindingCalled")) {
            let mut token = 0i64;
            let _ = rx.add_DevToolsProtocolEventReceived(
                &webview2_com::DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                    if let Some(a) = args {
                        let mut p = PWSTR::null();
                        if a.ParameterObjectAsJson(&mut p).is_ok() {
                            let mut text = webview2_com::take_pwstr(p);
                            if text.len() <= 64 * 1024 {
                                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                                    if v["name"] == BINDING {
                                        if let Some(payload) = v["payload"].as_str() {
                                            snapshot(&l, payload);
                                        }
                                    }
                                }
                            }
                            passwords::wipe_string(&mut text);
                        }
                    }
                    Ok(())
                })),
                &mut token,
            );
        }
    }
    crate::winview::devtools_view(&view, "Runtime.enable", &json!({}), |_| {});
    crate::winview::devtools_view(&view, "Runtime.addBinding", &json!({"name": BINDING, "executionContextName": WORLD}), |_| {});
    crate::winview::devtools_view(&view, "Page.addScriptToEvaluateOnNewDocument", &json!({"source": CAP_JS, "worldName": WORLD, "runImmediately": true}), |_| {});
}

#[derive(Deserialize)]
struct Snap {
    o: String,
    u: Secret,
    p: Secret,
}

/// Main thread: the capture script's snapshot from tab `label`. Kept only under the rules above.
fn snapshot(label: &str, payload: &str) {
    let Some(app) = crate::winview::app() else { return };
    let Some(tab) = label.strip_prefix("tab-").and_then(|n| n.parse::<u32>().ok()) else { return };
    let Ok(s) = serde_json::from_str::<Snap>(payload) else { return };
    if s.u.expose().len() > passwords::MAX_NAME || s.p.expose().len() > passwords::MAX_SECRET {
        return;
    }
    // A real press or Enter in this tab, just now.
    let marked = lock(&MARK).as_ref().is_some_and(|(t, at)| *t == tab && at.elapsed() <= MARK_AGE);
    if !marked {
        return;
    }
    let Ok(spot) = crate::tabs::fill_spot(&app, tab, crate::claude::job_tab()) else { return };
    let Ok(origin) = passwords::origin(&spot.url) else { return };
    if origin.as_str() != s.o {
        return;
    }
    let origin = origin.as_str().to_string();
    // A username alone: kept for the password page of a two-step sign-in.
    if s.p.expose().is_empty() {
        let mut g = lock(&USERS);
        g.retain(|u| u.0 != tab && u.3.elapsed() < USER_HOLD);
        g.push((tab, origin, s.u, Instant::now()));
        return;
    }
    let user = if s.u.expose().is_empty() {
        lock(&USERS).iter().find(|u| u.0 == tab && u.1 == origin && u.3.elapsed() < USER_HOLD).map(|u| Secret::new(u.2.expose().to_string())).unwrap_or_else(|| Secret::new(String::new()))
    } else {
        s.u
    };
    let h = hash(s.p.expose());
    if lock(&FILLED).iter().any(|f| f.0 == tab && f.1 == origin && f.2 == user.expose() && f.3 == h) {
        return;
    }
    let id = SAVE_ID.fetch_add(1, Ordering::SeqCst) + 1;
    {
        let mut g = lock(&PENDING);
        g.retain(|p| p.tab != tab);
        g.push(Pending { id, tab, origin, user, pass: s.p, update: false, at: Instant::now(), shown: false });
    }
    let a = app.clone();
    std::thread::spawn(move || later(&a, id));
}

/// Own thread, BAR_AFTER after the submit: decide whether to ask, then show the bar.
fn later(app: &AppHandle, id: u64) {
    std::thread::sleep(BAR_AFTER);
    let Some((tab, origin, user, pass)) = lock(&PENDING).iter().find(|p| p.id == id).map(|p| (p.tab, p.origin.clone(), Secret::new(p.user.expose().to_string()), Secret::new(p.pass.expose().to_string()))) else { return };
    let drop_it = || lock(&PENDING).retain(|p| p.id != id);
    // Still Ali's active tab on the same site.
    let Some(Ok(spot)) = on_main(app, move |a| crate::tabs::fill_spot(a, tab, crate::claude::job_tab())) else { return drop_it() };
    if passwords::origin(&spot.url).map(|o| o.as_str().to_string()).ok() == Some(origin.clone()) {
        // The same site still shows a password field: most likely a failed sign-in. No bar.
        if let Ok(p) = in_world(app, &spot, fill_script(&origin, None, None, None), false) {
            if p.starts_with("pw:") || p.starts_with("pwu:") {
                return drop_it();
            }
        }
    }
    let saved = names(&origin);
    let same_user = saved.iter().find(|(_, u)| u.expose() == user.expose()).map(|(id, _)| *id);
    if let Some(sid) = same_user {
        if pass_of(sid).is_some_and(|(_, p)| p.expose() == pass.expose()) {
            return drop_it();
        }
    } else if !user.expose().is_empty() && name_blank(&origin, user.expose(), pass.expose()) {
        drop_it();
        return note(app, "Saved the username with the password Iron made.");
    }
    let update = same_user.is_some();
    let bar = {
        let mut g = lock(&PENDING);
        let Some(p) = g.iter_mut().find(|p| p.id == id) else { return };
        p.update = update;
        p.shown = true;
        json!({"id": id, "tab": tab, "host": host_of(&origin), "update": update, "name": if update { user.expose().chars().take(64).collect::<String>() } else { String::new() }})
    };
    emit_save(app, bar);
    // The bar closes by itself after HOLD.
    std::thread::sleep(HOLD.saturating_sub(BAR_AFTER));
    let stale = lock(&PENDING).iter().any(|p| p.id == id && p.at.elapsed() >= HOLD.saturating_sub(Duration::from_secs(1)));
    if stale {
        drop_it();
        emit_save(app, Value::Null);
    }
}

fn emit_save(app: &AppHandle, bar: Value) {
    let seq = SAVE_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let key = crate::wins::key();
    for s in crate::ipc_guard::slots() {
        let save = if s == key { bar.clone() } else { Value::Null };
        crate::ipc_guard::emit_win(app, s, "pw-save", json!({"seq": seq, "save": save}));
    }
}

/// The bar's Save or Not now.
pub fn answer(app: &AppHandle, id: u64, yes: bool) -> Result<(), String> {
    let p = {
        let mut g = lock(&PENDING);
        let i = g.iter().position(|p| p.id == id && p.shown).ok_or("That question is closed.")?;
        g.remove(i)
    };
    emit_save(app, Value::Null);
    if yes {
        let a = app.clone();
        std::thread::spawn(move || {
            let r = store(&p.origin, p.user.expose(), p.pass.expose());
            note(&a, match r {
                Ok(Saved::Updated) => "Password updated.",
                Ok(_) => "Login saved.",
                Err(e) => e,
            });
        });
    }
    Ok(())
}

fn note(app: &AppHandle, text: &str) {
    crate::ipc_guard::emit_key(app, "pw-note", text.to_string());
}

// ---- The Passwords pane ----

#[derive(Serialize)]
pub struct Listed {
    id: u64,
    host: String,
    user: String,
}

/// Every saved login: host and username (no password, so no Hello), sorted by host.
pub fn list() -> Vec<Listed> {
    let rows: Vec<Row> = lock(&VAULT).rows.clone();
    let mut out: Vec<Listed> = rows.iter().filter_map(|r| open(&r.user, &r.origin).map(|u| Listed { id: r.id, host: host_of(&r.origin).to_string(), user: u.expose().to_string() })).collect();
    out.sort_by(|a, b| a.host.cmp(&b.host).then(a.user.cmp(&b.user)));
    out
}

/// Copy a login's password to the clipboard after Windows Hello. It leaves the clipboard after 30 s
/// unless something else was copied meanwhile, and Windows clipboard history does not keep it.
pub fn copy(app: &AppHandle, id: u64) -> Result<(), String> {
    let origin = lock(&VAULT).rows.iter().find(|r| r.id == id).map(|r| r.origin.clone()).ok_or("That login is gone.")?;
    hello(app, &format!("Copy your password for {}", host_of(&origin)))?;
    let (_, p) = pass_of(id).ok_or("Iron could not open that login.")?;
    let seq = crate::win::clip_secret(p.expose()).ok_or("Iron could not copy the password.")?;
    std::thread::spawn(move || {
        std::thread::sleep(CLIP_FOR);
        crate::win::clip_clear_if(seq);
    });
    Ok(())
}

/// Delete a login after Windows Hello.
pub fn delete(app: &AppHandle, id: u64) -> Result<(), String> {
    let origin = lock(&VAULT).rows.iter().find(|r| r.id == id).map(|r| r.origin.clone()).ok_or("That login is gone.")?;
    hello(app, &format!("Delete your login for {}", host_of(&origin)))?;
    let mut v = lock(&VAULT);
    v.rows.retain(|r| r.id != id);
    write(&v).map_err(String::from)
}

/// Import a CSV file Ali picks (Chrome, Brave, Edge, iCloud Passwords and most managers export one).
/// Columns are found by name: url (or website), username (or login), password. http and odd rows are
/// skipped. A login already saved with the same password is skipped; a different one is updated.
pub fn import(app: &AppHandle) -> Result<String, String> {
    let at = crate::plat::home_os().map(PathBuf::from).unwrap_or_default();
    let Some(path) = crate::win::choose_file(front_hwnd(app), &at, "Choose a passwords CSV file to import", "CSV files", "*.csv") else { return Ok(String::new()) };
    let meta = std::fs::metadata(&path).map_err(|_| "Iron could not read that file.")?;
    if meta.len() > MAX_FILE {
        return Err("That file is too big.".into());
    }
    let mut text = std::fs::read_to_string(&path).map_err(|_| "Iron could not read that file (it must be UTF-8 text).")?;
    let r = import_text(&text);
    passwords::wipe_string(&mut text);
    let (added, updated, skipped) = r?;
    Ok(format!("Imported {added} new, updated {updated}, skipped {skipped}. Delete the CSV file now: it holds your passwords in plain text."))
}

fn import_text(text: &str) -> Result<(usize, usize, usize), String> {
    let mut rows = csv(text.trim_start_matches('\u{feff}'));
    if rows.is_empty() {
        return Err("That file has no rows.".into());
    }
    let head: Vec<String> = rows.remove(0).iter().map(|h| h.expose().trim().to_ascii_lowercase()).collect();
    let col = |names: &[&str]| head.iter().position(|h| names.contains(&h.as_str()));
    let (Some(cu), Some(cn), Some(cp)) = (col(&["url", "website", "login_uri", "web site"]), col(&["username", "login", "user name", "login_username", "email"]), col(&["password", "login_password"])) else {
        return Err("Iron could not find the url, username and password columns.".into());
    };
    let (mut added, mut updated, mut skipped) = (0, 0, 0);
    for r in rows {
        let (Some(u), Some(n), Some(p)) = (r.get(cu), r.get(cn), r.get(cp)) else {
            skipped += 1;
            continue;
        };
        let Ok(o) = passwords::origin(u.expose().trim()) else {
            skipped += 1;
            continue;
        };
        match store(o.as_str(), n.expose(), p.expose()) {
            Ok(Saved::New) => added += 1,
            Ok(Saved::Updated) => updated += 1,
            Ok(Saved::Same) | Err(_) => skipped += 1,
        }
    }
    Ok((added, updated, skipped))
}

/// RFC 4180 CSV: quoted fields may hold commas, quotes ("") and line breaks. Every cell a Secret.
fn csv(text: &str) -> Vec<Vec<Secret>> {
    let mut rows = Vec::new();
    let mut row: Vec<Secret> = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    cell.push('"');
                }
                '"' => quoted = false,
                _ => cell.push(c),
            }
            continue;
        }
        match c {
            '"' if cell.is_empty() => quoted = true,
            ',' => row.push(Secret::new(std::mem::take(&mut cell))),
            '\r' => {}
            '\n' => {
                row.push(Secret::new(std::mem::take(&mut cell)));
                if !(row.len() == 1 && row[0].expose().is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            _ => cell.push(c),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(Secret::new(cell));
        rows.push(row);
    }
    rows
}

/// Is there any saved login (the key button's dot)?
pub fn any() -> bool {
    !lock(&VAULT).rows.is_empty()
}

#[allow(dead_code)]
fn _origin_type(_: Origin) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_reads_quotes_commas_and_breaks() {
        let r = csv("name,url,username,password\r\nA,https://a.com/x,\"me,you\",\"p\"\"w\nx\"\r\n\r\nB,https://b.com,b,c");
        assert_eq!(r.len(), 3);
        assert_eq!(r[1][2].expose(), "me,you");
        assert_eq!(r[1][3].expose(), "p\"w\nx");
        assert_eq!(r[2][3].expose(), "c");
    }
}
