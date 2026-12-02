//! Names at the login field (Phase 6 step 1, Sec: password-adjacent gesture code). Rules measured
//! in spike 15 (docs/SPIKES.md section 15); mouse only (Tab is cut, DECISIONS 27/11/26).
//! 1. Iron's event monitor (mac.rs) tells this module about every real left press and release on a
//!    page and every key press, from the monitor itself (no work there: a few numbers are stored).
//! 2. Right after the monitor has handed the release on to WebKit (the main queue, never inside
//!    the monitor), memory-only checks: the tab Ali is looking at, not Claude's, hidden or a job's
//!    (tabs::fill_spot, the fill's own rules), an https page, and the press and the release both on
//!    this tab's view. Anything else: nothing runs. No paired helper: step 10, not step 3.
//! 3. field.js's `lookup` in Iron's private world (rules 1 to 7), then the native cross-check (rule
//!    8): the page's own clientX/Y of the press and the release equal the monitor's window points
//!    (1.5 px), both points are inside the field's box in window points, and no key came in.
//! 4. The usernames: from the per-tab cache (tab, origin, page, helper generation), or from the
//!    paired helper only (apw::names_paired: never starts or pairs one).
//! 5. Right before the menu: still the same click, under 3 s old, no key since the press, the same
//!    tab, page and helper, then field.js's strict pin check and the per-load limits (once per
//!    field, 3 menus per load). From the click on, field.js watches the pin (every DOM change,
//!    scroll, resize and frame) and one failed check ends it for good, so a change in the turn
//!    between that check and the menu (the page runs in its own process) still makes the pick fill
//!    nothing. A pin that dies once its menu check passed is reported by field.js ("dead",
//!    mac/channel.rs): a menu not yet shown is not shown, an open one closes (cancelTracking).
//! 6. A native menu (Iron's own NSMenu) at the field's bottom-left: the names (cleaned, at most
//!    10), then Lock Passwords. Item tags carry the menu's number, so an older menu's item does
//!    nothing. A pick goes to fill::start_pinned, which re-checks everything and fills only the pinned fields.
//!    A lone username field (step 1b, field.js kind "lone") fills the username only: no Touch ID,
//!    no password request. No name or password is ever logged.
//! 8. Step 3: on a new-password field (field.js `np`) whose helper's hello said it can open the
//!    Passwords app's New Password sheet (`apw::strong_cap`), the menu also has "Create Strong
//!    Password in Passwords", and shows even with no saved names. A pick goes to fill::start_strong
//!    (Apple's cmd 13 with Iron's own https origin). Iron makes and fills no password.
//! 9. Step 4: a verification code field (field.js kind "code": autocomplete one-time-code, or the
//!    heuristic there) asks the paired helper for its code names (apw::codes_paired, cmd 16; only
//!    if its hello said canFillOneTimeCodes), never cached. No entries: no menu, so macOS's own
//!    texted-code suggestion is left alone. Items read "Verification code for <name>"; a pick goes
//!    to fill::start_code. No code value is ever in this module.
//! 10. "Unlock Passwords" (02/12/26, Ali: "show me the accounts like Brave"; before it a click with
//!    no paired helper did nothing at all, and the helper is off most of the time). With no paired
//!    helper, a click on a page that has field.js (it loaded while a helper was paired) goes through
//!    steps 2, 3 and 5 as usual (lookup, pin, native check, field.js's strict final check with a 3
//!    minute pin life), and the menu has one item, "Unlock Passwords". No code field (its names need
//!    a paired helper). Its pick goes to fill::start_unlock with the click's tab, origin, page and
//!    pin: that fill checks them, starts and pairs the helper (the code bar), checks the page and
//!    the pin again, asks the names (the picker if several), then the pinned fill as for a name
//!    pick, so the password can only land in the field Ali clicked. A click never starts a helper.
//! 11. The light rule: whether the page has field.js is noted at each commit (`committed`, from the
//!    tab's controller, mac/blocker.rs). A page with none gets nothing at all on a click (no eval, so
//!    no private world is made), paired or not. It gets the menu after its next load.
//! field.js is only in page loads that start while a helper is paired (`on`, mac/blocker.rs).
use crate::passwords::{self, Names};
use objc2::rc::Retained;
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSEvent, NSMenu, NSMenuItem};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use objc2_web_kit::{WKUserScript, WKUserScriptInjectionTime, WKWebView};
use serde_json::Value;
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tauri::AppHandle;

const FIELD_JS: &str = include_str!("field.js");
/// Step 10's one item.
const UNLOCK: &str = "Unlock Passwords";
/// field.js's https guard. The selftest's fixture is http://127.0.0.1 (passwords::TEST_HTTP), so
/// its pages get the script with this test turned off.
const HTTPS_ONLY: &str = r#"location.protocol !== "https:""#;
/// field.js's lone-field rule and newsletter-word test, for the selftest's negative controls.
#[cfg(any(test, feature = "selftest"))]
const HINT_RULE: &str = "(old ? hint(e) : userish(e))";
#[cfg(any(test, feature = "selftest"))]
const NOT_RULE: &str = "if (NOT.test(near)) return false;";
/// field.js's single-use press record, for the selftest's negative control "gesturereplay".
#[cfg(any(test, feature = "selftest"))]
const CONSUME_RULE: &str = r#"if (r.why !== "wait-mouseup") S.down = S.up = null;"#;
/// The lookup waits for the page's mouseup at most this many times, 2 ms apart (spike 15).
const RETRIES: u32 = 25;
/// A menu later than this after the click is not shown (the names took too long).
const LATE: Duration = Duration::from_secs(3);
/// The most names the menu shows.
const MENU_NAMES: usize = 10;
/// The most cached name lists (one per tab, in practice only the active tab's).
const CACHE_MAX: usize = 8;
/// A never-shown window lays the page out shorter than its view, with the gap at the top (spike
/// 09: 32 pt). A shown window has none. A bigger gap means Iron does not know the layout: refuse.
const MAX_GAP: f64 = 40.0;
/// The page's click point and the monitor's point may differ this much (CSS px, spike 15 rule 8).
const POINT_SLACK: f64 = 1.5;
/// field.js's press may be at most this much older than the native press (ms; DOM time stamps are
/// coarsened to 1 ms). An older one is a stale record, not this click (fix round 2).
const AGE_SLACK: f64 = 25.0;

static APP: OnceLock<AppHandle> = OnceLock::new();
/// Every key press the monitor saw (Claude's own are never counted: the monitor drops them first).
static KEYS: AtomicU64 = AtomicU64::new(0);
/// One more at every left press on a page: a newer press makes an older click's work stale.
static PRESS: AtomicU64 = AtomicU64::new(0);
/// The latest menu's number (its item ids carry it).
static MENU_SEQ: AtomicU64 = AtomicU64::new(0);

/// The press and release the monitor saw, main thread only.
#[derive(Clone)]
struct Click {
    seq: u64,
    win: isize,
    down: NSPoint,
    up: Option<(NSPoint, Instant)>,
    /// KEYS at the press.
    keys: u64,
    /// The press's own NSEvent timestamp (seconds of system uptime).
    ts: f64,
}

thread_local! {
    static CLICK: RefCell<Option<Click>> = const { RefCell::new(None) };
    /// The script, and whether it is the selftest's http version.
    static SCRIPT: RefCell<Option<(bool, Retained<WKUserScript>)>> = const { RefCell::new(None) };
    /// The menu on screen and its number, while its tracking loop runs.
    static OPEN: RefCell<Option<(u64, Retained<NSMenu>)>> = const { RefCell::new(None) };
    /// The menu items' target (an item holds its target weakly).
    static TARGET: RefCell<Option<Retained<Target>>> = const { RefCell::new(None) };
    /// Pins field.js reported dead after their menu check (tab label, pin id), newest last.
    static DEAD: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    /// Step 11: the tabs whose committed page has field.js (noted at each commit). Unknown: none.
    static SCRIPTED: RefCell<std::collections::HashMap<String, bool>> = RefCell::new(std::collections::HashMap::new());
}

/// A menu item's tag: the menu's number times 16, plus the name's index (LOCK: Lock Passwords).
const LOCK: isize = 15;
/// The tag of "Create Strong Password in Passwords" (step 3).
const STRONG: isize = 14;
/// The tag of "Unlock Passwords" (step 10).
const KEY: isize = 13;

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Target has no ivars.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "IronFieldMenuTarget"]
    struct Target;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Target {}

    impl Target {
        // SAFETY: an action method: AppKit passes the chosen item.
        #[unsafe(method(pick:))]
        fn pick(&self, item: &NSMenuItem) {
            let (seq, k) = (item.tag() >> 4, item.tag() & 15);
            let what = match k {
                LOCK => "lock".to_string(),
                STRONG => "strong".to_string(),
                KEY => "key".to_string(),
                _ => k.to_string(),
            };
            if let Some(app) = APP.get() {
                picked(app, &format!("pwn:{seq}:{what}"));
            }
        }
    }
);

fn target(mtm: MainThreadMarker) -> Retained<Target> {
    TARGET.with(|t| {
        t.borrow_mut()
            .get_or_insert_with(|| {
                let this = mtm.alloc::<Target>().set_ivars(());
                // SAFETY: NSObject's init on a freshly allocated object.
                unsafe { msg_send![super(this), init] }
            })
            .clone()
    })
}

/// What the memory checks found for a click.
#[derive(Clone)]
struct Gate {
    seq: u64,
    spot: crate::tabs::FillSpot,
    origin: String,
    helper: u64,
    label: String,
    nav: u64,
}

/// A field the lookup and the native check accepted.
#[derive(Clone)]
struct Bound {
    id: String,
    /// A lone username field (step 1b): the pick fills the username only.
    lone: bool,
    /// A password field whose autocomplete has new-password (step 3: the menu may offer Apple's strong password).
    np: bool,
    /// A verification code field (step 4).
    code: bool,
    /// No paired helper (step 10): the menu's one item is "Unlock Passwords".
    unlock: bool,
    /// The field's box and the visual viewport, CSS px.
    rect: [f64; 4],
    geo: Geo,
}

/// One cached list of names.
struct Entry {
    tab: u32,
    origin: String,
    nav: u64,
    commits: u32,
    helper: u64,
    names: Names,
}

static CACHE: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

/// The latest menu, for its pick.
struct Popup {
    seq: u64,
    gate: Gate,
    pin: String,
    lone: bool,
    /// The menu has the strong password item.
    strong: bool,
    /// The names are verification codes' (step 4): a pick fills a code.
    code: bool,
    /// The "Unlock Passwords" menu (step 10): its pick starts fill::start_unlock.
    unlock: bool,
    names: Names,
}

static POPUP: Mutex<Option<Popup>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Call once in setup.
pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
}

/// Is a helper paired (apw.rs `tell_paired`)? Only then do new page loads get field.js: the private
/// world it needs costs about 0.7 MB per page (DECISIONS 27/11/26), and the menu needs a paired
/// helper anyway. Pages that started loading before the pairing keep having none until they load
/// again (WebKit adds user scripts only to new documents).
static ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Should new page loads get field.js now? (mac/blocker.rs, main thread.)
pub fn on() -> bool {
    #[cfg(feature = "selftest")]
    if test::ALWAYS.load(Ordering::SeqCst) {
        return true;
    }
    ON.load(Ordering::SeqCst)
}

/// A helper was paired or stopped (apw.rs, any thread): every visible tab's next load gets field.js
/// or not (mac/blocker.rs rebuilds the tabs' scripts on the main queue).
pub fn paired(now: bool) {
    if ON.swap(now, Ordering::SeqCst) != now {
        later(0, super::blocker::field_changed);
    }
}

/// The field script for a new visible tab (mac/blocker.rs `new_config`; it adds it to the tab's page
/// loads while `on()`). Hidden pages never get it.
pub fn script(mtm: MainThreadMarker) -> Option<Retained<WKUserScript>> {
    #[cfg(feature = "selftest")]
    if let Some(s) = test::probe(mtm) {
        return s;
    }
    #[cfg(feature = "selftest")]
    let http = crate::passwords::TEST_HTTP.load(Ordering::SeqCst);
    #[cfg(not(feature = "selftest"))]
    let http = false;
    SCRIPT.with(|s| {
        let mut s = s.borrow_mut();
        if s.as_ref().is_none_or(|(h, _)| *h != http) {
            #[allow(unused_mut)]
            let mut src = if http { FIELD_JS.replacen(HTTPS_ONLY, "false", 1) } else { FIELD_JS.to_string() };
            // Negative controls (selftest only): the old step 1b hint rule, and no newsletter words.
            #[cfg(feature = "selftest")]
            {
                if crate::agent_tools::dev_control("hintonly") {
                    src = src.replacen(HINT_RULE, "hint(e)", 1);
                }
                if crate::agent_tools::dev_control("nonotwords") {
                    src = src.replacen(NOT_RULE, "", 1);
                }
                if crate::agent_tools::dev_control("gesturereplay") {
                    src = src.replacen(CONSUME_RULE, "", 1);
                }
            }
            let world = super::channel::world(mtm);
            // SAFETY: main thread; plain object creation. true = main frame only.
            let made = unsafe { WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(WKUserScript::alloc(mtm), &NSString::from_str(&src), WKUserScriptInjectionTime::AtDocumentStart, true, &world) };
            *s = Some((http, made));
        }
        s.as_ref().map(|(_, m)| m.clone())
    })
}

// ---- from the event monitor (main thread, inside the monitor: store and return) ----

/// A left press on a page view (mac.rs knows it was not on Iron's own UI).
pub fn pressed(e: &NSEvent) {
    let seq = PRESS.fetch_add(1, Ordering::SeqCst) + 1;
    let c = Click { seq, win: e.windowNumber(), down: e.locationInWindow(), up: None, keys: KEYS.load(Ordering::SeqCst), ts: e.timestamp() };
    CLICK.with(|k| *k.borrow_mut() = Some(c));
}

/// A left press anywhere else: no click to follow.
pub fn pressed_elsewhere() {
    PRESS.fetch_add(1, Ordering::SeqCst);
    CLICK.with(|k| *k.borrow_mut() = None);
}

/// A real left click on a page (press and release on the same page view). The lookup starts on
/// the main queue, after the monitor has handed the release on to WebKit.
pub fn released(e: &NSEvent) {
    let seq = CLICK.with(|k| {
        let mut k = k.borrow_mut();
        let c = k.as_mut().filter(|c| c.up.is_none() && c.win == e.windowNumber())?;
        c.up = Some((e.locationInWindow(), Instant::now()));
        Some(c.seq)
    });
    if let Some(seq) = seq {
        later(0, move || bind(seq, 0));
    }
}

/// Any key press (not Claude's): no menu for a click before it.
pub fn key() {
    KEYS.fetch_add(1, Ordering::SeqCst);
}

// ---- the main queue ----

/// Run `f` on the main queue: after the current event (the monitor and WebKit's own handling of
/// it) is done, never inside it. `ms` 0: as soon as possible.
pub(super) fn later(ms: u64, f: impl FnOnce() + 'static) {
    #[repr(C)]
    struct Queue([u8; 0]);
    extern "C" {
        static _dispatch_main_q: Queue;
        fn dispatch_async_f(q: *const Queue, ctx: *mut c_void, work: extern "C" fn(*mut c_void));
        fn dispatch_after_f(when: u64, q: *const Queue, ctx: *mut c_void, work: extern "C" fn(*mut c_void));
        fn dispatch_time(when: u64, delta: i64) -> u64;
    }
    extern "C" fn run(ctx: *mut c_void) {
        // SAFETY: `ctx` is the Box made below, given to GCD exactly once.
        let f = unsafe { Box::from_raw(ctx.cast::<Box<dyn FnOnce()>>()) };
        // A panic must not cross into GCD.
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
            eprintln!("names: a main-queue step panicked");
        }
    }
    let b: Box<Box<dyn FnOnce()>> = Box::new(Box::new(f));
    let ctx = Box::into_raw(b).cast::<c_void>();
    // SAFETY: the main queue is libdispatch's own static; `run` takes the box back once. The
    // closure may hold main-thread-only values: it only ever runs on the main queue.
    unsafe {
        let q: *const Queue = &raw const _dispatch_main_q;
        if ms == 0 {
            dispatch_async_f(q, ctx, run);
        } else {
            dispatch_after_f(dispatch_time(0, (ms * 1_000_000) as i64), q, ctx, run);
        }
    }
}

fn click(seq: u64) -> Option<Click> {
    CLICK.with(|k| k.borrow().clone()).filter(|c| c.seq == seq && c.up.is_some())
}

fn refuse(why: &str) {
    #[cfg(feature = "selftest")]
    test::why(why);
    let _ = why; // never logged: a log line per click would be noise, and reasons can name fields
}

/// The memory checks for click `seq` (step 2). Main thread.
fn gate(seq: u64) -> Result<(Gate, Retained<WKWebView>, Click), &'static str> {
    let c = click(seq).ok_or("stale-click")?;
    let app = APP.get().ok_or("no-app")?;
    let id = crate::tabs::active_id(app).ok_or("no-tab")?;
    let spot = match crate::tabs::fill_spot(app, id, crate::claude::job_tab()) {
        Ok(s) => s,
        Err(_) => {
            forget_tab(id);
            return Err("tab-excluded");
        }
    };
    let origin = passwords::origin(&spot.url).map_err(|_| "not-https")?.as_str().to_string();
    // 0: no paired helper (ids start at 1): the menu can only offer "Unlock Passwords" (step 10).
    let helper = crate::mac::apw::paired_id().unwrap_or(0);
    let label = format!("tab-{id}");
    let (view, nav) = super::channel::view_of(&label).ok_or("no-view")?;
    let (up, _) = c.up.ok_or("stale-click")?;
    if !on_view(&view, c.win, c.down) || !on_view(&view, c.win, up) {
        return Err("not-on-this-tab");
    }
    Ok((Gate { seq, spot, origin, helper, label, nav }, view, c))
}

/// Is window point `p` of window `win` on this view (the front-most view there is it or inside it)?
fn on_view(view: &WKWebView, win: isize, p: NSPoint) -> bool {
    let Some(w) = view.window() else { return false };
    if w.windowNumber() != win {
        return false;
    }
    w.contentView().and_then(|c| c.hitTest(p)).is_some_and(|h| h.isDescendantOf(view))
}

/// Step 2 and 3, for click `seq`.
fn bind(seq: u64, attempt: u32) {
    let (g, view, c) = match gate(seq) {
        Ok(x) => x,
        Err(why) => return refuse(why),
    };
    // Step 11: a page that committed with no field.js gets no eval at all (no private world).
    if !SCRIPTED.with(|m| m.borrow().get(&g.label).copied().unwrap_or(false)) {
        return refuse("no-field-script");
    }
    #[cfg(feature = "selftest")]
    test::LOOKUPS.fetch_add(1, Ordering::SeqCst);
    let js = "window.__ironField && typeof __ironField.lookup === 'function' ? __ironField.lookup() : '{\"ok\":false,\"why\":\"no-script\"}'";
    let v2 = view.clone();
    super::channel::eval(&view, js, super::channel::MAX_MSG, move |r| {
        let j: Value = match r.as_deref().map(serde_json::from_str) {
            Ok(Ok(v)) => v,
            _ => return refuse("lookup-failed"),
        };
        if j["why"] == "wait-mouseup" && attempt < RETRIES {
            return later(2, move || bind(seq, attempt + 1));
        }
        // The release never reached the page (fix round 3): end that press record, so a later
        // release (say after a press into an iframe the top frame never saw) cannot complete it.
        if let Some(n) = j["n"].as_u64().filter(|_| j["why"] == "wait-mouseup" && !noexpire_control()) {
            super::channel::eval(&v2, &format!("window.__ironField && __ironField.expire({n}), ''"), super::channel::MAX_MSG, |_| {});
        }
        if j["ok"] != true {
            return refuse(j["why"].as_str().unwrap_or("lookup-refused"));
        }
        match native_check(&v2, &c, &j) {
            Ok(b) => {
                #[cfg(feature = "selftest")]
                if let Some((_, t)) = c.up {
                    test::time(t.elapsed());
                }
                if g.helper == 0 {
                    return unlock(g.clone(), b);
                }
                names(g.clone(), b);
            }
            Err(why) => refuse(why),
        }
    });
}

/// Step 10: no paired helper, so no names: the pinned field gets the one-item "Unlock Passwords"
/// menu (a code field gets nothing). The pin goes back if the menu is refused.
fn unlock(g: Gate, mut b: Bound) {
    let not = |g: &Gate, b: &Bound, why: &str| {
        release(&g.label, &b.id, true);
        refuse(why);
    };
    if b.code {
        return not(&g, &b, "locked-code-field");
    }
    #[cfg(feature = "selftest")]
    if crate::agent_tools::dev_control("nolockmenu") {
        return not(&g, &b, "control-nolockmenu");
    }
    b.unlock = true;
    present(g, b, Names(Vec::new(), false));
}

/// The view's size and the visual viewport, for the conversions below.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Geo {
    bw: f64,
    bh: f64,
    ox: f64,
    oy: f64,
    vw: f64,
    vh: f64,
    /// innerWidth and innerHeight (the layout viewport with its scroll bars), the pinch scale.
    iw: f64,
    ih: f64,
    vs: f64,
}

/// Points per CSS px and the gap above the page, or None if the layout is not one Iron knows.
/// innerWidth spans the whole view, classic scroll bar included, so view width / innerWidth is the
/// page zoom, and the visual viewport's scale adds pinch (spike 15 used the visual viewport's
/// width, which leaves a classic scroll bar out). The gap: the view's height minus the layout
/// viewport's (its horizontal scroll bar included). The page's own click point checks this on
/// every click (rule 8).
fn scale(g: &Geo) -> Option<(f64, f64)> {
    if !(g.vw >= 1.0 && g.vh >= 1.0 && g.bw >= 1.0 && g.bh >= 1.0 && g.iw >= 1.0 && g.ih >= 1.0 && g.vs >= 0.1 && g.ox.is_finite() && g.oy.is_finite()) {
        return None;
    }
    let z = g.bw / g.iw;
    let (s, gap) = (z * g.vs, g.bh - g.ih * z);
    // The visual viewport lies inside the layout viewport.
    let fits = g.vw * g.vs <= g.iw + 0.5 && g.vh * g.vs <= g.ih + 0.5;
    (fits && s.is_finite() && gap.is_finite() && (-1.0..=MAX_GAP).contains(&gap)).then_some((s, gap.max(0.0)))
}

/// A CSS point (from the layout viewport's top left) as a view point from the view's top left.
fn css_to_view(g: &Geo, s: f64, gap: f64, x: f64, y: f64) -> (f64, f64) {
    ((x - g.ox) * s, gap + (y - g.oy) * s)
}

/// The other way.
fn view_to_css(g: &Geo, s: f64, gap: f64, px: f64, py: f64) -> (f64, f64) {
    (px / s + g.ox, (py - gap) / s + g.oy)
}

fn num(v: &Value, k: &str) -> f64 {
    v[k].as_f64().unwrap_or(f64::NAN)
}

/// A window point as a view point from the view's top left.
fn window_to_top(view: &WKWebView, p: NSPoint) -> (f64, f64) {
    let q = view.convertPoint_fromView(p, None);
    (q.x, if view.isFlipped() { q.y } else { view.bounds().size.height - q.y })
}

/// A top-left view rect (x, y, w, h) as a window rect.
fn top_to_window(view: &WKWebView, r: [f64; 4]) -> NSRect {
    let y = if view.isFlipped() { r[1] } else { view.bounds().size.height - r[1] - r[3] };
    view.convertRect_toView(NSRect::new(NSPoint::new(r[0], y), NSSize::new(r[2], r[3])), None)
}

/// The field's box in window points, or None for a layout Iron does not know.
fn field_in_window(view: &WKWebView, b: &Bound) -> Option<NSRect> {
    let (s, gap) = scale(&b.geo)?;
    let (x, y) = css_to_view(&b.geo, s, gap, b.rect[0], b.rect[1]);
    let r = top_to_window(view, [x, y, b.rect[2] * s, b.rect[3] * s]);
    [r.origin.x, r.origin.y, r.size.width, r.size.height].iter().all(|v| v.is_finite()).then_some(r)
}

fn geo_of(view: &WKWebView, v: &Value) -> Geo {
    let b = view.bounds().size;
    Geo { bw: b.width, bh: b.height, ox: num(v, "ox"), oy: num(v, "oy"), vw: num(v, "w"), vh: num(v, "h"), iw: num(v, "iw"), ih: num(v, "ih"), vs: num(v, "s") }
}

/// Spike 15 rule 8: the event WebKit gave the page is the event the monitor saw.
fn native_check(view: &WKWebView, c: &Click, j: &Value) -> Result<Bound, &'static str> {
    let id = j["id"].as_str().filter(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())).ok_or("bad-id")?;
    let r = &j["rect"];
    let b = Bound { id: id.to_string(), lone: j["kind"] == "lone", np: j["np"] == true, code: j["kind"] == "code", unlock: false, rect: [num(r, "x"), num(r, "y"), num(r, "w"), num(r, "h")], geo: geo_of(view, &j["v"]) };
    if !b.rect.iter().all(|v| v.is_finite()) {
        return Err("bad-rect");
    }
    // The page's press is this native press, not an older one field.js still held (fix round 2).
    let age = j["age"].as_f64().filter(|a| a.is_finite() && *a >= 0.0).ok_or("no-press-age")?;
    let native_age = (objc2_foundation::NSProcessInfo::processInfo().systemUptime() - c.ts) * 1000.0;
    if age > native_age + AGE_SLACK && !replay_control() {
        return Err("stale-press");
    }
    let (s, gap) = scale(&b.geo).ok_or("odd-layout")?;
    let (up, _) = c.up.ok_or("stale-click")?;
    for (native, page) in [(c.down, &j["down"]), (up, &j["up"])] {
        let (px, py) = window_to_top(view, native);
        let (cx, cy) = view_to_css(&b.geo, s, gap, px, py);
        if !((cx - num(page, "x")).abs() <= POINT_SLACK && (cy - num(page, "y")).abs() <= POINT_SLACK) {
            return Err("page-event-differs-from-native");
        }
    }
    let w = field_in_window(view, &b).ok_or("odd-layout")?;
    let inside = |p: NSPoint| p.x >= w.origin.x - 0.5 && p.x <= w.origin.x + w.size.width + 0.5 && p.y >= w.origin.y - 0.5 && p.y <= w.origin.y + w.size.height + 0.5;
    if !inside(c.down) || !inside(up) {
        return Err("native-point-outside-rect");
    }
    if KEYS.load(Ordering::SeqCst) != c.keys {
        return Err("native-key-between");
    }
    Ok(b)
}

// ---- the names ----

/// Step 4: names from the cache, or from the paired helper on a thread of its own.
fn names(g: Gate, b: Bound) {
    if b.code {
        return codes(g, b);
    }
    let hit = {
        let mut c = lock(&CACHE);
        let hit = c.iter().find(|e| e.tab == g.spot.id && e.origin == g.origin && e.nav == g.nav && e.commits == g.spot.commits && e.helper == g.helper).map(|e| Names(e.names.list().to_vec(), e.names.apple_asks()));
        if hit.is_none() {
            c.retain(|e| e.tab != g.spot.id);
        }
        hit
    };
    if let Some(n) = hit {
        return present(g, b, n);
    }
    let spawned = std::thread::Builder::new().name("pw-names".into()).spawn(move || {
        // A click only shows names: it does not keep the helper from going idle.
        let (n, helper) = match crate::mac::apw::names_paired(&g.spot.url, Some(g.helper), false) {
            Ok(r) => r,
            // "No logins here" is an answer too (cached, so the next click asks nothing).
            Err(crate::mac::apw::NO_LOGIN) if crate::mac::apw::paired_id() == Some(g.helper) => (Names(Vec::new(), false), g.helper),
            Err(_) => return refuse("names-failed"),
        };
        let Some(app) = APP.get() else { return };
        if helper != g.helper || !crate::tabs::fill_same(app, &g.spot, crate::claude::job_tab()) {
            return refuse("changed-during-names");
        }
        let copy = Names(n.list().to_vec(), n.apple_asks());
        {
            let mut c = lock(&CACHE);
            // A Lock (or a new helper) since the reply: its stop may have cleared the cache before
            // this lock was taken, so these names must not go in after it (present checks again).
            if crate::mac::apw::paired_id() != Some(helper) {
                return refuse("changed-during-names");
            }
            c.retain(|e| e.tab != g.spot.id);
            if c.len() >= CACHE_MAX {
                c.remove(0);
            }
            c.push(Entry { tab: g.spot.id, origin: g.origin.clone(), nav: g.nav, commits: g.spot.commits, helper, names: n });
        }
        // Off the main thread, so this posts to the main loop.
        let _ = app.run_on_main_thread(move || present(g, b, copy));
    });
    if spawned.is_err() {
        refuse("no-thread");
    }
}

/// Phase 6 step 4: a code field's names, from the paired helper only (cmd 16), on a thread of its
/// own. Not cached: Apple's codes come and go. Fail closed: no capability, no names.
fn codes(g: Gate, b: Bound) {
    if !crate::mac::apw::codes_cap(g.helper) {
        return refuse("no-codes-cap");
    }
    let spawned = std::thread::Builder::new().name("pw-codes".into()).spawn(move || {
        let (n, helper) = match crate::mac::apw::codes_paired(&g.spot.url, Some(g.helper), false) {
            Ok(r) => r,
            Err(_) => return refuse("codes-failed"),
        };
        let Some(app) = APP.get() else { return };
        if helper != g.helper || !crate::tabs::fill_same(app, &g.spot, crate::claude::job_tab()) {
            return refuse("changed-during-codes");
        }
        let _ = app.run_on_main_thread(move || present(g, b, n));
    });
    if spawned.is_err() {
        refuse("no-thread");
    }
}

/// The memory checks right before the menu (main thread).
fn still(g: &Gate) -> Result<(), &'static str> {
    let c = click(g.seq).ok_or("newer-click")?;
    let (_, at) = c.up.ok_or("newer-click")?;
    if at.elapsed() > LATE {
        return Err("too-late");
    }
    if KEYS.load(Ordering::SeqCst) != c.keys {
        return Err("key-since-click");
    }
    let app = APP.get().ok_or("no-app")?;
    if !crate::tabs::fill_same(app, &g.spot, crate::claude::job_tab()) || super::channel::nav_of(&g.label) != Some(g.nav) {
        return Err("tab-changed");
    }
    // 0 (step 10, no helper): still none paired.
    if crate::mac::apw::paired_id().unwrap_or(0) != g.helper {
        return Err("helper-changed");
    }
    Ok(())
}

/// Selftest negative control "noexpire": a press whose release never came stays in field.js.
fn noexpire_control() -> bool {
    #[cfg(feature = "selftest")]
    return crate::agent_tools::dev_control("noexpire");
    #[cfg(not(feature = "selftest"))]
    false
}

/// Selftest negative control "gesturereplay": no press age check (field.js also keeps its record).
fn replay_control() -> bool {
    #[cfg(feature = "selftest")]
    return crate::agent_tools::dev_control("gesturereplay");
    #[cfg(not(feature = "selftest"))]
    false
}

/// Selftest negative control "nonamegate": a field with no saved names still gets a menu.
fn names_gate_off() -> bool {
    #[cfg(feature = "selftest")]
    return crate::agent_tools::dev_control("nonamegate");
    #[cfg(not(feature = "selftest"))]
    false
}

/// Step 3: does this menu get "Create Strong Password in Passwords"? A new-password field, and the
/// helper's hello said it can open the Passwords app's New Password sheet (unknown: no). The page
/// is https already (the gate refused any other origin).
fn strong_ok(g: &Gate, b: &Bound) -> bool {
    b.np && crate::mac::apw::strong_cap(g.helper)
}

/// Step 5, main thread: the last checks, then the menu.
fn present(g: Gate, b: Bound, mut n: Names) {
    // Page 2 of a username-first login: the name Ali used on page 1 (same tab and origin) comes first.
    if let Some(i) = crate::mac::save::remembered(g.spot.id, &g.origin).and_then(|r| n.0.iter().position(|x| *x == r)) {
        let x = n.0.remove(i);
        n.0.insert(0, x);
    }
    if n.list().is_empty() && !strong_ok(&g, &b) && !b.unlock && !names_gate_off() {
        return refuse("no-names");
    }
    #[cfg(feature = "selftest")]
    {
        let ms = test::HOLD_PRESENT.swap(0, Ordering::SeqCst);
        if ms > 0 {
            return later(ms, move || present(g, b, n));
        }
    }
    if let Err(why) = still(&g) {
        return refuse(why);
    }
    let Some((view, _)) = super::channel::view_of(&g.label) else { return refuse("no-view") };
    let js = format!("window.__ironField ? __ironField.final({}, {}) : ''", serde_json::to_string(&b.id).unwrap_or_default(), b.unlock);
    // `eval` takes a closure it may call more than once; the menu shows at most once.
    let once = RefCell::new(Some((g, b, n)));
    super::channel::eval(&view, &js, super::channel::MAX_MSG, move |r| {
        let Some((g, b, n)) = once.borrow_mut().take() else { return };
        let j: Value = r.ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        if j["ok"] != true {
            return refuse(j["why"].as_str().unwrap_or("final-failed"));
        }
        // The menu's own tracking loop runs from a plain main-queue turn, not inside WebKit's callback.
        #[cfg(feature = "selftest")]
        if test::HOLD_SHOW.swap(false, Ordering::SeqCst) {
            test::HELD_SHOW.store(true, Ordering::SeqCst);
            return later(10, move || test::hold_show(g, b, n, 0));
        }
        common(move || go_show(g, b, n));
    });
}

/// Run `f` on the main run loop in its common modes (CFRunLoopPerformBlock), not as a main-queue
/// block: the menu's tracking loop runs inside it, and inside a main-queue block that loop would
/// hold back every other main-queue block until the menu closed.
fn common(f: impl FnOnce() + 'static) {
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRunLoopGetMain() -> *mut c_void;
        fn CFRunLoopPerformBlock(rl: *mut c_void, mode: *const c_void, block: &block2::Block<dyn Fn()>);
        fn CFRunLoopWakeUp(rl: *mut c_void);
        static kCFRunLoopCommonModes: *const c_void;
    }
    let once = RefCell::new(Some(f));
    let block = block2::RcBlock::new(move || {
        if let Some(f) = once.borrow_mut().take() {
            f();
        }
    });
    // SAFETY: CoreFoundation copies the block; the main run loop and the mode constant live for
    // the whole process. The block only runs on the main thread (the main run loop's).
    unsafe {
        let rl = CFRunLoopGetMain();
        CFRunLoopPerformBlock(rl, kCFRunLoopCommonModes, &block);
        CFRunLoopWakeUp(rl);
    }
}

fn go_show(g: Gate, b: Bound, n: Names) {
    if let Err(why) = still(&g) {
        release(&g.label, &b.id, true);
        return refuse(why);
    }
    show(g, b, n);
}

/// Tell field.js the pin is finished (its watch stops; `back`: the menu never showed, so it does not
/// count against this load). Main thread or not.
pub(super) fn release(label: &str, id: &str, back: bool) {
    if MainThreadMarker::new().is_none() {
        let (label, id) = (label.to_string(), id.to_string());
        return later(0, move || release(&label, &id, back));
    }
    let Some((view, _)) = super::channel::view_of(label) else { return };
    let js = format!("window.__ironField ? (__ironField.done({}, {back}), 'ok') : ''", serde_json::to_string(id).unwrap_or_default());
    super::channel::eval(&view, &js, super::channel::MAX_MSG, |_| {});
}

/// Close menu `seq` if it is the one on screen (cancelTracking). Main thread or not.
fn cancel(seq: u64) {
    if MainThreadMarker::new().is_none() {
        return later(0, move || cancel(seq));
    }
    let open = OPEN.with(|o| o.borrow().as_ref().filter(|(s, _)| *s == seq).map(|(_, m)| m.clone()));
    if let Some(m) = open {
        m.cancelTracking();
    }
    #[cfg(feature = "selftest")]
    test::CLOSED.lock().unwrap_or_else(|e| e.into_inner()).push(seq);
}

/// Did field.js report pin `id` of tab `label` dead (main thread)?
fn is_dead(label: &str, id: &str) -> bool {
    DEAD.with(|d| d.borrow().iter().any(|(l, p)| l == label && p == id))
}

/// Step 6: the native menu at the field. Main thread; returns when the menu closes. The last
/// look before it: field.js's "dead" report for this pin (it comes on this thread, so nothing
/// arrives between this check and the menu's tracking loop; a later one closes the menu).
fn show(g: Gate, b: Bound, n: Names) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let not = |why: &str| {
        release(&g.label, &b.id, true);
        refuse(why);
    };
    let Some((view, _)) = super::channel::view_of(&g.label) else { return not("no-view") };
    let Some(w) = field_in_window(&view, &b) else { return not("odd-layout") };
    let Some(h) = view.window().and_then(|w| w.contentView()).map(|c| c.bounds().size.height) else { return not("no-window") };
    if is_dead(&g.label, &b.id) {
        return not("pin-dead");
    }
    let seq = MENU_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let strong = strong_ok(&g, &b);
    if n.list().is_empty() && !strong && !b.unlock && !names_gate_off() {
        return not("no-names");
    }
    let menu = build(mtm, seq, &n, strong, b.code, b.unlock);
    let items = n.list().len().min(MENU_NAMES);
    let (pin, tab, label) = (b.id.clone(), g.spot.id, g.label.clone());
    #[cfg(feature = "selftest")]
    let top = n.list().first().cloned().unwrap_or_default();
    *lock(&POPUP) = Some(Popup { seq, gate: g, pin, lone: b.lone, strong, code: b.code, unlock: b.unlock, names: n });
    OPEN.with(|o| *o.borrow_mut() = Some((seq, menu.clone())));
    #[cfg(feature = "selftest")]
    if test::RECORD.load(Ordering::SeqCst) {
        // The window point of the field's bottom-left, y from the top (as Tauri's popup took it).
        test::SHOWN.lock().unwrap_or_else(|e| e.into_inner()).push(test::Shown { seq, tab, names: items, x: w.origin.x, y: h - w.origin.y, strong, code: b.code, top, key: if b.unlock { UNLOCK } else { "" }.to_string() });
        if test::TRACK.swap(false, Ordering::SeqCst) {
            test::track(seq);
        }
        OPEN.with(|o| *o.borrow_mut() = None);
        return;
    }
    let _ = (tab, items, h, &label);
    // The field's bottom-left in the view's own points (WKWebView is flipped: y grows down).
    let r = view.convertRect_fromView(w, None);
    let at = NSPoint::new(r.origin.x, if view.isFlipped() { r.origin.y + r.size.height } else { r.origin.y });
    let chosen = menu.popUpMenuPositioningItem_atLocation_inView(None, at, Some(&view));
    OPEN.with(|o| *o.borrow_mut() = None);
    if !chosen {
        // Closed with no pick (Escape, a click elsewhere, or closed by Iron): the pin is finished.
        release(&label, &b.id, false);
        let mut p = lock(&POPUP);
        if p.as_ref().is_some_and(|p| p.seq == seq) {
            *p = None;
        }
    }
}

/// A menu item's title: the name, or for a code field "Verification code for <name>".
fn title(name: &str, code: bool) -> String {
    match (code, name.is_empty()) {
        (false, _) => crate::mac::fill::shown_name(name),
        (true, true) => "Verification code".into(),
        (true, false) => format!("Verification code for {}", crate::mac::fill::shown_name(name)),
    }
}

/// The menu: up to 10 names (cleaned as the picker cleans them), then Lock Passwords. `unlock`
/// (step 10): "Unlock Passwords" only.
fn build(mtm: MainThreadMarker, seq: u64, n: &Names, strong: bool, code: bool, unlock: bool) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Iron"));
    menu.setAutoenablesItems(false);
    let t = target(mtm);
    let item = |title: &str, tag: Option<isize>| {
        // SAFETY: a plain item; `pick:` is Target's action method with the item as sender.
        let i = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(title), tag.map(|_| sel!(pick:)), &NSString::from_str("")) };
        match tag {
            // SAFETY: the target lives in TARGET for the life of the app.
            Some(tag) => unsafe {
                i.setTarget(Some(&t));
                i.setTag(((seq as isize) << 4) | tag);
            },
            None => i.setEnabled(false),
        }
        menu.addItem(&i);
    };
    if unlock {
        item(UNLOCK, Some(KEY));
        return menu;
    }
    for (i, name) in n.list().iter().take(MENU_NAMES).enumerate() {
        item(&title(name, code), Some(i as isize));
    }
    if n.list().len() > MENU_NAMES && !code {
        item("More logins: use the key button", None);
    }
    if strong {
        item("Create Strong Password in Passwords", Some(STRONG));
    }
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    item("Lock Passwords", Some(LOCK));
    menu
}

/// field.js says pin `id` in tab `label` failed a check after its menu check (mac/channel.rs, main
/// thread). Remembered for `show`; if it is the open menu's pin, the menu is forgotten (a pick
/// does nothing) and closed.
pub fn dead(label: &str, id: &str) {
    DEAD.with(|d| {
        let mut d = d.borrow_mut();
        if d.len() >= 16 {
            d.remove(0);
        }
        d.push((label.to_string(), id.to_string()));
    });
    let seq = {
        let mut p = lock(&POPUP);
        match p.as_ref() {
            Some(o) if o.gate.label == label && o.pin == id && !(o.unlock && stale_control()) => p.take().map(|o| o.seq),
            _ => None,
        }
    };
    if let Some(seq) = seq {
        cancel(seq);
    }
}

/// What a menu item asks for.
#[derive(Debug, PartialEq)]
enum Pick {
    Name(usize),
    Lock,
    Strong,
    /// "Unlock Passwords" (step 10).
    Key,
}

/// What a "pwn:<seq>:<what>" id asks, if it is well formed and for menu `latest`.
fn choice(id: &str, latest: u64) -> Option<Pick> {
    let (seq, what) = id.strip_prefix("pwn:")?.split_once(':')?;
    if seq.parse::<u64>().ok()? != latest {
        return None;
    }
    match what {
        "lock" => return Some(Pick::Lock),
        "strong" => return Some(Pick::Strong),
        "key" => return Some(Pick::Key),
        _ => {}
    }
    let i: usize = what.parse().ok().filter(|_| what.bytes().all(|b| b.is_ascii_digit()))?;
    (i < MENU_NAMES).then_some(Pick::Name(i))
}

/// A click on a field menu item (Target, main thread; the selftest calls it from its own thread).
/// Only the latest menu counts, once.
pub fn picked(app: &AppHandle, id: &str) {
    let Some(p) = lock(&POPUP).take() else { return };
    // Selftest negative control "nopin": the fill gets no pin, so it must fill nothing.
    #[cfg(feature = "selftest")]
    let pin = if crate::agent_tools::dev_control("nopin") { String::new() } else { p.pin.clone() };
    #[cfg(not(feature = "selftest"))]
    let pin = p.pin.clone();
    let pinned = |user: String| crate::mac::fill::Pinned { tab: p.gate.spot.id, origin: p.gate.origin.clone(), nav: p.gate.nav, commits: p.gate.spot.commits, helper: p.gate.helper, pin: pin.clone(), user_only: p.lone, user };
    match choice(id, p.seq) {
        // Step 10: pair, then the pinned fill for the click's tab, origin, page and pin.
        Some(Pick::Key) if p.unlock && unlock_old() => crate::mac::fill::start(app, Some(p.gate.spot.id), Some(p.gate.origin.clone())),
        Some(Pick::Key) if p.unlock => crate::mac::fill::start_unlock(app, pinned(String::new())),
        Some(Pick::Lock) if !p.unlock => {
            release(&p.gate.label, &p.pin, false);
            drop(std::thread::spawn(crate::mac::apw::lock));
        }
        Some(Pick::Name(i)) if i < p.names.list().len() && p.code => crate::mac::fill::start_code(app, pinned(p.names.list()[i].clone())),
        Some(Pick::Name(i)) if i < p.names.list().len() => crate::mac::fill::start_pinned(app, pinned(p.names.list()[i].clone())),
        // Only a menu that had the item can send it: the same one-shot id check as every pick.
        Some(Pick::Strong) if p.strong => crate::mac::fill::start_strong(app, pinned(String::new())),
        _ => {}
    }
}

/// Selftest negative controls "unlockunpinned" and "unlockstale": the "Unlock Passwords" pick goes to
/// round 0's unpinned key button fill (it records the page at the pick and writes into the focused
/// field), so the attack lines must fail.
fn unlock_old() -> bool {
    #[cfg(feature = "selftest")]
    return crate::agent_tools::dev_control("unlockunpinned") || stale_control();
    #[cfg(not(feature = "selftest"))]
    false
}

/// Selftest negative control "unlockstale": also keep the open "Unlock Passwords" menu through a
/// commit and a dead pin.
fn stale_control() -> bool {
    #[cfg(feature = "selftest")]
    return crate::agent_tools::dev_control("unlockstale");
    #[cfg(not(feature = "selftest"))]
    false
}

/// For the fill (mac/fill.rs), main thread: does pin `id` still hold on page `nav` of the tab (the
/// loose check, as fill.js's)? `reply` gets the answer; false if nothing could run.
pub fn pin_holds(label: &str, nav: u64, id: &str, reply: std::sync::mpsc::Sender<bool>) -> bool {
    let Some((view, now)) = super::channel::view_of(label) else { return false };
    if now != nav {
        return false;
    }
    let js = format!("window.__ironField ? __ironField.holds({}) : 'no'", serde_json::to_string(id).unwrap_or_default());
    super::channel::eval(&view, &js, super::channel::MAX_MSG, move |r| {
        let _ = reply.send(r.as_deref() == Ok("ok"));
    });
    true
}

// ---- forgetting ----

/// Every helper stop (apw.rs): no cached name and no open menu outlives the helper.
pub fn clear_cache() {
    lock(&CACHE).clear();
    let gone = lock(&POPUP).take();
    if let Some(p) = gone {
        cancel(p.seq);
    }
}

/// The tab navigated, closed or stopped being Ali's active allowed tab: its names go, and its open
/// menu closes.
fn forget_tab(id: u32) {
    lock(&CACHE).retain(|e| e.tab != id);
    let gone = {
        let mut p = lock(&POPUP);
        if p.as_ref().is_some_and(|p| p.gate.spot.id == id && !(p.unlock && stale_control())) { p.take() } else { None }
    };
    if let Some(p) = gone {
        cancel(p.seq);
    }
}

fn tab_of(label: &str) -> Option<u32> {
    label.strip_prefix("tab-")?.parse().ok()
}

/// A page committed in the tab (channel.rs, main thread): its names are another page's now, and
/// whether it has field.js is noted (step 11).
pub fn committed(label: &str) {
    let has = super::blocker::has_field(label);
    SCRIPTED.with(|m| m.borrow_mut().insert(label.to_string(), has));
    if let Some(id) = tab_of(label) {
        forget_tab(id);
    }
}

/// The tab closed (channel.rs).
pub fn forget(label: &str) {
    SCRIPTED.with(|m| m.borrow_mut().remove(label));
    if let Some(id) = tab_of(label) {
        forget_tab(id);
    }
}

/// After any tab change (tabs.rs, off the main thread): drop the names of every tab that is no
/// longer the active, allowed tab on the same page (shared, a job's, sealed from Claude, switched
/// away). Never holds the cache lock while it asks tabs.rs.
pub fn prune(app: &AppHandle) {
    let held: Vec<(u32, u32)> = lock(&CACHE).iter().map(|e| (e.tab, e.commits)).collect();
    if held.is_empty() {
        return;
    }
    let job = crate::claude::job_tab();
    let gone: Vec<u32> = held.into_iter().filter(|(t, c)| crate::tabs::fill_spot(app, *t, job).map_or(true, |s| s.commits != *c)).map(|(t, _)| t).collect();
    for t in gone {
        forget_tab(t);
    }
}

/// Selftest only: the menu seam, counters and a real-looking click.
#[cfg(feature = "selftest")]
pub mod test {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    /// While set, the menu is recorded here instead of popped up (hidden runs show no menu).
    pub static RECORD: AtomicBool = AtomicBool::new(false);
    /// While set, page loads get field.js (or the probe's script) with no paired helper (the probe).
    pub static ALWAYS: AtomicBool = AtomicBool::new(false);
    /// Lookups run in a page so far (a click that failed the memory checks runs none).
    pub static LOOKUPS: AtomicUsize = AtomicUsize::new(0);
    pub static WHY: Mutex<Vec<String>> = Mutex::new(Vec::new());
    pub static TIMES: Mutex<Vec<f64>> = Mutex::new(Vec::new());
    pub static SHOWN: Mutex<Vec<Shown>> = Mutex::new(Vec::new());
    /// Once: wait this many ms before the last checks (the page gets time to change and change back).
    pub static HOLD_PRESENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    /// Once: after the strict check, wait (main thread free) until GO_SHOW, then show.
    pub static HOLD_SHOW: AtomicBool = AtomicBool::new(false);
    pub static HELD_SHOW: AtomicBool = AtomicBool::new(false);
    pub static GO_SHOW: AtomicBool = AtomicBool::new(false);
    /// Once: the recorded menu runs the run loop in AppKit's menu tracking mode (as the real menu's
    /// loop does) until it is closed or 3 s pass.
    pub static TRACK: AtomicBool = AtomicBool::new(false);
    /// Menus closed because their pin died.
    pub static CLOSED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    /// The memory probe's arm for new tabs: 0 the real script; 1 none; 2 one empty statement in
    /// Iron's world; 3 only six capture listeners there; 4 those plus the prototype getters field.js
    /// reads; 5 one empty statement in the page's own world.
    pub static PROBE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

    const LISTEN: &str = r#"(function(){var S={p:null,d:null,u:null,f:0,k:false},o={capture:true,passive:true};
addEventListener("pointerdown",function(e){if(e.isTrusted)S.p=e.target},o);
addEventListener("mousedown",function(e){if(e.isTrusted)S.d=e.target},o);
addEventListener("mouseup",function(e){if(e.isTrusted)S.u=e.target},o);
addEventListener("focusin",function(e){S.f++},o);
addEventListener("keydown",function(e){if(e.isTrusted)S.k=true},o);
addEventListener("pagehide",function(){S.d=null},o);
PROTOS})();"#;
    const PROTOS: &str = r#"var D=Document.prototype,N=Node.prototype,I=HTMLInputElement.prototype,g=function(p,n){return Object.getOwnPropertyDescriptor(p,n).get};
S.g=[g(D,"activeElement"),D.elementFromPoint,g(N,"isConnected"),g(I,"form"),g(I,"type"),g(HTMLFormElement.prototype,"elements"),D.querySelectorAll,N.getRootNode,Element.prototype.getBoundingClientRect,g(N,"parentElement"),g(N,"nodeType"),g(Element.prototype,"tagName"),g(I,"name"),g(Element.prototype,"id")];"#;

    /// The probe arm's script: None for the real one (arm 0), Some(None) for no script.
    pub(super) fn probe(mtm: MainThreadMarker) -> Option<Option<Retained<WKUserScript>>> {
        use objc2_web_kit::WKContentWorld;
        let (src, world) = match PROBE.load(Ordering::SeqCst) {
            0 => return None,
            1 => return Some(None),
            2 => (";".to_string(), super::super::channel::world(mtm)),
            3 => (LISTEN.replace("PROTOS", ""), super::super::channel::world(mtm)),
            4 => (LISTEN.replace("PROTOS", PROTOS), super::super::channel::world(mtm)),
            // SAFETY: main thread; a plain class method.
            _ => (";".to_string(), unsafe { WKContentWorld::pageWorld(mtm) }),
        };
        // SAFETY: main thread; plain object creation. true = main frame only.
        Some(Some(unsafe { WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(WKUserScript::alloc(mtm), &NSString::from_str(&src), WKUserScriptInjectionTime::AtDocumentStart, true, &world) }))
    }

    pub(super) fn hold_show(g: Gate, b: Bound, n: Names, tries: u32) {
        if !GO_SHOW.load(Ordering::SeqCst) && tries < 250 {
            return later(10, move || hold_show(g, b, n, tries + 1));
        }
        common(move || go_show(g, b, n));
    }

    /// The menu's tracking loop, without a menu on screen: the run loop in tracking mode, so only
    /// what the real loop would deliver (field.js's report among it) gets through.
    pub(super) fn track(seq: u64) {
        #[link(name = "CoreFoundation", kind = "framework")]
        extern "C" {
            fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, after_one: u8) -> i32;
        }
        let mode = NSString::from_str("NSEventTrackingRunLoopMode");
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until && !CLOSED.lock().unwrap_or_else(|e| e.into_inner()).contains(&seq) {
            // SAFETY: main thread; an NSString is a CFString (toll-free bridged).
            unsafe { CFRunLoopRunInMode(Retained::as_ptr(&mode).cast(), 0.05, 1) };
        }
    }

    #[derive(Clone, Debug)]
    pub struct Shown {
        pub seq: u64,
        pub tab: u32,
        pub names: usize,
        pub x: f64,
        pub y: f64,
        pub strong: bool,
        /// A verification code menu (step 4).
        pub code: bool,
        /// The first name in the menu.
        pub top: String,
        /// "Unlock Passwords" for the step 10 menu, else empty.
        pub key: String,
    }

    pub(super) fn why(w: &str) {
        let mut v = WHY.lock().unwrap_or_else(|e| e.into_inner());
        if v.len() > 200 {
            v.remove(0);
        }
        v.push(w.to_string());
    }

    pub(super) fn time(d: Duration) {
        TIMES.lock().unwrap_or_else(|e| e.into_inner()).push(d.as_secs_f64() * 1000.0);
    }

    /// The window point of CSS point (x, y) in the tab's page, by the module's own conversion.
    /// `v` is field.js's viewport object. Main thread.
    pub fn point(label: &str, x: f64, y: f64, v: &Value) -> Option<(f64, f64)> {
        let (view, _) = super::super::channel::view_of(label)?;
        let g = geo_of(&view, v);
        let (s, gap) = scale(&g)?;
        let (px, py) = css_to_view(&g, s, gap, x, y);
        let r = top_to_window(&view, [px, py, 0.0, 0.0]);
        Some((r.origin.x, r.origin.y))
    }

    fn event(label: &str, ty: objc2_app_kit::NSEventType, x: f64, y: f64, claude: bool) -> Option<(Retained<NSEvent>, Retained<WKWebView>)> {
        let (view, _) = super::super::channel::view_of(label)?;
        let wn = view.window()?.windowNumber();
        let ts = objc2_foundation::NSProcessInfo::processInfo().systemUptime();
        if claude {
            crate::mac::input::test_tag(ts);
        }
        let pressure = if ty == objc2_app_kit::NSEventType::LeftMouseDown { 1.0 } else { 0.0 };
        let e = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(ty, NSPoint::new(x, y), objc2_app_kit::NSEventModifierFlags::empty(), ts, wn, None, 0, 1, pressure)?;
        Some((e, view))
    }

    /// Main thread: a left press (or release) at window point (x, y), handed to Iron's real event
    /// monitor and then to the tab's view, as AppKit does (an inactive window drops mouse events
    /// after the monitor, so they go to the view, spike 15). `claude`: tagged as Claude's event.
    pub fn mouse(label: &str, down: bool, x: f64, y: f64, claude: bool) -> bool {
        use objc2_app_kit::NSEventType;
        let ty = if down { NSEventType::LeftMouseDown } else { NSEventType::LeftMouseUp };
        let Some((e, view)) = event(label, ty, x, y, claude) else { return false };
        let passed = crate::mac::test_monitor(&e);
        if passed {
            if down {
                view.mouseDown(&e);
            } else {
                view.mouseUp(&e);
            }
        }
        true
    }

    /// Main thread: a left press or release to Iron's monitor and, if `view_too`, to the tab's view
    /// (`monitor` false: the view only). For a release the page never sees (fix round 3).
    pub fn mouse_to(label: &str, down: bool, x: f64, y: f64, monitor: bool, view_too: bool) -> bool {
        use objc2_app_kit::NSEventType;
        let ty = if down { NSEventType::LeftMouseDown } else { NSEventType::LeftMouseUp };
        let Some((e, view)) = event(label, ty, x, y, false) else { return false };
        if monitor && !crate::mac::test_monitor(&e) {
            return false;
        }
        if view_too {
            if down {
                view.mouseDown(&e);
            } else {
                view.mouseUp(&e);
            }
        }
        true
    }

    /// Main thread: one key ("x"), through the monitor, then to the view.
    pub fn key(label: &str) -> bool {
        use objc2_app_kit::NSEventType;
        let Some((view, _)) = super::super::channel::view_of(label) else { return false };
        let Some(wn) = view.window().map(|w| w.windowNumber()) else { return false };
        let s = NSString::from_str("x");
        for ty in [NSEventType::KeyDown, NSEventType::KeyUp] {
            let ts = objc2_foundation::NSProcessInfo::processInfo().systemUptime();
            let Some(e) = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(ty, NSPoint::new(0.0, 0.0), objc2_app_kit::NSEventModifierFlags::empty(), ts, wn, None, &s, &s, false, 7) else { return false };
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

    /// The cached name lists right now.
    pub fn cached() -> usize {
        lock(&CACHE).len()
    }

    /// What a pick of name `i` in the open menu would start (the menu stays open).
    pub fn pinned(i: usize) -> Option<crate::mac::fill::Pinned> {
        let g = lock(&POPUP);
        let p = g.as_ref()?;
        let user = p.names.list().get(i)?.clone();
        Some(crate::mac::fill::Pinned { tab: p.gate.spot.id, origin: p.gate.origin.clone(), nav: p.gate.nav, commits: p.gate.spot.commits, helper: p.gate.helper, pin: p.pin.clone(), user_only: p.lone, user })
    }

    /// The pid of the WebContent process behind tab `label` (WebKit's `_webProcessIdentifier`).
    /// Main thread.
    pub fn web_pid(label: &str) -> Option<i32> {
        let (view, _) = super::super::channel::view_of(label)?;
        // SAFETY: a plain property read, asked only if the view answers it.
        let can: bool = unsafe { msg_send![&*view, respondsToSelector: sel!(_webProcessIdentifier)] };
        let pid: i32 = if can { unsafe { msg_send![&*view, _webProcessIdentifier] } } else { 0 };
        (pid > 0).then_some(pid)
    }

    /// The open menu's number, if one waits for a pick.
    pub fn popup() -> Option<u64> {
        lock(&POPUP).as_ref().map(|p| p.seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geo() -> Geo {
        Geo { bw: 1000.0, bh: 600.0, ox: 0.0, oy: 0.0, vw: 800.0, vh: 480.0, iw: 800.0, ih: 480.0, vs: 1.0 }
    }

    #[test]
    fn scale_folds_in_zoom_and_refuses_odd_layouts() {
        assert_eq!(scale(&geo()), Some((1.25, 0.0)));
        // A never-shown window: the page is 32 pt shorter, the gap sits on top.
        assert_eq!(scale(&Geo { vh: 456.0, ih: 456.0, ..geo() }), Some((1.25, 30.0)));
        // Classic scroll bars (12 CSS px each): the visual viewport is smaller, the scale is not.
        assert_eq!(scale(&Geo { vw: 788.0, vh: 468.0, ..geo() }), Some((1.25, 0.0)));
        // Pinch 2x: the visual viewport is half the layout viewport.
        assert_eq!(scale(&Geo { vw: 400.0, vh: 240.0, vs: 2.0, ..geo() }), Some((2.5, 0.0)));
        for bad in [Geo { vw: 0.0, ..geo() }, Geo { bw: f64::NAN, ..geo() }, Geo { ih: 300.0, ..geo() }, Geo { ih: 600.0, vh: 600.0, ..geo() }, Geo { ox: f64::INFINITY, ..geo() }, Geo { iw: 0.0, ..geo() }, Geo { vw: 900.0, ..geo() }, Geo { vs: f64::NAN, ..geo() }] {
            assert_eq!(scale(&bad), None, "{bad:?}");
        }
    }

    #[test]
    fn css_and_view_points_round_trip() {
        let g = Geo { ox: 10.0, oy: 20.0, ..geo() };
        let (s, gap) = (1.25, 32.0);
        let (px, py) = css_to_view(&g, s, gap, 110.0, 220.0);
        assert_eq!((px, py), (125.0, 282.0));
        assert_eq!(view_to_css(&g, s, gap, px, py), (110.0, 220.0));
    }

    #[test]
    fn menu_ids_are_checked() {
        assert_eq!(choice("pwn:7:0", 7), Some(Pick::Name(0)));
        assert_eq!(choice("pwn:7:9", 7), Some(Pick::Name(9)));
        assert_eq!(choice("pwn:7:lock", 7), Some(Pick::Lock));
        assert_eq!(choice("pwn:7:strong", 7), Some(Pick::Strong));
        assert_eq!(choice("pwn:7:key", 7), Some(Pick::Key));
        assert_eq!(choice("pwn:6:key", 7), None, "an older menu");
        assert_eq!(choice("pwn:6:strong", 7), None, "an older menu");
        assert_eq!(choice("pwn:6:0", 7), None, "an older menu");
        for bad in ["pwn:7:10", "pwn:7:-1", "pwn:7:+1", "pwn:7:", "pwn:7", "pwn:x:0", "pwn::0", "pwn:more", "pwn:7:0:1", "pw:7:fill", "pwn:7:lock2", "pwn:7:Strong", "pwn:7:strong2", "pwn:7:Key", "pwn:7:key1", ""] {
            assert_eq!(choice(bad, 7), None, "{bad}");
        }
    }

    #[test]
    fn https_guard_is_there_once() {
        assert_eq!(FIELD_JS.matches(HTTPS_ONLY).count(), 1);
        // The selftest's negative controls each replace one exact place.
        assert_eq!(FIELD_JS.matches(HINT_RULE).count(), 1);
        assert_eq!(FIELD_JS.matches(NOT_RULE).count(), 1);
        assert_eq!(FIELD_JS.matches(CONSUME_RULE).count(), 1);
    }

    /// The `userish` block (lines between the markers, indentation aside).
    fn userish_of(src: &str) -> Vec<&str> {
        let a = src.find("// userish:begin").expect("begin marker");
        let b = src.find("// userish:end").expect("end marker");
        assert_eq!(src.matches("// userish:begin").count(), 1);
        src[a..b].lines().map(str::trim).collect()
    }

    #[test]
    fn userish_is_the_same_in_every_script() {
        let field = userish_of(FIELD_JS);
        assert!(field.len() > 10, "{field:?}");
        assert_eq!(field, userish_of(include_str!("fill.js")), "fill.js");
    }

    #[test]
    fn code_items_say_what_they_fill() {
        assert_eq!(title("ali@example.com", false), "ali@example.com");
        assert_eq!(title("ali@example.com", true), "Verification code for ali@example.com");
        assert_eq!(title("", true), "Verification code");
        assert_eq!(title("a\u{202E}b", true), "Verification code for ab");
    }

    #[test]
    fn labels_name_tabs() {
        assert_eq!(tab_of("tab-12"), Some(12));
        assert_eq!(tab_of("chrome"), None);
        assert_eq!(tab_of("tab-x"), None);
    }
}
