//! Save and update logins (Phase 6 step 2, Sec: passwords). Like Apple's iCloud Passwords extension,
//! with Iron's own question first.
//! 1. Iron's event monitor (mac.rs) marks every real Enter in a page and every real left press on a
//!    page, with the tab view it went to (Claude's tagged events are dropped before this). Nothing
//!    else runs there.
//! 2. field.js (Iron's private world, only on https pages that loaded while a helper is paired) reads
//!    the typed username and password in its first capture listener of that Enter (keydown) or press
//!    on a submit control (pointerdown), before any page handler can clear them (spike 14e), and
//!    posts them once. mac/channel.rs takes the frame and origin from WebKit (main frame, the tab's
//!    own origin) and hands the snapshot here.
//! 3. `snapshot`, main thread: kept only if the monitor marked that same kind of event on that same
//!    view within 1 s, the tab is Ali's active tab and allowed (tabs::fill_spot: not Claude's, not
//!    hidden, not a job's), the page is https, and a helper is paired. A page-made event is not
//!    trusted, so field.js never posts for it; a trusted event Iron's monitor did not see (Claude's,
//!    sent to its own tab's view) has no mark. Skipped when it is what Iron filled in that tab
//!    (salted hash). A username alone (two-step page 1) is kept for that tab and origin for 5 min.
//! 4. Held as a Secret per tab until Save, Not now, 120 s, tab close, lock, a helper change or a
//!    switch to another tab while its bar is up. A navigation is not a wipe: the bar shows after
//!    the submit's navigation settles (a commit within 10 s, then the load ends or 5 s pass). Then
//!    field.js looks once: the same origin still showing a password field is a failed login (no
//!    bar). No commit within 10 s: a page whose password field is gone (a single-page app's login)
//!    gets the bar; one that still shows it is wiped with no bar.
//! 5. The bar (the chrome's popover): "Save login for <host>?" or, when the paired helper already
//!    has that username for the host, "Update password for <name>?". Iron asks no Touch ID: Apple's
//!    helper shows its own dialog or Touch ID on every save (spike 14 live run, 28/11/26).
//! 6. Save: Apple's cmd 6 ACT 4 through the paired helper only (apw::save_paired, never a start or
//!    pairing), never with an empty username. No reply comes (normal); Apple's own dialog is the
//!    confirmation, so Iron says only "Sent to Passwords." (no read-back: it could hold the helper
//!    for a minute and stop it on a timeout).
//! No password or username is ever logged; Iron's copies are overwritten when dropped.
use crate::passwords::{self, Secret};
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSView};
use objc2_web_kit::WKWebView;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tauri::AppHandle;

/// A snapshot counts only this soon after the monitor's mark.
const MARK_AGE: Duration = Duration::from_secs(1);
/// A snapshot lives at most this long (bar or not).
const HOLD: Duration = Duration::from_secs(120);
/// The submit's navigation must commit within this, or the snapshot goes with no bar.
const NAV_WAIT: Duration = Duration::from_secs(10);
/// After the commit, the bar waits for the load to end, at most this long.
const SETTLE: Duration = Duration::from_secs(5);
/// A two-step login's page 1 username is kept this long.
const STEP1: Duration = Duration::from_secs(300);
/// What Iron filled is remembered this long (the submit after a fill can come much later).
const FILLED: Duration = Duration::from_secs(30 * 60);
/// The most entries of each kind (one per tab in practice).
const MAX_KEPT: usize = 16;

/// What the bar says once the login went to Apple's helper.
pub const SENT: &str = "Sent to Passwords.";
pub const SAVE_FAILED: &str = "Iron could not save this login.";

static APP: OnceLock<AppHandle> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(1);
/// Every bar emit is numbered (the chrome drops older ones); and the bar on screen now.
static SEQ: AtomicU64 = AtomicU64::new(0);
static SHOWN: AtomicU64 = AtomicU64::new(0);

/// Call once in setup.
pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A String overwritten when dropped (a username).
struct Wiped(String);

impl Drop for Wiped {
    fn drop(&mut self) {
        passwords::wipe_string(&mut self.0);
    }
}

// Parsed straight into the wiping type: a later field that fails drops (so wipes) this one too.
impl<'de> Deserialize<'de> for Wiped {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(Wiped)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum How {
    Enter,
    Press,
}

/// Where the username's value came from, as field.js saw it (fix round 1): the last trusted input
/// left it so (or only its case or outer spaces changed since), no trusted input ever reached the
/// field, or a script changed it after Ali typed.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Ut {
    Typed,
    None,
    Set,
}

/// field.js's snapshot. No Debug: nothing of it is ever printed. `pt`: every password field it used
/// still holds the value its last trusted input left (a script-set password is never offered).
pub struct Snap {
    how: How,
    user: Wiped,
    pw: Secret,
    lone: bool,
    pt: bool,
    ut: Ut,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    kind: String,
    how: String,
    user: Wiped,
    pw: Secret,
    lone: bool,
    pt: bool,
    ut: String,
}

/// field.js's "save" message: exactly {kind, how, user, pw, lone, pt, ut}, a username of at most
/// 512 bytes, a password of at most 4096; lone (a username alone) has no password, else one is
/// needed. The username and password parse straight into wiping holders, so every path wipes them.
pub(super) fn parse(text: &str) -> Option<Snap> {
    let r: Raw = serde_json::from_str(text).ok()?;
    let how = match r.how.as_str() {
        "enter" => Some(How::Enter),
        "press" => Some(How::Press),
        _ => None,
    };
    let ut = match r.ut.as_str() {
        "typed" => Some(Ut::Typed),
        "none" => Some(Ut::None),
        "set" => Some(Ut::Set),
        _ => None,
    };
    let (u, p) = (r.user.0.len(), r.pw.expose().len());
    let ok = r.kind == "save" && how.is_some() && ut.is_some() && u <= passwords::MAX_NAME && p <= passwords::MAX_SECRET && r.lone == (p == 0) && !(r.lone && u == 0);
    ok.then(|| Snap { how: how.unwrap_or(How::Enter), user: r.user, pw: r.pw, lone: r.lone, pt: r.pt, ut: ut.unwrap_or(Ut::Set) })
}

// ---- the monitor's marks (main thread, inside the monitor: store and return) ----

struct Mark {
    how: How,
    view: usize,
    at: Instant,
}

thread_local! {
    static MARK: RefCell<Option<Mark>> = const { RefCell::new(None) };
}

/// The WKWebView `v` is or sits in, as an address (only ever compared, never used).
pub(super) fn web_view_of(v: &NSView) -> Option<usize> {
    if v.downcast_ref::<WKWebView>().is_some() {
        return Some(v as *const NSView as usize);
    }
    // SAFETY: main thread; a plain property read.
    let mut up = unsafe { v.superview() };
    for _ in 0..16 {
        let x = up?;
        if x.downcast_ref::<WKWebView>().is_some() {
            return Some(Retained::as_ptr(&x) as usize);
        }
        // SAFETY: as above.
        up = unsafe { x.superview() };
    }
    None
}

fn mark(how: How, view: Option<usize>) {
    MARK.with(|m| *m.borrow_mut() = view.map(|view| Mark { how, view, at: Instant::now() }));
}

/// A key press Ali made (the monitor, untagged). Only Return or keypad Enter, not held down, with no
/// Command, Control or Option, aimed at a view that is (inside) a WKWebView.
pub fn key(e: &NSEvent) {
    // field.js only runs while a helper is paired: with none, nothing here can be used.
    if !super::names::on() {
        return;
    }
    let enter = matches!(e.keyCode(), 36 | 76) && !e.isARepeat() && !e.modifierFlags().intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control | NSEventModifierFlags::Option);
    if !enter {
        return;
    }
    let view = MainThreadMarker::new().and_then(|mtm| e.window(mtm)).and_then(|w| w.firstResponder()).and_then(|r| r.downcast_ref::<NSView>().and_then(web_view_of));
    mark(How::Enter, view);
}

/// A left press on a page (the monitor already knows it was not on Iron's own UI).
pub fn pressed(e: &NSEvent) {
    if !super::names::on() {
        return;
    }
    let view = MainThreadMarker::new().and_then(|mtm| e.window(mtm)).and_then(|w| w.contentView()).and_then(|c| c.hitTest(e.locationInWindow())).and_then(|h| web_view_of(&h));
    mark(How::Press, view);
}

// ---- what is kept ----

struct Pending {
    id: u64,
    tab: u32,
    label: String,
    /// The tab's committed address and origin at the snapshot (Iron's own, never the page's word).
    url: String,
    host: String,
    commits: u32,
    helper: u64,
    user: Wiped,
    pw: Secret,
    at: Instant,
    /// The commit after the submit, once seen.
    committed: Option<Instant>,
    /// The bar is on screen.
    shown: bool,
    update: bool,
}

struct Step1 {
    tab: u32,
    origin: String,
    user: Wiped,
    at: Instant,
}

struct Filled {
    tab: u32,
    origin: String,
    user: Wiped,
    hash: [u8; 32],
    at: Instant,
}

static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
static STEPS: Mutex<Vec<Step1>> = Mutex::new(Vec::new());
static FILLS: Mutex<Vec<Filled>> = Mutex::new(Vec::new());

/// A random salt made once per run, so a kept hash says nothing outside this process.
fn hash(pw: &str) -> [u8; 32] {
    static SALT: OnceLock<[u8; 32]> = OnceLock::new();
    let salt = SALT.get_or_init(|| {
        let mut b = [0u8; 32];
        // SAFETY: the buffer is valid for 32 bytes.
        unsafe { libc::arc4random_buf(b.as_mut_ptr().cast(), b.len()) };
        b
    });
    let mut h = Sha256::new();
    h.update(salt);
    h.update(pw.as_bytes());
    h.finalize().into()
}

/// Keep at most MAX_KEPT, dropping the oldest first.
fn push<T>(v: &mut Vec<T>, x: T) -> Option<T> {
    let old = (v.len() >= MAX_KEPT).then(|| v.remove(0));
    v.push(x);
    old
}

/// The fill put `pw` for `user` into tab `tab` on `origin` (mac/fill.rs, any thread): a submit of
/// exactly that asks nothing.
pub fn filled(tab: u32, origin: &str, user: &str, pw: &str) {
    let f = Filled { tab, origin: origin.to_string(), user: Wiped(user.to_string()), hash: hash(pw), at: Instant::now() };
    let mut g = lock(&FILLS);
    g.retain(|x| !(x.tab == tab && x.origin == origin));
    let _ = push(&mut g, f);
}

/// A page 1 username for tab `tab` on `origin`, kept 5 min (a name only, never a secret): typed and
/// submitted (step 2), or filled alone by Iron (the key button or field menu on a username-first
/// page). Page 2 uses it: the save's username, the key button's pick, the field menu's first name.
pub fn remember(tab: u32, origin: &str, user: &str) {
    let mut g = lock(&STEPS);
    g.retain(|x| x.at.elapsed() <= STEP1 && !(x.tab == tab && x.origin == origin));
    let _ = push(&mut g, Step1 { tab, origin: origin.to_string(), user: Wiped(user.to_string()), at: Instant::now() });
}

/// The kept page 1 username for exactly this tab and origin, if under 5 min old.
pub fn remembered(tab: u32, origin: &str) -> Option<String> {
    lock(&STEPS).iter().find(|x| x.tab == tab && x.origin == origin && x.at.elapsed() <= STEP1).map(|x| x.user.0.clone())
}

/// Iron itself put `user` into a field of tab `tab` on `origin` lately (a fill, or step 1b's
/// username-only fill).
fn iron_user(tab: u32, origin: &str, user: &str) -> bool {
    lock(&FILLS).iter().any(|f| f.tab == tab && f.origin == origin && f.at.elapsed() <= FILLED && f.user.0 == user)
}

fn is_filled(tab: u32, origin: &str, user: &str, pw: &str) -> bool {
    let h = hash(pw);
    lock(&FILLS).iter().any(|f| f.tab == tab && f.origin == origin && f.at.elapsed() <= FILLED && f.hash == h && (f.user.0 == user || user.is_empty()))
}

fn tab_of(label: &str) -> Option<u32> {
    label.strip_prefix("tab-")?.parse().ok()
}

fn refuse(why: &str) {
    #[cfg(feature = "selftest")]
    test::why(why);
    let _ = why; // never logged (one line per Enter would be noise)
}

/// field.js's snapshot for tab `label` (mac/channel.rs, main thread, after its frame, origin and
/// rate checks).
pub(super) fn snapshot(label: &str, s: Snap) {
    if let Err(why) = keep(label, s) {
        refuse(why);
    }
}

fn keep(label: &str, s: Snap) -> Result<(), &'static str> {
    let (view, _) = super::channel::view_of(label).ok_or("no-view")?;
    let me = Retained::as_ptr(&view) as usize;
    // Only a mark for this very view and kind is used up, so a stray message cannot spend Ali's.
    let real = MARK.with(|m| {
        let mut m = m.borrow_mut();
        let ok = m.as_ref().is_some_and(|k| k.how == s.how && k.view == me && k.at.elapsed() <= MARK_AGE);
        if ok {
            *m = None;
        }
        ok
    });
    if !real {
        return Err("no-real-event");
    }
    let app = APP.get().ok_or("no-app")?;
    let tab = tab_of(label).ok_or("no-tab")?;
    let spot = crate::tabs::fill_spot(app, tab, crate::claude::job_tab()).map_err(|_| "tab-excluded")?;
    let origin = passwords::origin(&spot.url).map_err(|_| "not-https")?;
    let helper = crate::mac::apw::paired_id().ok_or("not-paired")?;
    let o = origin.as_str().to_string();
    // Fix round 1: only what Ali typed (or Iron filled) is offered. A username no trusted input
    // reached counts only if Iron filled it; a script change after he typed never counts.
    if s.lone {
        if s.ut == Ut::Set || (s.ut == Ut::None && !iron_user(tab, &o, &s.user.0)) {
            return Err("script-set");
        }
        remember(tab, &o, &s.user.0);
        return Err("username-kept");
    }
    let Snap { mut user, pw, pt, ut, .. } = s;
    let carried = lock(&STEPS).iter().find(|x| x.tab == tab && x.origin == o && x.at.elapsed() <= STEP1).map(|x| Wiped(x.user.0.clone()));
    // Page 2 of a two-step login: the kept page 1 username wins over any name Ali did not type on
    // this page (a hidden or prefilled field the page set).
    let from_step1 = carried.is_some() && (user.0.is_empty() || ut != Ut::Typed);
    if from_step1 {
        if let Some(c) = carried {
            user = c;
        }
    }
    if is_filled(tab, &o, &user.0, pw.expose()) {
        return Err("filled-by-iron");
    }
    let user_ok = from_step1
        || match ut {
            Ut::Typed => true,
            Ut::None => user.0.is_empty() || iron_user(tab, &o, &user.0),
            Ut::Set => false,
        };
    if !pt || !user_ok {
        return Err("script-set");
    }
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let host = o.split_once("://").map_or("", |(_, r)| r).to_string();
    let p = Pending { id, tab, label: label.to_string(), url: spot.url, host, commits: spot.commits, helper, user, pw, at: Instant::now(), committed: None, shown: false, update: false };
    let (old, over) = {
        let mut g = lock(&PENDING);
        let old = g.iter().position(|x| x.tab == tab).map(|i| g.remove(i));
        (old, push(&mut g, p))
    };
    for x in [old, over].iter().flatten() {
        gone(app, x);
    }
    #[cfg(feature = "selftest")]
    test::KEPT.fetch_add(1, Ordering::SeqCst);
    super::names::later(poll_ms(), move || poll(id));
    Ok(())
}

// ---- the wait for the navigation, then the bar ----

fn hold() -> Duration {
    #[cfg(feature = "selftest")]
    if let ms @ 1.. = test::HOLD_MS.load(Ordering::SeqCst) {
        return Duration::from_millis(ms);
    }
    HOLD
}

fn poll_ms() -> u64 {
    250
}

/// What a poll found, worked out with no lock held.
enum Next {
    Again(u64),
    Drop(&'static str),
    /// Ask field.js whether the page still shows a password field (`spa`: no commit came).
    Look(bool),
}

/// Main thread, every 250 ms while snapshot `id` waits (1 s once its bar shows). One chain per
/// snapshot: a look or an ask takes it over and starts it again.
fn poll(id: u64) {
    let Some(app) = APP.get() else { return };
    let seen = lock(&PENDING).iter().find(|p| p.id == id).map(|p| (p.tab, p.label.clone(), p.commits, p.helper, p.at, p.committed, p.shown));
    let Some((tab, label, commits, helper, at, committed, shown)) = seen else { return };
    let mut first = committed;
    let next = if at.elapsed() > hold() {
        Next::Drop("timeout")
    } else {
        match crate::mac::apw::paired_now() {
            // LIVE held for a moment by another thread: not a change, look again.
            Err(()) => Next::Again(poll_ms()),
            Ok(h) if h != Some(helper) => Next::Drop("helper-changed"),
            // The bar belongs to its tab: a switch away while it is up counts as Not now.
            Ok(_) if shown => {
                if crate::tabs::active_id(app) == Some(tab) {
                    Next::Again(1000)
                } else {
                    Next::Drop("tab-changed")
                }
            }
            Ok(_) => match crate::tabs::fill_spot(app, tab, crate::claude::job_tab()) {
                Err(crate::tabs::FILL_CLAUDE) => Next::Drop("tab-excluded"),
                // Not the active tab right now, or between pages: wait (120 s at most).
                Err(_) => Next::Again(poll_ms()),
                Ok(s) if s.commits == commits => {
                    if at.elapsed() > NAV_WAIT {
                        Next::Look(true)
                    } else {
                        Next::Again(poll_ms())
                    }
                }
                Ok(_) => {
                    let since = *first.get_or_insert_with(Instant::now);
                    // SAFETY: main thread; a plain property read on a live view.
                    let loading = super::channel::view_of(&label).is_some_and(|(v, _)| unsafe { v.isLoading() });
                    if loading && since.elapsed() < SETTLE {
                        Next::Again(poll_ms())
                    } else {
                        Next::Look(false)
                    }
                }
            },
        }
    };
    match next {
        Next::Again(ms) => {
            if let Some(p) = lock(&PENDING).iter_mut().find(|p| p.id == id) {
                p.committed = first;
            }
            super::names::later(ms, move || poll(id));
        }
        Next::Drop(why) => {
            drop_id(app, id);
            refuse(why);
        }
        Next::Look(spa) => look(app, id, tab, &label, spa),
    }
}

/// field.js, once, on the page the submit led to: does it still show a password field? On the
/// login's own origin that is a failed login (a wrong password reloads the form): no bar, or an
/// Update would overwrite a good password with a typo. With no commit at all (`spa`) a page whose
/// password field is gone gets the bar. A page with no field.js shows none. Not the active tab, or
/// no answer (the page is changing): the poll goes on and looks again.
fn look(app: &AppHandle, id: u64, tab: u32, label: &str, spa: bool) {
    let Some((view, _)) = super::channel::view_of(label) else { return drop_id(app, id) };
    let js = "(function(){var f=window.__ironField;return f&&f.pw?f.pw():''})()";
    super::channel::eval(&view, js, 8, move |r| {
        let Some(app) = APP.get() else { return };
        let Some(origin) = lock(&PENDING).iter().find(|p| p.id == id).and_then(|p| passwords::origin(&p.url).ok()) else { return };
        let here = crate::tabs::fill_spot(app, tab, crate::claude::job_tab()).ok().and_then(|s| passwords::origin(&s.url).ok());
        match r {
            Ok(t) if t == "1" && (spa || here.as_ref() == Some(&origin)) => {
                drop_id(app, id);
                refuse(if spa { "no-navigation" } else { "still-login-form" });
            }
            Ok(_) if here.is_some() => ask(app, id, spa),
            _ => super::names::later(poll_ms(), move || poll(id)),
        }
    });
}

/// The wording, on its own thread (the helper call blocks): does the paired helper already have
/// this username for the host? No username (none on the page, none kept from page 1): the helper's
/// only name for the host, as an Update; with none or several, no bar (cmd 6 never goes nameless).
/// `spa` (no commit, only the password field gone): no real success signal, so only a new login is
/// offered; an Update there could overwrite a good password with a failed try (fix round 3).
fn ask(app: &AppHandle, id: u64, spa: bool) {
    let job = lock(&PENDING).iter().find(|p| p.id == id).map(|p| (p.url.clone(), Wiped(p.user.0.clone()), p.helper));
    let Some((url, user, helper)) = job else { return };
    let a = app.clone();
    let spawned = std::thread::Builder::new().name("pw-save-ask".into()).spawn(move || {
        let found = {
            let names = crate::mac::apw::names_paired(&url, Some(helper), false).ok();
            let list = names.as_ref().map_or(&[][..], |(n, _)| n.list());
            match (user.0.is_empty(), list) {
                (false, l) => Some((None, l.iter().any(|x| *x == user.0))),
                (true, [only]) => Some((Some(Wiped(only.clone())), true)),
                (true, _) => None,
            }
        };
        drop(user);
        let b = a.clone();
        let why = match found {
            None => Some("no-username"),
            Some((_, true)) if spa => Some("no-success-signal"),
            _ => None,
        };
        let (Some((name, update)), None) = (found, why) else {
            let _ = a.run_on_main_thread(move || {
                drop_id(&b, id);
                refuse(why.unwrap_or("no-username"));
            });
            return;
        };
        if let Some(n) = name {
            if let Some(p) = lock(&PENDING).iter_mut().find(|p| p.id == id) {
                p.user = n;
            }
        }
        let _ = a.run_on_main_thread(move || show(&b, id, update));
    });
    if spawned.is_err() {
        drop_id(app, id);
    }
}

/// Main thread: the bar for snapshot `id`, if it is still kept, its helper still paired and its
/// tab still Ali's active one. SHOWN and the emit happen under the same lock as the flag, so a
/// clear or tab close racing this cannot leave a bar with nothing behind it. Busy, or another tab
/// active: the poll goes on and asks again once this tab is back.
fn show(app: &AppHandle, id: u64, update: bool) {
    let paired = crate::mac::apw::paired_now();
    let active = crate::tabs::active_id(app);
    {
        let mut g = lock(&PENDING);
        let Some(p) = g.iter_mut().find(|p| p.id == id) else { return };
        match paired {
            Ok(h) if h != Some(p.helper) => {
                drop(g);
                drop_id(app, id);
                return refuse("helper-changed");
            }
            Ok(_) if active == Some(p.tab) => {
                p.shown = true;
                p.update = update;
                // The username is shown cleaned, as the field menu and the picker show names.
                let bar = json!({"id": id, "tab": p.tab, "host": p.host, "update": update, "name": if update { crate::mac::fill::shown_name(&p.user.0) } else { String::new() }});
                SHOWN.store(id, Ordering::SeqCst);
                #[cfg(feature = "selftest")]
                test::bar(&bar);
                emit(app, bar);
            }
            _ => {}
        }
    }
    super::names::later(1000, move || poll(id));
}

fn emit(app: &AppHandle, bar: Value) {
    let seq = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    // The bar shows in the front window only; every other chrome gets null with the same number, so a bar
    // left in a window that is no longer in front closes.
    let key = crate::wins::key();
    for s in crate::ipc_guard::slots() {
        let save = if s == key { bar.clone() } else { Value::Null };
        crate::ipc_guard::emit_win(app, s, "pw-save", json!({"seq": seq, "save": save}));
    }
}

/// A kept snapshot went (it is dropped, so wiped, by the caller): its bar goes too.
fn gone(app: &AppHandle, p: &Pending) {
    if p.shown && SHOWN.compare_exchange(p.id, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
        #[cfg(feature = "selftest")]
        test::CLOSED.fetch_add(1, Ordering::SeqCst);
        emit(app, Value::Null);
    }
}

fn drop_id(app: &AppHandle, id: u64) {
    let p = {
        let mut g = lock(&PENDING);
        g.iter().position(|p| p.id == id).map(|i| g.remove(i))
    };
    if let Some(p) = p {
        gone(app, &p);
    }
}

fn note(app: &AppHandle, text: &str) {
    #[cfg(feature = "selftest")]
    test::NOTES.lock().unwrap_or_else(|e| e.into_inner()).push(text.to_string());
    crate::ipc_guard::emit_key(app, "pw-note", text);
}

// ---- Ali's answer ----

/// Save or Not now on bar `id` (the chrome's popover, through pw_save or pw_save_no). Only a bar
/// that is on screen can be answered, once. Not now wipes the snapshot; Save sends it on its own
/// thread and returns at once.
pub fn answer(app: &AppHandle, id: u64, yes: bool) -> Result<(), String> {
    let p = {
        let mut g = lock(&PENDING);
        let i = g.iter().position(|p| p.id == id && p.shown).ok_or("That question was closed.")?;
        g.remove(i)
    };
    gone(app, &p);
    if !yes {
        refuse("not-now");
        return Ok(());
    }
    let a = app.clone();
    std::thread::Builder::new()
        .name("pw-save".into())
        .spawn(move || save_now(&a, p))
        .map(|_| ())
        .map_err(|_| SAVE_FAILED.to_string())
}

/// The front window changed (wins.rs): the save bar on screen closes as its Not now would (the login
/// Iron held is wiped).
pub fn dismiss_shown(app: &AppHandle) {
    let id = SHOWN.load(Ordering::SeqCst);
    if id != 0 {
        let _ = answer(app, id, false);
    }
}

fn save_now(app: &AppHandle, p: Pending) {
    let Pending { url, helper, user, pw, .. } = p;
    if let Err(e) = crate::mac::apw::save_paired(&url, &user.0, pw, helper) {
        crate::crumbs::note("passwords", "save: not sent");
        return note(app, e);
    }
    crate::crumbs::note("passwords", "save: sent to Apple's helper");
    #[cfg(feature = "selftest")]
    test::SENT.fetch_add(1, Ordering::SeqCst);
    note(app, SENT);
}

// ---- forgetting ----

/// Tab `label` closed (mac/channel.rs): everything kept for it goes.
pub fn forget(label: &str) {
    let Some(tab) = tab_of(label) else { return };
    lock(&STEPS).retain(|x| x.tab != tab);
    lock(&FILLS).retain(|x| x.tab != tab);
    let p = {
        let mut g = lock(&PENDING);
        g.iter().position(|p| p.tab == tab).map(|i| g.remove(i))
    };
    if let (Some(p), Some(app)) = (p, APP.get()) {
        gone(app, &p);
    }
}

/// Every helper stop (lock, sleep, quit, a dead or failed helper, apw.rs): nothing kept outlives it.
pub fn clear() {
    lock(&STEPS).clear();
    lock(&FILLS).clear();
    let all = std::mem::take(&mut *lock(&PENDING));
    if let Some(app) = APP.get() {
        for p in &all {
            gone(app, p);
        }
    }
}

/// Selftest only: the bar, the counters and the reasons.
#[cfg(feature = "selftest")]
pub mod test {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// While set, a snapshot lives this many ms instead of 120 s.
    pub static HOLD_MS: AtomicU64 = AtomicU64::new(0);
    /// Bars taken off the screen (a null emit).
    pub static CLOSED: AtomicUsize = AtomicUsize::new(0);
    pub static KEPT: AtomicUsize = AtomicUsize::new(0);
    pub static SENT: AtomicUsize = AtomicUsize::new(0);
    pub static WHY: Mutex<Vec<String>> = Mutex::new(Vec::new());
    pub static NOTES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// Every bar shown: (id, host, update, name).
    pub static BARS: Mutex<Vec<(u64, String, bool, String)>> = Mutex::new(Vec::new());

    pub(super) fn why(w: &str) {
        let mut v = WHY.lock().unwrap_or_else(|e| e.into_inner());
        if v.len() > 200 {
            v.remove(0);
        }
        v.push(w.to_string());
    }

    pub(super) fn bar(b: &Value) {
        let s = |k: &str| b[k].as_str().unwrap_or("").to_string();
        BARS.lock().unwrap_or_else(|e| e.into_inner()).push((b["id"].as_u64().unwrap_or(0), s("host"), b["update"] == true, s("name")));
    }

    /// Snapshots kept now.
    pub fn pending() -> usize {
        lock(&PENDING).len()
    }

    /// Main thread: Return in tab `label`'s view. `monitor`: as Ali's own key (the view made first
    /// responder, as a click in it does, then Iron's real event monitor, then the view); else as
    /// Claude's events go (tagged, straight to the view, never through the monitor: mac/input.rs).
    /// Text typed at the tab's cursor one key at a time (key down and up to the view: trusted keydown,
    /// then the input, as Ali's keyboard makes them). insertText: alone would not count as typed.
    /// `n` presses of the Delete key (backward delete) in the tab, as real keys.
    pub fn delete_keys(label: &str, n: usize) -> bool {
        let Some((v, _)) = super::super::channel::view_of(label) else { return false };
        (0..n).all(|_| crate::mac::input::key(&v, "\u{7f}", 51).is_ok())
    }

    pub fn type_keys(label: &str, text: &str) -> bool {
        let Some((v, _)) = super::super::channel::view_of(label) else { return false };
        text.chars().all(|c| crate::mac::input::key(&v, c.encode_utf8(&mut [0; 4]), 0).is_ok())
    }

    pub fn enter(label: &str, monitor: bool) -> bool {
        use objc2_app_kit::{NSEventType, NSResponder};
        use objc2_foundation::{NSPoint, NSProcessInfo, NSString};
        let Some((view, _)) = super::super::channel::view_of(label) else { return false };
        if !monitor {
            return crate::mac::input::enter(&view).is_ok();
        }
        let Some(w) = view.window() else { return false };
        let r: &NSResponder = &view;
        w.makeFirstResponder(Some(r));
        let s = NSString::from_str("\r");
        for ty in [NSEventType::KeyDown, NSEventType::KeyUp] {
            let ts = NSProcessInfo::processInfo().systemUptime();
            let Some(e) = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(ty, NSPoint::new(0.0, 0.0), NSEventModifierFlags::empty(), ts, w.windowNumber(), None, &s, &s, false, 36) else { return false };
            if crate::mac::test_monitor(&e) {
                if ty == NSEventType::KeyDown {
                    view.keyDown(&e);
                } else {
                    view.keyUp(&e);
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(how: &str, user: &str, pw: &str, lone: bool) -> String {
        json!({"kind": "save", "how": how, "user": user, "pw": pw, "lone": lone, "pt": true, "ut": "typed"}).to_string()
    }

    #[test]
    fn the_save_message_is_strict() {
        let s = parse(&msg("enter", "ali", "pw-1", false)).expect("a good one");
        assert!(s.how == How::Enter && s.user.0 == "ali" && s.pw.expose() == "pw-1" && !s.lone);
        assert!(parse(&msg("press", "", "pw-1", false)).is_some_and(|s| s.how == How::Press && s.user.0.is_empty()));
        assert!(parse(&msg("enter", "ali", "", true)).is_some_and(|s| s.lone));
        let ut = |u: &str, pt: bool| parse(&json!({"kind": "save", "how": "enter", "user": "a", "pw": "p", "lone": false, "pt": pt, "ut": u}).to_string()).map(|s| (s.ut, s.pt));
        assert_eq!(ut("none", false), Some((Ut::None, false)));
        assert_eq!(ut("set", true), Some((Ut::Set, true)));
        assert_eq!(ut("typed ", true), None);
        for bad in [
            msg("click", "ali", "pw", false),
            msg("enter", "ali", "", false),
            msg("enter", "ali", "pw", true),
            msg("enter", "", "", true),
            msg("enter", &"a".repeat(513), "pw", false),
            msg("enter", "ali", &"p".repeat(4097), false),
            json!({"kind": "dead", "how": "enter", "user": "a", "pw": "p", "lone": false, "pt": true, "ut": "typed"}).to_string(),
            json!({"kind": "save", "how": "enter", "user": "a", "pw": "p", "lone": false, "pt": true, "ut": "typed", "x": 1}).to_string(),
            json!({"kind": "save", "how": "enter", "user": "a", "pw": "p", "pt": true, "ut": "typed"}).to_string(),
            json!({"kind": "save", "how": "enter", "user": 5, "pw": "p", "lone": false, "pt": true, "ut": "typed"}).to_string(),
            json!({"kind": "save", "how": "enter", "user": "a", "pw": "p", "lone": false, "pt": "yes", "ut": "typed"}).to_string(),
            json!({"kind": "save", "how": "enter", "user": "a", "pw": "p", "lone": false}).to_string(),
            "[]".into(),
            "".into(),
        ] {
            assert!(parse(&bad).is_none(), "{bad}");
        }
        // Exactly 512 and 4096 bytes fit (UTF-8 bytes, not characters).
        assert!(parse(&msg("enter", &"\u{e9}".repeat(256), &"p".repeat(4096), false)).is_some());
        assert!(parse(&msg("enter", &"\u{e9}".repeat(257), "p", false)).is_none());
    }

    /// The password parses before `lone` fails: an Err, and the parsed fields are the wiping types
    /// (a type check: this does not compile if Raw holds a plain String again).
    #[test]
    fn a_partly_parsed_snapshot_is_held_in_wiping_types() {
        let bad = r#"{"kind":"save","how":"enter","user":"ali","pw":"secret-9","lone":"no","pt":true,"ut":"typed"}"#;
        assert!(serde_json::from_str::<Raw>(bad).is_err());
        assert!(parse(bad).is_none());
        let good: Raw = serde_json::from_str(r#"{"kind":"save","how":"enter","user":"ali","pw":"secret-9","lone":false,"pt":true,"ut":"typed"}"#).expect("good");
        let (_, _): (&Wiped, &Secret) = (&good.user, &good.pw);
        assert!(good.user.0 == "ali" && good.pw.expose() == "secret-9");
    }

    #[test]
    fn a_fill_is_matched_by_hash_user_and_origin() {
        filled(9001, "https://a.example", "ali", "secret-1");
        assert!(is_filled(9001, "https://a.example", "ali", "secret-1"));
        assert!(is_filled(9001, "https://a.example", "", "secret-1"), "the username field was gone at the submit");
        assert!(!is_filled(9001, "https://a.example", "ali", "secret-2"), "a changed password asks");
        assert!(!is_filled(9001, "https://a.example", "bob", "secret-1"), "another username asks");
        assert!(!is_filled(9002, "https://a.example", "ali", "secret-1"), "another tab");
        assert!(!is_filled(9001, "https://b.example", "ali", "secret-1"), "another origin");
        assert_ne!(hash("x"), hash("y"));
        assert!(iron_user(9001, "https://a.example", "ali") && !iron_user(9001, "https://a.example", "bob") && !iron_user(9002, "https://a.example", "ali"));
        lock(&FILLS).retain(|f| f.tab != 9001);
        remember(9001, "https://a.example", "ali");
        assert_eq!(remembered(9001, "https://a.example").as_deref(), Some("ali"));
        assert_eq!(remembered(9001, "https://a.example:8443"), None, "another origin (port)");
        assert_eq!(remembered(9002, "https://a.example"), None, "another tab");
        lock(&STEPS).retain(|x| x.tab != 9001);
    }

    #[test]
    fn labels_name_tabs() {
        assert_eq!(tab_of("tab-3"), Some(3));
        assert_eq!(tab_of("chrome"), None);
    }
}
