//! Password fill (Phase 5 step 4, Sec). Ali's click on "Fill Password" (in the key menu or the Edit
//! menu: native menu items with no shortcut, which no page, chrome script or Claude event can press;
//! other Mac apps with Accessibility access can, so Touch ID is the real gate: Apple's or Iron's,
//! exactly one per fill) starts one fill for the tab he is looking at, on a thread of its own:
//! 1. Record the tab on the main thread: its id, that it is the active tab, not Claude's (agent
//!    group, sidebar job, running answer) and not a hidden page, its committed address and commit
//!    count (tabs::fill_spot), and the bridge's navigation number. Only an https origin goes on.
//! 2. Check it all again, then ask for the usernames of that exact origin (Apple's names-only ghost
//!    search, no Touch ID; this may start and pair the helper). Check again. Several: the chrome's
//!    picker (names cleaned; it answers an index), checked again every 200 ms while it is open.
//! 3. Touch ID: if Apple's names reply said RequiresUserAuthenticationToFill (a literal true),
//!    Apple's helper asks at the password request and Iron asks nothing. Otherwise (false, missing,
//!    odd) Iron asks Touch ID with the bare host before any password request; no or unavailable
//!    ends the fill there. Check again.
//! 4. The one password, then check again. If Apple said it asks but the password came back in
//!    under 700 ms (too fast for a person to answer its sheet), Iron asks Touch ID before filling.
//! 5. On the main thread, in one turn: the navigation number, the last check and the seal (one step
//!    under the tab lock), then the fill script (fill.js) in Iron's private world, main frame only.
//!    Every main-thread step here is cancelled by its wait's timeout if it has not started (`Turn`),
//!    so a step stuck behind a busy main thread can never fill after Iron said it failed.
//!
//! The field menu (Phase 6 step 1, mac/names.rs) starts the same fill with a `Pinned` pick: the
//! page must still be the one the menu was shown on, the names come again from the same paired
//! helper (never a start or pairing), the pick must be among them (no picker), and fill.js writes
//! only into the fields pinned at the click, after field.js's pin check. A lone username field
//! (step 1b, `user_only`) gets the username only: no Touch ID, no password request, the same
//! checks and seal otherwise.
//!
//! Any change: "The page changed. Nothing was filled." Iron's copies are overwritten after.
//! That one Touch ID is Ali's consent for this one fill (never both: Iron's only doubled Apple's).
//! It does not protect the saved passwords: a program running as Ali could ask the paired helper
//! (DECISIONS, Phase 5 step 4 and the one-prompt row).
use crate::passwords::{self, CHANGED};
use crate::tabs::{self, FillSpot};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

const FILL_JS: &str = include_str!("fill.js");
/// How long the picker stays open, and how often it looks at the tab meanwhile.
const PICK_LIMIT: Duration = Duration::from_secs(120);
const PICK_LOOK: Duration = Duration::from_millis(200);
/// How long the fill script may take to answer.
const FILL_WAIT: Duration = Duration::from_secs(5);
/// After FILL_WAIT, how much longer Iron waits for a step that had already started.
const STARTED_WAIT: Duration = Duration::from_secs(30);
/// A password reply faster than this after Apple said it asks Touch ID: no person answered Apple's
/// sheet, so Iron asks its own before filling.
const APPLE_SHEET_MIN: Duration = Duration::from_millis(700);
/// The longest username the picker shows (characters).
const NAME_SHOWN: usize = 64;

// Iron's sentences (the chrome shows them in a quiet bar).
pub const DENIED: &str = "Touch ID did not pass. Nothing was filled.";
pub const UNDER_WAY: &str = "A fill is already under way.";
pub const NO_PICK: &str = "No login was picked. Nothing was filled.";
pub const NO_FIELD: &str = "Iron found no password field on this page.";
pub const MANY: &str = "Click the password field, then try again.";
pub const FAILED: &str = "Iron could not fill this page.";
pub const UNSURE: &str = "Iron could not tell if the fill worked. Check the page.";

/// One fill at a time.
static FILLING: AtomicBool = AtomicBool::new(false);

/// Clears FILLING when the fill thread ends, a panic too.
struct Busy;

impl Drop for Busy {
    fn drop(&mut self) {
        FILLING.store(false, Ordering::SeqCst);
    }
}

/// What the click recorded.
struct Rec {
    spot: FillSpot,
    /// The bridge's navigation number for the page (mac/channel.rs).
    nav: u64,
    origin: passwords::Origin,
    /// The origin without its scheme, as the key menu and the picker show it.
    shown: String,
}

/// A pick in the field menu (Phase 6 step 1, mac/names.rs): everything the menu was shown for.
/// The fill re-reads the names from the same paired helper, checks the pick is among them, skips
/// the picker, and writes only into the fields pinned at the click (fill.js, `pin`).
pub struct Pinned {
    pub tab: u32,
    pub origin: String,
    /// The bridge's navigation number and the tab's commit count at the click.
    pub nav: u64,
    pub commits: u32,
    /// The helper (its id) that gave the names the menu showed.
    pub helper: u64,
    /// The private world's id of the pinned field (field.js).
    pub pin: String,
    /// A lone username field (step 1b): fill the username only, with no Touch ID and no password.
    pub user_only: bool,
    /// The picked username, overwritten when this is dropped.
    pub user: String,
}

impl Drop for Pinned {
    fn drop(&mut self) {
        passwords::wipe_string(&mut self.user);
    }
}

/// A menu click asked for a fill: `tab` and `origin` are what the key menu showed (None: the Edit
/// menu, for the active tab). Never blocks: the fill runs on its own thread, and any refusal goes
/// to the chrome as a note.
pub fn start(app: &AppHandle, tab: Option<u32>, origin: Option<String>) {
    start_with(app, tab, origin, None);
}

/// A pick in the field menu. Same as `start`, for the pinned field.
pub fn start_pinned(app: &AppHandle, p: Pinned) {
    let (tab, origin) = (p.tab, p.origin.clone());
    start_with(app, Some(tab), Some(origin), Some(p));
}

/// Phase 6 step 3: a pick of "Create Strong Password in Passwords" (mac/names.rs). Same one-fill-at-a-time
/// rule. Iron generates and fills nothing: after the page and pin checks it asks Apple's helper to
/// open the Passwords app's New Password sheet for this origin (apw::strong_paired). No Touch ID
/// (Apple's sheet handles it).
pub fn start_strong(app: &AppHandle, p: Pinned) {
    if FILLING.swap(true, Ordering::SeqCst) {
        return note(app, UNDER_WAY);
    }
    let a = app.clone();
    let spawned = std::thread::Builder::new().name("pw-strong".into()).spawn(move || {
        let _busy = Busy;
        match run_strong(&a, &p) {
            Ok(()) => crate::crumbs::note("passwords", "strong password: asked the Passwords app to open"),
            Err(e) => {
                crate::crumbs::note("passwords", "strong password: not opened");
                note(&a, e);
            }
        }
    });
    if spawned.is_err() {
        FILLING.store(false, Ordering::SeqCst);
        note(app, FAILED);
    }
}

fn run_strong(app: &AppHandle, p: &Pinned) -> Result<(), &'static str> {
    if objc2::MainThreadMarker::new().is_some() {
        return Err(FAILED);
    }
    let rec = record(app, Some(p.tab))?;
    if rec.origin.as_str() != p.origin || p.tab != rec.spot.id || p.nav != rec.nav || p.commits != rec.spot.commits {
        return Err(CHANGED);
    }
    pin_holds(app, &rec, p)?;
    same(app, &rec)?;
    // The pin is used up before the one request goes out.
    crate::mac::names::release(&format!("tab-{}", p.tab), &p.pin, false);
    // The URL is Iron's own verified origin for the tab, never anything the page said.
    crate::mac::apw::strong_paired(&rec.spot.url, p.helper)
}

/// Phase 6 step 4: a pick of "Verification code for <name>" in a code field's menu (mac/names.rs).
/// Same one-fill-at-a-time rule and checks as a pinned fill: the page and the pin still hold, the
/// pick is still among the paired helper's code names (cmd 16 again), then one Touch ID by Iron
/// only if Apple's list did not say a literal RequiresUserAuthenticationToFill true (and the 700 ms
/// guard after cmd 17), then cmd 17, then the code into the pinned field only. No Enter, no submit.
pub fn start_code(app: &AppHandle, p: Pinned) {
    if FILLING.swap(true, Ordering::SeqCst) {
        return note(app, UNDER_WAY);
    }
    note(app, "");
    let a = app.clone();
    let spawned = std::thread::Builder::new().name("pw-code".into()).spawn(move || {
        let _busy = Busy;
        match run_code(&a, &p) {
            Ok(_) => note(&a, ""),
            Err(e) => note(&a, e),
        }
    });
    if spawned.is_err() {
        FILLING.store(false, Ordering::SeqCst);
        note(app, FAILED);
    }
}

/// `start_code`'s work, blocking (the selftest calls it directly). Ok("filled:c").
pub fn run_code(app: &AppHandle, p: &Pinned) -> Result<&'static str, &'static str> {
    if objc2::MainThreadMarker::new().is_some() {
        return Err(FAILED);
    }
    let rec = record(app, Some(p.tab))?;
    if rec.origin.as_str() != p.origin || p.tab != rec.spot.id || p.nav != rec.nav || p.commits != rec.spot.commits {
        return Err(CHANGED);
    }
    pin_holds(app, &rec, p)?;
    same(app, &rec)?;
    let names = crate::mac::apw::codes_paired(&rec.spot.url, Some(p.helper), true)?.0;
    same(app, &rec)?;
    if !names.list().iter().any(|n| *n == p.user) {
        return Err(CHANGED);
    }
    if names.apple_asks() {
        crate::crumbs::note("passwords", "code: Apple asks Touch ID at the code");
    } else {
        crate::crumbs::note("passwords", "code: Iron asks Touch ID (Apple will not)");
        iron_asks_with(app, &rec, Some(&p.origin), crate::mac::auth::touch_id_code)?;
    }
    same(app, &rec)?;
    let asked = Instant::now();
    let code = crate::mac::apw::code_paired(&rec.spot.url, &p.user, p.helper)?;
    if names.apple_asks() && asked.elapsed() < APPLE_SHEET_MIN {
        crate::crumbs::note("passwords", "code: Apple's code came too fast for its sheet, Iron asks Touch ID");
        iron_asks_with(app, &rec, Some(&p.origin), crate::mac::auth::touch_id_code)?;
    }
    same(app, &rec)?;
    // parse_code checked it already; fill.js checks it again right before the write.
    if !passwords::code_ok(code.expose()) {
        return Err(FAILED);
    }
    let js = Wiped(code_script(&rec.origin, code.expose(), &p.pin));
    drop(code); // wipes itself; the script holds the only copy left in Iron
    let r = fill_now(app, &rec, js);
    tabs::sealed_now(app);
    r
}

fn start_with(app: &AppHandle, tab: Option<u32>, origin: Option<String>, pin: Option<Pinned>) {
    if FILLING.swap(true, Ordering::SeqCst) {
        return note(app, UNDER_WAY);
    }
    note(app, "");
    let a = app.clone();
    let spawned = std::thread::Builder::new().name("pw-fill".into()).spawn(move || {
        let _busy = Busy;
        match run_with(&a, tab, origin.as_deref(), pin.as_ref()) {
            Ok(_) => note(&a, ""),
            Err(e) => note(&a, e),
        }
    });
    if spawned.is_err() {
        FILLING.store(false, Ordering::SeqCst);
        note(app, FAILED);
    }
}

/// Tell the chrome how the fill went ("" clears the bar). Iron's own sentences only, never a value.
fn note(app: &AppHandle, text: &str) {
    if !text.is_empty() {
        eprintln!("passwords: fill: {text}");
    }
    let _ = app.emit_to(crate::ipc_guard::CHROME, "pw-note", text);
}

/// The whole fill, blocking. Ok carries the script's answer ("filled:1" or "filled:2"). Never call
/// it on the main thread (it waits for it). The selftest calls it directly.
#[cfg(feature = "selftest")]
pub fn run(app: &AppHandle, tab: Option<u32>, origin: Option<&str>) -> Result<&'static str, &'static str> {
    run_with(app, tab, origin, None)
}

/// `run`, or with `pin` the field menu's fill (see `Pinned`). The selftest calls it directly too.
pub fn run_with(app: &AppHandle, tab: Option<u32>, origin: Option<&str>, pin: Option<&Pinned>) -> Result<&'static str, &'static str> {
    if objc2::MainThreadMarker::new().is_some() {
        return Err(FAILED);
    }
    let rec = record(app, tab)?;
    if origin.is_some_and(|o| o != rec.origin.as_str()) {
        return Err(CHANGED);
    }
    // The page the menu was shown on: a navigation since the click fills nothing. And the pinned
    // field must still hold before any helper request or Touch ID (fill.js checks it again last).
    if let Some(p) = pin {
        if p.tab != rec.spot.id || p.nav != rec.nav || p.commits != rec.spot.commits {
            return Err(CHANGED);
        }
        pin_holds(app, &rec, p)?;
    }
    #[cfg(feature = "selftest")]
    test::hold(1);
    same(app, &rec)?;
    // The key button: what the page shows decides the fill, before any helper request or Touch ID
    // (29/11/26: a username-first page used to ask Touch ID, fetch the password, then fail).
    let page = match pin {
        None => Some(probe(app, &rec)?),
        Some(_) => None,
    };
    let names = match pin {
        // The same paired helper that gave the menu its names: never a new start or pairing.
        Some(p) => crate::mac::apw::names_paired(&rec.spot.url, Some(p.helper), true)?.0,
        None => crate::mac::apw::usernames(&rec.spot.url)?,
    };
    same(app, &rec)?;
    let i = match (pin, names.list().len()) {
        // The pick must still be one of Apple's names for this origin; no picker.
        (Some(p), _) => names.list().iter().position(|n| *n == p.user).ok_or(CHANGED)?,
        (None, 0) => {
            crate::crumbs::note("passwords", "fill: Apple sent no logins for this site");
            return Err(crate::mac::apw::NO_LOGIN);
        }
        // Page 2 of a username-first login: the name filled on page 1 (same tab, same origin), no picker.
        (None, _) if page == Some("pw") && let Some(k) = crate::mac::save::remembered(rec.spot.id, rec.origin.as_str()).and_then(|r| names.list().iter().position(|n| *n == r)) => k,
        (None, 1) => 0,
        (None, _) => pick(app, &rec, names.list())?,
    };
    // Page 1 of a username-first login (no password field shown yet): the username alone, as the
    // field menu's step 1b does. No Touch ID, no password request. The name is kept for page 2.
    if page == Some("user") {
        same(app, &rec)?;
        let name = &names.list()[i];
        crate::mac::save::filled(rec.spot.id, rec.origin.as_str(), name, "");
        let r = fill_now(app, &rec, Wiped(script(&rec.origin, name, None, None)));
        tabs::sealed_now(app);
        if r == Ok("filled:u") {
            crate::mac::save::remember(rec.spot.id, rec.origin.as_str(), name);
        }
        return r;
    }
    // Step 1b: a lone username field gets the username only. Nothing secret is asked for, so no
    // Touch ID (usernames show with none in the menu too) and no password request.
    if let Some(p) = pin.filter(|p| p.user_only) {
        same(app, &rec)?;
        // Step 2: a later submit may carry this username with no trusted input (mac/save.rs).
        crate::mac::save::filled(rec.spot.id, rec.origin.as_str(), &names.list()[i], "");
        let js = Wiped(script(&rec.origin, &names.list()[i], None, Some(&p.pin)));
        let r = fill_now(app, &rec, js);
        tabs::sealed_now(app);
        if r == Ok("filled:u") {
            crate::mac::save::remember(rec.spot.id, rec.origin.as_str(), &names.list()[i]);
        }
        return r;
    }
    if names.apple_asks() {
        crate::crumbs::note("passwords", "fill: Apple asks Touch ID at the password");
    } else {
        // Apple's helper will not ask (its setting is off, or its reply did not say): Iron asks, before
        // any password request, so a fill never goes without Ali's consent.
        crate::crumbs::note("passwords", "fill: Iron asks Touch ID (Apple will not)");
        iron_asks(app, &rec, origin)?;
    }
    #[cfg(feature = "selftest")]
    test::hold(2);
    same(app, &rec)?;
    let user = &names.list()[i];
    let asked = Instant::now();
    let secret = match pin {
        Some(p) => crate::mac::apw::password_paired(&rec.spot.url, user, p.helper)?,
        None => crate::mac::apw::password(&rec.spot.url, user)?,
    };
    if names.apple_asks() {
        if asked.elapsed() < APPLE_SHEET_MIN {
            // Too fast for a person to answer Apple's sheet, so it likely never showed. Fail closed:
            // Iron asks before anything is filled; a no drops `secret`, which wipes itself.
            crate::crumbs::note("passwords", "fill: Apple's password came too fast for its sheet, Iron asks Touch ID");
            iron_asks(app, &rec, origin)?;
        } else {
            crate::crumbs::note("passwords", "fill: Apple's password came after its sheet had time to show");
        }
    }
    #[cfg(feature = "selftest")]
    test::hold(3);
    same(app, &rec)?;
    let js = Wiped(script(&rec.origin, user, Some(secret.expose()), pin.map(|p| p.pin.as_str())));
    // Phase 6 step 2: a submit of exactly what Iron fills asks nothing (mac/save.rs keeps a salted
    // hash only). Kept before the fill: the page may submit the moment the value lands.
    crate::mac::save::filled(rec.spot.id, rec.origin.as_str(), user, secret.expose());
    drop(secret); // wipes itself; the script holds the only copy left in Iron
    #[cfg(feature = "selftest")]
    test::hold(4);
    let r = fill_now(app, &rec, js);
    tabs::sealed_now(app);
    drop(names);
    r
}

/// Iron's own Touch ID, with the bare host. No or unavailable: their sentence, and the fill stops.
fn iron_asks(app: &AppHandle, rec: &Rec, origin: Option<&str>) -> Result<(), &'static str> {
    iron_asks_with(app, rec, origin, crate::mac::auth::touch_id)
}

/// `iron_asks` with the sheet's own words (`auth::touch_id_code` for a verification code).
fn iron_asks_with(app: &AppHandle, rec: &Rec, origin: Option<&str>, ask: fn(&str) -> Result<(), crate::mac::auth::AuthError>) -> Result<(), &'static str> {
    let host = bare_host(&rec.origin).ok_or(passwords::NOT_HTTPS)?;
    // The Touch ID sheet names the host only. The key menu already showed the port; from the Edit
    // menu the chrome shows the full origin first.
    if origin.is_none() && host != rec.shown {
        note(app, &format!("Filling on {}. Touch ID shows the host only.", rec.shown));
    }
    match ask(host) {
        Ok(()) => Ok(()),
        Err(crate::mac::auth::AuthError::Unavailable) => Err(crate::mac::auth::UNAVAILABLE),
        Err(_) => Err(DENIED),
    }
}

/// The host of an origin with no scheme or port, for the Touch ID sheet (mac/auth.rs checks it).
fn bare_host(o: &passwords::Origin) -> Option<&str> {
    let rest = o.as_str().split_once("://")?.1;
    Some(rest.split_once(':').map_or(rest, |(h, _)| h))
}

/// Step 1, on the main thread: the tab as `tabs::fill_spot` sees it, its bridge navigation number
/// and its origin. `tab` None means the active tab.
fn record(app: &AppHandle, tab: Option<u32>) -> Result<Rec, &'static str> {
    let (tx, rx) = mpsc::channel();
    let a = app.clone();
    let turn = Turn::queue(app, move || {
        let r = (|| -> Result<(FillSpot, u64), &'static str> {
            let id = tab.or_else(|| tabs::active_id(&a)).ok_or(tabs::FILL_NOT_HERE)?;
            let spot = tabs::fill_spot(&a, id, crate::claude::job_tab())?;
            let nav = crate::mac::channel::nav_of(&format!("tab-{id}")).ok_or(tabs::FILL_NOT_HERE)?;
            Ok((spot, nav))
        })();
        let _ = tx.send(r);
    })?;
    let (spot, nav) = turn.wait(&rx).map_err(|_| FAILED)??;
    let origin = passwords::origin(&spot.url)?;
    let shown = origin.as_str().split_once("://").map_or("", |(_, r)| r).to_string();
    Ok(Rec { spot, nav, origin, shown })
}

/// The field menu's pin still holds in the page (field.js, the same check fill.js makes last).
fn pin_holds(app: &AppHandle, rec: &Rec, p: &Pinned) -> Result<(), &'static str> {
    let (tx, rx) = mpsc::channel::<bool>();
    let (label, nav, id) = (format!("tab-{}", rec.spot.id), rec.nav, p.pin.clone());
    let turn = Turn::queue(app, move || {
        if !crate::mac::names::pin_holds(&label, nav, &id, tx.clone()) {
            let _ = tx.send(false);
        }
    })?;
    match turn.wait(&rx) {
        Ok(true) => Ok(()),
        _ => Err(CHANGED),
    }
}

/// The tab is still as recorded (from memory, off the main thread; the last look is in `fill_now`).
fn same(app: &AppHandle, rec: &Rec) -> Result<(), &'static str> {
    if tabs::fill_same(app, &rec.spot, crate::claude::job_tab()) {
        Ok(())
    } else {
        Err(CHANGED)
    }
}

/// A String overwritten when it is dropped (the script that holds the password).
struct Wiped(String);

impl Drop for Wiped {
    fn drop(&mut self) {
        passwords::wipe_string(&mut self.0);
    }
}

/// fill.js called with its four arguments as JSON, written straight into one buffer sized up front
/// (so no grown copy of the password is left behind). An empty username fills the password only.
/// `pin` (the field menu's pinned field, field.js): fill only the fields pinned at the click, after
/// the pin check; None: the focused or only password field, as before. `pass` None (null): the
/// pinned lone username field only (step 1b).
fn script(origin: &passwords::Origin, user: &str, pass: Option<&str>, pin: Option<&str>) -> String {
    let pin_len = pin.map_or(4, str::len);
    let mut s = String::with_capacity(FILL_JS.len() + 6 * (origin.as_str().len() + user.len() + pass.map_or(4, str::len) + pin_len) + 64);
    s.push_str(FILL_JS);
    s.push('(');
    let user = (!user.is_empty()).then_some(user);
    // SAFETY: serde_json writes only valid UTF-8 (JSON), so `s` stays a valid String.
    let ok = unsafe {
        let v = s.as_mut_vec();
        let mut ok = serde_json::to_writer(&mut *v, origin.as_str()).is_ok();
        v.push(b',');
        ok &= serde_json::to_writer(&mut *v, &user).is_ok();
        v.push(b',');
        ok &= serde_json::to_writer(&mut *v, &pass).is_ok();
        v.push(b',');
        ok &= serde_json::to_writer(&mut *v, &pin).is_ok();
        ok
    };
    if !ok {
        passwords::wipe_string(&mut s);
        return String::new();
    }
    s.push(')');
    s
}

/// fill.js for a verification code (step 4): `(origin, null, code, pin, true)`, built in one buffer
/// as `script` does.
fn code_script(origin: &passwords::Origin, code: &str, pin: &str) -> String {
    let mut s = script(origin, "", Some(code), Some(pin));
    if s.ends_with(')') {
        s.pop();
        s.push_str(",true)");
    }
    s
}

/// The key button, before any helper request: what the page shows (fill.js with no values, so
/// nothing is written and the tab is not sealed). Main thread, the recorded page only.
fn probe(app: &AppHandle, rec: &Rec) -> Result<&'static str, &'static str> {
    let js = script(&rec.origin, "", None, None);
    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    let (label, nav) = (format!("tab-{}", rec.spot.id), rec.nav);
    let turn = Turn::queue(app, move || {
        if !crate::mac::channel::fill(&label, nav, js, tx.clone()) {
            let _ = tx.send(Err("changed".into()));
        }
    })?;
    match turn.wait(&rx).as_ref().map(|r| r.as_ref().map(String::as_str).map_err(String::as_str)) {
        Ok(Ok("pw")) => Ok("pw"),
        Ok(Ok("pwu")) => Ok("pwu"),
        Ok(Ok("user")) => Ok("user"),
        Ok(Ok("nofield")) => Err(NO_FIELD),
        Ok(Ok("origin")) | Ok(Err("changed")) => Err(CHANGED),
        _ => Err(FAILED),
    }
}

/// Step 5, on the main thread in one turn: the page is still the recorded one (navigation number,
/// then the last check and the seal under the tab lock), then the script goes to WebKit. A tab whose
/// password reached WebKit stays sealed whatever the script answers.
fn fill_now(app: &AppHandle, rec: &Rec, js: Wiped) -> Result<&'static str, &'static str> {
    if js.0.is_empty() {
        return Err(FAILED);
    }
    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    let (a, spot, nav) = (app.clone(), rec.spot.clone(), rec.nav);
    let label = format!("tab-{}", spot.id);
    let turn = Turn::queue(app, move || {
        let mut js = js; // wiped when dropped, if it did not go to channel::fill (which wipes it)
        #[cfg(feature = "selftest")]
        test::hold(5);
        let go = crate::mac::channel::nav_of(&label) == Some(nav) && tabs::seal_if_same(&a, &spot, crate::claude::job_tab());
        if !(go && crate::mac::channel::fill(&label, nav, std::mem::take(&mut js.0), tx.clone())) {
            let _ = tx.send(Err("changed".into()));
        }
    })?;
    // A step cancelled before it started never sealed or filled: FAILED. One that started gives
    // its real answer; with none at all, Iron cannot say whether the script filled the page.
    match turn.wait(&rx).as_ref().map(|r| r.as_ref().map(String::as_str).map_err(String::as_str)) {
        Ok(Ok("filled:1")) => Ok("filled:1"),
        Ok(Ok("filled:2")) => Ok("filled:2"),
        Ok(Ok("filled:u")) => Ok("filled:u"),
        Ok(Ok("filled:c")) => Ok("filled:c"),
        Ok(Ok("origin" | "moved")) | Ok(Err("changed")) => Err(CHANGED),
        Ok(Ok("nofield")) => Err(NO_FIELD),
        Ok(Ok("many")) => Err(MANY),
        Err(Gone::Cancelled) => Err(FAILED),
        Ok(_) | Err(Gone::NoAnswer) => Err(UNSURE),
    }
}

/// Why a main-thread step gave no answer.
#[derive(Debug, PartialEq)]
enum Gone {
    /// The wait ran out before the step started; it will never run.
    Cancelled,
    /// The step ran, but no answer came even after STARTED_WAIT (or its reply was dropped).
    NoAnswer,
}

/// One main-thread step that a timed-out wait cancels. The rule for every main-thread wait in this
/// module: if the waiter gave up before the step started, the step never runs (its captured values,
/// such as the script, are dropped and wiped instead). A step that had started is waited for.
struct Turn(Arc<AtomicU8>);

const QUEUED: u8 = 0;
const RAN: u8 = 1;
const CANCELLED: u8 = 2;

impl Turn {
    fn queue(app: &AppHandle, f: impl FnOnce() + Send + 'static) -> Result<Turn, &'static str> {
        let state = Arc::new(AtomicU8::new(QUEUED));
        let s = state.clone();
        app.run_on_main_thread(move || {
            if s.compare_exchange(QUEUED, RAN, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                f();
            }
        })
        .map_err(|_| FAILED)?;
        Ok(Turn(state))
    }

    /// The step's answer. After FILL_WAIT a step not started yet is cancelled; one already running
    /// (or done) gets up to STARTED_WAIT more for its answer.
    fn wait<T>(&self, rx: &mpsc::Receiver<T>) -> Result<T, Gone> {
        match rx.recv_timeout(fill_wait()) {
            Ok(v) => Ok(v),
            Err(_) if self.0.compare_exchange(QUEUED, CANCELLED, Ordering::SeqCst, Ordering::SeqCst).is_ok() => Err(Gone::Cancelled),
            Err(_) => rx.recv_timeout(STARTED_WAIT).map_err(|_| Gone::NoAnswer),
        }
    }
}

fn fill_wait() -> Duration {
    #[cfg(feature = "selftest")]
    if let ms @ 1.. = test::FILL_MS.load(Ordering::SeqCst) {
        return Duration::from_millis(ms);
    }
    FILL_WAIT
}

// ---- the picker (several usernames for the origin) ----

struct Pick {
    id: u64,
    n: usize,
    /// Some(Some(i)): Ali picked name i. Some(None): Cancel.
    answer: Option<Option<usize>>,
}

static PICK: Mutex<Option<Pick>> = Mutex::new(None);
static PICK_CV: Condvar = Condvar::new();
static PICK_ID: AtomicU64 = AtomicU64::new(0);
static PICK_SEQ: AtomicU64 = AtomicU64::new(0);

fn picks() -> MutexGuard<'static, Option<Pick>> {
    PICK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A username as the picker shows it: invisible and bidi characters dropped, control characters
/// made spaces, cut to 64 characters (confirm.rs `clean`).
pub fn shown_name(name: &str) -> String {
    let s = crate::confirm::clean(name, NAME_SHOWN);
    if s.is_empty() {
        "(no username)".into()
    } else {
        s
    }
}

fn pick_limit() -> Duration {
    #[cfg(feature = "selftest")]
    if let ms @ 1.. = test::PICK_MS.load(Ordering::SeqCst) {
        return Duration::from_millis(ms);
    }
    PICK_LIMIT
}

/// Tell the chrome to show (or close, with null) the picker. Iron's copies of the names in the
/// message are overwritten once it is sent (Tauri's own serialized copy is not ours).
fn emit_pick(app: &AppHandle, pick: serde_json::Value) {
    let seq = PICK_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let mut m = serde_json::Map::new();
    m.insert("seq".into(), seq.into());
    m.insert("pick".into(), pick);
    let mut m = serde_json::Value::Object(m);
    let _ = app.emit_to(crate::ipc_guard::CHROME, "pw-pick", &m);
    passwords::wipe_value(&mut m);
}

/// Show the chrome's picker and wait for Ali's choice (an index into `names`). While it is open the
/// tab is checked every 200 ms: any change closes it with CHANGED. 120 s or Cancel: NO_PICK.
fn pick(app: &AppHandle, rec: &Rec, names: &[String]) -> Result<usize, &'static str> {
    let id = PICK_ID.fetch_add(1, Ordering::SeqCst) + 1;
    *picks() = Some(Pick { id, n: names.len(), answer: None });
    let shown: Vec<serde_json::Value> = names.iter().map(|n| serde_json::Value::String(shown_name(n))).collect();
    // Built by moving the names in (json! would copy them, and the copies would not be wiped).
    let mut p = serde_json::Map::new();
    p.insert("id".into(), id.into());
    p.insert("host".into(), rec.shown.clone().into());
    p.insert("names".into(), serde_json::Value::Array(shown));
    emit_pick(app, serde_json::Value::Object(p));
    let end = Instant::now() + pick_limit();
    let r = loop {
        {
            let g = picks();
            let state = g.as_ref().filter(|p| p.id == id).map(|p| p.answer);
            match state {
                Some(Some(Some(i))) => break Ok(i),
                Some(Some(None)) | None => break Err(NO_PICK),
                Some(None) => drop(PICK_CV.wait_timeout(g, PICK_LOOK)),
            }
        }
        // Outside the picker's lock (tabs and claude.rs take their own).
        if same(app, rec).is_err() {
            break Err(CHANGED);
        }
        if Instant::now() >= end {
            break Err(NO_PICK);
        }
    };
    let mut g = picks();
    if g.as_ref().is_some_and(|p| p.id == id) {
        *g = None;
    }
    drop(g);
    emit_pick(app, serde_json::Value::Null);
    r
}

/// The picker's answer from the chrome: name `index`, or None for Cancel. Only for the picker that
/// is open, once.
pub fn pick_answer(id: u64, index: Option<usize>) -> Result<(), String> {
    let mut g = picks();
    let p = g.as_mut().filter(|p| p.id == id && p.answer.is_none()).ok_or("That question is no longer open.")?;
    if index.is_some_and(|i| i >= p.n) {
        return Err("That login is not in the list.".into());
    }
    p.answer = Some(index);
    PICK_CV.notify_all();
    Ok(())
}

/// The open picker's id, if one waits (selftest).
#[cfg(feature = "selftest")]
pub fn pick_open() -> Option<u64> {
    picks().as_ref().filter(|p| p.answer.is_none()).map(|p| p.id)
}

/// Selftest only: hold the fill at a point (1: before the usernames, 2: right after Iron's own
/// Touch ID, before the password, 3: after it, before the fill) until released, so a test can
/// change the tab right there.
#[cfg(feature = "selftest")]
pub mod test {
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

    /// The code fill script for `origin` (selftest: fill.js's own digit check on a live pin).
    pub fn code_js(origin: &str, code: &str, pin: &str) -> Option<String> {
        Some(super::code_script(&crate::passwords::origin(origin).ok()?, code, pin))
    }
    pub static HOLD_AT: AtomicU8 = AtomicU8::new(0);
    pub static HELD: AtomicU8 = AtomicU8::new(0);
    pub static GO: AtomicBool = AtomicBool::new(false);
    pub static PICK_MS: AtomicU64 = AtomicU64::new(0);
    /// A shorter main-thread wait (ms) for the late-step line; 0: FILL_WAIT.
    pub static FILL_MS: AtomicU64 = AtomicU64::new(0);

    pub(super) fn hold(point: u8) {
        if HOLD_AT.load(Ordering::SeqCst) != point {
            return;
        }
        HELD.store(point, Ordering::SeqCst);
        let t = std::time::Instant::now();
        while !GO.swap(false, Ordering::SeqCst) && t.elapsed() < std::time::Duration::from_secs(20) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        HOLD_AT.store(0, Ordering::SeqCst);
        HELD.store(0, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_carries_the_three_values_as_json() {
        let o = passwords::origin("https://example.com/login").unwrap();
        let s = script(&o, "ali\"x", Some("p\u{2028}w\\'"), None);
        assert!(s.starts_with(FILL_JS));
        let args = &s[FILL_JS.len()..];
        assert_eq!(args, r#"("https://example.com","ali\"x","p w\\'",null)"#.replace(' ', "\u{2028}"));
        // No username: the password only.
        assert!(script(&o, "", Some("pw"), None).ends_with(r#"("https://example.com",null,"pw",null)"#));
        // The field menu's pin goes in as a JSON string.
        assert!(script(&o, "a", Some("pw"), Some("0123abcd")).ends_with(r#"("https://example.com","a","pw","0123abcd")"#));
        // A lone username field: no password at all (null).
        assert!(script(&o, "a", None, Some("0123abcd")).ends_with(r#"("https://example.com","a",null,"0123abcd")"#));
        // A verification code: no username, the code, the pin, and CODE true.
        let c = code_script(&o, "123456", "0123abcd");
        assert!(c.starts_with(FILL_JS) && c.ends_with(r#"("https://example.com",null,"123456","0123abcd",true)"#));
    }

    #[test]
    fn bare_host_drops_scheme_and_port() {
        let o = |s: &str| passwords::origin(s).unwrap();
        assert_eq!(bare_host(&o("https://example.com/")), Some("example.com"));
        assert_eq!(bare_host(&o("https://login.example.com:8443/x")), Some("login.example.com"));
        assert_eq!(bare_host(&o("https://xn--bcher-kva.example/")), Some("xn--bcher-kva.example"));
    }

    #[test]
    fn shown_names_are_plain() {
        assert_eq!(shown_name("ali@example.com"), "ali@example.com");
        assert_eq!(shown_name("ali\u{202E}moc"), "alimoc");
        assert_eq!(shown_name("a\u{0}b\nc"), "a b c");
        assert_eq!(shown_name("\u{200B}"), "(no username)");
        assert_eq!(shown_name(&"x".repeat(100)).chars().count(), NAME_SHOWN);
    }

    #[test]
    fn pick_answer_only_for_the_open_picker() {
        *picks() = Some(Pick { id: 7, n: 2, answer: None });
        assert!(pick_answer(6, Some(0)).is_err());
        assert!(pick_answer(7, Some(2)).is_err());
        assert!(pick_answer(7, Some(1)).is_ok());
        assert!(pick_answer(7, Some(0)).is_err(), "answered once");
        *picks() = None;
        assert!(pick_answer(7, None).is_err());
    }
}
