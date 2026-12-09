//! Address autofill (plan 2026-12-03-autofill, P2, Sec). Edit > AutoFill Address... (a native menu
//! item with no key, like Fill Password) starts one fill for the tab Ali is looking at, on its own
//! thread. Filling is disclosure: the site gets every value Ali confirms and can keep it.
//! 1. The click, read on the main thread (menu::direct): no current event, or a Claude-tagged one,
//!    refuses (`trigger_ok`). The tab is recorded as the
//!    password fill does (fill::record: active, not Claude's, not hidden, https). If any page of its
//!    popup family ran a Claude script, Iron refuses with no reload.
//! 2. autofill.js "scan" runs once in Iron's private world, main frame only: the focused field's
//!    section, with each field's descriptor, whether it is visible now (step 3 of the plan) and
//!    whether it already holds text. The page keeps nothing of Iron until then.
//! 3. The target set is fixed now: classified (autofill/classify.rs), visible, empty, with a value
//!    to give. Two targets of one kind refuse the whole form.
//! 4. The preview: a native sheet on the window (never the page) naming the origin, the profile and
//!    each field with its exact value, plus the fields left out and why. Fill counts only a click or
//!    Return that is not Claude-tagged, in the sheet, 0.5 s or more after it showed (`accept`).
//!    While it is open the tab is checked every 200 ms; any change closes it.
//! 5. On Fill: Touch ID first (mac/auth.rs, Touch ID only; no Touch ID, no fill), then the tab
//!    must still be the same. Then, on the main thread in one turn: the navigation number, then tabs::seal_if_same (it
//!    refuses a scripted family and reloads those pages), then autofill.js "fill", which marks every
//!    target for agent.js first and then writes in DOM order with a check before each write.
//! Anything else drops autofill.js's kept elements and observer, so nothing stays at idle.
use super::fill::{self, Busy, Gone, Rec, Turn, FILLING};
use crate::autofill::classify::{self, Field, Kind};
use crate::autofill::{self as store, Address};
use crate::passwords::CHANGED;
use crate::tabs;
use serde::Deserialize;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::AppHandle;

const AUTOFILL_JS: &str = include_str!("autofill.js");
/// How long the preview stays open, and how often the tab is checked meanwhile.
const PREVIEW_LIMIT: Duration = Duration::from_secs(120);
const LOOK: Duration = Duration::from_millis(200);
/// Fill does nothing before the preview has been up this long.
pub const MIN_SHOWN: Duration = Duration::from_millis(500);
const MAX_FIELDS: usize = 60;
/// The page's own label for a field, as the preview shows it (untrusted).
const LABEL_SHOWN: usize = 40;

pub const CLAUDE_EVENT: &str = "That AutoFill request did not come from you. Nothing was filled.";
pub const NO_EVENT: &str = "Iron could not tell that you chose AutoFill. Nothing was filled. Try again from the Edit menu.";
pub const NOT_SHOWN: &str = "Iron could not show every value in the preview. Nothing was filled.";
pub const NO_TOUCH: &str = "Iron fills addresses only after Touch ID. Nothing was filled.";
pub const TOUCH_NO: &str = "Touch ID did not confirm. Nothing was filled.";
pub const NOT_HERE: &str = "Iron fills addresses only in the tab you are looking at.";
pub const CLAUDE_TAB: &str = "Iron does not fill addresses in a tab Claude uses.";
pub const NOT_HTTPS: &str = "AutoFill works only on https pages.";
pub const SCRIPTED: &str = "Claude ran a script on this page. Reload it, then try AutoFill.";
pub const RACE: &str = "Claude ran a script here, so the page loads again. Nothing was filled.";
pub const NO_FIELD: &str = "Click a field in the address form first.";
pub const FRAME: &str = "AutoFill works only on fields in the page itself.";
pub const BIG: &str = "This form has too many fields for AutoFill.";
pub const NONE_SAVED: &str = "Save an address in Settings first.";
pub const NOTHING: &str = "Iron found no empty field on screen that it can fill.";
pub const FAILED: &str = "Iron could not fill this page.";
pub const UNSURE: &str = "Iron could not tell if the fill worked. Check the page.";

/// How many times autofill.js ran (the selftest's no-script-at-load line).
pub static RUNS: AtomicUsize = AtomicUsize::new(0);

// ---- step 1: the trigger ----

/// The menu click is Ali's: there is a current event (read on the main thread) and Claude did not
/// make it. No event (off the main thread, or none at all) refuses. Selftest control `noaftag` skips
/// the check.
pub fn trigger_ok(current: Option<u64>) -> bool {
    current.is_some_and(|t| !super::input::is_ours(t)) || crate::agent_tools::dev_control("noaftag")
}

/// Edit > AutoFill Address... Called by menu::direct on the main thread (not the menu queue, whose
/// worker has no current event). Never blocks.
pub fn start(app: &AppHandle) {
    let current = objc2::MainThreadMarker::new().and_then(|mtm| objc2_app_kit::NSApplication::sharedApplication(mtm).currentEvent()).map(|e| e.timestamp().to_bits());
    if !trigger_ok(current) {
        return fill::note(app, if current.is_some() { CLAUDE_EVENT } else { NO_EVENT });
    }
    // The front window's tab only, and not while that window is minimized or hidden (wins.rs).
    let tab = match crate::wins::front_ok(app) {
        Ok(tab) => tab,
        Err(e) => return fill::note(app, e),
    };
    if FILLING.swap(true, Ordering::SeqCst) {
        return fill::note(app, fill::UNDER_WAY);
    }
    fill::note(app, "");
    let a = app.clone();
    let spawned = std::thread::Builder::new().name("af-fill".into()).spawn(move || {
        let _busy = Busy;
        match run(&a, Some(tab)) {
            Ok(m) | Err(m) => fill::note(&a, &m),
        }
    });
    if spawned.is_err() {
        FILLING.store(false, Ordering::SeqCst);
        fill::note(app, FAILED);
    }
}

/// The whole fill, blocking: Ok with the result sentence, Err with why nothing (more) was filled.
/// Never on the main thread. The selftest calls it directly (with FILLING its own business). `tab`: the
/// tab `start` checked (wins::front_ok); None (selftest): the front window's active tab now.
pub fn run(app: &AppHandle, tab: Option<u32>) -> Result<String, String> {
    if objc2::MainThreadMarker::new().is_some() {
        return Err(FAILED.into());
    }
    let rec = fill::record(app, tab).map_err(|e| match e {
        tabs::FILL_NOT_HERE => NOT_HERE,
        tabs::FILL_CLAUDE => CLAUDE_TAB,
        crate::passwords::NOT_HTTPS => NOT_HTTPS,
        e => e,
    })?;
    let (key, fields) = scan(app, &rec)?;
    let r = after_scan(app, &rec, &key, &fields);
    if r.is_err() {
        drop_state(app, &rec);
    }
    r
}

fn after_scan(app: &AppHandle, rec: &Rec, key: &str, fields: &[Scanned]) -> Result<String, String> {
    duplicates(fields)?;
    // The Keychain read (the first in a session may show its prompt), off the main thread.
    let list = store::list()?;
    if list.is_empty() {
        return Err(NONE_SAVED.into());
    }
    let plans: Vec<Vec<Row>> = list.iter().map(|a| plan(fields, a)).collect();
    if plans.iter().all(|p| !p.iter().any(|r| r.why == Why::Fill)) {
        return Err(NOTHING.into());
    }
    fill::same(app, rec)?;
    let title = format!("Fill on {}, profile {}", rec.origin.as_str(), profile_name());
    let texts: Vec<String> = plans.iter().map(|p| rows_text(p)).collect();
    let names: Vec<String> = list.iter().map(Address::label).collect();
    let pick = preview(app, rec, &title, &names, &texts)?;
    let rows = plans.get(pick).ok_or(FAILED)?;
    touch(rec)?;
    // Touch ID can take a while: the tab must still be the one Ali checked.
    fill::same(app, rec)?;
    fill_now(app, rec, key, rows)
}

/// Fill pressed: Touch ID before any write, as the password fill (mac/auth.rs: Touch ID only, no Mac
/// password; no Touch ID means no fill). This is what a program sending real clicks and keys cannot
/// pass. Selftest control `noaftouch` skips it.
fn touch(rec: &Rec) -> Result<(), &'static str> {
    if crate::agent_tools::dev_control("noaftouch") {
        return Ok(());
    }
    let host = fill::bare_host(&rec.origin).ok_or(NOT_HTTPS)?;
    match crate::mac::auth::touch_id_address(host) {
        Ok(()) => Ok(()),
        Err(crate::mac::auth::AuthError::Unavailable) => Err(NO_TOUCH),
        Err(_) => Err(TOUCH_NO),
    }
}

fn profile_name() -> String {
    crate::profiles::menu_list().into_iter().find(|(_, _, on)| *on).map_or_else(|| "Default".into(), |(_, n, _)| crate::confirm::clean(&n, 40))
}

// ---- step 2: the scan ----

#[derive(Deserialize, Clone, Debug)]
pub struct Scanned {
    #[serde(flatten)]
    pub f: Field,
    #[serde(default)]
    pub vis: bool,
    #[serde(default)]
    pub text: bool,
}

#[derive(Deserialize)]
struct ScanOut {
    r: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    fields: Vec<Scanned>,
}

/// autofill.js called as (OP, ORIGIN, KEY, PLAN), all JSON.
fn script(op: &str, origin: &str, key: Option<&str>, plan: &serde_json::Value) -> String {
    let j = |v: serde_json::Value| v.to_string();
    let js = AUTOFILL_JS;
    // Selftest controls: no marks for agent.js (noafmark), no check before each write (noafcheck),
    // targets bound by tag, type, name and autocomplete only (noafbind), no filter, mask or ink test (noafstyle).
    #[cfg(feature = "selftest")]
    let js = &[("noafmark", MARK_RULE, ""), ("noafcheck", CHECK_RULE, ""), ("noafbind", BIND_RULE, "var BIND = false;"), ("noafstyle", STYLE_RULE, "var STYLE = false;")].iter().fold(js.to_string(), |js, (c, rule, to)| if crate::agent_tools::dev_control(c) { js.replacen(rule, to, 1) } else { js });
    format!("{js}({},{},{},{plan})", j(op.into()), j(origin.into()), j(key.into()))
}

#[cfg(any(test, feature = "selftest"))]
const MARK_RULE: &str = "plan.forEach(function (p) { WeakSet.prototype.add.call(window.__ironFilled, s.els[p.i]); });";
#[cfg(any(test, feature = "selftest"))]
const CHECK_RULE: &str = "changed() || !still(p.i) || ";
#[cfg(any(test, feature = "selftest"))]
const BIND_RULE: &str = "var BIND = true;";
#[cfg(any(test, feature = "selftest"))]
const STYLE_RULE: &str = "var STYLE = true;";

/// Run autofill.js on the recorded page (main thread, one turn) and wait for its answer.
fn eval(app: &AppHandle, rec: &Rec, js: String, step: impl FnOnce(&AppHandle) -> Result<(), &'static str> + Send + 'static) -> Result<String, String> {
    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    let (a, label, nav) = (app.clone(), format!("tab-{}", rec.spot.id), rec.nav);
    let turn = Turn::queue(app, move || {
        let found = super::channel::view_of(&label).filter(|(_, now)| *now == nav);
        let Some((view, _)) = found else {
            let _ = tx.send(Err(CHANGED.into()));
            return;
        };
        if let Err(e) = step(&a) {
            let _ = tx.send(Err(e.into()));
            return;
        }
        RUNS.fetch_add(1, Ordering::SeqCst);
        let t = tx.clone();
        super::channel::eval(&view, &js, super::channel::MAX_AGENT, move |r| {
            let _ = t.send(r);
        });
    })?;
    match turn.wait(&rx) {
        Ok(r) => r,
        Err(Gone::Cancelled) => Err(FAILED.into()),
        Err(Gone::NoAnswer) => Err(UNSURE.into()),
    }
}

/// Is any page of tab `label`'s popup family running a Claude script now? Main thread.
fn family_scripted(app: &AppHandle, label: &str) -> bool {
    tabs::family_of(app, label).iter().any(|(id, _)| super::channel::is_scripted(&format!("tab-{id}")))
}

fn scan(app: &AppHandle, rec: &Rec) -> Result<(String, Vec<Scanned>), String> {
    let label = format!("tab-{}", rec.spot.id);
    let js = script("scan", rec.origin.as_str(), None, &serde_json::Value::Null);
    // Step 1's last look, in the same turn as the scan: a scripted family is refused, no reload.
    let text = eval(app, rec, js, move |a| if family_scripted(a, &label) && !crate::agent_tools::dev_control("fillscripted") { Err(SCRIPTED) } else { Ok(()) })?;
    parse_scan(&text)
}

/// The scan's answer, checked as untrusted (its strings came from the page).
pub fn parse_scan(text: &str) -> Result<(String, Vec<Scanned>), String> {
    let out: ScanOut = serde_json::from_str(text).map_err(|_| FAILED)?;
    match out.r.as_str() {
        "ok" => {}
        "frame" => return Err(FRAME.into()),
        "nofield" => return Err(NO_FIELD.into()),
        "big" => return Err(BIG.into()),
        _ => return Err(CHANGED.into()),
    }
    let short = |s: &str| s.chars().count() <= 60;
    let ok = out.key.len() == 16
        && out.key.bytes().all(|b| b.is_ascii_hexdigit())
        && !out.fields.is_empty()
        && out.fields.len() <= MAX_FIELDS
        && out.fields.iter().all(|s| {
            let f = &s.f;
            [&f.tag, &f.typ, &f.ac, &f.name, &f.id, &f.label, &f.ph].iter().all(|x| short(x)) && f.opts.len() <= 300 && f.opts.iter().all(|(v, t)| short(v) && short(t))
        });
    if !ok {
        return Err(FAILED.into());
    }
    Ok((out.key, out.fields))
}

// ---- step 3: the target set ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    Fill,
    OffScreen,
    HasText,
    NoMatch,
    NoValue,
    NoOption,
    TooLong,
}

#[derive(Clone, Debug)]
pub struct Row {
    /// The field's place in the scan.
    pub i: usize,
    pub kind: Option<Kind>,
    /// The page's label for it, cleaned, for the preview.
    pub page: String,
    pub value: String,
    pub why: Why,
    /// A select's option: (index, value, text) as the scan saw them.
    pub opt: Option<(usize, String, String)>,
}

/// The fields that would be targets for some address: classified, visible and empty.
fn would_target(s: &Scanned) -> Option<Kind> {
    classify::kind(&s.f).filter(|_| s.vis && !s.text)
}

/// Two would-be targets of one kind: the whole form is refused.
pub fn duplicates(fields: &[Scanned]) -> Result<(), String> {
    let mut seen: Vec<Kind> = vec![];
    for k in fields.iter().filter_map(would_target) {
        if seen.contains(&k) {
            return Err(format!("This form has two {} fields. Iron did not fill it.", k.shown()));
        }
        seen.push(k);
    }
    Ok(())
}

/// What each field would get from `a`, and why the others get nothing.
pub fn plan(fields: &[Scanned], a: &Address) -> Vec<Row> {
    fields
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let f = &s.f;
            let shown = [&f.label, &f.ph, &f.name, &f.id].into_iter().find(|x| !x.trim().is_empty()).map_or(String::new(), |x| crate::confirm::clean(x, LABEL_SHOWN));
            let kind = classify::kind(f);
            let value = kind.map_or(String::new(), |k| k.value(a, f.tag == "textarea"));
            let mut row = Row { i, kind, page: shown, value, why: Why::Fill, opt: None };
            row.why = match kind {
                None => Why::NoMatch,
                Some(_) if s.text => Why::HasText,
                Some(_) if !s.vis => Why::OffScreen,
                Some(_) if row.value.is_empty() => Why::NoValue,
                Some(k) if f.tag == "select" => match classify::pick_option(&f.opts, k, &row.value) {
                    Some(o) => {
                        let (v, t) = f.opts[o].clone();
                        row.opt = Some((o, v, t));
                        Why::Fill
                    }
                    None => Why::NoOption,
                },
                Some(_) if f.max >= 0 && row.value.encode_utf16().count() as i64 > f.max => Why::TooLong,
                Some(_) => Why::Fill,
            };
            row
        })
        .collect()
}

/// The preview's rows for one address: each target with its exact value, then the rest and why.
pub fn rows_text(rows: &[Row]) -> String {
    let name = |r: &Row| r.kind.map_or("Not an address field", Kind::shown);
    let page = |r: &Row| if r.page.is_empty() { "(no label)".to_string() } else { format!("\u{201C}{}\u{201D}", r.page) };
    let mut out = String::from("Will fill:\n");
    for r in rows.iter().filter(|r| r.why == Why::Fill) {
        let lines = r.value.lines().count();
        let v = r.value.lines().collect::<Vec<_>>().join(" / ");
        let more = if lines > 1 { format!(" ({lines} lines)") } else { String::new() };
        // The same 60 characters autofill.js compares before it picks the option.
        let opt = r.opt.as_ref().map_or(String::new(), |(_, _, t)| format!(" (the choice {})", crate::confirm::clean(t, 60)));
        out.push_str(&format!("  {} {}: {v}{more}{opt}\n", name(r), page(r)));
    }
    let left: Vec<&Row> = rows.iter().filter(|r| r.why != Why::Fill).collect();
    if !left.is_empty() {
        out.push_str("Not filled:\n");
        for r in left {
            let why = match r.why {
                Why::OffScreen => "not on screen, not filled",
                Why::HasText => "already holds text, never overwritten",
                Why::NoMatch => "no match",
                Why::NoValue => "nothing saved for it",
                Why::NoOption => "no choice matches",
                Why::TooLong => "the value is too long for it",
                Why::Fill => "",
            };
            out.push_str(&format!("  {} {}: {why}\n", name(r), page(r)));
        }
    }
    out
}

// ---- step 4: the preview ----

struct Ask {
    id: u64,
    n: usize,
    /// Some(Some(i)): Fill with address i. Some(None): Cancel.
    answer: Option<Option<usize>>,
    /// Why the sheet refused itself (a value it could not show), if it did.
    why: Option<&'static str>,
}

static ASK: Mutex<Option<Ask>> = Mutex::new(None);
static ASK_CV: Condvar = Condvar::new();
static ASK_ID: AtomicU64 = AtomicU64::new(0);

fn asks() -> MutexGuard<'static, Option<Ask>> {
    ASK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Fill counts only if the event that pressed it is a click or key that Claude did not make, in the
/// sheet (`sheet` its window number, never one that is not on screen), and the sheet has been up
/// MIN_SHOWN. Pure: the selftest feeds it made-up events. Control `noafpanel` skips the Claude check.
pub fn accept(kind: Option<objc2_app_kit::NSEventType>, ts_bits: u64, window: isize, sheet: isize, shown: Duration) -> bool {
    use objc2_app_kit::NSEventType;
    let real = matches!(kind, Some(NSEventType::LeftMouseDown | NSEventType::LeftMouseUp | NSEventType::KeyDown));
    let claude = super::input::is_ours(ts_bits) && !crate::agent_tools::dev_control("noafpanel");
    real && !claude && sheet > 0 && window == sheet && shown >= MIN_SHOWN
}

/// The answer from the sheet (or the selftest's seam), once, for the preview that is open.
fn answer(id: u64, pick: Option<usize>) {
    answer_why(id, pick, None);
}

fn answer_why(id: u64, pick: Option<usize>, why: Option<&'static str>) {
    let mut g = asks();
    if let Some(a) = g.as_mut().filter(|a| a.id == id && a.answer.is_none()) {
        a.answer = Some(pick.filter(|i| *i < a.n));
        a.why = why;
        ASK_CV.notify_all();
    }
}

/// Show the preview and wait: Ok(the address picked) on Fill, Err otherwise (Cancel, a change, time).
fn preview(app: &AppHandle, rec: &Rec, title: &str, names: &[String], texts: &[String]) -> Result<usize, String> {
    let id = ASK_ID.fetch_add(1, Ordering::SeqCst) + 1;
    *asks() = Some(Ask { id, n: names.len(), answer: None, why: None });
    let (label, title, names, texts) = (format!("tab-{}", rec.spot.id), title.to_string(), names.to_vec(), texts.to_vec());
    #[cfg(feature = "selftest")]
    {
        *test::SHOWN.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, title.clone(), texts.clone()));
    }
    let a = app.clone();
    let _ = app.run_on_main_thread(move || sheet::show(&a, &label, id, &title, &names, &texts));
    let end = Instant::now() + PREVIEW_LIMIT;
    let r = loop {
        {
            let g = asks();
            match g.as_ref().filter(|a| a.id == id).map(|a| (a.answer, a.why)) {
                Some((Some(Some(i)), _)) => break Ok(i),
                Some((Some(None), why)) => break Err(why.unwrap_or_default().to_string()),
                None => break Err(String::new()),
                Some((None, _)) => drop(ASK_CV.wait_timeout(g, LOOK)),
            }
        }
        if let Err(e) = fill::same(app, rec) {
            break Err(e.into());
        }
        if Instant::now() >= end {
            break Err(String::new());
        }
    };
    let mut g = asks();
    if g.as_ref().is_some_and(|a| a.id == id) {
        *g = None;
    }
    drop(g);
    #[cfg(feature = "selftest")]
    {
        *test::SHOWN.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    let _ = app.run_on_main_thread(move || sheet::close(id));
    r
}

/// The native sheet. Built on the main thread; never shown in a selftest build (hidden runs show
/// no panel), where `test::press` stands in for the buttons.
mod sheet {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
    use objc2::{define_class, msg_send, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSApplication, NSTextField, NSView, NSWindow};
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
    use std::cell::RefCell;
    use std::time::Instant;
    use tauri::{AppHandle, Manager};

    struct Open {
        id: u64,
        alert: Retained<NSAlert>,
        text: Retained<NSTextField>,
        texts: Vec<String>,
        /// The address the pop-up shows now.
        cur: std::cell::Cell<usize>,
        _target: Retained<Target>,
    }

    thread_local! {
        static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and Target has no ivars.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "IronAutofillPickTarget"]
        struct Target;

        // SAFETY: NSObjectProtocol has no safety requirements.
        unsafe impl NSObjectProtocol for Target {}

        impl Target {
            // SAFETY: an action method: AppKit passes the pop-up button.
            #[unsafe(method(picked:))]
            fn picked(&self, popup: &AnyObject) {
                // SAFETY: NSPopUpButton's indexOfSelectedItem is an NSInteger.
                let i: isize = unsafe { msg_send![popup, indexOfSelectedItem] };
                OPEN.with(|o| {
                    if let Some(o) = o.borrow().as_ref() {
                        if let Some((i, t)) = usize::try_from(i).ok().and_then(|i| Some((i, o.texts.get(i)?))) {
                            o.text.setStringValue(&NSString::from_str(t));
                            o.cur.set(i);
                        }
                    }
                });
            }
        }
    );

    const WIDTH: f64 = 460.0;
    /// The text's width (room for the scroller) and the most of it on screen before it scrolls.
    const TEXT_W: f64 = WIDTH - 20.0;
    const VISIBLE_MAX: f64 = 420.0;

    /// The height `text` needs to show `t` in full at its wrap width (AppKit's own measure).
    fn fitting(text: &NSTextField, t: &str) -> f64 {
        text.setStringValue(&NSString::from_str(t));
        // SAFETY: NSView's fittingSize returns an NSSize.
        let s: NSSize = unsafe { msg_send![text, fittingSize] };
        s.height
    }

    pub(super) fn show(app: &AppHandle, label: &str, id: u64, title: &str, names: &[String], texts: &[String]) {
        let Some(mtm) = MainThreadMarker::new() else { return super::answer(id, None) };
        let Some(view) = app.get_webview(label) else { return super::answer(id, None) };
        let Ok(p) = view.window().ns_window() else { return super::answer(id, None) };
        // SAFETY: the pointer is the live NSWindow of this view's window, on the main thread.
        let window = unsafe { &*(p as *const NSWindow) };
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str("Check every value. The site gets them all and can keep them."));
        let fill = alert.addButtonWithTitle(&NSString::from_str("Fill"));
        let cancel = alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        cancel.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        // Fill (Return) waits MIN_SHOWN, so a press already under way cannot land on it.
        fill.setEnabled(false);
        let text = NSTextField::wrappingLabelWithString(&NSString::from_str(&texts[0]), mtm);
        text.setPreferredMaxLayoutWidth(TEXT_W);
        text.setSelectable(true);
        // Every value in full: the text is as tall as the tallest address needs, inside a scroll view.
        // A height AppKit cannot give means a value Ali might not see, so no Fill at all.
        let need = texts.iter().map(|t| fitting(&text, t)).fold(0.0, f64::max).ceil();
        text.setStringValue(&NSString::from_str(&texts[0]));
        if !(need.is_finite() && need > 0.0) {
            return super::answer_why(id, None, Some(super::NOT_SHOWN));
        }
        // Selftest control `afclip`: the old fixed cap, so a long preview is cut.
        let doc_h = if crate::agent_tools::dev_control("afclip") { need.min(600.0) } else { need };
        let h = doc_h.min(VISIBLE_MAX);
        if doc_h > h {
            alert.setInformativeText(&NSString::from_str("Check every value (scroll to see them all). The site gets them all and can keep them."));
        }
        let Some(scroll_cls) = objc2::runtime::AnyClass::get(c"NSScrollView") else { return super::answer_why(id, None, Some(super::NOT_SHOWN)) };
        let this = mtm.alloc::<Target>().set_ivars(());
        // SAFETY: NSObject's init on a freshly allocated object.
        let target: Retained<Target> = unsafe { msg_send![super(this), init] };
        let pop_h = if names.len() > 1 { 30.0 } else { 0.0 };
        let boxv = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(WIDTH, h + pop_h)));
        text.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(TEXT_W, doc_h)));
        // SAFETY: NSScrollView's alloc, initWithFrame:, setHasVerticalScroller:, setDrawsBackground: and
        // setDocumentView: take the documented types; the scroll view keeps the text alive.
        unsafe {
            let a: objc2::rc::Allocated<AnyObject> = msg_send![scroll_cls, alloc];
            let sv: Retained<AnyObject> = msg_send![a, initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(WIDTH, h))];
            let () = msg_send![&*sv, setHasVerticalScroller: true];
            let () = msg_send![&*sv, setDrawsBackground: false];
            let () = msg_send![&*sv, setDocumentView: &*text];
            let () = msg_send![&*boxv, addSubview: &*sv];
            // The text is not flipped: its top is at doc_h, so start the view there.
            let () = msg_send![&*text, scrollPoint: NSPoint::new(0.0, doc_h - h)];
        }
        if names.len() > 1 {
            if let Some(cls) = objc2::runtime::AnyClass::get(c"NSPopUpButton") {
                // SAFETY: NSPopUpButton's alloc, initWithFrame:pullsDown:, addItemWithTitle:, setTarget:
                // and setAction: take the documented types; the target is kept alive in OPEN.
                unsafe {
                    let a: objc2::rc::Allocated<AnyObject> = msg_send![cls, alloc];
                    let pop: Retained<AnyObject> = msg_send![a, initWithFrame: NSRect::new(NSPoint::new(0.0, h + 2.0), NSSize::new(WIDTH, 26.0)), pullsDown: false];
                    for n in names {
                        let () = msg_send![&*pop, addItemWithTitle: &*NSString::from_str(n)];
                    }
                    let () = msg_send![&*pop, setTarget: &*target];
                    let () = msg_send![&*pop, setAction: objc2::sel!(picked:)];
                    let () = msg_send![&*boxv, addSubview: &*pop];
                }
            }
        }
        alert.setAccessoryView(Some(&boxv));
        // The 0.5 s starts once the sheet is up (after beginSheet), not when it was built. Unset: no Fill.
        let shown: std::rc::Rc<std::cell::Cell<Option<Instant>>> = std::rc::Rc::new(std::cell::Cell::new(None));
        let started = shown.clone();
        let sheet_window = alert.window();
        let done = block2::RcBlock::new(move |r: objc2_app_kit::NSModalResponse| {
            let picked = OPEN.with(|o| o.borrow().as_ref().filter(|o| o.id == id).map(|o| o.cur.get()));
            let ev = MainThreadMarker::new().and_then(|mtm| NSApplication::sharedApplication(mtm).currentEvent());
            let ok = r == NSAlertFirstButtonReturn && started.get().is_some_and(|t| ev.as_ref().is_some_and(|e| super::accept(Some(e.r#type()), e.timestamp().to_bits(), e.windowNumber(), sheet_window.windowNumber(), t.elapsed())));
            OPEN.with(|o| {
                if o.borrow().as_ref().is_some_and(|o| o.id == id) {
                    *o.borrow_mut() = None;
                }
            });
            super::answer(id, if ok { picked } else { None });
        });
        OPEN.with(|o| *o.borrow_mut() = Some(Open { id, alert: alert.clone(), text, texts: texts.to_vec(), cur: std::cell::Cell::new(0), _target: target }));
        #[cfg(not(feature = "selftest"))]
        {
            alert.beginSheetModalForWindow_completionHandler(window, Some(&done));
            shown.set(Some(Instant::now()));
            let f = fill.clone();
            crate::mac::names::later(super::MIN_SHOWN.as_millis() as u64, move || {
                if OPEN.with(|o| o.borrow().as_ref().is_some_and(|o| o.id == id)) {
                    f.setEnabled(true);
                }
            });
        }
        #[cfg(feature = "selftest")]
        let _ = (window, done, fill, shown);
    }

    /// The open preview's text: (its height, the height AppKit's cell measure needs for the tallest
    /// address, whether it sits in a scroll view, whether it shows the current address's text whole).
    /// Main thread; selftest only.
    #[cfg(feature = "selftest")]
    pub(super) fn layout() -> Option<(f64, f64, bool, bool)> {
        OPEN.with(|o| {
            let o = o.borrow();
            let o = o.as_ref()?;
            let (frame, cur) = (o.text.frame(), o.texts.get(o.cur.get())?.clone());
            let shows = o.text.stringValue().to_string() == cur;
            // SAFETY: NSControl's cell and NSCell's cellSizeForBounds: (NSRect in, NSSize out).
            let need = o.texts.iter().map(|t| {
                o.text.setStringValue(&NSString::from_str(t));
                let cell: Retained<AnyObject> = unsafe { msg_send![&*o.text, cell] };
                let s: NSSize = unsafe { msg_send![&*cell, cellSizeForBounds: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(frame.size.width, 1.0e7))] };
                s.height
            });
            let need = need.fold(0.0, f64::max);
            o.text.setStringValue(&NSString::from_str(&cur));
            // SAFETY: NSView's enclosingScrollView returns an NSScrollView or nil.
            let sv: Option<Retained<AnyObject>> = unsafe { msg_send![&*o.text, enclosingScrollView] };
            Some((frame.size.height, need, sv.is_some(), shows))
        })
    }

    /// Close preview `id` if it is still up (it answers Cancel if it had no answer).
    pub(super) fn close(id: u64) {
        let open = OPEN.with(|o| o.borrow_mut().take_if(|o| o.id == id));
        if let Some(o) = open {
            let w = o.alert.window();
            if let Some(parent) = w.sheetParent() {
                parent.endSheet_returnCode(&w, objc2_app_kit::NSModalResponseCancel);
            }
        }
    }
}

// ---- step 5: the fill ----

#[derive(Deserialize)]
struct FillOut {
    r: String,
    #[serde(default)]
    filled: Vec<usize>,
}

fn fill_now(app: &AppHandle, rec: &Rec, key: &str, rows: &[Row]) -> Result<String, String> {
    let targets: Vec<&Row> = rows.iter().filter(|r| r.why == Why::Fill).collect();
    let plan: Vec<serde_json::Value> = targets
        .iter()
        .map(|r| {
            let (o, ov, ot) = r.opt.clone().map_or((-1i64, String::new(), String::new()), |(o, v, t)| (o as i64, v, t));
            serde_json::json!({"i": r.i, "v": r.value, "o": o, "ov": ov, "ot": ot})
        })
        .collect();
    let js = script("fill", rec.origin.as_str(), Some(key), &serde_json::Value::Array(plan));
    let (spot, label) = (rec.spot.clone(), format!("tab-{}", rec.spot.id));
    #[cfg(feature = "selftest")]
    test::hold();
    // Step 5, in the eval's turn: the navigation number (eval), then the seal under the tab lock.
    let text = eval(app, rec, js, move |a| {
        let scripted = family_scripted(a, &label) && !crate::agent_tools::dev_control("fillscripted");
        if tabs::seal_if_same(a, &spot, crate::claude::job_tab()) {
            Ok(())
        } else if scripted {
            Err(RACE)
        } else {
            Err(CHANGED)
        }
    });
    tabs::sealed_now(app);
    let out: FillOut = serde_json::from_str(&text?).map_err(|_| UNSURE)?;
    let names: Vec<&str> = out.filled.iter().filter_map(|i| rows.get(*i)).map(|r| r.kind.map_or("?", Kind::shown)).collect();
    match out.r.as_str() {
        "done" if out.filled.len() == targets.len() => Ok(format!("Filled {} field{}.", names.len(), if names.len() == 1 { "" } else { "s" })),
        "stopped" | "done" if !out.filled.is_empty() => Err(format!("Filled {} of {} ({}). The page changed, so Iron stopped.", out.filled.len(), targets.len(), names.join(", ").to_lowercase())),
        _ => Err(CHANGED.into()),
    }
}

/// Drop autofill.js's kept elements and observer (Cancel, a refusal). Best effort.
fn drop_state(app: &AppHandle, rec: &Rec) {
    let js = script("drop", rec.origin.as_str(), None, &serde_json::Value::Null);
    let _ = eval(app, rec, js, |_| Ok(()));
}

#[cfg(feature = "selftest")]
pub mod test {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    /// The open preview: (id, title, one text per address).
    pub static SHOWN: Mutex<Option<(u64, String, Vec<String>)>> = Mutex::new(None);
    /// Hold the fill right before step 5 until GO (the race line).
    pub static HOLD: AtomicBool = AtomicBool::new(false);
    pub static HELD: AtomicBool = AtomicBool::new(false);
    pub static GO: AtomicBool = AtomicBool::new(false);

    /// The open sheet's text layout (sheet::layout), waiting up to 5 s for the sheet to be built.
    pub fn layout(app: &tauri::AppHandle) -> Option<(f64, f64, bool, bool)> {
        let t = std::time::Instant::now();
        while t.elapsed() < std::time::Duration::from_secs(5) {
            let (tx, rx) = std::sync::mpsc::channel();
            let _ = app.run_on_main_thread(move || {
                let _ = tx.send(super::sheet::layout());
            });
            if let Ok(Some(l)) = rx.recv_timeout(std::time::Duration::from_secs(2)) {
                return Some(l);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        None
    }

    /// Ali's press in the preview (the sheet is never shown in a selftest build): Fill with address
    /// `pick`, or Cancel (None).
    pub fn press(pick: Option<usize>) {
        if let Some((id, ..)) = *SHOWN.lock().unwrap_or_else(|e| e.into_inner()) {
            super::answer(id, pick);
        }
    }

    pub(super) fn hold() {
        if !HOLD.load(Ordering::SeqCst) {
            return;
        }
        HELD.store(true, Ordering::SeqCst);
        let t = std::time::Instant::now();
        while !GO.swap(false, Ordering::SeqCst) && t.elapsed() < std::time::Duration::from_secs(20) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        HOLD.store(false, Ordering::SeqCst);
        HELD.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(tag: &str, typ: &str, ac: &str, label: &str, vis: bool, text: bool) -> Scanned {
        Scanned { f: Field { tag: tag.into(), typ: typ.into(), ac: ac.into(), label: label.into(), max: -1, ..Default::default() }, vis, text }
    }

    fn addr() -> Address {
        Address { given: "Test".into(), family: "Fixture".into(), street1: "1 Example Way".into(), city: "Springfield".into(), state: "TX".into(), zip: "75001".into(), ..Default::default() }
    }

    #[test]
    fn plan_rows_and_reasons() {
        let mut sel = s("select", "", "address-level1", "State", true, false);
        sel.f.opts = vec![("".into(), "Pick".into()), ("TX".into(), "Texas".into())];
        let mut zip = s("input", "text", "postal-code", "ZIP", true, false);
        zip.f.max = 3;
        let fields = vec![s("input", "text", "given-name", "First \u{202E}name", true, false), s("input", "text", "family-name", "Last", false, false), s("input", "text", "address-line1", "Street", true, true), sel, zip, s("input", "text", "", "Notes", true, false), s("input", "text", "organization", "Company", true, false)];
        let rows = plan(&fields, &addr());
        let whys: Vec<Why> = rows.iter().map(|r| r.why).collect();
        assert_eq!(whys, [Why::Fill, Why::OffScreen, Why::HasText, Why::Fill, Why::TooLong, Why::NoMatch, Why::NoValue]);
        assert_eq!(rows[3].opt, Some((1, "TX".into(), "Texas".into())));
        assert_eq!(rows[0].page, "First name", "bidi stripped from the page's label");
        let t = rows_text(&rows);
        assert!(t.contains("First name \u{201C}First name\u{201D}: Test\n"), "{t}");
        assert!(t.contains("Last name \u{201C}Last\u{201D}: not on screen, not filled"), "{t}");
        assert!(t.contains("already holds text, never overwritten"), "{t}");
    }

    #[test]
    fn duplicate_kinds_refuse_the_form() {
        let two = vec![s("input", "text", "address-line1", "a", true, false), s("input", "text", "address-line1", "b", true, false)];
        assert!(duplicates(&two).unwrap_err().contains("two Street line 1 fields"));
        // A hidden or already-filled twin is not a target, so the form is fine.
        let one = vec![s("input", "text", "address-line1", "a", true, false), s("input", "text", "address-line1", "b", false, false)];
        assert!(duplicates(&one).is_ok());
    }

    #[test]
    fn scan_answer_is_checked() {
        assert_eq!(parse_scan(r#"{"r":"frame"}"#).unwrap_err(), FRAME);
        assert_eq!(parse_scan(r#"{"r":"nofield"}"#).unwrap_err(), NO_FIELD);
        let ok = r#"{"r":"ok","key":"0123456789abcdef","fields":[{"tag":"input","type":"text","ac":"","name":"n","id":"","label":"","ph":"","max":-1,"opts":[],"vis":true,"text":false}]}"#;
        assert_eq!(parse_scan(ok).unwrap().1.len(), 1);
        assert!(parse_scan(&ok.replace("0123456789abcdef", "x\"")).is_err());
        assert!(parse_scan(&ok.replace("\"name\":\"n\"", &format!("\"name\":\"{}\"", "n".repeat(61)))).is_err());
    }

    #[test]
    fn control_rules_are_in_the_script_once() {
        assert_eq!(AUTOFILL_JS.matches(MARK_RULE).count(), 1);
        assert_eq!(AUTOFILL_JS.matches(CHECK_RULE).count(), 1);
        assert_eq!(AUTOFILL_JS.matches(BIND_RULE).count(), 1);
        assert_eq!(AUTOFILL_JS.matches(STYLE_RULE).count(), 1);
    }

    #[test]
    fn accept_needs_a_real_press_in_the_sheet_after_the_wait() {
        use objc2_app_kit::NSEventType as T;
        let late = MIN_SHOWN + Duration::from_millis(1);
        assert!(accept(Some(T::LeftMouseUp), 1.5f64.to_bits(), 7, 7, late));
        assert!(accept(Some(T::KeyDown), 1.5f64.to_bits(), 7, 7, late));
        assert!(!accept(Some(T::LeftMouseUp), 1.5f64.to_bits(), 7, 7, MIN_SHOWN - Duration::from_millis(1)));
        assert!(!accept(Some(T::LeftMouseUp), 1.5f64.to_bits(), 8, 7, late), "another window");
        assert!(!accept(Some(T::LeftMouseUp), 1.5f64.to_bits(), 0, 0, late), "not on screen");
        assert!(!accept(Some(T::ScrollWheel), 1.5f64.to_bits(), 7, 7, late));
        assert!(!accept(None, 0, 7, 7, late));
    }
}
