//! File > Sign In with Passkey. macOS gives passkeys only to signed browsers (spike 20), so Iron
//! opens a visible Google Chrome on the tab's page, Ali signs in there, and Iron copies only that
//! site's cookies into its own store, then reloads the tab.
//! - Only Ali's menu click starts it (no shortcut, no command, no agent tool, no page). The site is
//!   the active tab's, read from Rust's tab list: its registrable domain (psl), https only.
//! - Chrome: Google-signed, by path, over --remote-debugging-pipe (no port), responsibility
//!   disclaimed, --disable-updater-scheduler (mac/apw.rs `spawn_with`), with a new empty 0700
//!   profile folder per run (passkey-chrome-<n>). The folder is deleted and Chrome killed when Ali
//!   clicks Done or Cancel, quits Chrome, after 10 minutes, at Iron's quit, and by the launch sweep.
//! - Done reads Chrome's cookies over the pipe (`Storage.getCookies`), keeps only the ones WebKit
//!   would send to the tab's own host whose registrable domain is the site (`for_site`; never
//!   partitioned) and that pass the Brave import's checks, closes Chrome, optionally clears the site
//!   (a box on the first sheet, off by default), then sets them with a read back (mac/cookies.rs
//!   `set_checked`). No localStorage, no other site. Values are never logged or shown.
use super::apw::{self, Cdp, Proc};
use crate::brave::Cookie;
use serde_json::{json, Value};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, Url};

pub const MENU_ID: &str = "passkey_sign_in";
const PREFIX: &str = "passkey-chrome";
/// How long Iron waits for Ali at each question before it closes Chrome.
const LIMIT: Duration = Duration::from_secs(10 * 60);
const STEP: Duration = Duration::from_secs(15);
#[cfg_attr(feature = "selftest", allow(dead_code))] // the selftest shows no real sheet or alert
const TITLE: &str = "Sign In with Passkey";

pub const NO_PAGE: &str = "Open the site's sign-in page in this tab first.";
pub const NOT_HTTPS: &str = "Sign in with passkey works on https pages only.";
pub const USER_IN_ADDRESS: &str = "This address has a user name in it. Open the site without it, then try again.";
pub const SHARED: &str = "This page is on a shared domain (like github.io), so Iron cannot tell which cookies are this site's. Nothing was done.";
pub const LOCAL: &str = "Sign in with passkey does not work on localhost or other local names.";
pub const BAD_HOST: &str = "Iron cannot use this address for a passkey sign-in.";
pub const NO_CLEAR: &str = "Iron could not remove this site's old cookies first. Nothing was copied.";
pub const PARTIAL: &str = "Chrome gave a cookie for this site that Iron cannot copy, so Iron copied nothing and removed nothing.";
const CLEAR_BOX: &str = "Remove this site's old cookies before copying";
pub const BUSY: &str = "A passkey sign-in is already open.";
pub const NO_CHROME: &str = "Sign in with passkey needs Google Chrome in Applications.";
pub const NO_START: &str = "Chrome did not start. Nothing was copied.";
pub const NO_READ: &str = "Iron could not read the sign-in from Chrome. Nothing was copied.";
pub const CLOSED: &str = "Chrome closed before you clicked Done. Nothing was copied.";
pub const TIMED_OUT: &str = "No answer in 10 minutes, so Iron closed Chrome. Nothing was copied.";
pub const MOVED: &str = "The tab moved to another site. Nothing was done.";
pub const NO_ASK: &str = "Iron could not show the question. Nothing was done.";

/// How a sign-in ended.
#[derive(Debug, PartialEq)]
pub enum End {
    Copied(usize),
    Cancelled,
    Msg(String),
}

/// The Chrome of the run in progress.
struct Live {
    id: u64,
    cdp: Arc<Cdp>,
    child: Proc,
    profile: PathBuf,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);
static BUSY_NOW: AtomicBool = AtomicBool::new(false);
static NEXT: AtomicU64 = AtomicU64::new(1);
static QUIT: AtomicBool = AtomicBool::new(false);
/// Profile folders whose delete failed. Retried under LIFE at the next start and at quit; the
/// launch sweep deletes any left.
static PENDING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
/// Held by the launch sweep and by each start from making its folder until its Chrome is in LIVE,
/// so the sweep never deletes a new run's folder. `true` once the sweep ran.
static LIFE: Mutex<bool> = Mutex::new(false);

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn data_dir(app: &AppHandle) -> Option<PathBuf> {
    app.try_state::<crate::db::DataDir>().map(|d| crate::profiles::part_dir("passkey", &d.0))
}

/// At launch, off the main thread: kill a Chrome and delete folders a crash left. A run that started
/// first already swept (under LIFE), so this never touches a new run's folder.
pub fn init(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let mut swept = guard(&LIFE);
        if !*swept {
            if let Some(d) = data_dir(&app) {
                sweep(&chrome_path(), &d);
            }
            *swept = true;
        }
    });
}

/// Iron is quitting: close Chrome and delete its folder now. Waits for a stop already under way
/// (both hold LIFE), so Iron never exits with a signed-in profile still on disk.
pub fn quit() {
    QUIT.store(true, Ordering::SeqCst);
    stop(None);
    #[cfg(feature = "selftest")]
    if test::NO_PENDING.load(Ordering::SeqCst) {
        return; // control: no retry at quit
    }
    let _l = guard(&LIFE);
    retry_pending();
}

/// Try again to delete the folders a failed delete left. Only under LIFE.
fn retry_pending() {
    guard(&PENDING).retain(|p| !remove(p));
}

/// The menu item: a thread of its own (it waits for Ali).
pub fn start(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let snap = crate::tabs::snapshot(&app);
        let shown = snap.tabs.iter().find(|t| Some(t.id) == snap.active).and_then(|t| Some((t.id, Url::parse(&t.url).ok()?)));
        let end = match &shown {
            Some((id, u)) => sign_in(&app, Some(*id), u),
            None => End::Msg(NO_PAGE.into()),
        };
        crate::crumbs::note("passkey", &format!("ended: {}", match &end { End::Copied(_) => "copied", End::Cancelled => "cancelled", End::Msg(_) => "message" }));
        match end {
            End::Copied(n) => {
                let mut text = format!("Copied {n} cookie{}.", if n == 1 { "" } else { "s" });
                // Reload only the tab asked about, and only while it is still on that site.
                if let Some((id, _)) = shown.filter(|(id, u)| site_of(u).is_ok_and(|(_, k)| same_site(&app, Some(*id), &k))) {
                    if crate::tabs::reload(&app, id).is_ok() {
                        text.push_str(" Reloading.");
                    }
                }
                tell(&app, &text);
            }
            End::Msg(m) => tell(&app, &m),
            End::Cancelled => {}
        }
    });
}

fn tell(app: &AppHandle, text: &str) {
    #[cfg(feature = "selftest")]
    {
        let _ = app;
        guard(&test::SHOWN).push(text.to_string());
    }
    #[cfg(not(feature = "selftest"))]
    let _ = super::cookies::alert(app, TITLE, text, &[]);
}

/// The site a sign-in is for: (host, registrable domain), or the message saying why not. https only
/// (the selftest build also takes http on 127.0.0.1, like borrowed sign-ins), no user
/// name or password in the address, and the key must be a registrable domain or an IPv4 address
/// (never a public suffix such as github.io, never localhost).
pub fn site_of(url: &Url) -> Result<(String, String), &'static str> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(NO_PAGE);
    }
    let host = url.host_str().ok_or(BAD_HOST)?.to_ascii_lowercase();
    if !url.username().is_empty() || url.password().is_some() {
        return Err(USER_IN_ADDRESS);
    }
    if host.contains(':') {
        return Err(BAD_HOST); // IPv6
    }
    // psl calls any unlisted name its own site (app.localhost), so local names go first.
    if host.parse::<Ipv4Addr>().is_err() && (!host.contains('.') || host.ends_with(".localhost")) {
        return Err(LOCAL);
    }
    if url.scheme() != crate::borrow::scheme_for(&host) {
        return Err(NOT_HTTPS);
    }
    let key = super::sitedata::site_key(&host).ok_or(BAD_HOST)?;
    if key.parse::<Ipv4Addr>().is_ok() || psl::domain_str(&key) == Some(key.as_str()) {
        return Ok((host, key));
    }
    Err(SHARED)
}

/// Does a cookie with this domain (leading dot for a domain cookie) belong to the sign-in on `host`
/// (site `key`)? Both of:
/// - WebKit would send it to `host` itself (borrow.rs `wanted`): host-only cookies only for exactly
///   that host, domain cookies only on the host or a parent of it that is not a public suffix. So a
///   sibling's session (a host-only mail.example.com cookie while signing in on login.example.com)
///   is never copied over the one Iron has.
/// - Its own registrable domain is the key, so a nested public suffix stays a boundary (a cookie
///   for .amazonaws.com is not x.s3.amazonaws.com's).
///
/// An IP key: only a host-only cookie for exactly that address.
pub fn for_site(host: &str, key: &str, domain: &str) -> bool {
    #[cfg(feature = "selftest")]
    if test::NO_FILTER.load(Ordering::SeqCst) {
        return true;
    }
    #[cfg(feature = "selftest")]
    if test::NO_HOST_RULE.load(Ordering::SeqCst) || test::NO_SAME_SITE.load(Ordering::SeqCst) {
        let d = domain.to_ascii_lowercase();
        let bare = d.strip_prefix('.').unwrap_or(&d);
        let applies = if test::NO_HOST_RULE.load(Ordering::SeqCst) {
            bare == key || bare.strip_suffix(key).is_some_and(|rest| rest.len() > 1 && rest.ends_with('.')) // the first build's rule
        } else {
            crate::borrow::wanted(host, &crate::borrow::Meta { domain: d.clone(), partitioned: false })
        };
        return applies && (test::NO_SAME_SITE.load(Ordering::SeqCst) || psl::domain_str(bare) == Some(key));
    }
    applies(host, key, domain)
}

/// `for_site`'s rule with no selftest seams (the remove-old-cookies box uses it as is).
fn applies(host: &str, key: &str, domain: &str) -> bool {
    let d = domain.to_ascii_lowercase();
    if key.parse::<Ipv4Addr>().is_ok() {
        return d == host;
    }
    let bare = d.strip_prefix('.').unwrap_or(&d);
    crate::borrow::wanted(host, &crate::borrow::Meta { domain: d.clone(), partitioned: false }) && psl::domain_str(bare) == Some(key)
}

/// One cookie from Chrome's `Storage.getCookies`.
#[derive(Debug, PartialEq)]
enum Parsed {
    Keep(Cookie),
    /// Not sent to the page anyway: partitioned, or expired.
    Skip,
    /// A missing or wrongly typed field, or anything the Brave import would refuse (bad host,
    /// control characters, ';', too long). Iron cannot copy it as it is.
    Bad,
}

fn parse_one(c: &Value, now: f64) -> Parsed {
    match parse_fields(c, now) {
        Some(Some(k)) => Parsed::Keep(k),
        Some(None) => Parsed::Skip,
        None => Parsed::Bad,
    }
}

/// None: bad. Some(None): skip. Some(Some(cookie)): keep.
fn parse_fields(c: &Value, now: f64) -> Option<Option<Cookie>> {
    let s = |k: &str| c.get(k).and_then(Value::as_str);
    let b = |k: &str| c.get(k).and_then(Value::as_bool);
    let (name, value, domain, path) = (s("name")?, s("value")?, s("domain")?, s("path")?);
    if c.get("partitionKey").is_some_and(|p| !p.is_null()) || b("partitionKeyOpaque") == Some(true) {
        return Some(None);
    }
    let expires = c.get("expires").and_then(Value::as_f64)?;
    let expires = (b("session") != Some(true) && expires > 0.0).then_some(expires);
    if expires.is_some_and(|t| t <= now) {
        return Some(None);
    }
    let path = if path.is_empty() { "/" } else { path };
    use crate::brave::{clean, host_ok, MAX_NAME_VALUE, MAX_PATH};
    if !host_ok(domain) || !clean(name, false) || !clean(value, false) || !clean(path, true) || name.len() + value.len() > MAX_NAME_VALUE || path.len() > MAX_PATH {
        return None;
    }
    let same_site = match s("sameSite") {
        Some("Strict") => 2,
        Some("Lax") => 1,
        _ => 0,
    };
    Some(Some(Cookie { domain: domain.to_string(), name: name.to_string(), value: value.to_string(), path: path.to_string(), expires, secure: b("secure")?, http_only: b("httpOnly")?, same_site }))
}

/// The cookies for the sign-in on `host` (site `key`) in a `Storage.getCookies` reply. Err(text) for
/// a bad reply, too many, or any record for this sign-in Iron cannot copy (a session cut in half
/// is worse than none, and the remove-old-cookies box must not run on it). Each logged with its
/// reason. A record with no domain counts as this sign-in's.
pub fn pick(host: &str, key: &str, reply: &Value, now: f64) -> Result<Vec<Cookie>, &'static str> {
    let Some(all) = reply.get("cookies").and_then(Value::as_array) else {
        crate::crumbs::note("passkey", "cookie read failed: the reply has no cookie list");
        return Err(NO_READ);
    };
    let mut kept = vec![];
    for c in all {
        if c.get("domain").and_then(Value::as_str).is_some_and(|d| !for_site(host, key, d)) {
            continue;
        }
        match parse_one(c, now) {
            Parsed::Keep(k) => kept.push(k),
            Parsed::Skip => {}
            #[cfg(feature = "selftest")]
            Parsed::Bad if test::NO_STRICT.load(Ordering::SeqCst) => {} // control: the first build skipped it
            Parsed::Bad => {
                crate::crumbs::note("passkey", "cookie read refused: a cookie for this sign-in has a missing or bad field");
                return Err(PARTIAL);
            }
        }
    }
    crate::crumbs::note("passkey", &format!("Chrome gave {} cookies, {} for this sign-in", all.len(), kept.len()));
    if kept.len() > crate::borrow::MAX_COOKIES {
        return Err("Chrome had too many cookies for this site. Nothing was copied.");
    }
    Ok(kept)
}

fn chrome_path() -> PathBuf {
    #[cfg(feature = "selftest")]
    if let Some(p) = guard(&test::CHROME).clone() {
        return p;
    }
    PathBuf::from(apw::CHROME)
}

fn chrome_ok(exe: &Path) -> bool {
    // The selftest's fake Chrome is Iron's own binary, which Google did not sign.
    #[cfg(feature = "selftest")]
    if guard(&test::CHROME).is_some() {
        return exe.is_file();
    }
    exe.is_file() && apw::signed_by_google(exe)
}

/// Chrome's command line: visible, the pipe, the new profile, no first-run pages, no sync and no
/// updater wake, then the page.
fn args(profile: &Path, url: &Url) -> Vec<String> {
    let mut a = vec!["--remote-debugging-pipe".to_string(), format!("--user-data-dir={}", profile.display())];
    a.extend(
        [
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-sync",
            "--disable-component-update",
            "--disable-default-apps",
            "--disable-features=Translate",
            "--disable-component-extensions-with-background-pages",
            // As for the password helper: else Chrome wakes GoogleUpdater, and macOS asks Ali about App Management.
            "--disable-updater-scheduler",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    #[cfg(feature = "selftest")]
    if test::HEADLESS.load(Ordering::SeqCst) {
        a.push("--headless=new".into());
    }
    a.push(url.as_str().to_string());
    a
}

/// A folder name of ours: "passkey-chrome-<digits>".
fn ours_name(name: &str) -> bool {
    name.strip_prefix(PREFIX).and_then(|r| r.strip_prefix('-')).is_some_and(|n| (1..=20).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Kill a Chrome a crash left (our uid, Chrome's real path, one of our exact profile flags, the same
/// start time right before the kill), then delete every folder of ours in `data`. Only under LIFE.
fn sweep(exe: &Path, data: &Path) {
    let me = std::process::id() as i32;
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let real = std::fs::canonicalize(exe).ok();
    let ours = |a: &str| a.strip_prefix("--user-data-dir=").map(Path::new).is_some_and(|p| p.parent() == Some(data) && p.file_name().and_then(|n| n.to_str()).is_some_and(ours_name));
    for pid in apw::all_pids() {
        if pid == me || pid <= 1 || real.is_none() {
            continue;
        }
        let Some(first) = apw::bsd_of(pid).filter(|b| b.pbi_uid == uid) else { continue };
        if !apw::argv_of(pid).is_some_and(|v| v.iter().skip(1).any(|a| ours(a))) || apw::path_of(pid) != real {
            continue;
        }
        if !apw::bsd_of(pid).is_some_and(|b| b.pbi_uid == uid && b.pbi_start_tvsec == first.pbi_start_tvsec && b.pbi_start_tvusec == first.pbi_start_tvusec) {
            continue;
        }
        // SAFETY: plain syscalls on the pid just matched. A group leader takes its group with it.
        unsafe {
            if libc::getpgid(pid) == pid {
                libc::killpg(pid, libc::SIGKILL);
            } else {
                libc::kill(pid, libc::SIGKILL);
            }
        }
        crate::crumbs::note("passkey", "swept a leftover Chrome");
    }
    let Ok(rd) = std::fs::read_dir(data) else { return };
    for e in rd.flatten() {
        if e.file_name().to_str().is_some_and(ours_name) {
            remove(&e.path());
        }
    }
}

/// Delete a profile folder. true once it is gone (also when it was never there).
fn remove(profile: &Path) -> bool {
    #[cfg(feature = "selftest")]
    if test::FAIL_REMOVE.swap(false, Ordering::SeqCst) {
        crate::crumbs::note("passkey", "could not delete the Chrome profile: (selftest)");
        return false;
    }
    // remove_dir_all does not follow links.
    match std::fs::remove_dir_all(profile) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            crate::crumbs::note("passkey", &format!("could not delete the Chrome profile: {e}"));
            false
        }
        _ => true,
    }
}

/// Take run `id` (any run for None) out of LIVE, ask Chrome to close (`Browser.close`, 1 s), close
/// the pipe (Chrome exits on EOF), wait up to 2 s, kill its process group, reap it and delete its
/// folder. All of it under LIFE, so a second stop (quit) waits until the folder is gone, and a start
/// or the sweep never runs in between.
fn stop(id: Option<u64>) {
    #[cfg(feature = "selftest")]
    let _life = (!(id.is_none() && test::NO_QUIT_WAIT.load(Ordering::SeqCst))).then(|| guard(&LIFE)); // control: quit without LIFE
    #[cfg(not(feature = "selftest"))]
    let _life = guard(&LIFE);
    let Some(mut l) = guard(&LIVE).take_if(|l| id.is_none_or(|i| i == l.id)) else { return };
    #[cfg(feature = "selftest")]
    {
        test::STOP_HELD.store(true, Ordering::SeqCst);
        while test::HOLD_STOP.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    #[cfg(feature = "selftest")]
    let close = !test::NO_CLOSE.load(Ordering::SeqCst);
    #[cfg(not(feature = "selftest"))]
    let close = true;
    if close {
        // A clean close first (visible windows go, the profile is let go); the pipe and kill follow anyway.
        let _ = l.cdp.call("Browser.close", json!({}), None, Duration::from_secs(1));
    }
    l.cdp.close();
    let pid = l.child.id() as i32;
    let t = Instant::now();
    while !apw::exited(pid) && t.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: plain syscall. The leader is not reaped yet, so the group id is still ours.
    unsafe { libc::killpg(pid, libc::SIGKILL) };
    let _ = l.child.wait();
    #[cfg(feature = "selftest")]
    if test::KEEP_PROFILE.load(Ordering::SeqCst) {
        return;
    }
    if !remove(&l.profile) {
        guard(&PENDING).push(l.profile);
    }
}

/// Stops run `id` when dropped, on every way out of `sign_in` (a panic too).
struct StopOnDrop(u64);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        stop(Some(self.0));
    }
}

/// Clears the busy mark when dropped.
struct NotBusy;
impl Drop for NotBusy {
    fn drop(&mut self) {
        BUSY_NOW.store(false, Ordering::SeqCst);
    }
}

/// Has Chrome of run `id` exited (or is the run gone)?
fn gone(id: u64) -> bool {
    guard(&LIVE).as_ref().is_none_or(|l| l.id != id || apw::exited(l.child.id() as i32))
}

/// Is tab `tab` (if any) still on site `key`?
fn same_site(app: &AppHandle, tab: Option<u32>, key: &str) -> bool {
    let Some(id) = tab else { return true };
    let snap = crate::tabs::snapshot(app);
    snap.tabs.iter().find(|t| t.id == id).and_then(|t| Url::parse(&t.url).ok()).and_then(|u| site_of(&u).ok()).is_some_and(|(_, k)| k == key)
}

fn limit() -> Duration {
    #[cfg(feature = "selftest")]
    if let ms @ 1.. = test::LIMIT_MS.load(Ordering::SeqCst) {
        return Duration::from_millis(ms);
    }
    LIMIT
}

/// The whole sign-in for the page `url` in tab `tab`. Blocks until it ends; never on the main thread.
pub fn sign_in(app: &AppHandle, tab: Option<u32>, url: &Url) -> End {
    let (host, key) = match site_of(url) {
        Ok(s) => s,
        Err(e) => return End::Msg(e.into()),
    };
    if BUSY_NOW.swap(true, Ordering::SeqCst) {
        return End::Msg(BUSY.into());
    }
    let _busy = NotBusy;
    let text = format!("Iron opens Google Chrome with a new, empty profile at {host}. Sign in there with your passkey, then click Done in Iron. Iron copies the cookies for {key} only, then closes Chrome and deletes that profile.");
    let clear_first = match ask(app, tab, &text, "Open Chrome", Some(CLEAR_BOX), || false) {
        Ask::Yes(c) => c,
        Ask::NotShown => return End::Msg(NO_ASK.into()),
        _ => return End::Cancelled,
    };
    if !same_site(app, tab, &key) {
        return End::Msg(MOVED.into());
    }
    let exe = chrome_path();
    if !chrome_ok(&exe) {
        crate::crumbs::note("passkey", "no Google-signed Chrome");
        return End::Msg(NO_CHROME.into());
    }
    let Some(data) = data_dir(app) else { return End::Msg(NO_START.into()) };
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let profile = data.join(format!("{PREFIX}-{id}"));
    let cdp = {
        let mut swept = guard(&LIFE);
        if !*swept {
            sweep(&exe, &data);
            *swept = true;
        }
        if QUIT.load(Ordering::SeqCst) {
            return End::Cancelled;
        }
        retry_pending();
        remove(&profile);
        let made = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&profile)
        };
        if let Err(e) = made {
            crate::crumbs::note("passkey", &format!("profile: {e}"));
            return End::Msg(NO_START.into());
        }
        #[cfg(feature = "selftest")]
        {
            *guard(&test::LAST_PROFILE) = Some(profile.clone());
        }
        let (child, cdp) = match apw::spawn_with(&exe, &args(&profile, url)) {
            Ok(x) => x,
            Err(e) => {
                crate::crumbs::note("passkey", &format!("could not start Chrome: {e}"));
                if !remove(&profile) {
                    guard(&PENDING).push(profile);
                }
                return End::Msg(NO_START.into());
            }
        };
        #[cfg(feature = "selftest")]
        test::LAST_PID.store(child.id() as u64, Ordering::SeqCst);
        *guard(&LIVE) = Some(Live { id, cdp: cdp.clone(), child, profile });
        cdp
    };
    let _stop = StopOnDrop(id);
    // A quit that came while LIFE was held has already stopped this run (it waited for LIFE).
    if QUIT.load(Ordering::SeqCst) {
        return End::Cancelled;
    }
    if cdp.call("Browser.getVersion", json!({}), None, STEP).is_err() {
        return End::Msg(NO_START.into());
    }
    let text = format!("Sign in to {host} in the Chrome window. When the site shows you are signed in, click Done. Iron closes Chrome after 10 minutes.");
    match ask(app, tab, &text, "Done", None, || gone(id)) {
        Ask::Yes(_) => {}
        Ask::No => return End::Cancelled,
        Ask::Over => return End::Msg(TIMED_OUT.into()),
        Ask::Gone => return End::Msg(CLOSED.into()),
        Ask::NotShown => return End::Msg(NO_ASK.into()),
    }
    let mut reply = match cdp.call("Storage.getCookies", json!({}), None, STEP) {
        Ok(v) => v,
        Err(e) => {
            // Closed with Chrome still running means the pipe refused the answer: over 1 MB or a bad
            // message (the "passwords" crumb just before says which); Timeout and Refused are Chrome's.
            let alive = !gone(id);
            crate::crumbs::note("passkey", &format!("cookie read failed: {e:?}, Chrome {}", if alive { "still running" } else { "gone" }));
            return End::Msg(if alive { NO_READ.into() } else { CLOSED.into() });
        }
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let picked = pick(&host, &key, &reply, now);
    crate::passwords::wipe_value(&mut reply);
    drop(_stop); // Chrome and its profile go before Iron's store is touched.
    let cookies = match picked {
        Ok(c) if c.is_empty() => return End::Msg(format!("Chrome had no cookies for {host}. Nothing was copied.")),
        Ok(c) => c,
        Err(e) => return End::Msg(e.into()),
    };
    // Only now, with a sign-in in hand: a Cancel or an empty result never signs Ali out.
    if clear_first && !clear_site(app, &host, &key) {
        return End::Msg(NO_CLEAR.into());
    }
    #[cfg(feature = "selftest")]
    guard(&test::EVENTS).push("set");
    let Ok(n) = super::cookies::set_checked(app, cookies) else {
        return End::Msg(format!("Iron could not save every cookie for {key}. Some may be saved. Try again."));
    };
    End::Copied(n)
}

/// The remove-old-cookies box: delete the cookies in Iron's store that the sign-in's own would
/// replace or sit beside (the ones `host` gets from site `key`). Cookies only: localStorage, other
/// website data and sibling hosts' cookies stay.
fn clear_site(app: &AppHandle, host: &str, key: &str) -> bool {
    #[cfg(feature = "selftest")]
    guard(&test::EVENTS).push("clear");
    let (host, key) = (host.to_string(), key.to_string());
    #[cfg(feature = "selftest")]
    let wide = test::WIDE_CLEAR.load(Ordering::SeqCst);
    #[cfg(not(feature = "selftest"))]
    let wide = false;
    let r = super::cookies::remove_where(app, move |d| {
        if wide {
            // control: every cookie under the key, siblings too
            let b = d.strip_prefix('.').unwrap_or(d);
            return b == key || b.ends_with(&format!(".{key}"));
        }
        applies(&host, &key, d)
    });
    match r {
        Ok(n) => {
            crate::crumbs::note("passkey", &format!("removed {n} old cookies first"));
            true
        }
        Err(()) => {
            crate::crumbs::note("passkey", "removing the old cookies failed");
            false
        }
    }
}

#[derive(Debug, PartialEq)]
enum Ask {
    /// The button, and the checkbox (false when there is none).
    Yes(bool),
    No,
    /// The time limit passed.
    Over,
    /// `stop_if` said so (Chrome exited).
    Gone,
    NotShown,
}

/// Ask on tab `tab`'s window as a sheet (Iron stays usable). `button` has no key; Return and Escape
/// both mean Cancel, so only a click says yes. `check`: a checkbox's words (off by default), or none.
/// Ends as Over after the limit, or Gone when `stop_if` says so; both close the sheet. Blocks.
fn ask(app: &AppHandle, tab: Option<u32>, text: &str, button: &str, check: Option<&str>, stop_if: impl Fn() -> bool) -> Ask {
    let (tx, rx) = channel::<(bool, bool)>();
    let n = SHEET_N.fetch_add(1, Ordering::SeqCst);
    #[cfg(feature = "selftest")]
    let _held = {
        let _ = (app, tab, button);
        test::show(text, check, tx)
    };
    #[cfg(not(feature = "selftest"))]
    {
        let Some(tab) = tab else { return Ask::NotShown };
        sheet(app, &format!("tab-{tab}"), n, text, button, check, tx);
    }
    let t = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok((yes, checked)) => return if yes { Ask::Yes(checked) } else { Ask::No },
            Err(RecvTimeoutError::Disconnected) => return Ask::NotShown,
            Err(RecvTimeoutError::Timeout) => {
                let end = if stop_if() {
                    Ask::Gone
                } else if t.elapsed() >= limit() {
                    Ask::Over
                } else {
                    continue;
                };
                end_sheet(app, n);
                return end;
            }
        }
    }
}

static SHEET_N: AtomicU64 = AtomicU64::new(0);

#[cfg(not(feature = "selftest"))]
thread_local! {
    /// The sheet up now and its number (main thread only).
    static SHEET: std::cell::RefCell<Option<(u64, objc2::rc::Retained<objc2_app_kit::NSAlert>)>> = const { std::cell::RefCell::new(None) };
}

/// Show the sheet on the window of view `label`. `tx` hears (true, checkbox) for `button`, (false, _)
/// for Cancel; it is dropped unanswered if the sheet cannot show.
/// Keys (probed 02/12/26 on a hidden sheet): NSAlert's Return goes to the window's default button
/// cell, which is the button whose key is "\r"; Escape goes to a button whose key is Escape. One
/// button holds one key, so Cancel takes Return and a zero-size accessory button takes Escape and
/// clicks Cancel (`performClick:`). Escape measured: Cancel. Return could not be driven in the probe.
#[cfg(not(feature = "selftest"))]
fn sheet(app: &AppHandle, label: &str, n: u64, text: &str, button: &str, check: Option<&str>, tx: Sender<(bool, bool)>) {
    use objc2_app_kit::{NSAlert, NSButton, NSWindow};
    use objc2_foundation::{MainThreadMarker, NSString};
    let (label, text, button, check, handle) = (label.to_string(), text.to_string(), button.to_string(), check.map(str::to_string), app.clone());
    let _ = app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let Some(view) = handle.get_webview(&label) else { return };
        let Ok(p) = view.window().ns_window() else { return };
        // SAFETY: the pointer is the live NSWindow of this view's window, and we are on the main thread.
        let window = unsafe { &*(p as *const NSWindow) };
        let a = NSAlert::new(mtm);
        a.setMessageText(&NSString::from_str(TITLE));
        a.setInformativeText(&NSString::from_str(&text));
        a.addButtonWithTitle(&NSString::from_str(&button)).setKeyEquivalent(&NSString::from_str(""));
        let cancel = a.addButtonWithTitle(&NSString::from_str("Cancel"));
        cancel.setKeyEquivalent(&NSString::from_str("\r"));
        let esc = NSButton::new(mtm);
        esc.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        // SAFETY: Cancel outlives the alert's views (the alert keeps both); performClick: takes a sender.
        unsafe {
            esc.setTarget(Some(&cancel));
            esc.setAction(Some(objc2::sel!(performClick:)));
        }
        a.setAccessoryView(Some(&esc));
        if let Some(c) = &check {
            a.setShowsSuppressionButton(true);
            if let Some(b) = a.suppressionButton() {
                b.setTitle(&NSString::from_str(c));
                // SAFETY: NSButton's `setState:` takes an NSInteger (off is 0).
                let _: () = unsafe { objc2::msg_send![&*b, setState: 0isize] };
            }
        }
        // The checkbox, not the alert: the alert keeps this block, so holding it here would be a cycle.
        let boxed = check.as_ref().and_then(|_| a.suppressionButton());
        let done = block2::RcBlock::new(move |r: objc2_app_kit::NSModalResponse| {
            SHEET.with(|s| {
                let mut s = s.borrow_mut();
                if s.as_ref().is_some_and(|(k, _)| *k == n) {
                    *s = None;
                }
            });
            let on = boxed.as_ref().is_some_and(|b| {
                // SAFETY: NSButton's `state` is an NSInteger (NSControlStateValueOn is 1).
                let v: isize = unsafe { objc2::msg_send![&**b, state] };
                v == 1
            });
            let _ = tx.send((r == objc2_app_kit::NSAlertFirstButtonReturn, on));
        });
        a.beginSheetModalForWindow_completionHandler(window, Some(&done));
        SHEET.with(|s| *s.borrow_mut() = Some((n, a)));
    });
}

/// End sheet `n` if it is still up (it answers Cancel, which nobody hears any more). Any thread.
fn end_sheet(app: &AppHandle, n: u64) {
    #[cfg(feature = "selftest")]
    {
        let _ = (app, n);
        test::ENDED.fetch_add(1, Ordering::SeqCst);
    }
    #[cfg(not(feature = "selftest"))]
    let _ = app.run_on_main_thread(move || {
        let Some((_, a)) = SHEET.with(|s| s.borrow_mut().take_if(|(k, _)| *k == n)) else { return };
        let sheet = a.window();
        if let Some(parent) = sheet.sheetParent() {
            parent.endSheet_returnCode(&sheet, objc2_app_kit::NSModalResponseCancel);
        }
    });
}

// ---- selftest seams (never in a normal build) ----

#[cfg(feature = "selftest")]
pub mod test {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;
    /// The program started as Chrome (the selftest's fake), or None for the real one.
    pub static CHROME: Mutex<Option<PathBuf>> = Mutex::new(None);
    /// Real Chrome runs headless in the selftest (no window, no focus taken).
    pub static HEADLESS: AtomicBool = AtomicBool::new(false);
    /// A shorter wait than 10 minutes (0: the real one).
    pub static LIMIT_MS: AtomicU64 = AtomicU64::new(0);
    /// Answers to the questions in order: Some(true) the button, Some(false) Cancel, None no answer.
    /// An empty queue answers Cancel.
    pub static ANSWERS: Mutex<VecDeque<Option<bool>>> = Mutex::new(VecDeque::new());
    /// The checkbox as Ali leaves it (off, as the sheet starts, unless a line turns it on).
    pub static CHECK: AtomicBool = AtomicBool::new(false);
    /// Wait this long before giving an answer (a real page needs time to load).
    pub static ANSWER_AFTER_MS: AtomicU64 = AtomicU64::new(0);
    /// The questions ("text | checkbox words") and messages shown, in order.
    pub static SHOWN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// "clear" and "set", in the order they happened.
    pub static EVENTS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    /// How many questions were closed by Iron (time limit or Chrome gone).
    pub static ENDED: AtomicUsize = AtomicUsize::new(0);
    pub static LAST_PROFILE: Mutex<Option<PathBuf>> = Mutex::new(None);
    pub static LAST_PID: AtomicU64 = AtomicU64::new(0);
    /// Hold a stop right after it took the run out of LIVE (under LIFE); STOP_HELD says it got there.
    pub static HOLD_STOP: AtomicBool = AtomicBool::new(false);
    pub static STOP_HELD: AtomicBool = AtomicBool::new(false);
    /// Controls: keep the profile folder after a stop; copy every domain; the first build's
    /// key-wide rule instead of the host rule; no registrable-domain check; quit without LIFE (it
    /// does not wait); no Browser.close; ignore the clear-first checkbox. IRON_PASSKEY_CONTROL=
    /// hostrule|samesite|quitwait|noclose|noclear turns one on for the whole group.
    pub static KEEP_PROFILE: AtomicBool = AtomicBool::new(false);
    pub static NO_FILTER: AtomicBool = AtomicBool::new(false);
    pub static NO_HOST_RULE: AtomicBool = AtomicBool::new(false);
    pub static NO_SAME_SITE: AtomicBool = AtomicBool::new(false);
    pub static NO_QUIT_WAIT: AtomicBool = AtomicBool::new(false);
    pub static NO_CLOSE: AtomicBool = AtomicBool::new(false);
    pub static NO_CLEAR_BOX: AtomicBool = AtomicBool::new(false);
    /// More controls: skip a bad record instead of refusing (nostrict); remove every cookie under
    /// the key, siblings too (wideclear); no retry of failed deletes at quit (nopending).
    pub static NO_STRICT: AtomicBool = AtomicBool::new(false);
    pub static WIDE_CLEAR: AtomicBool = AtomicBool::new(false);
    pub static NO_PENDING: AtomicBool = AtomicBool::new(false);
    /// The next profile delete fails (as a PermissionDenied would).
    pub static FAIL_REMOVE: AtomicBool = AtomicBool::new(false);

    /// The question, answered from ANSWERS. A "no answer" keeps its sender (returned) until the wait ends.
    pub(super) fn show(text: &str, check: Option<&str>, tx: Sender<(bool, bool)>) -> Option<Sender<(bool, bool)>> {
        guard(&SHOWN).push(format!("{text} | {}", check.unwrap_or("")));
        let checked = check.is_some() && CHECK.load(Ordering::SeqCst) && !NO_CLEAR_BOX.load(Ordering::SeqCst);
        let a = guard(&ANSWERS).pop_front().unwrap_or(Some(false));
        match a {
            Some(yes) => {
                let ms = ANSWER_AFTER_MS.load(Ordering::SeqCst);
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(ms));
                    let _ = tx.send((yes, checked));
                });
                None
            }
            None => Some(tx),
        }
    }

    /// Put every seam back (the group's IRON_PASSKEY_CONTROL stays on).
    pub fn reset() {
        *guard(&CHROME) = None;
        HEADLESS.store(false, Ordering::SeqCst);
        LIMIT_MS.store(0, Ordering::SeqCst);
        guard(&ANSWERS).clear();
        CHECK.store(false, Ordering::SeqCst);
        ANSWER_AFTER_MS.store(0, Ordering::SeqCst);
        guard(&SHOWN).clear();
        guard(&EVENTS).clear();
        ENDED.store(0, Ordering::SeqCst);
        *guard(&LAST_PROFILE) = None;
        LAST_PID.store(0, Ordering::SeqCst);
        HOLD_STOP.store(false, Ordering::SeqCst);
        STOP_HELD.store(false, Ordering::SeqCst);
        QUIT.store(false, Ordering::SeqCst);
        KEEP_PROFILE.store(false, Ordering::SeqCst);
        NO_FILTER.store(false, Ordering::SeqCst);
        let c = std::env::var("IRON_PASSKEY_CONTROL").unwrap_or_default();
        NO_HOST_RULE.store(c == "hostrule", Ordering::SeqCst);
        NO_SAME_SITE.store(c == "samesite", Ordering::SeqCst);
        NO_QUIT_WAIT.store(c == "quitwait", Ordering::SeqCst);
        NO_CLOSE.store(c == "noclose", Ordering::SeqCst);
        NO_CLEAR_BOX.store(c == "noclear", Ordering::SeqCst);
        NO_STRICT.store(c == "nostrict", Ordering::SeqCst);
        WIDE_CLEAR.store(c == "wideclear", Ordering::SeqCst);
        NO_PENDING.store(c == "nopending", Ordering::SeqCst);
        FAIL_REMOVE.store(false, Ordering::SeqCst);
        guard(&PENDING).clear();
    }

    /// A stop of whatever run is live, as Done or Cancel does it.
    pub fn stop_any() {
        super::stop(None);
    }

    /// The launch sweep on `data`, as init runs it.
    pub fn sweep_now(data: &Path) {
        let _l = guard(&LIFE);
        super::sweep(&chrome_path(), data);
    }

    pub fn pending() -> usize {
        guard(&PENDING).len()
    }

    pub fn folder_name(name: &str) -> bool {
        ours_name(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(u: &str) -> Result<(String, String), &'static str> {
        site_of(&Url::parse(u).unwrap())
    }

    #[test]
    fn the_site_is_the_registrable_domain_on_https() {
        let ok = |h: &str, k: &str| Ok((h.to_string(), k.to_string()));
        assert_eq!(site("https://www.github.com/login"), ok("www.github.com", "github.com"));
        assert_eq!(site("https://a.b.example.co.uk/"), ok("a.b.example.co.uk", "example.co.uk"));
        assert_eq!(site("https://accounts.google.com/"), ok("accounts.google.com", "google.com"));
        assert_eq!(site("https://93.184.216.34/"), ok("93.184.216.34", "93.184.216.34"));
        // A site on a public suffix host is its own site, not the suffix.
        assert_eq!(site("https://ali.github.io/x").map(|s| s.1), Ok("ali.github.io".into()));
        assert_eq!(site("https://x.s3.amazonaws.com/").map(|s| s.1), Ok("x.s3.amazonaws.com".into()));
        // Refused, each with its own words.
        for (no, why) in [
            ("http://www.github.com/", NOT_HTTPS),
            ("https://u:p@www.github.com/", USER_IN_ADDRESS),
            ("https://u@www.github.com/", USER_IN_ADDRESS),
            ("https://github.io/", SHARED),
            ("https://co.uk/", SHARED),
            ("https://s3.amazonaws.com/", SHARED),
            ("https://localhost/", LOCAL),
            ("https://app.localhost/", LOCAL),
            ("https://intranet/", LOCAL),
            ("https://[::1]/", BAD_HOST),
            ("file:///etc/hosts", NO_PAGE),
            ("data:text/html,x", NO_PAGE),
            ("about:blank", NO_PAGE),
        ] {
            assert_eq!(site(no), Err(why), "{no}");
        }
    }

    #[test]
    fn only_cookies_the_signin_host_gets_from_its_own_site() {
        let (h, k) = ("login.example.co.uk", "example.co.uk");
        for yes in ["login.example.co.uk", "LOGIN.example.co.uk", ".login.example.co.uk", ".example.co.uk"] {
            assert!(for_site(h, k, yes), "{yes}");
        }
        // Siblings (host-only or domain), the apex host-only cookie, suffixes and other sites.
        for no in [
            "mail.example.co.uk", ".mail.example.co.uk", "example.co.uk", "a.login.example.co.uk", ".a.login.example.co.uk",
            "co.uk", ".co.uk", "notexample.co.uk", ".notexample.co.uk", "example.co.uk.evil.com", "other.co.uk", "uk", "", ".", "example.com",
        ] {
            assert!(!for_site(h, k, no), "{no}");
        }
        // A nested public suffix is a boundary both ways (s3.amazonaws.com is on the list).
        let (h, k) = ("x.s3.amazonaws.com", "x.s3.amazonaws.com");
        assert!(for_site(h, k, "x.s3.amazonaws.com") && for_site(h, k, ".x.s3.amazonaws.com"));
        for no in [".amazonaws.com", "amazonaws.com", ".s3.amazonaws.com", "s3.amazonaws.com", "y.s3.amazonaws.com", ".y.s3.amazonaws.com"] {
            assert!(!for_site(h, k, no), "{no}");
        }
        let (h, k) = ("www.amazonaws.com", "amazonaws.com");
        assert!(for_site(h, k, ".amazonaws.com") && for_site(h, k, "www.amazonaws.com"));
        for no in ["victim.s3.amazonaws.com", ".victim.s3.amazonaws.com", ".s3.amazonaws.com"] {
            assert!(!for_site(h, k, no), "{no}");
        }
        // An IPv4 site: that exact address only.
        let ip = "93.184.216.34";
        assert!(for_site(ip, ip, ip));
        for no in ["1.93.184.216.34", ".93.184.216.34", "184.216.34", ".216.34"] {
            assert!(!for_site(ip, ip, no), "{no}");
        }
    }

    fn ck(domain: &str, extra: Value) -> Value {
        let mut c = json!({"name": "sid", "value": "v", "domain": domain, "path": "/", "expires": 4_000_000_000.0, "size": 4, "httpOnly": true, "secure": true, "session": false, "sameSite": "Lax", "priority": "Medium", "sourceScheme": "Secure", "sourcePort": 443});
        if let (Some(o), Some(x)) = (c.as_object_mut(), extra.as_object()) {
            o.extend(x.clone());
        }
        c
    }

    #[test]
    fn pick_keeps_only_good_cookies_for_the_site() {
        let now = 1_800_000_000.0;
        let (h, k) = ("www.example.com", "example.com");
        let reply = json!({"cookies": [
            ck("www.example.com", json!({})),
            ck(".example.com", json!({"name": "dom", "sameSite": "Strict", "httpOnly": false})),
            ck(".www.example.com", json!({"name": "sess", "session": true, "expires": -1})),
            ck("example.com", json!({"name": "apex"})),
            ck("mail.example.com", json!({"name": "sibling"})),
            ck("other.com", json!({})),
            ck(".com", json!({})),
            ck("www.example.com", json!({"name": "part", "partitionKey": {"topLevelSite": "https://a.com", "hasCrossSiteAncestor": false}})),
            ck("www.example.com", json!({"name": "opaque", "partitionKeyOpaque": true})),
            ck("www.example.com", json!({"name": "old", "expires": 1_000.0})),
            // Bad, but not this sign-in's: ignored.
            ck("other.com", json!({"name": "noexp", "expires": null})),
            ck("mail.example.com", json!({"name": "semi", "value": "a;b"})),
        ]});
        let got = pick(h, k, &reply, now).unwrap();
        let names: Vec<_> = got.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["sid", "dom", "sess"]);
        assert_eq!((got[0].same_site, got[0].http_only, got[0].secure, got[0].expires), (1, true, true, Some(4_000_000_000.0)));
        assert_eq!((got[1].domain.as_str(), got[1].same_site, got[1].http_only), (".example.com", 2, false));
        assert_eq!(got[2].expires, None);
        // One bad record for this sign-in refuses the whole copy.
        for bad in [
            ck(".www.example.com", json!({"name": "noexp", "session": true, "expires": null})),
            ck("www.example.com", json!({"name": "semi", "value": "a;b"})),
            ck(".example.com", json!({"name": "ctl", "value": "a\nb"})),
            ck("www.example.com", json!({"name": "notype", "secure": "yes"})),
            ck("www.example.com", json!({"name": "long", "value": "x".repeat(crate::brave::MAX_NAME_VALUE)})),
            json!({"name": "missing"}),
        ] {
            let mut r = reply.clone();
            r["cookies"].as_array_mut().unwrap().push(bad.clone());
            assert_eq!(pick(h, k, &r, now).map(|v| v.len()), Err(PARTIAL), "{bad}");
        }
        assert!(pick(h, k, &json!({"nope": []}), now).is_err());
        let many = json!({"cookies": (0..=crate::borrow::MAX_COOKIES).map(|i| ck(h, json!({"name": format!("c{i}")}))).collect::<Vec<_>>()});
        assert!(pick(h, k, &many, now).is_err());
    }

    #[test]
    fn folder_names_are_exact() {
        assert!(ours_name("passkey-chrome-1") && ours_name("passkey-chrome-12345"));
        for no in ["passkey-chrome", "passkey-chrome-", "passkey-chrome-1a", "passkey-chromex-1", "apw-chrome-1", "passkey-chrome-../x", &format!("passkey-chrome-{}", "1".repeat(21))] {
            assert!(!ours_name(no), "{no}");
        }
    }

    #[test]
    fn chrome_gets_the_pipe_and_no_port() {
        let a = args(Path::new("/d/passkey-chrome-3"), &Url::parse("https://www.example.com/login?x=1").unwrap());
        assert!(a.contains(&"--remote-debugging-pipe".to_string()) && a.contains(&"--disable-updater-scheduler".to_string()));
        assert!(!a.iter().any(|x| x.starts_with("--remote-debugging-port") || x.starts_with("--headless")));
        assert_eq!(a[1], "--user-data-dir=/d/passkey-chrome-3");
        assert_eq!(a.last().map(String::as_str), Some("https://www.example.com/login?x=1"));
    }
}
