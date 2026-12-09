// Page full screen inside the Iron window. A page-world script (mac/pagefs.js) supplies the full-screen
// API for the MAIN frame only (child frames keep WebKit's own, which opens its separate window). The
// script is not trusted: every step here is decided by Rust.
//
// Entry is a transaction with a nonce that Rust makes:
//   page "enter" -> Rust checks (active plain tab, at most 6 requests a second, a real click or key from
//   the last second which it SPENDS, nothing else going on, the site's name known and no other Iron
//   popover open) and answers `ack(nonce, ok)` -> the page styles its element and, if it is still
//   connected, sends "confirm:nonce" (else "abort:nonce") -> only then does Rust commit: Iron's own
//   notice ("<site> is full screen. Press Esc to exit.", an overlay popover the page cannot draw over,
//   kept 3 s whatever the page does) is shown FIRST; if it cannot be, nothing is committed. Then the
//   window enters macOS full screen (unless it already is) and `tabs::top` and `left` give 0.
// Leaving: Esc (always, also for a request still pending; mac.rs swallows that key), the page's exit,
// switching or closing the tab, a new page, the window leaving full screen another way, or the
// 10 s settle for a transition that never reports. All of them end in `apply`, which resets everything
// together (state, flag, layout, notice, the page, click credit). The window has phases (Entering, On,
// ExitAfterEnter, Leaving); the rules are the pure `reduce`.
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

static APP: OnceLock<AppHandle> = OnceLock::new();
/// True while a tab is full screen: `tabs::layout` then gives the tab the whole window.
static ON: AtomicBool = AtomicBool::new(false);
static ST: Mutex<G> = Mutex::new(G { cur: None, pend: None, rate: None, gen: 0, notice: 0 });
static NONCE: AtomicU64 = AtomicU64::new(1);
/// Enter requests that passed the rate check, and acks sent (selftest numbers; two atomic adds).
pub static HANDLED: AtomicUsize = AtomicUsize::new(0);
pub static ACKED: AtomicUsize = AtomicUsize::new(0);

/// At most this many "enter" requests per tab per second; the rest are dropped with no answer.
/// "exit", "abort" and "confirm" are never dropped: they only end or finish what is already going.
const RATE: u32 = 6;
const CONFIRM_WITHIN: Duration = Duration::from_secs(1);
const NOTICE_FOR: Duration = Duration::from_secs(3);
/// A window transition that never reports is settled after this long.
const SETTLE_AFTER: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Entering,
    On,
    /// A leave came while Entering: exit as soon as the enter finished.
    ExitAfterEnter,
    Leaving,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Cur {
    tab: u32,
    /// Iron put the window into macOS full screen for this page, so it takes it out again.
    entered: bool,
    phase: Phase,
}

struct Pend {
    tab: u32,
    nonce: u64,
}

struct G {
    cur: Option<Cur>,
    pend: Option<Pend>,
    /// (tab, second started, enter requests in it)
    rate: Option<(u32, Instant, u32)>,
    /// Changes at every commit, so a late timer or notification can tell it is stale.
    gen: u64,
    /// The notice's popover number (overlay.rs), 0 when none.
    notice: u64,
}

/// Selftest controls (IRON_FS_CONTROL, one value). Each makes its own line FAIL:
/// "nogate" skips the click check, "norate" skips the rate limit, "ratealways" also rate-limits exit,
/// "early" commits at the request without the page's confirm, "keepcredit" keeps the click credit
/// after a leave, "optnotice" lets an entry go on without the notice, "pendesc" makes Esc ignore a
/// pending request. A selftest build never makes the real (hidden) window full screen.
#[cfg(feature = "selftest")]
fn control(name: &str) -> bool {
    std::env::var("IRON_FS_CONTROL").is_ok_and(|v| v == name)
}
#[cfg(not(feature = "selftest"))]
fn control(_: &str) -> bool {
    false
}

pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
}

pub fn active() -> bool {
    ON.load(Ordering::SeqCst)
}

/// The window slot the full-screen page is in (multi-window), set before ON.
static SLOT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Is a page full screen in window `slot` (its tabs then cover the whole window, tabs.rs `top`/`left`)?
pub fn active_in(slot: u8) -> bool {
    active() && SLOT.load(Ordering::SeqCst) == slot
}

/// The window the full-screen page is in.
fn fs_window(app: &AppHandle) -> Option<tauri::Window> {
    crate::wins::window(app, SLOT.load(Ordering::SeqCst))
}

/// Is a request waiting for the page's confirm? (selftest)
#[cfg(feature = "selftest")]
pub fn pending() -> bool {
    g().pend.is_some()
}

fn g() -> MutexGuard<'static, G> {
    ST.lock().unwrap_or_else(|e| e.into_inner())
}

fn tab_id(label: &str) -> Option<u32> {
    label.strip_prefix("tab-")?.parse().ok()
}

// ---- The state reducer (pure) ----

#[derive(Clone, Copy, PartialEq, Debug)]
enum Ev {
    /// Esc, the page's exit, tab switch or close, a new page, the window leaving full screen.
    Leave,
    /// SETTLE_AFTER passed and the window is still in a transition.
    Timeout,
    /// NSWindowDidEnterFullScreenNotification.
    EnterDone,
    /// NSWindowDidExitFullScreenNotification.
    ExitDone,
}

/// What to do with the window after an event.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Step {
    Nothing,
    /// Ask the window to leave full screen now.
    ExitNow,
    /// Leave full screen if the window is in it (a stuck transition).
    ForceExit,
}

/// The new state and the window step. The layout is covered exactly while the state is Entering or On
/// (`covers`), so state, flag and layout can never disagree.
fn reduce(cur: Option<Cur>, ev: Ev) -> (Option<Cur>, Step) {
    let Some(mut c) = cur else { return (None, Step::Nothing) };
    match (ev, c.phase) {
        (Ev::Leave, Phase::Entering | Phase::On) if !c.entered => (None, Step::Nothing),
        (Ev::Leave, Phase::Entering) => {
            c.phase = Phase::ExitAfterEnter; // wait for the enter to finish, then exit
            (Some(c), Step::Nothing)
        }
        (Ev::Leave, Phase::On) => {
            c.phase = Phase::Leaving;
            (Some(c), Step::ExitNow)
        }
        (Ev::EnterDone, Phase::Entering) => {
            c.phase = Phase::On;
            (Some(c), Step::Nothing)
        }
        (Ev::EnterDone, Phase::ExitAfterEnter) => {
            c.phase = Phase::Leaving;
            (Some(c), Step::ExitNow)
        }
        (Ev::ExitDone, Phase::Leaving) => (None, Step::Nothing),
        (Ev::Timeout, _) if c.entered => (None, Step::ForceExit),
        (Ev::Timeout, _) => (None, Step::Nothing),
        _ => (Some(c), Step::Nothing),
    }
}

fn covers(c: &Option<Cur>) -> bool {
    c.is_some_and(|c| matches!(c.phase, Phase::Entering | Phase::On))
}

/// Run event `ev` on the state if the tab passes `which` (Timeout and the notifications check `gen`
/// instead). Every reset path goes through here: the state, the flag, the notice, the click credit, the
/// layout, the page and the window all move together.
fn apply(app: &AppHandle, ev: Ev, which: impl Fn(u32) -> bool, gen: Option<u64>, tell_page: bool) {
    let (before, after, step, notice, gen_now) = {
        let mut s = g();
        let before = s.cur;
        if before.is_none_or(|c| !which(c.tab)) || gen.is_some_and(|x| x != s.gen) {
            return;
        }
        let (after, step) = reduce(before, ev);
        s.cur = after;
        let on = covers(&after);
        ON.store(on, Ordering::SeqCst);
        let notice = if on { 0 } else { std::mem::take(&mut s.notice) };
        (before, after, step, notice, s.gen)
    };
    let tab = before.map(|c| c.tab).unwrap_or(0);
    if covers(&before) && !covers(&after) {
        // Uncovered: the notice goes, the click credit is dropped, the layout comes back, the page is told.
        if notice != 0 {
            crate::overlay::close(app, false, notice);
        }
        if !control("keepcredit") {
            crate::tabs::clear_activation(app, tab);
        }
        let _ = crate::tabs::layout(app);
        crate::tabs::focus_page(app, tab);
        if tell_page {
            tell(app, tab, "window.__ironFs&&__ironFs.out()");
        }
    }
    // The window's full-screen switch leaves the keyboard with no page (Space did nothing on YouTube).
    if matches!(ev, Ev::EnterDone | Ev::ExitDone) {
        crate::tabs::focus_page(app, tab);
    }
    match step {
        Step::ExitNow => exit_window(app, gen_now),
        Step::ForceExit => {
            if let Some(w) = fs_window(app) {
                if w.is_fullscreen().unwrap_or(false) {
                    let _ = w.set_fullscreen(false);
                }
            }
        }
        Step::Nothing => {}
    }
}

fn leave(app: &AppHandle, which: impl Fn(u32) -> bool + Copy, tell_page: bool) {
    drop_pend(app, which, tell_page);
    apply(app, Ev::Leave, which, None, tell_page);
}

/// A request waiting for the page's confirm, for a tab that passes `which`, is dropped (and the page told).
fn drop_pend(app: &AppHandle, which: impl Fn(u32) -> bool, tell_page: bool) {
    let tab = {
        let mut s = g();
        if s.pend.as_ref().is_some_and(|p| which(p.tab)) {
            s.pend.take().map(|p| p.tab)
        } else {
            None
        }
    };
    if let Some(tab) = tab {
        crate::tabs::clear_activation(app, tab);
        if tell_page {
            tell(app, tab, "window.__ironFs&&__ironFs.out()");
        }
    }
}

// ---- Page messages ----

/// A page message from tab `label` (mac/pagefs.rs, main thread, main frame only, at most 40 bytes).
pub fn asked(label: &str, msg: &str) {
    let (Some(app), Some(id)) = (APP.get(), tab_id(label)) else { return };
    // Only the active tab is looked at; the rest cost one read.
    if crate::tabs::active_id(app) != Some(id) {
        return;
    }
    if control("ratealways") && !rate_ok(id) {
        return;
    }
    match msg.split_once(':') {
        None if msg == "enter" => {
            if rate_ok(id) {
                HANDLED.fetch_add(1, Ordering::SeqCst);
                enter(app, id);
            }
        }
        None if msg == "exit" => leave(app, |t| t == id, false), // the page has left already
        Some(("confirm", n)) => confirm(app, id, n.parse().unwrap_or(0)),
        Some(("abort", n)) => abort(id, n.parse().unwrap_or(0)),
        _ => {}
    }
}

/// Counts "enter" requests (and every message under the "ratealways" control).
fn rate_ok(id: u32) -> bool {
    if control("norate") {
        return true;
    }
    let now = Instant::now();
    let mut s = g();
    match &mut s.rate {
        Some((t, since, n)) if *t == id && now.saturating_duration_since(*since) < Duration::from_secs(1) => {
            *n += 1;
            *n <= RATE
        }
        r => {
            *r = Some((id, now, 1));
            true
        }
    }
}

/// The site's name for the notice, from the tab's committed address.
fn host_of(app: &AppHandle, id: u32) -> Option<String> {
    let u = tauri::Url::parse(&crate::tabs::url_of(app, id)?).ok()?;
    u.host_str().filter(|h| !h.is_empty()).map(str::to_string)
}

/// "enter": check, spend the click, make a nonce and answer. Nothing is committed yet.
fn enter(app: &AppHandle, id: u32) {
    // A request while another is open: coalesced, no answer. While full screen or in a transition: no.
    {
        let s = g();
        if s.pend.is_some() {
            return;
        }
        if s.cur.is_some() {
            drop(s);
            tell_ack(app, id, 0, false);
            return;
        }
    }
    // The notice is mandatory: no site name or another Iron popover open means no entry (and no click spent).
    if !control("optnotice") && (host_of(app, id).is_none() || crate::overlay::state().is_some()) {
        tell_ack(app, id, 0, false);
        return;
    }
    if !crate::tabs::may_fullscreen(app, id, !control("nogate")) {
        tell_ack(app, id, 0, false);
        return;
    }
    let nonce = NONCE.fetch_add(1, Ordering::SeqCst);
    g().pend = Some(Pend { tab: id, nonce });
    if control("early") {
        commit(app, id);
    }
    tell_ack(app, id, nonce, true);
    // No confirm in time: the request is dropped and the page told.
    let app2 = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(CONFIRM_WITHIN);
        let stale = {
            let mut s = g();
            if s.pend.as_ref().is_some_and(|p| p.nonce == nonce) {
                s.pend = None;
                true
            } else {
                false
            }
        };
        if stale {
            tell(&app2, id, "window.__ironFs&&__ironFs.out()");
        }
    });
}

fn confirm(app: &AppHandle, id: u32, nonce: u64) {
    let ok = {
        let mut s = g();
        if s.pend.as_ref().is_some_and(|p| p.tab == id && p.nonce == nonce) {
            s.pend = None;
            true
        } else {
            false
        }
    };
    if ok {
        commit(app, id);
    }
}

fn abort(id: u32, nonce: u64) {
    let mut s = g();
    if s.pend.as_ref().is_some_and(|p| p.tab == id && p.nonce == nonce) {
        s.pend = None;
    }
}

/// The page confirmed: the notice first (no notice, no full screen), then the window and the layout.
fn commit(app: &AppHandle, id: u32) {
    // The tab's own window goes full screen.
    let Some(slot) = crate::tabs::win_of(app, id) else { return };
    let Some(win) = crate::wins::window(app, slot) else { return };
    if g().cur.is_some() {
        return;
    }
    SLOT.store(slot, Ordering::SeqCst);
    let shown = notice(app, id);
    if shown.is_none() && !control("optnotice") {
        crate::tabs::clear_activation(app, id);
        tell(app, id, "window.__ironFs&&__ironFs.out()");
        return;
    }
    let entered = !cfg!(feature = "selftest") && !win.is_fullscreen().unwrap_or(true);
    let gen = {
        let mut s = g();
        s.gen += 1;
        s.cur = Some(Cur { tab: id, entered, phase: if entered && cfg!(target_os = "macos") { Phase::Entering } else { Phase::On } });
        s.notice = shown.unwrap_or(0);
        ON.store(true, Ordering::SeqCst);
        s.gen
    };
    // Not under the lock: the window's resize events call `resized`, which takes it.
    if entered {
        #[cfg(target_os = "macos")]
        {
            let a = app.clone();
            crate::mac::pagefs::observe_once(&win, "NSWindowDidEnterFullScreenNotification", move || apply(&a, Ev::EnterDone, |_| true, Some(gen), false));
        }
        if win.set_fullscreen(true).is_err() {
            // The window would not go: leave the whole entry, not half of it.
            apply(app, Ev::Timeout, |_| true, Some(gen), true);
            return;
        }
        settle_later(app, gen);
    }
    let _ = crate::tabs::layout(app);
    crate::tabs::focus_page(app, id);
}

/// Ask the window to leave full screen, and note when it has.
fn exit_window(app: &AppHandle, gen: u64) {
    let Some(win) = fs_window(app) else { return };
    #[cfg(target_os = "macos")]
    {
        let a = app.clone();
        crate::mac::pagefs::observe_once(&win, "NSWindowDidExitFullScreenNotification", move || apply(&a, Ev::ExitDone, |_| true, Some(gen), false));
    }
    if win.set_fullscreen(false).is_err() {
        apply(app, Ev::ExitDone, |_| true, Some(gen), false);
    } else {
        settle_later(app, gen);
    }
}

/// A transition that never reports back is settled by the same reducer: the window is put out of full
/// screen if Iron made it so, and everything is reset.
fn settle_later(app: &AppHandle, gen: u64) {
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(SETTLE_AFTER);
        let a = app.clone();
        let _ = app.run_on_main_thread(move || {
            // A state that is On or fully gone needs nothing; the reducer's Timeout only matters while
            // a transition is still open, so check that first.
            let open = g().cur.is_some_and(|c| c.phase != Phase::On);
            if open {
                apply(&a, Ev::Timeout, |_| true, Some(gen), true);
            }
        });
    });
}

/// The notice (overlay.rs): the site's name, drawn by Iron above the tab, kept 3 s through page clicks.
/// None if it cannot be shown. The popover number otherwise.
fn notice(app: &AppHandle, id: u32) -> Option<u64> {
    use crate::overlay::{Kind, Spec};
    let host = host_of(app, id)?;
    if crate::overlay::state().is_some() {
        return None; // another Iron popover is open (it asks its own question); never replace it
    }
    let slot = crate::tabs::win_of(app, id)?;
    let width = crate::wins::window(app, slot).and_then(|w| Some(w.inner_size().ok()?.to_logical::<f64>(w.scale_factor().ok()?).width)).unwrap_or(600.0);
    let spec = Spec { kind: Kind::Note, left: (width / 2.0 - crate::overlay::W / 2.0).max(0.0), top: 16.0, arrow: crate::overlay::W / 2.0, tab: None, pair: None, pick: None, save: None, note: Some(format!("{host} is full screen. Press Esc to exit.")) };
    let n = crate::overlay::show(app, spec, slot).ok()?;
    crate::overlay::pin(n);
    let app2 = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(NOTICE_FOR);
        let mine = {
            let mut s = g();
            if s.notice == n {
                s.notice = 0;
                true
            } else {
                false
            }
        };
        if mine {
            crate::overlay::close(&app2, false, n);
        }
    });
    Some(n)
}

fn tell(app: &AppHandle, id: u32, js: &str) {
    if let Some(w) = app.get_webview(&format!("tab-{id}")) {
        let _ = w.eval(js);
    }
}

fn tell_ack(app: &AppHandle, id: u32, nonce: u64, ok: bool) {
    ACKED.fetch_add(1, Ordering::SeqCst);
    tell(app, id, &format!("window.__ironFs&&__ironFs.ack({nonce},{ok})"));
}

/// Esc was pressed (mac.rs's event monitor). True if it ended page full screen or a request still
/// waiting for the page's confirm: the monitor then swallows the key, so the page never sees it and it
/// is no click credit. Two flag reads otherwise.
pub fn esc() -> bool {
    let Some(app) = APP.get() else { return false };
    let pending = !control("pendesc") && g().pend.is_some();
    if !active() && !pending {
        return false;
    }
    leave(app, |_| true, true);
    true
}

/// Window `slot` resized (main.rs): if Iron put it in full screen and it has left that since (green
/// button, Ctrl+Cmd+F, a close), the page leaves too. Other windows' resizes change nothing here.
pub fn resized(app: &AppHandle, slot: u8) {
    if !active_in(slot) {
        return;
    }
    let full = fs_window(app).and_then(|w| w.is_fullscreen().ok()).unwrap_or(true);
    if !full && g().cur.is_some_and(|c| c.entered && c.phase == Phase::On) {
        leave(app, |_| true, true);
    }
}

/// The tab `id` was closed or loaded a new page: its page is gone, nothing to tell.
pub fn tab_gone(app: &AppHandle, id: u32) {
    if active() || g().pend.is_some() {
        leave(app, |t| t == id, false);
    }
}

/// Another tab was shown in the same window: the one in full screen leaves (and is told, it is only
/// hidden). A switch in another window leaves it alone.
pub fn shown(app: &AppHandle, id: u32) {
    if active() || g().pend.is_some() {
        let win = crate::tabs::win_of(app, id);
        leave(app, |t| t != id && crate::tabs::win_of(app, t) == win, true);
    }
}

#[cfg(test)]
mod tests {
    use super::{covers, reduce, Cur, Ev, Phase, Step};

    fn cur(entered: bool, phase: Phase) -> Option<Cur> {
        Some(Cur { tab: 1, entered, phase })
    }

    #[test]
    fn a_leave_waits_for_the_enter_and_never_exits_a_window_that_is_not_ours() {
        assert_eq!(reduce(cur(true, Phase::Entering), Ev::Leave), (cur(true, Phase::ExitAfterEnter), Step::Nothing));
        assert_eq!(reduce(cur(true, Phase::On), Ev::Leave), (cur(true, Phase::Leaving), Step::ExitNow));
        assert_eq!(reduce(cur(false, Phase::On), Ev::Leave), (None, Step::Nothing));
        assert_eq!(reduce(cur(false, Phase::Entering), Ev::Leave), (None, Step::Nothing));
        assert_eq!(reduce(cur(true, Phase::Leaving), Ev::Leave), (cur(true, Phase::Leaving), Step::Nothing));
        assert_eq!(reduce(None, Ev::Leave), (None, Step::Nothing));
    }

    #[test]
    fn the_notifications_finish_the_transitions() {
        assert_eq!(reduce(cur(true, Phase::Entering), Ev::EnterDone), (cur(true, Phase::On), Step::Nothing));
        assert_eq!(reduce(cur(true, Phase::ExitAfterEnter), Ev::EnterDone), (cur(true, Phase::Leaving), Step::ExitNow));
        assert_eq!(reduce(cur(true, Phase::Leaving), Ev::ExitDone), (None, Step::Nothing));
        assert_eq!(reduce(cur(true, Phase::On), Ev::ExitDone), (cur(true, Phase::On), Step::Nothing));
    }

    #[test]
    fn a_timeout_from_any_phase_ends_off_with_the_layout_restored() {
        for phase in [Phase::Entering, Phase::On, Phase::ExitAfterEnter, Phase::Leaving] {
            let (after, step) = reduce(cur(true, phase), Ev::Timeout);
            assert!(after.is_none() && !covers(&after), "{phase:?} ends Off");
            assert_eq!(step, Step::ForceExit);
        }
        assert_eq!(reduce(cur(false, Phase::Entering), Ev::Timeout), (None, Step::Nothing));
    }

    #[test]
    fn the_layout_is_covered_only_while_entering_or_on() {
        assert!(covers(&cur(true, Phase::Entering)) && covers(&cur(false, Phase::On)));
        assert!(!covers(&cur(true, Phase::ExitAfterEnter)) && !covers(&cur(true, Phase::Leaving)) && !covers(&None));
    }
}
