// The tab-to-Rust bridge (plan step 11). Each tab gets one script message handler, "iron", that
// exists only in Iron's private content world ("iron-bridge"). Page script runs in the page world,
// so it cannot see or call it. Our own script there (channel.js) is run by Rust only when it is
// needed: on YouTube pages (the stall watchdog) and when the user asks for the page text. Normal pages
// run nothing else (field.js's six listeners on https pages while a helper is paired, below, are the
// one exception).
//
// Two directions of data:
// - Reports (the watchdog's stall). They come as messages, and they are reports, not facts. Rust
//   takes the frame and the origin from WebKit (WKScriptMessage), never from the message, and checks
//   in this order: main frame, the tab's current origin, 20 per second per tab, a string of at most
//   MAX_MSG UTF-16 units, the exact shape (`Msg`), and the page's navigation number. Anything else
//   is dropped, counted and logged (once per reason per page).
// - Page text. It is not a message at all: Rust runs the text walk and takes its return value from
//   WebKit's completion handler, so text exists only as the answer to a request. The answer is used
//   only if the tab is still on the page it was asked on.
//
// - The password fill (Phase 5 step 4, mac/fill.rs): one script in the same private world, main
//   frame only, run once after Ali's click and Touch ID. It is not a message either.
// - The login field watch (Phase 6 step 1, mac/names.rs, field.js): the one script normal https
//   pages get at document start in this world (six tiny passive listeners), and only page loads
//   that start while a helper is paired (the world costs about 0.7 MB per page). It answers only when
//   Rust asks after a real click, through its return value. Its message "dead" names a pin whose
//   check failed after its menu was shown; Rust only uses it to close that open menu. Its message
//   "save" (Phase 6 step 2) is the typed login at a real Enter or submit press, with the same frame,
//   origin and rate checks; mac/save.rs keeps it only if Iron's event monitor saw that event.
//
// Everything runs on the main thread (WebKit objects are main-thread only), and the state sits in a
// thread_local that only the main thread ever sees, like mac/blocker.rs.
use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{NSError, NSObject, NSObjectProtocol, NSString};
use objc2_web_kit::{WKContentWorld, WKScriptMessage, WKScriptMessageHandler, WKUserContentController, WKWebView};
use serde::Deserialize;
use super::shot;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::time::Instant;

use crate::bucket::Bucket;

const NAME: &str = "iron";
const WORLD: &str = "iron-bridge";
const JS: &str = include_str!("channel.js");
const AGENT_JS: &str = include_str!("agent.js");
/// Biggest message, in UTF-16 units (NSString's length). A stall report is about 80.
pub const MAX_MSG: usize = 1024;
/// Most UTF-16 units of page text (step 15), and of any script answer Rust reads.
pub const MAX_TEXT: usize = 30_000;
/// Most UTF-16 units of an agent.js answer (30,000 characters of text plus 250 controls).
pub const MAX_AGENT: usize = 262_144;
/// Phase 6 step 2: field.js's save snapshot (a password of up to 4096 bytes in it, JSON-escaped) has
/// its own cap and parse (mac/save.rs), and its text is overwritten once parsed. field.js writes it
/// with exactly this start.
pub const MAX_SAVE: usize = 32_768;
const SAVE_START: &str = r#"{"kind":"save","#;
/// Messages per second per tab, and the burst a full bucket allows.
const RATE: f64 = 20.0;

/// The only message the bridge carries. Anything else fails to parse and is dropped.
#[derive(Deserialize, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Msg {
    /// Step 14: a playing video's time has not moved for 8 s.
    Stall { nav: u64, video: String, time: f64 },
    /// field.js: the pin `id` (16 hex) whose menu was shown failed a check (mac/names.rs closes it).
    Dead { id: String },
}

/// Strict parse: exact fields (serde), then bounded strings and numbers.
pub fn parse(body: &str) -> Option<Msg> {
    // serde's tagged enums also take the array form (["stall", 1, ...]): only an object is allowed.
    if !body.starts_with('{') {
        return None;
    }
    let m: Msg = serde_json::from_str(body).ok()?;
    let ok = match &m {
        Msg::Stall { video, time, .. } => (1..=64).contains(&video.len()) && video.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') && (0.0..=1e7).contains(time),
        Msg::Dead { id } => id.len() == 16 && id.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')),
    };
    ok.then_some(m)
}

/// Why a message (or a text answer) was dropped. The number is its slot in `REFUSED`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refused {
    NoTab,
    Frame,
    Origin,
    Rate,
    NotString,
    Size,
    Shape,
    Stale,
}

/// Messages accepted, and dropped per reason (selftest and logs).
pub static ACCEPTED: AtomicUsize = AtomicUsize::new(0);
/// Page text requests so far (the selftest proves only `claude_ask` makes them).
pub static TEXT_REQUESTS: AtomicUsize = AtomicUsize::new(0);
/// agent.js runs so far (the selftest proves a normal page load never makes one).
pub static AGENT_RUNS: AtomicUsize = AtomicUsize::new(0);

/// Selftest only: while set, the answer of an agent "read" waits on a helper thread (never the main
/// thread) after the page gave it, so a read is in flight on purpose. How many waited.
#[cfg(feature = "selftest")]
pub static PAUSE_READ: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "selftest")]
pub static READ_HELD: AtomicUsize = AtomicUsize::new(0);
pub static REFUSED: [AtomicUsize; 8] = [const { AtomicUsize::new(0) }; 8];

/// Scheme, host and port. Port 0 means the scheme's default, as WKSecurityOrigin reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct Origin {
    scheme: String,
    host: String,
    port: u16,
}

impl Origin {
    fn new(scheme: &str, host: &str, port: i64) -> Option<Origin> {
        let host = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
        let ok = !scheme.is_empty() && !host.is_empty();
        ok.then(|| Some(Origin { scheme: scheme.to_ascii_lowercase(), host, port: u16::try_from(port).ok()? })).flatten()
    }

    fn of_url(url: &str) -> Option<Origin> {
        let u = tauri::Url::parse(url).ok()?;
        Origin::new(u.scheme(), u.host_str()?, u.port().unwrap_or(0).into())
    }
}

/// The checks of one tab, with no Objective-C in them, so they have unit tests.
pub struct Gate {
    nav: u64,
    origin: Option<Origin>,
    bucket: Bucket,
}

impl Gate {
    pub fn new(now: Instant) -> Gate {
        Gate { nav: 0, origin: None, bucket: Bucket::new(now, RATE) }
    }

    /// A new page committed in the tab: new navigation number and origin.
    pub fn commit(&mut self, url: &str) {
        self.nav += 1;
        self.origin = Origin::of_url(url);
    }

    /// Who sent it (WebKit's frame info, never the message) and how often.
    pub fn source(&mut self, main: bool, from: Option<&Origin>, now: Instant) -> Result<(), Refused> {
        if !main {
            return Err(Refused::Frame);
        }
        if from.is_none() || from != self.origin.as_ref() {
            return Err(Refused::Origin);
        }
        if !self.bucket.take(now) {
            return Err(Refused::Rate);
        }
        Ok(())
    }

    /// The message itself. `units` is its length in UTF-16 units; `body` is empty when it is too long.
    pub fn message(&self, body: &str, units: usize) -> Result<Msg, Refused> {
        if units > MAX_MSG {
            return Err(Refused::Size);
        }
        let m = parse(body).ok_or(Refused::Shape)?;
        // A pin id is random per page and only acts on the open menu's own pin: no page number.
        if matches!(&m, Msg::Stall { nav, .. } if *nav != self.nav) {
            return Err(Refused::Stale);
        }
        Ok(m)
    }
}

/// Is this a page that gets the stall watchdog? (https, youtube.com or a subdomain.)
pub fn wants_watchdog(url: &str) -> bool {
    let Ok(u) = tauri::Url::parse(url) else { return false };
    #[cfg(feature = "selftest")]
    if u.host_str().is_some() && test::WATCH_HOST.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == u.host_str() {
        return true;
    }
    u.scheme() == "https" && u.host_str().is_some_and(|h| h == "youtube.com" || h.ends_with(".youtube.com"))
}

fn script(nav: u64, mode: &str) -> String {
    // Selftest control: the text walk reads textareas again.
    let js = if crate::agent_tools::pw_control("textarea") { JS.replace(", textarea: 1 }", " }") } else { JS.to_string() };
    format!("{js}({nav},{})", serde_json::to_string(mode).unwrap_or_default())
}

struct Tab {
    ucc: Retained<WKUserContentController>,
    #[cfg_attr(not(feature = "selftest"), allow(dead_code))] // WebKit keeps its own; the selftest watches this one
    handler: Retained<Handler>,
    view: Option<Weak<WKWebView>>,
    gate: Gate,
    /// Refusal reasons already logged for this page (one bit each).
    logged: u16,
    /// The current page is a YouTube page (start the watchdog once the view is known).
    watch: bool,
}

thread_local! {
    static TABS: RefCell<HashMap<String, Tab>> = RefCell::new(HashMap::new());
    static WORLD_OBJ: RefCell<Option<Retained<WKContentWorld>>> = const { RefCell::new(None) };
    // Labels whose NoTab drop was logged (a message for a tab we no longer know). Capped.
    static NOTAB_LOGGED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

/// Our private world. One object for every tab (WebKit hands back the same one while it lives).
pub(super) fn world(mtm: MainThreadMarker) -> Retained<WKContentWorld> {
    // SAFETY: main thread (the marker proves it); a plain class method with a valid name.
    WORLD_OBJ.with(|w| w.borrow_mut().get_or_insert_with(|| unsafe { WKContentWorld::worldWithName(&ns(WORLD), mtm) }).clone())
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Handler has no Drop of its own (its
    // ivar, the tab label, is a plain String that objc2 drops).
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "IronBridgeHandler"]
    #[ivars = String]
    struct Handler;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Handler {}

    // SAFETY: the method name and signature are WKScriptMessageHandler's.
    unsafe impl WKScriptMessageHandler for Handler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _ucc: &WKUserContentController, msg: &WKScriptMessage) {
            receive(self.ivars(), msg);
        }
    }
);

impl Handler {
    fn new(mtm: MainThreadMarker, label: String) -> Retained<Handler> {
        let this = mtm.alloc::<Handler>().set_ivars(label);
        // SAFETY: NSObject's init on a freshly allocated object with its ivars set.
        unsafe { msg_send![super(this), init] }
    }
}

/// Give a new tab's controller the handler. Called by mac/blocker.rs `new_config`, main thread.
pub fn attach(label: &str, ucc: &Retained<WKUserContentController>, mtm: MainThreadMarker) {
    #[cfg(feature = "selftest")]
    if test::NO_HANDLER.load(Ordering::SeqCst) {
        return; // the selftest's load-time comparison
    }
    let handler = Handler::new(mtm, label.to_string());
    let world = world(mtm);
    // SAFETY: main thread. WebKit throws only if the name is already taken in that world; the
    // controller is brand new (new_config made it for this tab), so it never is. The catch is
    // a second guard, so an Objective-C exception can never unwind into Rust.
    let added = unsafe { objc2::exception::catch(std::panic::AssertUnwindSafe(|| ucc.addScriptMessageHandler_contentWorld_name(ProtocolObject::from_ref(&*handler), &world, &ns(NAME)))) };
    if added.is_err() {
        eprintln!("bridge: could not add the handler to {label}");
        return;
    }
    #[cfg(feature = "selftest")]
    test::frame_probe(ucc, &world, mtm);
    // A new view starts its page numbers again at 1, so refs to this tab's old pages must go, or
    // one could name an element of the new page.
    if let Some(id) = label.strip_prefix("tab-").and_then(|s| s.parse().ok()) {
        crate::agent_tools::forget_refs(id);
    }
    let tab = Tab { ucc: ucc.clone(), handler, view: None, gate: Gate::new(Instant::now()), logged: 0, watch: false };
    TABS.with(|t| t.borrow_mut().insert(label.to_string(), tab));
}

/// The tab closed: remove its handler from the world and forget it. Main thread.
pub fn forget(label: &str) {
    super::names::forget(label);
    super::save::forget(label);
    let Some(t) = TABS.with(|m| m.borrow_mut().remove(label)) else { return };
    let Some(mtm) = MainThreadMarker::new() else { return };
    // SAFETY: main thread; removing a handler name is always allowed (no exception, even if missing).
    unsafe { t.ucc.removeScriptMessageHandlerForName_contentWorld(&ns(NAME), &world(mtm)) };
}

/// The tab's WKWebView exists. `ptr` comes from Tauri's `with_webview` (main thread, alive for the
/// call). Only a weak reference is kept, so the bridge never keeps a closed view alive.
pub fn bind(label: &str, ptr: *mut c_void) {
    // SAFETY: Tauri passes the live WKWebView for the length of the call, on the main thread.
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return };
    let watch = TABS.with(|m| {
        let mut m = m.borrow_mut();
        let t = m.get_mut(label)?;
        t.view = Some(Weak::new(wk));
        // The first page may have committed before the view was known: start its watchdog now.
        t.watch.then(|| script(t.gate.nav, "watch"))
    });
    if let Some(js) = watch {
        eval(wk, &js, MAX_TEXT, |_| {});
    }
}

/// A new page committed in the tab (main thread, from shield.rs). Older pages' messages are stale
/// from now on. A YouTube page gets the watchdog. WebKit commits a page restored from the
/// back-forward cache too, so it gets a fresh watchdog (and the old copy's reports are stale).
pub fn committed(label: &str, url: &str) {
    super::names::committed(label); // the field menu's names were the old page's
    let job = TABS.with(|m| {
        let mut m = m.borrow_mut();
        let t = m.get_mut(label)?;
        t.gate.commit(url);
        t.logged = 0;
        t.watch = wants_watchdog(url);
        let view = t.view.as_ref().and_then(Weak::load)?;
        t.watch.then(|| (view, script(t.gate.nav, "watch")))
    });
    if let Some((view, js)) = job {
        eval(&view, &js, MAX_TEXT, |_| {});
    }
}

/// Get the page text, for claude.rs after a click in the sidebar (step 15). Runs channel.js's bounded text
/// walk in the private world and sends its answer to `reply`, but only if the tab is still on the
/// page it was asked on. Otherwise `reply` is dropped (its receiver sees the sender gone). False if
/// the tab has no view. Main thread.
pub fn request_text(label: &str, reply: Sender<String>) -> bool {
    TEXT_REQUESTS.fetch_add(1, Ordering::SeqCst);
    let Some((view, nav)) = TABS.with(|m| m.borrow().get(label).and_then(|t| Some((t.view.as_ref()?.load()?, t.gate.nav)))) else { return false };
    let label = label.to_string();
    eval(&view, &script(nav, "text"), MAX_TEXT, move |r| {
        let Ok(text) = r else { return };
        // The completion runs later, from the run loop, never inside one of our borrows.
        let now = TABS.with(|m| m.try_borrow().ok().and_then(|m| m.get(&label).map(|t| t.gate.nav)));
        if now == Some(nav) {
            let _ = reply.send(text);
        } else {
            REFUSED[Refused::Stale as usize].fetch_add(1, Ordering::SeqCst);
            eprintln!("bridge: dropped page text from {label}: the page changed");
        }
    });
    true
}

/// The tab's view and its navigation number (mac/names.rs). Main thread.
pub(super) fn view_of(label: &str) -> Option<(Retained<WKWebView>, u64)> {
    TABS.with(|m| m.borrow().get(label).and_then(|t| Some((t.view.as_ref()?.load()?, t.gate.nav))))
}

/// The page's navigation number (one more at every commit, see `committed`). Main thread.
pub fn nav_of(label: &str) -> Option<u64> {
    TABS.with(|m| m.borrow().get(label).map(|t| t.gate.nav))
}

/// Phase 5 step 4: run the fill script `js` (mac/fill.rs builds it; the password is in it) in the
/// private world of the main frame, only if the tab is still on page `nav`. `reply` gets the
/// script's short answer or an error. False (nothing ran) if the tab has no view or is on another
/// page. `js` is overwritten here before it is freed, whatever happens. Main thread.
pub fn fill(label: &str, nav: u64, mut js: String, reply: Sender<Result<String, String>>) -> bool {
    let found = TABS.with(|m| m.borrow().get(label).and_then(|t| Some((t.view.as_ref()?.load()?, t.gate.nav))));
    let ran = match found {
        Some((view, now)) if now == nav => {
            // Foundation's NSString copy and WebKit's copies are theirs, not Iron's to wipe.
            eval(&view, &js, MAX_MSG, move |r| {
                let _ = reply.send(r);
            });
            true
        }
        _ => false,
    };
    crate::passwords::wipe_string(&mut js);
    ran
}

/// An agent.js answer, or why there is none. Always sent exactly once.
pub type AgentAnswer = Result<(u64, String), String>;

use crate::agent_tools::STALE;

/// Run agent.js (`op` is "read", "scroll", step 5's "facts" or "state") in the tab's private world. Sends exactly one
/// answer to `reply`: the navigation number it ran on and the JSON text, or an error. The answer is
/// used only if the tab is still on the page it was asked on; `want_nav` is the page an id came
/// from (a different one is stale at once). Main thread. Never runs on a normal page load.
/// The answer goes through `then` first, on the main thread, in the same turn the answer arrives,
/// with the tab's view (step 5: the last check of a click target and the native events happen with
/// no gap in between). `then` runs only if the tab is still on the same page; reading passes it on.
pub fn agent_run_then(label: &str, op: &str, args: &serde_json::Value, want_nav: Option<u64>, reply: Sender<AgentAnswer>, then: impl FnOnce(&WKWebView, u64, String) -> AgentAnswer + 'static) {
    AGENT_RUNS.fetch_add(1, Ordering::SeqCst);
    let Some((view, nav)) = TABS.with(|m| m.borrow().get(label).and_then(|t| Some((t.view.as_ref()?.load()?, t.gate.nav)))) else {
        let _ = reply.send(Err("no view".into()));
        return;
    };
    if want_nav.is_some_and(|w| w != nav) {
        let _ = reply.send(Err(STALE.into()));
        return;
    }
    let js = format!("{AGENT_JS}({nav},{},{args})", serde_json::to_string(op).unwrap_or_default());
    let label = label.to_string();
    #[cfg(feature = "selftest")]
    let held = op == "read";
    // `eval` takes a closure it may call more than once; `then` runs at most once.
    let then = std::cell::RefCell::new(Some(then));
    // Weak: a hung page must not keep a closed tab's view alive.
    let v2 = Weak::new(&*view);
    eval(&view, &js, MAX_AGENT, move |r| {
        let now = TABS.with(|m| m.try_borrow().ok().and_then(|m| m.get(&label).map(|t| t.gate.nav)));
        // Taken out first: `then` sends native events, and the RefCell must not be borrowed meanwhile.
        let f = then.borrow_mut().take();
        let answer = match r {
            Ok(text) if now == Some(nav) => match (f, v2.load()) {
                (Some(f), Some(v)) => f(&v, nav, text),
                (None, _) => Err("answered twice".into()),
                (_, None) => Err("no view".into()),
            },
            Ok(_) => Err(STALE.into()),
            Err(e) => Err(e),
        };
        #[cfg(feature = "selftest")]
        if held && PAUSE_READ.load(Ordering::SeqCst) {
            READ_HELD.fetch_add(1, Ordering::SeqCst);
            let reply = reply.clone();
            std::thread::spawn(move || {
                while PAUSE_READ.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                let _ = reply.send(answer);
            });
            return;
        }
        let _ = reply.send(answer);
    });
}

/// agent.js "fire" on page `nav`: a right click's events or choosing a list's option, which have no
/// native event. Called right after Rust's last check; agent.js checks the element is the one it
/// checked (and the option the same) and does nothing otherwise. The answer is not waited for.
pub fn agent_fire(view: &WKWebView, nav: u64, args: &serde_json::Value) {
    let js = format!("{AGENT_JS}({nav},\"fire\",{args})");
    eval(view, &js, MAX_AGENT, |_| {});
}

/// What agent.js "rects" answers: the viewport size and the boxes of secret fields that hold a value.
#[derive(Deserialize)]
struct Rects {
    ok: bool,
    w: f64,
    h: f64,
    r: Vec<[f64; 4]>,
}

fn parse_rects(text: &str) -> Result<shot::Mask, String> {
    let r: Rects = serde_json::from_str(text).map_err(|_| "bad rects".to_string())?;
    if !r.ok || !(r.w >= 1.0 && r.h >= 1.0) || r.r.iter().flatten().any(|v| !v.is_finite()) {
        return Err("cannot be sure no secret is on screen".into());
    }
    Ok(shot::Mask { w: r.w, h: r.h, rects: r.r })
}

/// `snapshot`'s answer: the JPEG, the view's CSS width and height, and the full picture's width.
pub type Picture = (Vec<u8>, [f64; 2], f64);

/// A JPEG of the tab's page (mac/shot.rs) with every visible secret field painted over. Fails
/// closed: it asks agent.js for the boxes first; if that fails, times out or cannot be sure, there
/// is no picture. After the picture the boxes are asked again, and a change means no picture. A
/// page that changed meanwhile is stale. Sends exactly one answer. Main thread. `args` carries the
/// secret word lists. `gen` is the page's store (0: a visible tab): the caller admits the first
/// step, and each later hand-off to WebKit (the picture, the second look) is admitted on its own.
/// The answer also carries the view's CSS width and height then (agent_tools.rs turns screenshot
/// pixels into page points with the width, and a zoom checks both).
pub fn snapshot(label: &str, args: &serde_json::Value, gen: u64, frame: shot::Frame, reply: Sender<Result<Picture, String>>) {
    AGENT_RUNS.fetch_add(1, Ordering::SeqCst);
    let Some((view, nav)) = TABS.with(|m| m.borrow().get(label).and_then(|t| Some((t.view.as_ref()?.load()?, t.gate.nav)))) else {
        let _ = reply.send(Err("no view".into()));
        return;
    };
    let js = format!("{AGENT_JS}({nav},\"rects\",{args})");
    let (label, v2) = (label.to_string(), view.clone());
    let current = move |l: &str| TABS.with(|m| m.try_borrow().ok().and_then(|m| m.get(l).map(|t| t.gate.nav))) == Some(nav);
    let first_js = js.clone();
    eval(&view, &first_js, MAX_AGENT, move |first| {
        let (reply, label, js, v2b) = (reply.clone(), label.clone(), js.clone(), v2.clone());
        let mask = match first.and_then(|t| parse_rects(&t).map(|m| (t, m))) {
            Ok(x) if current(&label) => x,
            Ok(_) => return drop(reply.send(Err(STALE.into()))),
            Err(e) => return drop(reply.send(Err(e))),
        };
        let (first_text, mask) = mask;
        let view = [mask.w, mask.h];
        #[cfg(feature = "selftest")]
        {
            *LAST_RECTS.lock().unwrap_or_else(|e| e.into_inner()) = mask.rects.clone();
        }
        let v3 = v2b.clone();
        shot_hold();
        let r2 = reply.clone();
        let took = crate::hidden::admit(gen, move || {
            later_step();
            shot::take(&v2b, mask, frame, move |pic| {
                let (reply, label, first_text) = (reply.clone(), label.clone(), first_text.clone());
                let jpeg = match pic {
                    Ok(j) if current(&label) => j,
                    Ok(_) => return drop(reply.send(Err(STALE.into()))),
                    Err(e) => return drop(reply.send(Err(e))),
                };
                // The boxes must be what they were when the picture was taken.
                let r3 = reply.clone();
                let looked = crate::hidden::admit(gen, || {
                    later_step();
                    eval(&v3, &js, MAX_AGENT, move |second| {
                        let _ = reply.send(match second {
                            Ok(t) if t == first_text && current(&label) => Ok((jpeg.0.clone(), view, jpeg.1)),
                            _ => Err("the page moved while the picture was taken".into()),
                        });
                    });
                });
                if looked.is_none() {
                    let _ = r3.send(Err(STALE.into()));
                }
            });
        });
        if took.is_none() {
            let _ = r2.send(Err(STALE.into()));
        }
    });
}

/// Selftest only: the boxes the last screenshot painted over (CSS px of the view).
#[cfg(feature = "selftest")]
pub static LAST_RECTS: std::sync::Mutex<Vec<[f64; 4]>> = std::sync::Mutex::new(Vec::new());

/// Selftest only: hold the picture chain (main thread) after the first look and before the picture,
/// how many times it was held, and how many later steps (picture, second look) went to WebKit.
#[cfg(feature = "selftest")]
pub static HOLD_SHOT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "selftest")]
pub static SHOT_HELD: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "selftest")]
pub static SHOT_STEPS: AtomicUsize = AtomicUsize::new(0);

fn shot_hold() {
    #[cfg(feature = "selftest")]
    {
        let ms = HOLD_SHOT_MS.load(Ordering::SeqCst);
        if ms > 0 {
            SHOT_HELD.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }
}

fn later_step() {
    #[cfg(feature = "selftest")]
    SHOT_STEPS.fetch_add(1, Ordering::SeqCst);
}

/// Run `js` in the private world of the main frame. `done` gets the result as text (empty if it is
/// not a string), an error, or "too long" past `cap` units.
pub(super) fn eval(view: &WKWebView, js: &str, cap: usize, done: impl Fn(Result<String, String>) + 'static) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let block = RcBlock::new(move |res: *mut AnyObject, err: *mut NSError| {
        // SAFETY: WebKit passes a live result or null, and a live error or null, on the main thread.
        let r = unsafe {
            match Retained::retain(err) {
                Some(e) => Err(e.localizedDescription().to_string()),
                None => match res.as_ref().and_then(|o| o.downcast_ref::<NSString>()) {
                    Some(s) if s.length() > cap => Err("too long".into()),
                    Some(s) => Ok(s.to_string()),
                    None => Ok(String::new()),
                },
            }
        };
        done(r);
    });
    // SAFETY: main thread; the caller holds the view for the call; the string, world and block are
    // valid for the call and WebKit copies the block. A null frame means the main frame.
    unsafe { view.evaluateJavaScript_inFrame_inContentWorld_completionHandler(&ns(js), None, &world(mtm), Some(&block)) };
}

/// A message that passed the checks: a report, or field.js's save snapshot (no Debug: it holds a password).
enum Got {
    Msg(Msg),
    Save(super::save::Snap),
}

// A message from tab `label`. Only the checks decide what happens; the message never names its tab,
// frame or origin itself.
fn receive(label: &str, msg: &WKScriptMessage) {
    let now = Instant::now();
    // SAFETY: WebKit hands us a live message on the main thread for the length of this call; these
    // are plain property reads.
    let (main, from, body) = unsafe {
        let frame = msg.frameInfo();
        let o = frame.securityOrigin();
        (frame.isMainFrame(), Origin::new(&o.protocol().to_string(), &o.host().to_string(), o.port() as i64), msg.body())
    };
    let r = TABS.with(|m| {
        // Never re-entered (WebKit delivers messages from the run loop), but a panic here would abort.
        let Ok(mut m) = m.try_borrow_mut() else { return Err(Refused::NoTab) };
        let Some(t) = m.get_mut(label) else { return Err(Refused::NoTab) };
        let r = t.gate.source(main, from.as_ref(), now).and_then(|()| {
            let s = body.downcast_ref::<NSString>().ok_or(Refused::NotString)?;
            let units = s.length();
            // WebKit already copied the body into this process; Rust does not copy a long one again.
            let mut text = if units <= MAX_SAVE { s.to_string() } else { String::new() };
            if text.starts_with(SAVE_START) {
                let snap = super::save::parse(&text);
                crate::passwords::wipe_string(&mut text);
                return snap.map(Got::Save).ok_or(Refused::Shape);
            }
            t.gate.message(if units <= MAX_MSG { &text } else { "" }, units).map(Got::Msg)
        });
        // Log each reason once per page, so a flood cannot flood the log.
        if let Err(why) = r {
            let bit = 1u16 << why as u16;
            if t.logged & bit == 0 {
                t.logged |= bit;
                eprintln!("bridge: dropped a message from {label}: {why:?}");
            }
        }
        r
    });
    match r {
        Err(why) => {
            if why == Refused::NoTab {
                NOTAB_LOGGED.with(|l| {
                    let mut l = l.borrow_mut();
                    if l.len() >= 1000 {
                        l.clear();
                    }
                    if l.insert(label.to_string()) {
                        eprintln!("bridge: dropped a message from {label}: {why:?}");
                    }
                });
            }
            REFUSED[why as usize].fetch_add(1, Ordering::SeqCst);
        }
        Ok(Got::Save(snap)) => {
            ACCEPTED.fetch_add(1, Ordering::SeqCst);
            super::save::snapshot(label, snap);
        }
        Ok(Got::Msg(Msg::Dead { id })) => {
            ACCEPTED.fetch_add(1, Ordering::SeqCst);
            crate::mac::names::dead(label, &id);
        }
        Ok(Got::Msg(Msg::Stall { video, time, .. })) => {
            ACCEPTED.fetch_add(1, Ordering::SeqCst);
            #[cfg(feature = "selftest")]
            test::STALLS.lock().unwrap_or_else(|e| e.into_inner()).push(video.clone());
            crate::rulelog::record(label, crate::rulelog::Kind::Watchdog, "", &format!("Video stopped at {:.0} s", time.clamp(0.0, 1e6)), false);
            // Only a bar, never an action: the page controls this report (watchdog.rs).
            crate::watchdog::stall(label, &video);
            eprintln!("bridge: {label} reports video {video} stalled at {time:.1} s");
        }
    }
}

/// Selftest helpers: run code in a tab's private world, read its navigation number, inject the
/// watchdog on a fixture page, and prove a closed tab's handler is really gone.
#[cfg(feature = "selftest")]
pub mod test {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::Mutex;

    /// While set, new tabs get a private-world script in every frame that sends one report from
    /// each subframe (WebKit offers no way to run code in a given iframe's world from Rust).
    pub static FRAME_PROBE: AtomicBool = AtomicBool::new(false);
    /// While set, new tabs get no handler (the load-time comparison).
    pub static NO_HANDLER: AtomicBool = AtomicBool::new(false);
    /// A host that counts as YouTube for the watchdog (the fixture server).
    pub static WATCH_HOST: Mutex<Option<String>> = Mutex::new(None);
    /// The video ids of accepted stall reports, in order.
    pub static STALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    const PROBE_JS: &str = r#"if (window !== window.top) webkit.messageHandlers.iron.postMessage(JSON.stringify({kind:"stall",nav:1,video:"frame",time:1}));"#;

    thread_local! {
        static HELD: RefCell<Option<(Retained<WKUserContentController>, Weak<Handler>)>> = const { RefCell::new(None) };
    }

    pub(super) fn frame_probe(ucc: &WKUserContentController, world: &WKContentWorld, mtm: MainThreadMarker) {
        use objc2_web_kit::{WKUserScript, WKUserScriptInjectionTime};
        if !FRAME_PROBE.load(Ordering::SeqCst) {
            return;
        }
        // SAFETY: main thread; plain object creation. false = every frame. Added before Tauri's own
        // scripts, so blocker.rs keeps it in the tab's base set on every rebuild.
        unsafe {
            let s = WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(WKUserScript::alloc(mtm), &ns(PROBE_JS), WKUserScriptInjectionTime::AtDocumentEnd, false, world);
            ucc.addUserScript(&s);
        }
    }

    pub fn nav(label: &str) -> Option<u64> {
        TABS.with(|m| m.borrow().get(label).map(|t| t.gate.nav))
    }

    pub fn has(label: &str) -> bool {
        TABS.with(|m| m.borrow().contains_key(label))
    }

    /// Step 5: a key the page has no use for ("q", nothing focused), sent the way the tools send
    /// keys. False if the tab has no view or the event could not be made.
    pub fn stray_key(label: &str) -> bool {
        let Some(view) = TABS.with(|m| m.borrow().get(label).and_then(|t| t.view.as_ref().and_then(Weak::load))) else { return false };
        crate::mac::input::key(&view, "q", 12).is_ok()
    }

    /// Run `js` in the tab's private world (main frame). False if the tab has no view.
    pub fn eval_in(label: &str, js: &str, done: Sender<Result<String, String>>) -> bool {
        let Some(view) = TABS.with(|m| m.borrow().get(label).and_then(|t| t.view.as_ref().and_then(Weak::load))) else { return false };
        eval(&view, js, MAX_TEXT, move |r| {
            let _ = done.send(r);
        });
        true
    }

    /// Start the watchdog on the current page, whatever its host.
    pub fn watch(label: &str, done: Sender<Result<String, String>>) -> bool {
        let Some(nav) = nav(label) else { return false };
        eval_in(label, &script(nav, "watch"), done)
    }

    /// Hold the tab's controller (so it cannot go away) and a weak reference to its handler.
    pub fn hold(label: &str) -> bool {
        let held = TABS.with(|m| m.borrow().get(label).map(|t| (t.ucc.clone(), Weak::from_retained(&t.handler))));
        let ok = held.is_some();
        HELD.with(|h| *h.borrow_mut() = held);
        ok
    }

    /// After `forget`: is the held handler gone although its controller is still alive? Only the
    /// handler's removal from the controller can release it then. Drops what `hold` kept.
    pub fn released() -> bool {
        HELD.with(|h| h.borrow_mut().take()).is_some_and(|(_ucc, weak)| weak.load().is_none())
    }

    /// The same check without dropping anything (to poll).
    pub fn still_held() -> bool {
        HELD.with(|h| h.borrow().as_ref().is_some_and(|(_, weak)| weak.load().is_some()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn gate_on(url: &str) -> (Gate, Instant) {
        let now = Instant::now();
        let mut g = Gate::new(now);
        g.commit(url);
        (g, now)
    }

    fn o(s: &str, h: &str, p: i64) -> Option<Origin> {
        Origin::new(s, h, p)
    }

    #[test]
    fn good_messages_parse() {
        assert_eq!(parse(r#"{"kind":"stall","nav":3,"video":"dQw4w9WgXcQ","time":12.5}"#), Some(Msg::Stall { nav: 3, video: "dQw4w9WgXcQ".into(), time: 12.5 }));
        assert_eq!(parse(r#"{"kind":"dead","id":"0123456789abcdef"}"#), Some(Msg::Dead { id: "0123456789abcdef".into() }));
        for bad in [r#"{"kind":"dead","id":"0123456789ABCDEF"}"#, r#"{"kind":"dead","id":"0123"}"#, r#"{"kind":"dead","id":"0123456789abcdef","nav":1}"#, r#"{"kind":"dead"}"#] {
            assert_eq!(parse(bad), None, "{bad}");
        }
        // Field order does not matter.
        assert!(parse(r#"{"time":0,"video":"a","nav":1,"kind":"stall"}"#).is_some());
    }

    #[test]
    fn unknown_kind_extra_field_and_bad_types_are_dropped() {
        for bad in [
            r#"{"kind":"rule","nav":1}"#,
            r#"{"kind":"text","nav":1,"token":42,"text":"forged"}"#,
            r#"{"kind":"STALL","nav":1,"video":"a","time":1}"#,
            r#"{"nav":1,"video":"a","time":1}"#,
            r#"{"kind":"stall","nav":1,"video":"a","time":1,"frame":"main"}"#,
            r#"{"kind":"stall","nav":1,"video":"a","time":1,"origin":"https://youtube.com"}"#,
            r#"{"kind":"stall","nav":1,"video":"a"}"#,
            r#"{"kind":"stall","nav":"1","video":"a","time":1}"#,
            r#"{"kind":"stall","nav":-1,"video":"a","time":1}"#,
            r#"{"kind":"stall","nav":1.5,"video":"a","time":1}"#,
            r#"{"kind":"stall","nav":1,"video":5,"time":1}"#,
            r#"{"kind":"stall","nav":1,"video":"a","time":"1"}"#,
            r#"{"kind":"stall","nav":1,"video":"a","time":1,"time":2}"#,
            r#"["stall",1,"a",1]"#,
            r#""stall""#,
            r#" {"kind":"stall","nav":1,"video":"a","time":1}"#,
            "not json",
            "",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn strings_and_numbers_are_bounded() {
        for bad in ["", "a b", "a\"b", "<script>", "ab/cd", &"a".repeat(65)] {
            let j = serde_json::json!({"kind":"stall","nav":1,"video":bad,"time":1}).to_string();
            assert_eq!(parse(&j), None, "{bad:?}");
        }
        assert!(parse(&serde_json::json!({"kind":"stall","nav":1,"video":"a".repeat(64),"time":1}).to_string()).is_some());
        for t in [-1.0, 1e8] {
            assert_eq!(parse(&serde_json::json!({"kind":"stall","nav":1,"video":"a","time":t}).to_string()), None, "{t}");
        }
    }

    #[test]
    fn oversize_is_refused_by_length_alone() {
        let (g, _) = gate_on("https://example.com/");
        let big = "x".repeat(MAX_MSG + 1);
        assert_eq!(g.message(&big, big.encode_utf16().count()), Err(Refused::Size));
        // The handler passes an empty body for a long string: still refused as too big.
        assert_eq!(g.message("", MAX_MSG + 1), Err(Refused::Size));
        // The largest real report fits.
        let worst = serde_json::json!({"kind":"stall","nav":u64::MAX,"video":"a".repeat(64),"time":1e7 - 0.123456789}).to_string();
        assert!(worst.encode_utf16().count() <= MAX_MSG && g.message(&worst, worst.len()) == Err(Refused::Stale));
    }

    #[test]
    fn token_bucket_allows_20_per_second() {
        let t0 = Instant::now();
        let mut b = Bucket::new(t0, RATE);
        assert_eq!((0..100).filter(|_| b.take(t0)).count(), 20, "a full bucket is a burst of 20");
        assert!(!b.take(t0 + Duration::from_millis(10)), "10 ms refills a fifth of a token");
        assert!(b.take(t0 + Duration::from_millis(60)), "50 ms more makes one token");
        let later = t0 + Duration::from_secs(10);
        assert_eq!((0..100).filter(|_| b.take(later)).count(), 20, "saving up stops at 20");
        // Steady flood for 1 s at 1 kHz: the 20 refilled (no burst left) plus rounding.
        let n = (1..=1000).filter(|i| b.take(later + Duration::from_millis(*i))).count();
        assert!((19..=21).contains(&n), "{n}");
    }

    #[test]
    fn stale_navigation_is_dropped() {
        let (mut g, _) = gate_on("https://example.com/a");
        let stall = |nav: u64| format!(r#"{{"kind":"stall","nav":{nav},"video":"v","time":1}}"#);
        assert!(g.message(&stall(1), 60).is_ok());
        g.commit("https://example.com/b");
        assert_eq!(g.message(&stall(1), 60), Err(Refused::Stale));
        assert_eq!(g.message(&stall(3), 60), Err(Refused::Stale), "a future number is no better");
        assert!(g.message(&stall(2), 60).is_ok());
    }

    #[test]
    fn only_the_main_frame_of_the_current_origin() {
        let (mut g, now) = gate_on("http://127.0.0.1:8080/page?x=1");
        assert_eq!(g.source(false, o("http", "127.0.0.1", 8080).as_ref(), now), Err(Refused::Frame));
        for wrong in [o("https", "127.0.0.1", 8080), o("http", "127.0.0.1", 8081), o("http", "localhost", 8080), o("http", "127.0.0.1", 0), None] {
            assert_eq!(g.source(true, wrong.as_ref(), now), Err(Refused::Origin), "{wrong:?}");
        }
        assert!(g.source(true, o("HTTP", "127.0.0.1", 8080).as_ref(), now).is_ok());
        // Default ports are 0 on both sides; IPv6 hosts match with or without brackets.
        let (mut g, now) = gate_on("https://www.youtube.com/watch?v=x");
        assert!(g.source(true, o("https", "www.youtube.com", 0).as_ref(), now).is_ok());
        let (mut g, now) = gate_on("http://[::1]:9000/");
        assert!(g.source(true, o("http", "::1", 9000).as_ref(), now).is_ok());
        // Before any commit there is no origin, so nothing passes; neither does an opaque origin.
        let mut g = Gate::new(now);
        assert_eq!(g.source(true, o("https", "example.com", 0).as_ref(), now), Err(Refused::Origin));
        assert_eq!(o("", "", 0), None);
        assert_eq!(o("https", "example.com", 70000), None);
    }

    #[test]
    fn watchdog_only_on_youtube_over_https() {
        for yes in ["https://www.youtube.com/watch?v=x", "https://youtube.com/", "https://m.youtube.com/watch?v=x"] {
            assert!(wants_watchdog(yes), "{yes}");
        }
        for no in ["http://www.youtube.com/watch?v=x", "https://notyoutube.com/watch", "https://youtube.com.evil.org/watch", "https://www.youtube-nocookie.com/embed/x", "about:blank", "junk"] {
            assert!(!wants_watchdog(no), "{no}");
        }
    }

    #[test]
    fn script_gets_its_arguments() {
        assert!(script(3, "text").ends_with("(3,\"text\")"));
    }
}
