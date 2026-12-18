// Tab list and the child webviews behind it. The only code that builds a tab.
// Layout from spike 01: the chrome webview fills the window, tabs sit in the content area.
//
// Threads: open, switch and close each hold one operation lock from start to end, so
// two of them never interleave. They wait for the main thread (add_child, show, hide),
// so never call them on the main thread itself.
use serde::Serialize;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::webview::{DownloadEvent, NewWindowResponse, PageLoadEvent, WebviewBuilder};
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Url, Webview, WebviewUrl};

use crate::ipc_guard;

/// Page text is untrusted and can be huge. Snapshots keep at most this much.
const MAX_TITLE: usize = 300;
const MAX_URL: usize = crate::nav::MAX_INPUT;

// WKWebView's default user agent has no Safari token, so Google and YouTube serve legacy pages. Say Safari.
#[cfg(target_os = "macos")]
const SAFARI_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.0 Safari/605.1.15";

// Fallback insets until the chrome sends its own (see set_overlay): tab strip 38 + toolbar 44.
const DEFAULT_TOP: u32 = 82;
const MAX_LEFT: u32 = 480;
const MAX_TOP: u32 = 400;

/// Most closed tabs we remember for "reopen closed tab".
pub(crate) const CLOSED_MAX: usize = 25;
/// Closed tabs the home screen can list (url and title, newest first).
const RECENT_MAX: usize = 10;
/// Most tabs open at once. Stops a page that opens tabs in a loop.
const MAX_TABS: usize = 100;
/// The error text when the live tab cap stops a new tab (links.rs shows a note for it).
pub const TOO_MANY: &str = "too many tabs";

/// The live tab cap. The selftest can lower it (to reach the cap without 100 views).
#[cfg(not(feature = "selftest"))]
fn max_tabs() -> usize {
    MAX_TABS
}
#[cfg(feature = "selftest")]
pub static CAP_FOR_TESTS: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "selftest")]
fn max_tabs() -> usize {
    match CAP_FOR_TESTS.load(Ordering::SeqCst) {
        0 => MAX_TABS,
        n => n,
    }
}
/// The next freeze number (every freeze of any tab gets its own).
fn next_freeze() -> u64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst) + 1
}

/// May an answer for freeze `given` unfreeze a tab that is `frozen` with freeze number `current`?
/// Only the exact freeze it was raised for.
fn freeze_current(frozen: bool, current: u64, given: u64) -> bool {
    frozen && current == given
}

/// Most tabs in the agent group (shared tabs, tabs Claude opened and hidden pages).
pub const MAX_AGENT_TABS: usize = 10;
/// `open_agent` refused: the group already has `MAX_AGENT_TABS`.
pub const AGENT_FULL: &str = "Claude already has 10 tabs.";
/// `open_agent` refused: the hidden page's store was torn down since the call began.
pub const STORE_GONE: &str = "That hidden page's store was closed.";
/// The colored frame around an agent tab's page, in px. The chrome draws it; the webview sits inside.
pub const AGENT_FRAME: f64 = 3.0;
/// A page may open a new tab at most this often (WebKit tells us nothing about user clicks).
const POPUP_GAP: Duration = Duration::from_millis(800);

/// How long the navigation stop lasts after an agent click or Enter that did not ask.
pub const GUARD: Duration = Duration::from_secs(2);
/// Navigations the stop cancelled (selftest counter).
pub static STEPS_STOPPED: AtomicUsize = AtomicUsize::new(0);

/// The navigation stop, pure: is a navigation to `url` at `now` cancelled? Only inside the guard
/// time and only for a path that looks like a purchase, a send or a delete (risk.rs `nav_asks`; with
/// Let Claude Act Without Asking on, a purchase or send one), or a form sent again (`resubmit`: a reload or
/// Back onto a POST result). The one address Ali let through with
/// Continue passes once.
fn guard_stops(guard: Option<Instant>, now: Instant, pass: &mut Option<String>, url: &Url, resubmit: bool) -> bool {
    if !guard.is_some_and(|g| now < g) || !(resubmit || crate::risk::nav_asks(url, crate::grants::full())) {
        return false;
    }
    // Continue lets that exact address through once: the query too (/delete?id=2 is not ?id=1), not
    // the fragment. A page that adds a timestamp asks again.
    let exact = |u: &Url| {
        let mut u = u.clone();
        u.set_fragment(None);
        if crate::agent_tools::act_control("anyquery") {
            u.set_query(None);
        }
        u
    };
    if pass.as_deref().and_then(|p| Url::parse(p).ok()).is_some_and(|p| exact(&p) == exact(url)) {
        *pass = None;
        return false;
    }
    true
}

/// New-window requests from tabs that were refused, and that became a tab (selftest counters).
pub static TAB_POPUPS_REFUSED: AtomicUsize = AtomicUsize::new(0);
pub static TAB_POPUPS_OPENED: AtomicUsize = AtomicUsize::new(0);
/// The selftest cannot make a real mouse click while hidden, so it can pretend there was one.
#[cfg(feature = "selftest")]
pub static GESTURE_FOR_TESTS: AtomicBool = AtomicBool::new(false);
static LAST_POPUP: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Clone, Serialize)]
pub struct Tab {
    pub id: u32,
    pub title: String,
    /// The last committed address. Empty until the first page commits. The address bar shows this.
    pub url: String,
    /// What we last asked this tab to load. Shown on the error page and used by Retry.
    pub target: String,
    pub loaded: bool,
    /// The last load we started never committed (refused, offline, no server...).
    pub failed: bool,
    /// The page's WebContent process died (`failed` is set too, so the page is hidden). The chrome
    /// shows "This page stopped" and Reload loads the tab's address again.
    pub crashed: bool,
    /// Restored from a saved session and not loaded yet: no webview until it is switched to.
    pub lazy: bool,
    /// The home screen: no page is loaded and there is no webview. The chrome draws it.
    pub home: bool,
    /// The shield mode of the tab's site (off, light or full). Filled in by `snapshot`, never stored.
    pub mode: &'static str,
    /// The host whose site icon Iron holds (the chrome asks `favicon` for the picture), or empty.
    /// Filled in by `snapshot`, never stored.
    pub fav: String,
    /// The video a "Video stuck?" bar waits on (see watchdog.rs). Filled in by `snapshot`, never stored.
    pub stall: Option<String>,
    // How many page commits this tab has had (see `watch`). Sent as `doc`: it changes with every new
    // document in the tab, a same-address reload too, so the Claude pane can drop an old answer.
    #[serde(rename = "doc")]
    pub commits: u32,
    /// Shared with Claude: in the agent group (see `share` and `open_agent`). The chrome draws its frame.
    pub agent: bool,
    /// The origin Claude was let into on this tab (grants::origin_key). A page that commits any other
    /// origin freezes the tab until it is allowed. Memory only.
    #[serde(skip)]
    allowed: Option<String>,
    /// The page went to an origin that is not allowed yet. Claude's tools refuse the tab until then.
    #[serde(skip)]
    frozen: bool,
    /// The approval in `allowed` is single use: the next commit spends it (http origins and `ask` sites).
    #[serde(skip)]
    once: bool,
    /// The number of the freeze this tab is in now (0 before any). Each freeze gets a new one, and an
    /// answer only unfreezes the exact freeze it was asked for.
    #[serde(skip)]
    freeze: u64,
    // How many load watches this tab has had (see `watch`).
    #[serde(skip)]
    watches: u32,
    // How many navigation requests reached on_navigation (our load has started if this grew).
    #[serde(skip)]
    requests: u32,
    // Page zoom, 1.0 is 100%. Per tab; the level for a site is saved in sitezoom.rs. The chrome shows it in the address bar.
    pub zoom: f64,
    /// The navigation stop (step 5): until this time, a navigation whose path looks like a purchase,
    /// a send or a delete is cancelled. Set by an agent click or Enter that did not ask.
    #[serde(skip)]
    guard: Option<Instant>,
    /// The one address the stop lets through (Ali pressed Continue). Used once.
    #[serde(skip)]
    nav_pass: Option<String>,
    /// The address the stop cancelled last, for the tool to ask about.
    #[serde(skip)]
    stopped: Option<String>,
    /// Ali is being asked about the load a wake's stop cancelled (agent_tools `wake_stop`, fix round
    /// 1): only then does `stopped` make the tab unsettled. Cleared by Continue and by the answer.
    #[serde(skip)]
    asking: bool,
    /// The sidebar job this agent tab belongs to (0: Ali shared it for outside clients). While that
    /// job runs only it sees the tab, and it sees only its own tabs (step 7).
    #[serde(skip)]
    job: u64,
    /// The tab whose Claude sidebar this tab shares (0: its own). Set when a sidebar job opens the
    /// tab, to the tab the chat lives in; kept after the job ends, cleared when that tab closes.
    pub side: u32,
    /// The job shared or opened this tab itself (not one Ali had shared): it is unshared when the job ends.
    #[serde(skip)]
    added: bool,
    /// Claude opened this tab (open_agent), so tabs_close may close it. Never a tab Ali shared.
    #[serde(skip)]
    opened: bool,
    /// A hidden page (Phase 4): an agent tab Claude opened with `hidden`. It has no place in the strip,
    /// history, the saved session, Home or the closed stack, and its view is never shown. Its data
    /// store is the in-memory one of its owner (`job`; mac/stores.rs).
    #[serde(skip)]
    pub hidden: bool,
    /// The commit number `read_page` last waited for this hidden page to settle on (0: none yet).
    #[serde(skip)]
    settled: u32,
    /// A hidden page's store number (hidden.rs), set at creation and never changed. 0 for other tabs.
    #[serde(skip)]
    store: u64,
    /// Iron filled a password here (Phase 5 step 4), or in a tab of its popup family (`seal_if_same`),
    /// or the tab was opened by one that was. Never cleared. Claude may still use the tab
    /// (30/11/26): agent.js hides password fields and the fields Iron filled. The tab never sleeps
    /// (its saved form state would hold the password). Any future Claude tool that runs page script
    /// must refuse a sealed tab.
    #[serde(skip)]
    pub sealed: bool,
    /// The tabs that opened this one as a popup, oldest first (kept after they close), so a fill
    /// in any of them seals this tab too.
    #[serde(skip)]
    from: Vec<u32>,
    /// Sleeping (Phase 7 item 4): the view is closed to save memory, and `lazy` is set too, so the tab
    /// is treated like a restored one that was never shown. The chrome draws a mark.
    pub asleep: bool,
    /// Pinned: sits at the front as a narrow icon chip with no close button, and is saved in the session.
    /// Pinned tabs are always before the others (`set_pinned`, `move_locked`, `restore` keep it so).
    pub pinned: bool,
    /// The page is making sound right now (WebKit's `_isPlayingAudio`, watched by mac/audio.rs). Never saved.
    /// `snapshot` sends it false for a tab with no view.
    pub audible: bool,
    /// Ali muted this tab. Kept while the tab sleeps (a wake mutes the new view again), never saved to the session.
    pub muted: bool,
    /// Reader mode: 0 nothing, 1 the page looks like an article (the address bar shows the Reader button), 2 this tab IS a reader
    /// view (`reader_of` is the page it was made from). Never saved.
    pub reader: u8,
    #[serde(skip)]
    reader_of: u32,
    /// WebKit's saved back and forward list for a sleeping tab (`mac::take_state`). Memory only.
    #[serde(skip)]
    slept: Option<Vec<u8>>,
    /// The last time this tab was the active one (or was made). Idle time counts from here.
    #[serde(skip)]
    seen: Instant,
    /// A real click or key press reached this tab's page since its last commit: a form may hold typing.
    #[serde(skip)]
    touched: bool,
    /// The tab just woke: its first commit is the old page again, not a new visit for history.
    #[serde(skip)]
    woke: bool,
    /// How the next commit was asked for (typed, reload, back_forward, bookmark) and when. History
    /// uses it only if under HINT_SECS old; otherwise the visit is a link. Information only.
    #[serde(skip)]
    hint: Option<(&'static str, Instant)>,
    /// The address the saved list ends on (what WebKit shows when it is restored). A wake is only
    /// confirmed when the view shows this address, loaded.
    #[serde(skip)]
    slept_url: Option<String>,
    /// Wakes that did not come back right. Two in a row show the failed page with Retry.
    #[serde(skip)]
    wake_fails: u8,
    /// Which wake is under way (each wake gets a new number; a late answer for an old one is ignored).
    #[serde(skip)]
    wake_gen: u32,
    /// WebKit's own popup of another tab (`popup`): it has a live `window.opener` and only it may
    /// close itself with window.close().
    #[serde(skip)]
    popup: bool,
    /// One popup's worth of permission: when a real click or key press reached this tab's page, and
    /// the commit count then. Spent by one popup; void after a commit, a switch or ACTIVATION.
    #[serde(skip)]
    act: Option<(Instant, u32)>,
    /// Claude's popup token (CiC round 2): when Iron sent Claude's checked click, Enter or Space to
    /// this agent tab, the commit count then, and the call's stop mark. Spent by one popup.
    #[serde(skip)]
    claude_act: Option<(Instant, u32, u64)>,
    /// The tab the last Claude click here opened, for that click's result (taken once).
    #[serde(skip)]
    popped: Option<u32>,
    /// A popup whose 2 s navigation stop came from its opener's click: that opener (a stop here is
    /// that click's to ask about). None once Claude clicks in this tab itself.
    #[serde(skip)]
    guard_from: Option<u32>,
    /// A local page macOS handed over (`open_file`): the one real file path this tab may load on
    /// file:. Cleared when the tab commits a web page. Such a tab never sleeps, is not saved in the
    /// session and does not go on the closed stack.
    #[serde(skip)]
    file: Option<std::path::PathBuf>,
    /// An app link question is up for this tab (applinks.rs): a second app link waits for nothing, it is dropped.
    #[serde(skip)]
    app_asking: bool,
    /// Claude's tab tried an app link since its last click result (taken by agent_tools.rs `finish`).
    #[serde(skip)]
    app_refused: bool,
    /// The page (commit count) that already asked about an app link with no click: one such question per page.
    #[serde(skip)]
    app_noclick: Option<u32>,
    /// The last top-frame web address let through and not yet committed (a server redirect's start).
    #[serde(skip)]
    app_pending: Option<String>,
    /// The window (slot 1..=8, wins.rs) the tab lives in. Never 0 for a tab in the list.
    #[serde(skip)]
    pub win: u8,
    /// Bumped by every Move Tab to New Window, in the move's own locked step: a fill spot taken before a
    /// move never matches after it, even once the new window is in front.
    moves: u32,
}

impl Tab {
    fn blank(id: u32) -> Tab {
        Tab { id, title: String::new(), url: String::new(), target: String::new(), loaded: false, failed: false, crashed: false, lazy: false, home: false, mode: "full", fav: String::new(), stall: None, commits: 0, agent: false, allowed: None, frozen: false, once: false, freeze: 0, watches: 0, requests: 0, zoom: 1.0, guard: None, nav_pass: None, stopped: None, asking: false, job: 0, side: 0, added: false, opened: false, hidden: false, settled: 0, store: 0, sealed: false, from: Vec::new(), asleep: false, pinned: false, audible: false, muted: false, reader: 0, reader_of: 0, slept: None, seen: Instant::now(), touched: false, woke: false, hint: None, slept_url: None, wake_fails: 0, wake_gen: 0, popup: false, act: None, claude_act: None, popped: None, guard_from: None, file: None, app_asking: false, app_refused: false, app_noclick: None, app_pending: None, win: 1, moves: 0 }
    }

    fn home(id: u32) -> Tab {
        Tab { title: "Home".into(), target: crate::session::HOME.into(), loaded: true, home: true, ..Tab::blank(id) }
    }
}

/// A closed tab the home screen offers again.
#[derive(Clone, Serialize, Debug, PartialEq)]
pub struct Recent {
    pub id: u32,
    pub url: String,
    pub title: String,
    /// The closed tab's opener chain (`Tab::from`), so reopening it from Home keeps its seal.
    #[serde(skip)]
    pub from: Vec<u32>,
    /// The window it closed in (`recent_in_window`).
    #[serde(skip)]
    pub win: u8,
}

/// Newest first, one row per address, at most RECENT_MAX.
fn push_recent(list: &mut Vec<Recent>, r: Recent) {
    list.retain(|e| e.url != r.url);
    list.insert(0, r);
    list.truncate(RECENT_MAX);
}

/// One window's tab state (multi-window P1). Slot 1 is window "main".
#[derive(Default, Clone)]
struct Win {
    slot: u8,
    /// The window's active tab (one of its own tabs, or None).
    active: Option<u32>,
    /// The tab that was active before it (`recent_in_window`). It may have closed or moved since.
    prev: Option<u32>,
    /// Pixels of the content area the chrome UI is using (suggestion list): tabs sit below
    /// them. OVERLAY_FULL means a full-page view (history, bookmarks): tabs are hidden.
    overlay: u32,
    /// Insets the chrome sends: sidebar width (0 when closed) and the height of toolbar, tab bar
    /// and any slim bar. Tabs fill the rest of the window.
    left: u32,
    top: u32,
}

#[derive(Default)]
struct Inner {
    /// Closed tabs for the home screen, newest first. Memory only.
    recent: Vec<Recent>,
    tabs: Vec<Tab>,
    /// The open windows' tab state, one per slot. There is no global "active": `key_active` is the
    /// front window's (wins.rs KEY), and each window has its own.
    wins: Vec<Win>,
    next: u32,
    /// Closed tabs, newest last: the closed tab's id, its address, and the tabs that opened it
    /// (`Tab::from`), so a reopened popup is still sealed by a fill in its opener. The session file
    /// keeps the address only.
    closed: Vec<(u32, String, Vec<u32>)>,
    /// Every tab id Iron ever sealed, for the life of the app (never cleared; ids are never reused).
    /// A new tab whose opener chain holds one is sealed, even if that tab has closed.
    sealed_ever: HashSet<u32>,
    /// Set by `freeze_shared` (the agent is starting or on), under the same lock `share` reads it with,
    /// so a share can never fall between the snapshot and the start. Cleared by Stop or a failed start.
    agent_on: bool,
    /// Hidden pages that closed lately, as (id, owner), newest last: a call that still names one gets
    /// "That tab was closed." Memory only, capped.
    gone: Vec<(u32, u64)>,
    /// The store numbers of hidden pages taken out of the list whose views are not closed yet (one
    /// per page): a torn-down store is kept, for its last wipe, until none is left here.
    closing: Vec<u64>,
}

impl Inner {
    fn win(&self, slot: u8) -> Option<&Win> {
        self.wins.iter().find(|w| w.slot == slot)
    }

    fn win_mut(&mut self, slot: u8) -> Option<&mut Win> {
        self.wins.iter_mut().find(|w| w.slot == slot)
    }

    /// The active tab of window `slot`.
    fn active_in(&self, slot: u8) -> Option<u32> {
        self.win(slot).and_then(|w| w.active)
    }

    /// The front window's active tab: "the tab Ali is using". Every security gate reads this.
    fn key_active(&self) -> Option<u32> {
        self.active_in(crate::wins::key())
    }

    /// Is tab `id` the active tab of its own window (shown, in some window)?
    fn shown(&self, id: u32) -> bool {
        self.tabs.iter().find(|t| t.id == id).is_some_and(|t| self.active_in(t.win) == Some(id))
    }

    /// The window of tab `id`.
    fn win_of(&self, id: u32) -> Option<u8> {
        self.tabs.iter().find(|t| t.id == id).map(|t| t.win)
    }
}

/// How many closed hidden pages `Inner::gone` remembers.
const GONE_MAX: usize = 64;

fn remember_gone(gone: &mut Vec<(u32, u64)>, id: u32, owner: u64) {
    if gone.len() >= GONE_MAX {
        gone.remove(0);
    }
    gone.push((id, owner));
}

/// `overlay` value for a full-page chrome view.
pub const OVERLAY_FULL: u32 = 10_000;
const OVERLAY_MAX: u32 = 600;

/// Remember a closed tab's address. Empty ones are skipped. The oldest drops out at the cap.
fn push_closed(stack: &mut Vec<(u32, String, Vec<u32>)>, id: u32, url: String, from: Vec<u32>) {
    if url.is_empty() {
        return;
    }
    if stack.len() >= CLOSED_MAX {
        stack.remove(0);
    }
    stack.push((id, url, from));
}

/// App state for tabs. Commands run on many threads, so it sits behind a Mutex.
/// `ops` is the operation lock (see the top of this file).
#[derive(Default)]
pub struct Tabs {
    state: Mutex<Inner>,
    ops: Mutex<()>,
}

#[derive(Clone, Serialize)]
pub struct Snapshot {
    /// The tabs Ali sees. Hidden pages are not in it, only counted.
    pub tabs: Vec<Tab>,
    pub active: Option<u32>,
    pub hidden: usize,
}

fn with<T>(app: &AppHandle, f: impl FnOnce(&mut Inner) -> T) -> T {
    f(&mut app.state::<Tabs>().state.lock().unwrap_or_else(|e| e.into_inner()))
}

fn op_lock(app: &AppHandle) -> MutexGuard<'_, ()> {
    app.state::<Tabs>().inner().ops.lock().unwrap_or_else(|e| e.into_inner())
}

// The operation lock if it is free now (for the main thread, which must never wait for it).
fn try_op_lock(app: &AppHandle) -> Option<MutexGuard<'_, ()>> {
    match app.state::<Tabs>().inner().ops.try_lock() {
        Ok(g) => Some(g),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

// Cut to at most n characters (not bytes, so a multi-byte letter is never split).
fn cap(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Close a tab's view. Its sound observer is removed first (mac/audio.rs: a view must not be freed while
/// observed). Both steps are queued for the main thread in this order. If the close fails the view stays,
/// so the observer goes back on (its Initial report refreshes `audible`).
pub(crate) fn close_view(w: &Webview) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    let _ = w.with_webview(|pw| crate::mac::audio::detach(pw.inner()));
    let r = close_or_fail(w);
    if r.is_ok() {
        crate::permissions::forget_tab(w.label());
    }
    #[cfg(target_os = "macos")]
    if r.is_err() {
        if let Some(id) = w.label().strip_prefix("tab-").and_then(|n| n.parse::<u32>().ok()) {
            let app = w.app_handle().clone();
            let _ = w.with_webview(move |pw| rewatch(&app, id, pw.inner()));
        }
    }
    r
}

/// Same, from the main thread with the view's pointer in hand (the sleep step).
#[cfg(target_os = "macos")]
fn close_view_now(w: &Webview, ptr: *mut std::ffi::c_void) -> tauri::Result<()> {
    crate::mac::audio::detach(ptr);
    let r = close_or_fail(w);
    if r.is_ok() {
        crate::permissions::forget_tab(w.label());
    }
    if r.is_err() {
        if let Some(id) = w.label().strip_prefix("tab-").and_then(|n| n.parse::<u32>().ok()) {
            rewatch(w.app_handle(), id, ptr);
        }
    }
    r
}

fn close_or_fail(w: &Webview) -> tauri::Result<()> {
    #[cfg(all(target_os = "macos", feature = "selftest"))]
    if crate::mac::audio::CLOSE_FAIL.load(Ordering::SeqCst) {
        return Err(tauri::Error::WebviewNotFound);
    }
    w.close()
}

/// A close failed: watch the still-live view of tab `id` again (a visible tab only). Main thread.
#[cfg(target_os = "macos")]
fn rewatch(app: &AppHandle, id: u32, ptr: *mut std::ffi::c_void) {
    if !with(app, |i| i.tabs.iter().any(|t| t.id == id && !t.hidden)) {
        return;
    }
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        crate::mac::audio::attach(app, id, ptr, mtm);
    }
}

/// WebKit says tab `id` started or stopped making sound (mac/audio.rs). Main thread; only a short lock.
pub fn set_audible(app: &AppHandle, id: u32, on: bool) {
    if with(app, |i| i.tabs.iter_mut().find(|t| t.id == id).is_some_and(|t| std::mem::replace(&mut t.audible, on) != on)) {
        push(app);
    }
}

/// Mute or unmute tab `id` (its speaker, or the tab menu). The choice is kept on the tab, so a sleeping
/// tab stays muted when it wakes (`build` mutes the new view). Not saved across a restart.
pub fn set_muted(app: &AppHandle, id: u32, on: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    if !crate::mac::audio::supported() {
        return Err("this WebKit cannot mute a tab".into());
    }
    #[cfg(not(target_os = "macos"))]
    return Err("not on this system yet".into());
    #[cfg(target_os = "macos")]
    {
        if !with(app, |i| i.tabs.iter_mut().find(|t| t.id == id && !t.hidden).map(|t| t.muted = on).is_some()) {
            return Err("no such tab".into());
        }
        if let Ok(w) = webview(app, id) {
            let _ = w.with_webview(move |pw| {
                crate::mac::audio::set_muted(pw.inner(), on);
            });
        }
        push(app);
        Ok(())
    }
}

/// The speaker's click: mute the tab, or unmute it if it is muted.
pub fn toggle_muted(app: &AppHandle, id: u32) -> Result<(), String> {
    let muted = with(app, |i| i.tabs.iter().find(|t| t.id == id && !t.hidden).map(|t| t.muted)).ok_or("no such tab")?;
    set_muted(app, id, !muted)
}

fn label(id: u32) -> String {
    format!("tab-{id}")
}

/// Every window's visible tabs (lookups by id, and lists over all tabs), with the FRONT window's active
/// tab as `active`. The chrome gets `snapshot_win` (its own window only).
pub fn snapshot(app: &AppHandle) -> Snapshot {
    let s = with(app, |i| Snapshot { tabs: i.tabs.iter().filter(|t| !t.hidden).cloned().collect(), active: i.key_active(), hidden: i.tabs.iter().filter(|t| t.hidden).count() });
    fill(app, s)
}

/// Window `slot`'s visible tabs and its own active tab (the chrome's list_tabs and tabs-changed).
pub fn snapshot_win(app: &AppHandle, slot: u8) -> Snapshot {
    let s = with(app, |i| Snapshot { tabs: i.tabs.iter().filter(|t| !t.hidden && t.win == slot).cloned().collect(), active: i.active_in(slot), hidden: i.tabs.iter().filter(|t| t.hidden).count() });
    fill(app, s)
}

fn fill(app: &AppHandle, mut s: Snapshot) -> Snapshot {
    for t in &mut s.tabs {
        t.mode = crate::shield::mode_of_url(app, &t.url);
        t.fav = crate::favicon::has(app, &t.url).unwrap_or_default();
        t.stall = crate::watchdog::pending(app, t.id);
        t.audible = t.audible && !t.lazy;
        // Selftest control "oneside": one sidebar for every tab, as before 01/12/26.
        if crate::claude::side_control("oneside") {
            t.side = u32::MAX;
        }
    }
    s
}

/// The tab whose Claude sidebar tab `id` shows: the tab it shares a sidebar with, else itself.
pub fn owner_of(app: &AppHandle, id: u32) -> u32 {
    with(app, |i| i.tabs.iter().find(|t| t.id == id).map_or(id, |t| if t.side != 0 { t.side } else { id }))
}

/// Every tab, hidden pages too (layout and show/hide need their views). Never for the chrome.
fn all(app: &AppHandle) -> Vec<Tab> {
    with(app, |i| i.tabs.clone())
}

static PUSH_PENDING: AtomicBool = AtomicBool::new(false);

// Tell each window's chrome (and only the chromes) that the tab list changed: each gets its own window's
// tabs. Changes within 50 ms are sent as one event, so a page spamming title changes cannot flood the UI.
fn push(app: &AppHandle) {
    crate::session::changed(app);
    if PUSH_PENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        PUSH_PENDING.store(false, Ordering::SeqCst);
        let snap = snapshot(&app);
        // The field menu's cached names go with any tab that is no longer the allowed active one.
        #[cfg(target_os = "macos")]
        {
            crate::mac::names::prune(&app);
            crate::menu::sync_clear_site(&app, &snap);
        }
        // A Claude answer belongs to a tab you are looking at: it stops once its tab is shown in no window.
        crate::claude::active_is(&shown_tabs(&app));
        for slot in crate::ipc_guard::slots() {
            crate::ipc_guard::emit_win(&app, slot, "tabs-changed", snapshot_win(&app, slot));
        }
        // The open site info panel re-reads its connection line, only when ITS tab commits or finishes loading
        // (no timer; nothing is sent when it is closed).
        static SENT: Mutex<Option<(u32, u32, bool)>> = Mutex::new(None);
        let now = crate::overlay::siteinfo_tab().and_then(|t| with(&app, |i| i.tabs.iter().find(|x| x.id == t).map(|x| (t, x.commits, x.loaded))));
        if now.is_some() && SENT.lock().map(|mut s| std::mem::replace(&mut *s, now) != now).unwrap_or(false) {
            let _ = app.emit_to(crate::ipc_guard::OVERLAY, "site-changed", ());
        }
        if now.is_none() {
            if let Ok(mut s) = SENT.lock() {
                *s = None;
            }
        }
    });
}

/// Tell the chrome the tab list changed (something outside this file changed what it shows).
pub fn changed(app: &AppHandle) {
    push(app);
}

/// The address the tab's page shows right now. It follows in-page navigation (pushState), which
/// the stored committed address does not. Not under any lock of ours: the webview answers from the main thread.
pub fn url_of(app: &AppHandle, id: u32) -> Option<String> {
    webview(app, id).ok()?.url().ok().map(|u| u.to_string())
}

/// (every part of the page secure, a server trust exists, who issued its certificate) for the site info panel. None: no view (asleep) or no answer.
#[cfg(target_os = "macos")]
pub fn security_of(app: &AppHandle, id: u32) -> Option<(bool, bool, Option<String>)> {
    let (tx, rx) = std::sync::mpsc::channel();
    webview(app, id).ok()?.with_webview(move |pw| { let _ = tx.send(crate::mac::trust::read(pw.inner())); }).ok()?;
    rx.recv_timeout(Duration::from_secs(2)).ok().flatten()
}

#[cfg(not(target_os = "macos"))]
pub fn security_of(_: &AppHandle, _: u32) -> Option<(bool, bool, Option<String>)> {
    None
}

fn update(app: &AppHandle, label: &str, f: impl FnOnce(&mut Tab)) {
    if let Some(id) = label.strip_prefix("tab-").and_then(|s| s.parse::<u32>().ok()) {
        with(app, |i| i.tabs.iter_mut().find(|t| t.id == id).map(f));
    }
    push(app);
}

/// Tab webview for an id that exists. Fails if the id is unknown.
fn webview(app: &AppHandle, id: u32) -> Result<Webview, String> {
    if !with(app, |i| i.tabs.iter().any(|t| t.id == id)) {
        return Err("no such tab".into());
    }
    app.get_webview(&label(id)).ok_or_else(|| "no such tab".into())
}

/// The tabs shown in some window (each window's active tab).
fn shown_tabs(app: &AppHandle) -> Vec<u32> {
    with(app, |i| i.wins.iter().filter_map(|w| w.active).collect())
}

/// Top edge of window `slot`'s tabs: under the address bar, and under any list its chrome has open.
fn top(app: &AppHandle, slot: u8) -> f64 {
    if crate::fullscreen::active_in(slot) {
        return 0.0; // page full screen: the tab covers the toolbar (fullscreen.rs)
    }
    with(app, |i| i.win(slot).map_or(DEFAULT_TOP, |w| w.top.max(DEFAULT_TOP) + if w.overlay >= OVERLAY_FULL { 0 } else { w.overlay })) as f64
}

/// Where window `slot`'s tabs start under the chrome's bars, without any open list (confirm.rs: the
/// confirm bar must sit wholly above this).
pub fn inset_top(app: &AppHandle, slot: u8) -> f64 {
    with(app, |i| i.win(slot).map_or(DEFAULT_TOP, |w| w.top.max(DEFAULT_TOP))) as f64
}

/// Left edge of window `slot`'s tabs: the sidebar width when it is open.
fn left(app: &AppHandle, slot: u8) -> f64 {
    if crate::fullscreen::active_in(slot) {
        return 0.0;
    }
    with(app, |i| i.win(slot).map_or(0, |w| w.left)) as f64
}

fn content_size(app: &AppHandle, slot: u8) -> Result<LogicalSize<f64>, String> {
    let win = crate::wins::window(app, slot).ok_or("no window")?;
    let size = win.inner_size().map_err(|e| e.to_string())?;
    let size = size.to_logical::<f64>(win.scale_factor().map_err(|e| e.to_string())?);
    Ok(LogicalSize::new((size.width - left(app, slot)).max(1.0), (size.height - top(app, slot)).max(1.0)))
}

/// Every window's layout (see `layout_slot`).
pub fn layout(app: &AppHandle) -> tauri::Result<()> {
    for slot in crate::ipc_guard::slots() {
        layout_slot(app, slot)?;
    }
    Ok(())
}

/// Window `slot`'s chrome over the whole window, each of its tabs in the content area. Runs on resize.
pub fn layout_slot(app: &AppHandle, slot: u8) -> tauri::Result<()> {
    let Some(win) = crate::wins::window(app, slot) else { return Ok(()) };
    let size = win.inner_size()?.to_logical::<f64>(win.scale_factor()?);
    if let Some(c) = crate::wins::chrome(app, slot) {
        c.set_position(LogicalPosition::new(0.0, 0.0))?;
        c.set_size(size)?;
    }
    // The confirm bar's checks read where the tabs start and how tall the window is.
    crate::confirm::set_layout(slot, inset_top(app, slot), size.height);
    let (top, left) = (top(app, slot), left(app, slot));
    let (cw, ch) = ((size.width - left).max(1.0), (size.height - top).max(1.0));
    for t in all(app).into_iter().filter(|t| t.win == slot) {
        if let Some(w) = app.get_webview(&label(t.id)) {
            let (pos, size) = placed(framed(left, top, cw, ch, t.agent), t.hidden);
            w.set_position(pos)?;
            w.set_size(size)?;
        }
    }
    Ok(())
}

/// Where a tab's webview sits in the content area. An agent tab sits `AGENT_FRAME` inside it on every
/// side, so the chrome's colored frame shows around the page.
fn framed(left: f64, top: f64, w: f64, h: f64, agent: bool) -> (LogicalPosition<f64>, LogicalSize<f64>) {
    let f = if agent { AGENT_FRAME } else { 0.0 };
    (LogicalPosition::new(left + f, top + f), LogicalSize::new((w - 2.0 * f).max(1.0), (h - 2.0 * f).max(1.0)))
}

/// Hidden pages sit this far left, outside the window, so even a frame drawn before `hide()` takes
/// effect is off-screen (tauri 2.12.7 has no "build hidden" for child views). Same size as a tab.
const OFFSCREEN_X: f64 = -20_000.0;

fn placed((pos, size): (LogicalPosition<f64>, LogicalSize<f64>), hidden: bool) -> (LogicalPosition<f64>, LogicalSize<f64>) {
    if hidden {
        (LogicalPosition::new(OFFSCREEN_X, pos.y), size)
    } else {
        (pos, size)
    }
}

// What a tab, or any frame in it, may navigate to: http, https, about:blank and
// about:srcdoc, never an app host or app origin. on_navigation gets no frame info, so
// data: and blob: are refused for frames too. That breaks data:/blob: iframes (some
// embeds, PDF viewers, code playground previews) and opening a generated blob file in
// the same tab. Downloads take a separate path (downloads.rs: http and https only). App schemes
// (tauri:, ipc:) and file: are never allowed.
pub fn tab_may_load(url: &Url, app_origins: &[Url]) -> bool {
    match url.scheme() {
        "http" | "https" => crate::nav::is_web_url(url) && !ipc_guard::is_app_origin(url, app_origins),
        "about" => matches!(url.path(), "blank" | "srcdoc"),
        _ => false,
    }
}

/// A web address a tab may be opened on (http or https, not an app host).
pub fn web_target(url: &Url, app_origins: &[Url]) -> bool {
    tab_may_load(url, app_origins) && matches!(url.scheme(), "http" | "https")
}

pub fn check_target(app: &AppHandle, url: &Url) -> Result<(), String> {
    if web_target(url, &ipc_guard::app_origins(app)) {
        Ok(())
    } else {
        Err("only http and https web addresses".into())
    }
}

/// A local web page: a file: URL on this Mac whose real path (symlinks resolved) is a regular file
/// ending in .html, .htm or .xhtml, in a folder that is not too broad to share (`broad_folder`).
/// Returns that real path. Only links.rs calls it, for the macOS Opened event; every other way in
/// keeps `check_target` (web only).
pub fn local_page(url: &Url) -> Option<std::path::PathBuf> {
    if url.scheme() != "file" {
        return None;
    }
    // to_file_path refuses a file URL with a host other than localhost.
    let given = url.to_file_path().ok()?;
    let path = std::fs::canonicalize(&given).ok()?;
    // The folder WebKit gets is the real file's folder. A symlinked folder (/tmp to /private/tmp) is
    // fine, but a file symlink pointing into another folder would grant that folder: refused.
    let same_folder = std::fs::canonicalize(given.parent()?).ok().as_deref() == path.parent();
    #[cfg(feature = "selftest")]
    let same_folder = same_folder || crate::links::control("linkfolder");
    if !same_folder {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let home = crate::plat::home_os().and_then(|h| std::fs::canonicalize(h).ok());
    let ok = path.to_str().is_some() && matches!(ext.as_str(), "html" | "htm" | "xhtml") && !broad_folder(path.parent()?, home.as_deref()) && std::fs::metadata(&path).ok()?.is_file();
    ok.then_some(path)
}

/// WebKit lets a local page read its whole folder and every folder inside it (measured: the
/// selftest's neighbours and a subfolder script load even when only the file is granted). So a page
/// directly in the home folder, in a folder above it, at the top of a drive or of the data volume,
/// or anywhere in a Time Machine backup is refused. Folders are compared by identity (device and
/// inode), not by name, so a firmlink path (/System/Volumes/Data/Users/<me>) cannot get round it.
/// Anything unknown (no home, a folder that cannot be read) is refused too.
#[cfg(unix)]
fn broad_folder(folder: &std::path::Path, home: Option<&std::path::Path>) -> bool {
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    if folder.components().any(|c| matches!(c.as_os_str().to_str(), Some(".timemachine" | ".MobileBackups" | "Backups.backupdb"))) {
        return true;
    }
    let (Some(home), Some(me)) = (home, id(folder)) else { return true };
    let mut banned = vec![];
    for a in home.ancestors() {
        match id(a) {
            Some(x) => banned.push(x),
            None => return true,
        }
    }
    let drives: Vec<_> = ["/Volumes", "/System/Volumes/Data"].iter().filter_map(|p| id(Path::new(p))).collect();
    banned.contains(&me) || drives.contains(&me) || folder.parent().and_then(id).is_some_and(|p| drives.contains(&p))
}
#[cfg(not(unix))]
fn broad_folder(_: &std::path::Path, _: Option<&std::path::Path>) -> bool {
    true
}

/// May a tab whose handed-over file is `file` load `u` on file:? Only that exact path.
fn file_allowed(u: &Url, file: Option<&std::path::Path>) -> bool {
    #[cfg(feature = "selftest")]
    if u.scheme() == "file" && crate::links::control("anyfile") {
        return true;
    }
    u.scheme() == "file" && file.is_some_and(|f| u.to_file_path().is_ok_and(|p| p == f))
}

// ---- the agent group (Phase 3 step 3) ----

/// One tab of the agent group, as Claude's tools see it. Memory only, no webview calls.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupTab {
    pub id: u32,
    pub title: String,
    /// The last committed address (full; the tools strip the query).
    pub url: String,
    pub active: bool,
    pub loading: bool,
    pub failed: bool,
    pub frozen: bool,
    /// Page commits so far (a navigation made a new page when this grows).
    pub nav: u32,
    /// The sidebar job that owns it, or 0.
    pub job: u64,
    /// A hidden page: no view on screen, its own in-memory store.
    pub hidden: bool,
    /// A hidden page that `read_page` already waited on for this page (see `mark_settled`).
    pub settled: bool,
    /// A hidden page's store number (hidden.rs), 0 for a visible tab.
    pub store: u64,
    /// Sleeping or restored and not loaded (no view yet), or still waking: a tool wakes it first.
    pub sleeping: bool,
}

/// `active`: the tab is shown in its window (multi-window: the agent sees every window's tabs).
fn group_tab(t: &Tab, active: bool) -> GroupTab {
    GroupTab { id: t.id, title: t.title.clone(), url: t.url.clone(), active, loading: !t.loaded && !t.lazy && !t.failed, failed: t.failed, frozen: t.frozen, nav: t.commits, job: t.job, hidden: t.hidden, settled: t.commits > 0 && t.settled == t.commits, store: t.store, sleeping: t.lazy || t.asleep }
}

/// The agent group, in tab order. Tabs outside it never show up here.
pub fn group(app: &AppHandle) -> Vec<GroupTab> {
    with(app, |i| i.tabs.iter().filter(|t| t.agent).map(|t| group_tab(t, i.shown(t.id))).collect())
}

/// Is this tab in the agent group?
pub fn is_agent(app: &AppHandle, id: u32) -> bool {
    with(app, |i| i.tabs.iter().any(|t| t.id == id && t.agent))
}

/// Is the tab you are looking at one Claude uses or has touched (shared, opened by a job, a sidebar tab, a
/// hidden page, a page with a filled password or a hidden store)? Typing in the address bar then sends
/// nothing to a search engine.
pub fn claude_active(app: &AppHandle) -> bool {
    with(app, |i| claude_touched(i, i.key_active()))
}

/// Has Claude used or touched tab `id` (see `claude_active`)? One read of the front tab, taken by the caller:
/// KEY can move while the tab list is walked, so it is never read again per tab.
fn claude_touched(i: &Inner, id: Option<u32>) -> bool {
    i.tabs.iter().any(|t| Some(t.id) == id && (t.agent || t.opened || t.side != 0 || t.job != 0 || t.hidden || t.sealed || t.store != 0))
}

/// `tab` is the tab you look at and Claude has not touched it (one read of the tab list and of KEY).
pub fn active_ok(app: &AppHandle, tab: Option<u32>) -> bool {
    with(app, |i| {
        let front = i.key_active();
        front == tab && !claude_touched(i, front)
    })
}

// ---- passwords (Phase 5 step 4) ----

/// What a password fill recorded about its tab at Ali's click, checked again before every step.
#[derive(Clone, Debug, PartialEq)]
pub struct FillSpot {
    pub id: u32,
    /// The committed address of the top frame (a pushState cannot change its origin).
    pub url: String,
    /// Page commits so far: any navigation since the click changes it.
    pub commits: u32,
    /// The tab's move count (`Tab::moves`): a move to another window since the click changes it.
    pub moves: u32,
}

/// Why a tab gets no fill. The helper is never asked for these tabs.
pub const FILL_NOT_HERE: &str = "Iron fills passwords only in the tab you are looking at.";
pub const FILL_CLAUDE: &str = "Iron does not fill passwords in a tab Claude uses.";

/// Tab `id` as a fill sees it now, or why it gets none: the active tab, on a committed page (not
/// Home, a placeholder, an error page or a hidden page), not in the agent group, not owned by a
/// sidebar job, and not the tab a Claude answer runs on (`busy`, from claude.rs).
pub fn fill_spot(app: &AppHandle, id: u32, busy: Option<u32>) -> Result<FillSpot, &'static str> {
    with(app, |i| spot_of(i, id, busy))
}

fn spot_of(i: &Inner, id: u32, busy: Option<u32>) -> Result<FillSpot, &'static str> {
    let t = i.tabs.iter().find(|t| t.id == id).ok_or(FILL_NOT_HERE)?;
    if t.hidden || t.agent || t.job != 0 || busy == Some(id) {
        return Err(FILL_CLAUDE);
    }
    if i.key_active() != Some(id) || t.home || t.lazy || t.asleep || t.failed || t.url.is_empty() {
        return Err(FILL_NOT_HERE);
    }
    Ok(FillSpot { id, url: t.url.clone(), commits: t.commits, moves: t.moves })
}

/// Is the tab still exactly as `spot` recorded it, and still allowed a fill?
pub fn fill_same(app: &AppHandle, spot: &FillSpot, busy: Option<u32>) -> bool {
    fill_spot(app, spot.id, busy).as_ref() == Ok(spot)
}

/// The last check and the seal in one step under the tab lock: if the tab is still as `spot`
/// recorded it, it is marked sealed for life and this is true. Quick, memory only (the main
/// thread calls it right before the fill script goes to WebKit).
pub fn seal_if_same(app: &AppHandle, spot: &FillSpot, busy: Option<u32>) -> bool {
    let mut sealed = Vec::new();
    let mut scripted: Vec<String> = Vec::new();
    let same = with(app, |i| {
        let same = spot_of(i, spot.id, busy).as_ref() == Ok(spot);
        if same {
            let fam = family(i, spot.id);
            // Fix N1: a Claude script ran in a page of the family; it could read the filled value and
            // write it where Claude reads. No seal and no fill: those pages load again first.
            #[cfg(target_os = "macos")]
            scripted.extend(fam.iter().map(|id| label(*id)).filter(|l| crate::mac::channel::is_scripted(l) && !crate::agent_tools::dev_control("fillscripted")));
            #[cfg(windows)]
            scripted.extend(fam.iter().map(|id| label(*id)).filter(|l| crate::wincap::is_scripted(l)));
            if !scripted.is_empty() {
                return false;
            }
            for t in i.tabs.iter_mut().filter(|t| fam.contains(&t.id)) {
                t.sealed = true;
                i.sealed_ever.insert(t.id);
                sealed.push((t.id, t.url.clone()));
            }
        }
        same
    });
    #[cfg(target_os = "macos")]
    scripted.iter().for_each(|l| {
        crate::mac::channel::end_scripts(l);
    });
    #[cfg(windows)]
    scripted.iter().for_each(|l| crate::winview::end_scripts(l));
    after_seal(&sealed);
    same
}

/// The popup family of tab `id`: popups are WebKit's own, so a page can reach its opener, the popups
/// it opened and their other popups through window.opener and the windows window.open returned. The
/// family: every tab (not hidden) whose chain shares a tab with this one's (`from` plus itself).
fn family(i: &Inner, id: u32) -> Vec<u32> {
    let fam: Vec<u32> = i.tabs.iter().find(|t| t.id == id).map(|t| [t.from.as_slice(), &[t.id]].concat()).unwrap_or_default();
    i.tabs.iter().filter(|t| !t.hidden && (fam.contains(&t.id) || t.from.iter().any(|f| fam.contains(f)))).map(|t| t.id).collect()
}

/// Tab `label`'s popup family (itself included) as (id, address). Fix N1 (channel::key).
pub fn family_of(app: &AppHandle, label: &str) -> Vec<(u32, String)> {
    let Some(id) = label.strip_prefix("tab-").and_then(|n| n.parse::<u32>().ok()) else { return Vec::new() };
    with(app, |i| family(i, id).into_iter().filter_map(|f| i.tabs.iter().find(|t| t.id == f).map(|t| (f, t.url.clone()))).collect())
}

/// CiC round 4 fix H1, right after tabs were sealed (main thread): their console and request
/// recording ends now (a page script may log the filled value). Scripts there are refused
/// (agent_tools `sealed`). Selftest control `sealcap` keeps the recording. Fix N1 does the same
/// when Ali types a secret into a scripted page.
pub fn after_seal(sealed: &[(u32, String)]) {
    #[cfg(target_os = "macos")]
    if !crate::agent_tools::dev_control("sealcap") {
        sealed.iter().for_each(|(id, _)| crate::mac::channel::cap_stop(&label(*id)));
    }
    #[cfg(windows)]
    if !crate::agent_tools::dev_control("sealcap") {
        sealed.iter().for_each(|(id, _)| crate::wincap::stop(&label(*id)));
    }
}

/// Seal tab `id` as a fill in its popup family would, without a fill (selftest: a shared tab sealed
/// while Claude records it). Main thread.
#[cfg(feature = "selftest")]
pub fn seal_for_test(app: &AppHandle, id: u32) {
    let sealed: Vec<(u32, String)> = with(app, |i| {
        let t = i.tabs.iter_mut().find(|t| t.id == id)?;
        t.sealed = true;
        let url = t.url.clone();
        i.sealed_ever.insert(id);
        Some((id, url))
    })
    .into_iter()
    .collect();
    after_seal(&sealed);
}

/// After a seal (called off the main thread, after the fill step): the chrome and the layout are
/// drawn again.
pub fn sealed_now(app: &AppHandle) {
    if let Err(e) = layout(app) {
        eprintln!("tabs: layout after a seal: {e}");
    }
    push(app);
}

/// Did Iron fill a password in tab `id` (or in a tab that opened it, before or after the fill)?
/// javascript_tool refuses such a tab (CiC round 4); the selftest reads it too.
pub fn is_sealed(app: &AppHandle, id: u32) -> bool {
    with(app, |i| i.tabs.iter().any(|t| t.id == id && t.sealed))
}

/// What a page commit at `origin` does to an agent tab, as (frozen, allowed). Frozen is sticky: only
/// Ali's answer for that navigation unfreezes it (`agent_allow`), never a later commit, not even one
/// back to the allowed origin. A commit that matches the approval is fine, and a single-use approval
/// is spent by it. Anything else freezes the tab.
fn commit_state(frozen: bool, allowed: Option<&str>, once: bool, origin: Option<&str>) -> (bool, Option<String>) {
    if frozen || origin.is_none() || origin != allowed {
        return (true, allowed.map(str::to_string));
    }
    (false, if once { None } else { allowed.map(str::to_string) })
}

/// Does sharing start the tab frozen? When the agent is on, or `freeze_shared` has begun turning it on.
fn share_freezes(on: bool, agent_on: bool, starting: bool) -> bool {
    on && (agent_on || starting)
}

/// Share a tab with Claude, or stop sharing it. Either way, a click made earlier in the page is no
/// longer good for a download (the ledger's own rule for a new page), and the tab's frame is redrawn.
/// Sharing needs a page address (not home; a sleeping or restored tab is fine and stays asleep) and
/// room in the group. A tab shared while the agent is on starts frozen, and agent_tools decides at once: an
/// https site that is not blocked is granted for this session (sharing is Ali's own act), anything
/// else (http, blocked) asks or stays frozen.
pub fn share(app: &AppHandle, id: u32, on: bool) -> Result<(), String> {
    share_with(app, id, on, None)
}

/// The sidebar's agent mode (step 7) shares the tab it starts on, whatever the agent switch says:
/// Ali's click is the consent. So the tab starts frozen and goes through the share decision, as if
/// the switch were on. A tab already shared but never decided (shared while the switch was off, so
/// not frozen and with no allowed origin) is frozen and decided now too. The tab then belongs to the
/// job. `seen` is the job's stop mark: after a Stop or the job's end nothing is shared, checked under
/// the same lock Stop's unsharing takes, and the share decision runs with that mark too.
pub fn share_for_sidebar(app: &AppHandle, id: u32, seen: u64) -> Result<(), String> {
    share_with(app, id, true, Some(seen))
}

pub const SHARE_STOPPED: &str = "Claude was stopped.";

fn share_with(app: &AppHandle, id: u32, on: bool, side: Option<u64>) -> Result<(), String> {
    let _op = op_lock(app);
    let sidebar = side.is_some();
    let agent_on = crate::agent::is_on() || sidebar;
    let (changed, check) = with(app, |i| {
        if side.is_some_and(crate::agent::stopped) {
            return Err(SHARE_STOPPED.to_string());
        }
        let starting = i.agent_on;
        let n = i.tabs.iter().filter(|t| t.agent).count();
        // A hidden page is never shared or unshared: unsharing would leave it as a non-agent tab.
        let t = i.tabs.iter_mut().find(|t| t.id == id && !t.hidden).ok_or("no such tab")?;
        // A sleeping or restored tab may be shared as it is (CiC round 2): its saved address goes
        // through the share decision now, and Claude's first tool call on it wakes it (`wake_agent`).
        if t.home || t.url.is_empty() {
            return Err("That tab has no page yet.".to_string());
        }
        let undecided = sidebar && t.agent && !t.frozen && t.allowed.is_none();
        let was_agent = t.agent;
        if t.agent == on && !undecided {
            // Already shared and decided: the sidebar job takes it as its own.
            if let Some(seen) = side {
                t.job = crate::agent::job_of(seen);
            }
            return Ok((false, None));
        }
        if on && !t.agent && n >= MAX_AGENT_TABS {
            return Err(format!("Claude can have {MAX_AGENT_TABS} tabs at most."));
        }
        let freeze = share_freezes(on, agent_on, starting);
        (t.agent, t.allowed, t.once, t.frozen, t.opened) = (on, None, false, freeze, false);
        if let Some(seen) = side {
            (t.job, t.added) = (crate::agent::job_of(seen), !was_agent);
        } else if !on {
            (t.job, t.added) = (0, false);
        }
        (t.guard, t.nav_pass, t.stopped, t.asking) = (None, None, None, false);
        if freeze {
            t.freeze = next_freeze();
        }
        Ok((true, freeze.then(|| (t.url.clone(), t.commits, t.freeze))))
    })?;
    // Shared with Claude: any camera or microphone grant the page holds ends (permissions.rs).
    if changed && on {
        crate::permissions::drop_grants(app, id);
    }
    if sidebar {
        // The tab is the job's now. An outside click or typing already past its owner check (under
        // the input lock) finishes first; none starts after this.
        crate::agent::input_barrier();
    }
    // CiC round 4: what was recorded for the old owner goes (unshared, or claimed by the sidebar).
    if !on || sidebar {
        stop_capture(app, vec![id]);
    }
    if changed {
        crate::downloads::committed(app, &label(id));
        layout(app).map_err(|e| e.to_string())?;
        push(app);
    }
    if let Some((url, nav, freeze)) = check {
        crate::agent_tools::shared(app, id, &url, nav, freeze, side.unwrap_or_else(crate::agent::stops));
    }
    Ok(())
}

/// The agent was just switched on: every tab shared while it was off is frozen now and must pass the
/// same share decision as a tab shared while it was on. Returns (tab, address, commit number, freeze number).
/// The tabs of a running sidebar job are its own and already decided: they are left alone.
pub fn freeze_shared(app: &AppHandle) -> Vec<(u32, String, u32, u64)> {
    let live = crate::agent::side_job();
    with(app, |i| {
        i.agent_on = true;
        i.tabs
            .iter_mut()
            .filter(|t| t.agent && !(t.job != 0 && t.job == live))
            .map(|t| {
                (t.allowed, t.once, t.frozen, t.freeze) = (None, false, true, next_freeze());
                (t.id, t.url.clone(), t.commits, t.freeze)
            })
            .collect()
    })
}

/// The start that `freeze_shared` began failed: shares are not frozen any more.
pub fn start_failed(app: &AppHandle) {
    with(app, |i| i.agent_on = false);
}

/// A tab Claude opened that Ali has not used and that has not settled: frozen (its site undecided or
/// refused), or built with no page committed yet (or only a popup's blank start). When its job ends or
/// Stop comes it stays frozen and closes (`close_unused`). A tab whose page committed stays as a normal
/// tab even while it still loads (fix round 2: its result must not be lost). An allowed tab still
/// asleep is settled too: it stays, as a normal sleeping tab. A woken parked popup whose load the
/// navigation stop cancelled, while Ali is asked about it (`asking`), is unsettled too (round 2
/// review). A stop on a tab whose page committed (a click's stop) leaves it settled (fix round 1).
/// Selftest controls: `stopsettled` (a tab being asked counts as settled), `anystopped` (any stop
/// counts, the old rule).
fn unsettled(t: &Tab) -> bool {
    let early = if popup_control("oldunsettled") { !t.loaded && t.commits <= 1 } else { t.commits == 0 || t.url == "about:blank" };
    let asking = (t.asking || (popup_control("anystopped") && t.stopped.is_some())) && !popup_control("stopsettled");
    t.agent && t.opened && (t.frozen || asking || (!t.lazy && early)) && !popup_control("endkeep")
}

/// Stop (the kill switch): every agent tab becomes a normal tab (Claude's unsettled ones stay frozen
/// and close), and every hidden page closes (Stop retired their stores first, agent.rs). Never
/// blocks, never takes the operation lock (Stop runs on the main thread, which tab operations wait
/// for). The layout change and the closes go on other threads.
pub fn clear_agent(app: &AppHandle) {
    stop_capture(app, with(app, |i| i.tabs.iter().filter(|t| t.agent).map(|t| t.id).collect()));
    let (gone, any, shut) = with(app, |i| {
        i.agent_on = false;
        // Hidden pages leave the list in this same step, so none of them can become a tab.
        let gone = take_hidden(i, |_| true);
        let mut any = !gone.is_empty();
        let mut shut = vec![];
        for t in i.tabs.iter_mut().filter(|t| t.agent) {
            if unsettled(t) {
                t.frozen = true;
                shut.push(t.id);
            } else {
                (t.agent, t.allowed, t.frozen, t.once, t.opened) = (false, None, false, false, false);
            }
            any = true;
            (t.guard, t.nav_pass, t.stopped, t.asking, t.job, t.added) = (None, None, None, false, 0, false);
        }
        (gone, any, shut)
    });
    close_unused(app, shut);
    close_hidden(app, gone);
    if any {
        let app = app.clone();
        std::thread::spawn(move || {
            let _ = layout(&app);
            push(&app);
        });
    }
}

/// A hidden page taken out of the tab list: (id, owner, store number).
type Gone = (u32, u64, u64);

/// Take the hidden pages `pick` names out of the list and remember them as closed. Call it under the
/// tab lock (`with`): memory only, so it is safe on the main thread.
fn take_hidden(i: &mut Inner, pick: impl Fn(&Tab) -> bool) -> Vec<Gone> {
    let gone: Vec<Gone> = i.tabs.iter().filter(|t| t.hidden && pick(t)).map(|t| (t.id, t.job, t.store)).collect();
    i.tabs.retain(|t| !(t.hidden && gone.iter().any(|g| g.0 == t.id)));
    for g in &gone {
        remember_gone(&mut i.gone, g.0, g.1);
        i.closing.push(g.2);
    }
    gone
}

/// Close what `take_hidden` took, on another thread so the caller never waits (`close_now`).
fn close_hidden(app: &AppHandle, gone: Vec<Gone>) {
    if gone.is_empty() {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || close_now(&app, gone));
}

/// Close what `take_hidden` took, on the calling thread (never the main thread): their loads stop at
/// once; then, under the operation lock (so a view still being built is closed right after its
/// build), their views close on the main thread and each store goes after its last view.
/// Every store that is torn down is wiped as well (all website data, since the epoch; `wipe_dead`):
/// once right after the loads stop, and again after the views closed, against that same store, which
/// is only then let go, so a response that was already on its way cannot leave a cookie behind.
/// (`end_stores` waits for that, whichever caller's close_now gets there.)
fn close_now(app: &AppHandle, gone: Vec<Gone>) {
    #[cfg(target_os = "macos")]
    {
        let ids: Vec<u32> = gone.iter().map(|g| g.0).collect();
        let a = app.clone();
        let _ = app.run_on_main_thread(move || {
            stop_views(&a, &ids);
            wipe_dead(&a);
        });
    }
    let _op = op_lock(app);
    for (id, ..) in &gone {
        if let Some(w) = app.get_webview(&label(*id)) {
            let _ = close_view(&w);
        }
        crate::shield::forget(app, &label(*id));
    }
    let closed: Vec<u64> = gone.iter().map(|g| g.2).collect();
    // On the main thread after the closes above (its queue keeps their order): the views are gone,
    // so their stores are no longer in use, and the last wipe lets them go.
    #[cfg(target_os = "macos")]
    {
        let a = app.clone();
        let _ = app.run_on_main_thread(move || {
            with(&a, |i| forget_closing(i, &closed));
            wipe_dead(&a);
        });
    }
    #[cfg(not(target_os = "macos"))]
    with(app, |i| forget_closing(i, &closed));
    let mut gens: Vec<u64> = gone.iter().map(|g| g.2).collect();
    gens.sort_unstable();
    gens.dedup();
    for g in gens {
        release_store(app, g);
    }
    push(app);
}

/// Views of stores `gens` (one each) are closed now.
fn forget_closing(i: &mut Inner, gens: &[u64]) {
    for g in gens {
        if let Some(p) = i.closing.iter().position(|c| c == g) {
            i.closing.swap_remove(p);
        }
    }
}

/// Wipe every torn-down store, and let go of those no tab and no closing view uses (mac/stores.rs
/// `wipe_dead`). Main thread.
#[cfg(target_os = "macos")]
fn wipe_dead(app: &AppHandle) {
    let used: Vec<u64> = with(app, |i| i.tabs.iter().map(|t| t.store).chain(i.closing.iter().copied()).collect());
    crate::mac::stores::wipe_dead(None, |g| used.contains(&g));
}

/// Stop the loads of views `ids`. Main thread (the calls run inline).
#[cfg(target_os = "macos")]
fn stop_views(app: &AppHandle, ids: &[u32]) {
    for id in ids {
        if let Some(w) = app.get_webview(&label(*id)) {
            let _ = w.with_webview(|pw| crate::mac::stop_loading(pw.inner()));
        }
    }
}

/// The end of a borrowed sign-in (hidden.rs `finish`), after its stores `gens` were retired: their
/// pages leave the list now, then (on this thread, never the main thread) every load of theirs
/// stops, their views close, and the stores are wiped and let go (`close_now`). Then it waits, up to
/// `wait`, until every one of those stores is let go after its last view and its final wipe, by
/// this close or by any other teardown that took a page first (the reaper): one teardown per store,
/// and every caller waits on it (mac/stores.rs `when_gone`). (pages went, all done in time)
pub fn end_stores(app: &AppHandle, gens: &[u64], wait: std::time::Duration) -> (bool, bool) {
    let gone = with(app, |i| take_hidden(i, |t| gens.contains(&t.store)));
    let any = !gone.is_empty();
    close_now(app, gone);
    #[cfg(target_os = "macos")]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        let list = gens.to_vec();
        // Queued after this close's last step on the main thread, so a store it lets go is seen as finishing.
        if app.run_on_main_thread(move || list.into_iter().for_each(|g| crate::mac::stores::when_gone(g, tx.clone()))).is_err() {
            return (any, false);
        }
        let end = std::time::Instant::now() + wait;
        let done = gens.iter().all(|_| rx.recv_timeout(end.saturating_duration_since(std::time::Instant::now())).is_ok());
        (any, done)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = wait; // shortcut: no hidden pages on Windows yet (2c)
        (any, true)
    }
}

/// Selftest only: let a borrowed page's navigations to another host through `on_navigation` (to reach
/// the backstop in `close_foreign`).
#[cfg(feature = "selftest")]
pub static NO_HOST_CHECK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Does `on_navigation` hold borrowed pages to their host? Always, outside the one selftest line.
fn host_check() -> bool {
    #[cfg(feature = "selftest")]
    return !NO_HOST_CHECK.load(std::sync::atomic::Ordering::SeqCst);
    #[cfg(not(feature = "selftest"))]
    true
}

/// A borrowed page committed a page on another host (the one-host list and on_navigation should make
/// that impossible; this is the backstop): it closes. Its store and borrow stay. Quick, memory only.
fn close_foreign(app: &AppHandle, id: u32, url: &str) {
    let gone = with(app, |i| take_hidden(i, |t| t.id == id));
    if !gone.is_empty() {
        crate::agent_tools::note("closed a signed-in page", url, "It reached another site.");
    }
    close_hidden(app, gone);
}

/// The hidden pages of stores `gens`, which hidden.rs has already retired: out of the list now, closed
/// on another thread. True if any went.
pub fn reap(app: &AppHandle, gens: &[u64]) -> bool {
    let gone = with(app, |i| take_hidden(i, |t| gens.contains(&t.store)));
    let any = !gone.is_empty();
    close_hidden(app, gone);
    any
}

/// A backstop, every second (hidden.rs): any hidden page whose store is no longer live leaves too.
/// Every teardown reaps its own pages; this makes sure none outlives its store by more than a moment.
/// It also wipes and lets go of every torn-down store, with pages or without (a borrow whose copy
/// stopped, or whose pages had all closed).
pub fn reap_dead(app: &AppHandle) -> bool {
    let gone = with(app, |i| take_hidden(i, |t| !crate::hidden::is_live(t.store)));
    let any = !gone.is_empty();
    close_hidden(app, gone);
    #[cfg(target_os = "macos")]
    {
        let a = app.clone();
        let _ = app.run_on_main_thread(move || wipe_dead(&a));
    }
    any
}

/// Did hidden page `id`, owned by `owner`, close lately, or is its store torn down and it is about to
/// leave? (A call naming it gets "That tab was closed.")
pub fn closed_hidden(app: &AppHandle, id: u32, owner: u64) -> bool {
    with(app, |i| i.gone.contains(&(id, owner)) || i.tabs.iter().any(|t| t.id == id && t.hidden && t.job == owner && !crate::hidden::is_live(t.store)))
}

/// The one guard for tab commands from the chrome: a hidden page, open or closed, is "no such tab".
/// The chrome never gets a hidden id (the snapshot leaves them out); this makes sure.
pub fn chrome_tab(app: &AppHandle, id: u32) -> Result<(), String> {
    if with(app, |i| i.tabs.iter().any(|t| t.id == id && t.hidden) || i.gone.iter().any(|g| g.0 == id)) {
        Err("no such tab".into())
    } else {
        Ok(())
    }
}

/// Navigation requests on_navigation has seen for a tab, and whether it is asleep (selftest).
#[cfg(feature = "selftest")]
pub fn requests_of(app: &AppHandle, id: u32) -> u32 {
    with(app, |i| i.tabs.iter().find(|t| t.id == id).map_or(0, |t| t.requests))
}

/// Is there a tab with this id at all, hidden or not? (selftest, and mac/dlctl.rs)
pub fn has_tab(app: &AppHandle, id: u32) -> bool {
    with(app, |i| i.tabs.iter().any(|t| t.id == id))
}

/// Let go of store `gen` (on the main thread, where WebKit objects live), unless a tab still uses it
/// when the main thread gets there.
fn release_store(app: &AppHandle, gen: u64) {
    #[cfg(target_os = "macos")]
    {
        let a = app.clone();
        let _ = app.run_on_main_thread(move || {
            if !with(&a, |i| i.tabs.iter().any(|t| t.store == gen)) {
                crate::mac::stores::release(gen);
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, gen); // shortcut: no hidden pages on Windows yet (2c)
}

/// `read_page` waited for hidden page `id` and it settled on commit `nav`: later reads of the same page skip the wait.
pub fn mark_settled(app: &AppHandle, id: u32, nav: u32) {
    with(app, |i| i.tabs.iter_mut().filter(|t| t.id == id && t.commits == nav).for_each(|t| t.settled = nav));
}

/// Sidebar job `job` ended (call after `agent::side_ended`, so the job can add no more): its hidden
/// pages close, the tabs it shared or opened itself become normal tabs, and tabs Ali had shared go
/// back to outside clients.
/// Like `clear_agent`: never blocks, no operation lock, the layout change on another thread.
pub fn end_job(app: &AppHandle, job: u64) {
    if job == 0 {
        return;
    }
    stop_capture(app, with(app, |i| i.tabs.iter().filter(|t| t.job == job).map(|t| t.id).collect()));
    let (gone, any, shut) = with(app, |i| {
        // Its hidden pages close (side_ended retired their stores first); they never become tabs.
        let gone = take_hidden(i, |t| t.job == job);
        let mut any = !gone.is_empty();
        let mut shut = vec![];
        for t in i.tabs.iter_mut().filter(|t| t.job == job) {
            if t.added && unsettled(t) {
                (t.frozen, any) = (true, true);
                shut.push(t.id);
            } else if t.added {
                (t.agent, t.allowed, t.frozen, t.once, t.opened, any) = (false, None, false, false, false, true);
                (t.guard, t.nav_pass, t.stopped, t.asking) = (None, None, None, false);
            }
            (t.job, t.added) = (0, false);
        }
        (gone, any, shut)
    });
    close_unused(app, shut);
    close_hidden(app, gone);
    if any {
        let app = app.clone();
        std::thread::spawn(move || {
            let _ = layout(&app);
            push(&app);
        });
    }
}

/// CiC round 4: the console and request recording of these tabs ends (a Stop, the job's end, an
/// unshare): what was kept goes and the recorder's scripts leave the tab (mac/channel.rs `cap_stop`).
/// Then a tab whose page ran a Claude script loads again (fix H1, `end_scripts`), so nothing the
/// script left running outlives the task. Selftest controls `keepcap` and `noreload` skip a step.
fn stop_capture(app: &AppHandle, ids: Vec<u32>) {
    crate::agent_tools::forget_secrets(&ids);
    // CiC round 5: their GIF recordings go too.
    crate::agent_tools::drop_recordings(&ids);
    #[cfg(target_os = "macos")]
    if !ids.is_empty() {
        let (keep, reload) = (crate::agent_tools::dev_control("keepcap"), !crate::agent_tools::dev_control("noreload"));
        let _ = app.run_on_main_thread(move || {
            for id in &ids {
                if !keep {
                    crate::mac::channel::cap_stop(&label(*id));
                }
                if reload {
                    crate::mac::channel::end_scripts(&label(*id));
                }
            }
        });
    }
    #[cfg(windows)]
    if !ids.is_empty() {
        let (keep, reload) = (crate::agent_tools::dev_control("keepcap"), !crate::agent_tools::dev_control("noreload"));
        let _ = app.run_on_main_thread(move || {
            for id in &ids {
                if !keep {
                    crate::wincap::stop(&label(*id));
                }
                if reload {
                    crate::winview::end_scripts(&label(*id));
                }
            }
        });
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = (app, ids);
}

/// An agent click or Enter that did not ask is about to go: start the 2 s navigation stop in tab
/// `id`, letting `pass` through once (Ali's Continue). Quick, memory only (the main thread calls it).
pub fn arm_guard(app: &AppHandle, id: u32, pass: Option<String>) {
    with(app, |i| {
        if let Some(t) = i.tabs.iter_mut().find(|t| t.id == id && t.agent) {
            (t.guard, t.nav_pass, t.stopped, t.asking, t.guard_from) = (Some(Instant::now() + GUARD), pass, None, false, None);
        }
    });
}

/// The address the navigation stop cancelled in tab `id` since it was armed, if any (taken once).
pub fn has_stopped(app: &AppHandle, id: u32) -> bool {
    with(app, |i| i.tabs.iter().any(|t| t.id == id && t.stopped.is_some()))
}

pub fn take_stopped(app: &AppHandle, id: u32) -> Option<String> {
    with(app, |i| i.tabs.iter_mut().find(|t| t.id == id).and_then(|t| t.stopped.take()))
}

/// The address a wake's stop cancelled, left in place, and the tab marked `asking` in the same step:
/// while Ali is asked, a job's end or a Stop counts the tab as unsettled and closes it (`unsettled`).
/// `wake_continue` clears both.
pub fn ask_stopped(app: &AppHandle, id: u32) -> Option<String> {
    with(app, |i| {
        let t = i.tabs.iter_mut().find(|t| t.id == id)?;
        t.asking |= t.stopped.is_some();
        t.stopped.clone()
    })
}

/// Open a new tab in the agent group, in the background: the active tab stays active and nothing is
/// focused. The tab's allowed origin is the address's own (the caller has checked and been allowed).
/// `seen` is the call's stop mark (`agent::mark`): after a Stop, or the end of its sidebar job, nothing is opened.
/// `store`: 0 for a visible agent tab, else a hidden page (Phase 4) in that in-memory store
/// (hidden.rs), the one the call took when it began: never shown, not in the strip, history, session,
/// Home or closed stack. The owner is the call's sidebar job (0 for outside clients). A store torn
/// down since the call began gets nothing (`STORE_GONE`).
pub fn open_agent(app: &AppHandle, url: Url, seen: u64, once: bool, store: u64) -> Result<u32, String> {
    let hidden = store != 0;
    let job = crate::agent::job_of(seen);
    // The new tab shows its job's sidebar (the chat lives in the tab Ali asked from).
    let side = crate::claude::job_owner(job);
    let _op = op_lock(app);
    check_target(app, &url)?;
    if url.as_str().len() > MAX_URL {
        return Err("address too long".into());
    }
    let origin = crate::grants::origin_key(&url).ok_or("only http and https web addresses")?;
    if with(app, |i| i.tabs.iter().filter(|t| !t.lazy).count() >= max_tabs()) {
        return Err(TOO_MANY.into());
    }
    // One section under the tab lock: the Stop check, the store check (a teardown retires the store
    // before it takes this lock to remove pages, so a page added here is either refused or removed),
    // the cap (hidden pages count) and the push.
    let id = with(app, |i| {
        if crate::agent::stopped(seen) {
            return Err("Claude was stopped.".to_string());
        }
        if hidden && !crate::hidden::is_live(store) {
            return Err(STORE_GONE.into());
        }
        if i.tabs.iter().filter(|t| t.agent).count() >= MAX_AGENT_TABS {
            return Err(AGENT_FULL.into());
        }
        i.next += 1;
        // The owner may have closed since `job_owner` (its close clears `side` under this lock).
        let side = if i.tabs.iter().any(|t| t.id == side) { side } else { 0 };
        // Multi-window: it opens in the window of the tab whose sidebar asked, else the front window.
        let win = i.win_of(side).unwrap_or_else(crate::wins::key);
        if i.win(win).is_none() {
            return Err("no window".to_string());
        }
        // A tab the sidebar job opens is that job's own, from its first moment.
        i.tabs.push(Tab { target: url.as_str().to_string(), agent: true, allowed: Some(origin), once, job, side, added: job != 0, opened: true, hidden, store, win, ..Tab::blank(i.next) });
        Ok(i.next)
    })?;
    // The store goes to `build` as it was taken here, never read back from the list, so a page torn
    // down meanwhile is never built as a normal tab: `build` refuses a store that is not live (no view,
    // an error), and a view made just before the retire loads nothing (on_navigation) and is closed.
    let watch = match build(app, id, url, hidden.then_some((job, store)), None) {
        Ok(w) => w,
        Err(e) => {
            with(app, |i| i.tabs.retain(|t| t.id != id));
            if hidden {
                release_store(app, store);
            }
            push(app);
            return Err(e);
        }
    };
    // Put the view back as it was: only the tab the user is looking at shows in that window. A hidden
    // page was hidden by `build` and stays so.
    match with(app, |i| i.win_of(id).and_then(|w| i.active_in(w))) {
        Some(a) if !hidden => show_only(app, a)?,
        _ => push(app),
    }
    watch.run(app, id);
    Ok(id)
}

fn owned_by_caller(tab_job: u64, seen: u64) -> bool {
    crate::agent_tools::visible(tab_job, crate::agent::job_of(seen), crate::agent::side_job())
}

/// May the call with mark `seen` act on agent tab `id` now (shared, and its owner)? Quick, memory
/// only: the main thread asks it right before Claude's native input.
/// Also drops the tab's app link note (`take_app_refused`): it is called right before each action is
/// sent, so only an app link tried during that action reaches its result.
pub fn may_act(app: &AppHandle, id: u32, seen: u64) -> bool {
    let keep = crate::applinks::control("stalenote");
    with(app, |i| {
        let t = i.tabs.iter_mut().find(|t| t.id == id && t.agent && owned_by_caller(t.job, seen) && crate::hidden::is_live(t.store));
        t.map(|t| t.app_refused &= keep).is_some()
    })
}

/// Iron is about to send Claude's checked click, Enter or Space to agent tab `id` (main thread,
/// inside the input lock): that one action may open one new tab (`popup_try`). Quick, memory only.
pub fn claude_gesture(app: &AppHandle, id: u32, seen: u64) {
    if popup_control("noclaude") {
        return;
    }
    with(app, |i| {
        if let Some(t) = i.tabs.iter_mut().find(|t| t.id == id && t.agent) {
            (t.claude_act, t.popped) = (Some((Instant::now(), t.commits, seen)), None);
        }
    });
}

/// CiC round 4: a script is about to run in tab `id`. WebKit runs it as if the user had clicked, so
/// a token left by an earlier Claude click must not let it open a tab: the token goes. Quick, memory
/// only (the main thread calls it). Selftest control IRON_DEV_CONTROL=keeptoken leaves it.
pub fn drop_gesture(app: &AppHandle, id: u32) {
    if crate::agent_tools::dev_control("keeptoken") {
        return;
    }
    with(app, |i| {
        if let Some(t) = i.tabs.iter_mut().find(|t| t.id == id) {
            t.claude_act = None;
        }
    });
}

/// The tab Claude's last click in tab `id` opened, if any (taken once, for the click's result).
pub fn take_popped(app: &AppHandle, id: u32) -> Option<u32> {
    with(app, |i| i.tabs.iter_mut().find(|t| t.id == id).and_then(|t| t.popped.take()))
}

/// Has tab `id` no view (restored and not loaded, or asleep)?
pub fn is_lazy(app: &AppHandle, id: u32) -> bool {
    with(app, |i| i.tabs.iter().any(|t| t.id == id && t.lazy))
}

/// Build a sleeping or restored tab's view (operation lock held), keeping the tab Ali is looking at
/// the one that shows.
fn build_behind(app: &AppHandle, id: u32) -> Result<(), String> {
    materialize(app, id)?;
    match with(app, |i| i.win_of(id).and_then(|w| i.active_in(w))) {
        Some(a) if a != id => show_only(app, a),
        _ => {
            push(app);
            Ok(())
        }
    }
}

/// A tool call on a sleeping or restored tab of the group (CiC round 2) wakes it first, in the
/// background: only the caller's own unfrozen tab, and not after a Stop, checked under the operation
/// lock. True if a wake started (the caller then waits for the page).
pub fn wake_agent(app: &AppHandle, id: u32, seen: u64) -> Result<bool, String> {
    let _op = op_lock(app);
    let go = with(app, |i| {
        if crate::agent::stopped(seen) {
            return Err(SHARE_STOPPED.to_string());
        }
        let Some(t) = i.tabs.iter_mut().find(|t| t.id == id && t.agent && t.lazy && !t.frozen && owned_by_caller(t.job, seen)) else { return Ok(false) };
        // A parked popup (Claude's click opened it; agent tabs never sleep otherwise) wakes with a 2 s
        // navigation stop, as if from that click: its own address goes once, a redirect to a purchase,
        // send or delete address stops and asks (`agent_tools::wake`).
        if t.opened && !t.from.is_empty() && !popup_control("nowakeguard") {
            (t.guard, t.nav_pass, t.guard_from) = (Some(Instant::now() + GUARD), Some(t.target.clone()), None);
        }
        // Any stop the wake's tool then asks about is from this wake, never an old one (fix round 1).
        (t.stopped, t.asking) = (None, false);
        Ok(true)
    })?;
    if go {
        build_behind(app, id)?;
        // A Stop during the build: the tool must not go on (Stop already made the tab a normal one).
        if crate::agent::stopped(seen) {
            return Err(SHARE_STOPPED.to_string());
        }
    }
    Ok(go)
}

/// Ali pressed Continue on a woken popup's stopped load: send tab `id` to `url` once, past a fresh
/// 2 s stop (the pass is that exact address). Its allowed site stays as it was, so another site still
/// freezes at commit and asks. Not after a Stop, not a tab the caller lost.
pub fn wake_continue(app: &AppHandle, id: u32, url: &str, seen: u64) -> Result<(), String> {
    let u = Url::parse(url).map_err(|e| e.to_string())?;
    let _op = op_lock(app);
    with(app, |i| {
        let t = i.tabs.iter_mut().find(|t| t.id == id && t.agent && !t.frozen && !t.lazy && owned_by_caller(t.job, seen) && !crate::agent::stopped(seen)).ok_or(SHARE_STOPPED)?;
        // The cancelled load may have been marked failed by its watch while Ali was asked.
        (t.guard, t.nav_pass, t.stopped, t.asking, t.failed) = (Some(Instant::now() + GUARD), Some(url.to_string()), None, false, false);
        Ok::<(), &str>(())
    })?;
    let watch = Watch::start(app, id); // replaces the cancelled load's watch
    webview(app, id)?.navigate(u).map_err(|e| e.to_string())?;
    watch.run(app, id);
    Ok(())
}

/// Selftest only: hold `agent_navigate` before it takes the operation lock (the unshare race check).
#[cfg(feature = "selftest")]
pub static PAUSE_NAV: AtomicBool = AtomicBool::new(false);

/// Send an agent tab to `url`, which the caller has checked and been allowed. The tab's allowed origin
/// becomes the new address's, in the same step. `once`: the approval is single use (http, `ask` sites).
/// Group membership is checked again here, under the operation lock that `share` takes, so a tab
/// unshared a moment ago is never navigated: it gets "not shared" and nothing loads.
pub fn agent_navigate(app: &AppHandle, id: u32, url: Url, seen: u64, once: bool) -> Result<(), String> {
    #[cfg(feature = "selftest")]
    while PAUSE_NAV.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let _op = op_lock(app);
    let origin = crate::grants::origin_key(&url).ok_or("only http and https web addresses")?;
    check_target(app, &url)?;
    let lazy = with(app, |i| {
        if crate::agent::stopped(seen) {
            return Err("Claude was stopped.".to_string());
        }
        // The owner is checked here too, under the operation lock a sidebar claim takes: a tab
        // claimed since the caller picked it is not navigated.
        // A hidden page whose store was torn down is not navigated (its on_navigation refuses the
        // load too, if a retire lands after this look).
        let t = i.tabs.iter_mut().find(|t| t.id == id && t.agent && !t.frozen && owned_by_caller(t.job, seen) && crate::hidden::is_live(t.store)).ok_or("That tab is not shared with Claude.")?;
        (t.allowed, t.once) = (Some(origin), once);
        // A sleeping or restored tab has no view: it is built on the new address, and its saved
        // history goes (a restore would race the new load).
        if t.lazy {
            t.target = url.as_str().to_string();
            (t.slept, t.slept_url, t.asleep, t.woke, t.wake_fails) = (None, None, false, false, 0);
        }
        Ok(t.lazy)
    })?;
    if lazy {
        return build_behind(app, id);
    }
    #[cfg(feature = "selftest")]
    {
        if PAUSE_NAV_GO.load(Ordering::SeqCst) {
            NAV_GO_HELD.fetch_add(1, Ordering::SeqCst);
        }
        while PAUSE_NAV_GO.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    navigate_tab(app, id, url, false)
}

/// Selftest only: hold a hidden page's `on_navigation` (main thread) after its first checks and
/// before its last look at the store, how many times it was held, and the held load's verdict.
#[cfg(feature = "selftest")]
pub static HOLD_NAV_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "selftest")]
pub static NAV_HELD: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "selftest")]
pub static NAV_LET: AtomicBool = AtomicBool::new(false);

/// A hidden page's last look (`look`), with the selftest hold before it.
fn last_look(look: impl FnOnce() -> bool) -> bool {
    #[cfg(feature = "selftest")]
    {
        let ms = HOLD_NAV_MS.load(Ordering::SeqCst);
        if ms > 0 {
            NAV_HELD.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(ms));
            let go = look();
            NAV_LET.store(go, Ordering::SeqCst);
            return go;
        }
    }
    look()
}

/// Inside on_navigation: does WebKit send a form again (vendored wry, Mac only)?
fn resubmits() -> bool {
    #[cfg(target_os = "macos")]
    return tauri_runtime_wry::wry::navigation_resubmits() && !crate::agent_tools::act_control("noresubmit");
    #[cfg(not(target_os = "macos"))]
    false
}

/// Inside on_navigation: is it the top frame's navigation (vendored wry, Mac only)? Elsewhere there
/// are no popups, so nothing reads it as a frame's.
fn main_frame() -> bool {
    #[cfg(target_os = "macos")]
    return tauri_runtime_wry::wry::navigation_main_frame() || popup_control("framenav");
    #[cfg(not(target_os = "macos"))]
    true
}

/// Inside on_navigation: what the app link rules need (vendored wry, Mac only). "Which frame asked" is
/// WebKit's source frame, not the frame being navigated: a frame's target=_blank link or its move of
/// the top is the frame's. No source given counts as a frame with no known site.
fn app_nav() -> crate::applinks::Nav {
    #[cfg(target_os = "macos")]
    {
        let src = tauri_runtime_wry::wry::navigation_source();
        let main = if crate::applinks::control("framemain") { main_frame() } else { src.as_ref().is_some_and(source_is_top) };
        let link = tauri_runtime_wry::wry::navigation_link_activated() || crate::applinks::control("anyclick");
        crate::applinks::Nav { main, top_load: main_frame(), link, source: src.as_ref().and_then(frame_origin) }
    }
    #[cfg(not(target_os = "macos"))]
    crate::applinks::Nav { main: true, top_load: true, link: false, source: None }
}

/// The source frame is this view's own top frame (an opener in another view drives a popup with its
/// own frame, which is not this page's).
#[cfg(target_os = "macos")]
fn source_is_top(s: &tauri_runtime_wry::wry::NewWindowSource) -> bool {
    s.main_frame && (s.same_view || crate::applinks::control("anyview"))
}

/// A frame's web origin as an address ("https://ads.example:8443/"), or None: no host (an opaque
/// origin, a sandboxed frame) or not http or https.
#[cfg(target_os = "macos")]
fn frame_origin(s: &tauri_runtime_wry::wry::NewWindowSource) -> Option<Url> {
    let port = if s.port > 0 { format!(":{}", s.port) } else { String::new() };
    Url::parse(&format!("{}://{}{port}/", s.scheme, s.host)).ok().filter(|u| !s.host.is_empty() && matches!(u.scheme(), "http" | "https"))
}

/// Fix round 2: a top-frame navigation, to a web origin it was not let into, of a Claude popup (never
/// used by Ali) that still holds WebKit's popup view, and so a live window.opener into Claude's tab
/// (`popup`): a redirect, a script or meta refresh, a timer, or the opener setting its address. Such
/// a load is cancelled before its request and the tab parked (no view, so no opener any more).
fn popup_hop(t: &Tab, u: &Url) -> bool {
    let origin = crate::grants::origin_key(u);
    t.agent && t.popup && t.opened && !t.frozen && origin.is_some() && origin != t.allowed && !popup_control("nonavpark")
}

/// Set the origin agent tab `id` may commit next (Back and Forward, checked by the caller), under
/// the operation lock and with the same owner checks as `agent_navigate`. Returns what it was, so a
/// step that did not go can put it back. None: the tab is not Claude's to use.
pub fn set_allowed(app: &AppHandle, id: u32, seen: u64, allowed: Option<String>, once: bool) -> Option<(Option<String>, bool)> {
    let _op = op_lock(app);
    with(app, |i| {
        let t = i.tabs.iter_mut().find(|t| t.id == id && t.agent && !t.frozen && owned_by_caller(t.job, seen) && crate::hidden::is_live(t.store))?;
        Some((std::mem::replace(&mut t.allowed, allowed), std::mem::replace(&mut t.once, once)))
    })
}

/// Selftest only: hold `agent_navigate` after its checks and before the navigation, and how many
/// times it was held.
#[cfg(feature = "selftest")]
pub static PAUSE_NAV_GO: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "selftest")]
pub static NAV_GO_HELD: AtomicUsize = AtomicUsize::new(0);

/// An answer for freeze number `freeze` of agent tab `id` allows it: unfreeze it. A
/// lasting approval remembers `origin`; a single-use one (`once`) was for this page only. Does
/// nothing if the tab is in another freeze now (a newer one has its own question) or is not frozen.
pub fn agent_allow(app: &AppHandle, id: u32, freeze: u64, origin: &str, once: bool) -> bool {
    with(app, |i| {
        // A sleeping tab keeps a single-use approval as its allowed site until its wake's first commit
        // spends it (commit_state); without it that commit would freeze again and ask twice.
        i.tabs.iter_mut().find(|t| t.id == id && t.agent && freeze_current(t.frozen, t.freeze, freeze) && crate::hidden::is_live(t.store)).map(|t| (t.allowed, t.once, t.frozen) = ((!once || t.lazy).then(|| origin.to_string()), once, false)).is_some()
    })
}

/// Stop the load of tab `id` (a page that went somewhere not allowed). Quick, safe on the main thread.
pub fn stop_loading(app: &AppHandle, id: u32) {
    #[cfg(target_os = "macos")]
    if let Ok(w) = webview(app, id) {
        let _ = w.with_webview(|pw| crate::mac::stop_loading(pw.inner()));
    }
    #[cfg(windows)]
    if let Ok(w) = webview(app, id) {
        crate::winview::stop(&w);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = (app, id);
}

/// Open a new tab on a web URL and make it active. Gets no capability, so no IPC.
/// Under the op lock: the window a command named is still the build it saw (a slot reused by a new
/// window has a new generation, ipc_guard.rs). Its slot, or "no window".
fn live(w: impl Into<crate::ipc_guard::Caller>) -> Result<u8, String> {
    let c = w.into();
    if crate::ipc_guard::current(c) {
        Ok(c.slot)
    } else {
        Err("no window".into())
    }
}

pub fn open(app: &AppHandle, url: Url) -> Result<u32, String> {
    open_in(app, url, crate::wins::key())
}

/// The same, in window `slot` (a chrome's own window).
pub fn open_in(app: &AppHandle, url: Url, slot: impl Into<crate::ipc_guard::Caller>) -> Result<u32, String> {
    let _op = op_lock(app);
    let slot = live(slot)?;
    open_locked(app, url, None, vec![], None, slot)
}

/// Open a new active tab on a web URL right after window `slot`'s current tab (the bookmarks bar's
/// Cmd+click): no opener, no opener chain, no inherited seal. With no current tab it goes last, like `open`.
pub fn open_after_active(app: &AppHandle, url: Url, slot: impl Into<crate::ipc_guard::Caller>) -> Result<u32, String> {
    let _op = op_lock(app);
    let slot = live(slot)?;
    let after = active_in(app, slot);
    open_locked(app, url, None, vec![], after, slot)
}

/// Selftest: the length of tab `id`'s opener chain (0: no opener).
#[cfg(feature = "selftest")]
pub fn opener_chain_len(app: &AppHandle, id: u32) -> Option<usize> {
    with(app, |i| i.tabs.iter().find(|t| t.id == id).map(|t| t.from.len()))
}

/// Open a local page macOS handed over (links.rs, the Opened event only) in a new active tab. The view
/// starts on about:blank, then WebKit loads the file with read access to its folder (`load_file`).
/// Not through wry's loadRequest: that sets no read scope at all (a precaution; not measured). Gets
/// no capability, so no IPC.
pub fn open_file(app: &AppHandle, url: &Url) -> Result<u32, String> {
    let path = local_page(url).ok_or("not a local web page")?;
    let target = Url::from_file_path(&path).map_err(|_| "not a local web page")?;
    let _op = op_lock(app);
    if with(app, |i| i.tabs.iter().filter(|t| !t.lazy).count() >= max_tabs()) {
        return Err(TOO_MANY.into());
    }
    let id = with(app, |i| {
        let id = reserve(i, &target, None, vec![], false);
        if let Some(t) = i.tabs.iter_mut().find(|t| t.id == id) {
            t.file = Some(path.clone());
        }
        id
    });
    if let Err(e) = build(app, id, Url::parse("about:blank").map_err(|e| e.to_string())?, None, None) {
        with(app, |i| i.tabs.retain(|t| t.id != id));
        push(app);
        return Err(e);
    }
    show_only(app, id)?;
    load_file(app, id, &path)?;
    Ok(id)
}

/// Load the tab's handed-over file once its about:blank has stopped loading, watched like any load.
#[cfg(target_os = "macos")]
fn load_file(app: &AppHandle, id: u32, path: &std::path::Path) -> Result<(), String> {
    let w = webview(app, id)?;
    let end = Instant::now() + Duration::from_secs(2);
    while loading(&w) == Some(true) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    // Checked again right before each load Iron starts (open, Reload, Retry): the file may have been
    // swapped for a symlink into another folder. Loads the page starts itself (location.reload, Back,
    // Forward, a link to its own address) pass only the exact-path match in on_navigation, which runs
    // on the main thread and does no file checks. shortcut: a swap between this check and WebKit's
    // read is not caught; it needs local write access, which already means file access.
    let still = Url::from_file_path(path).ok().and_then(|u| local_page(&u));
    if still.as_deref() != Some(path) {
        return Err("the local page changed or moved; it was not loaded".into());
    }
    // The folder: WebKit gives at least that even for the file alone (measured), so say so here.
    let folder = path.parent().ok_or("not a local web page")?;
    // Selftest control "widefile": the folder above it (the line on files outside the folder must fail).
    #[cfg(feature = "selftest")]
    let folder = if crate::links::control("widefile") { folder.parent().unwrap_or(folder) } else { folder };
    let access = folder.to_path_buf();
    let file = path.to_path_buf();
    let watch = Watch::start(app, id);
    w.with_webview(move |pw| crate::mac::load_file(pw.inner(), &file, &access)).map_err(|e| e.to_string())?;
    watch.run(app, id);
    Ok(())
}
// shortcut: no local pages on Windows yet (2c, Mac first). Upgrade: WebView2 with a folder scope.
#[cfg(not(target_os = "macos"))]
fn load_file(_: &AppHandle, _: u32, _: &std::path::Path) -> Result<(), String> {
    Err("Not available on Windows yet.".into())
}

/// Open the home screen in a new active tab. No page, no webview: the chrome draws it.
pub fn open_home(app: &AppHandle) -> Result<u32, String> {
    open_home_in(app, crate::wins::key())
}

/// The same, in window `slot` (a chrome's own window, or a new window).
pub fn open_home_in(app: &AppHandle, slot: impl Into<crate::ipc_guard::Caller>) -> Result<u32, String> {
    let _op = op_lock(app);
    let slot = live(slot)?;
    open_home_locked(app, slot)
}

// Needs the operation lock held.
fn open_home_locked(app: &AppHandle, slot: u8) -> Result<u32, String> {
    if with(app, |i| i.tabs.iter().filter(|t| !t.lazy).count() >= max_tabs()) {
        return Err(TOO_MANY.into());
    }
    let id = with(app, |i| {
        if i.win(slot).is_none() {
            return Err("no window".to_string());
        }
        i.next += 1;
        i.tabs.push(Tab { win: slot, ..Tab::home(i.next) });
        Ok(i.next)
    })?;
    show_only(app, id)?;
    Ok(id)
}

// Needs the operation lock held. `opener` is the tab a page opened this one from: it must
// still be the active tab at this moment, so a switch or close in between cancels the popup.
// `chain` is the opener chain of a reopened tab (used when there is no `opener`). `after` is the tab the
// new one goes right behind (the bookmarks bar), or None for the end.
// `slot`: the window it opens in (a tab with an opener goes in the opener's).
fn open_locked(app: &AppHandle, url: Url, opener: Option<u32>, chain: Vec<u32>, after: Option<u32>, slot: u8) -> Result<u32, String> {
    check_target(app, &url)?;
    if !with(app, |i| i.win(slot).is_some()) {
        return Err("no window".into());
    }
    if url.as_str().len() > MAX_URL {
        return Err("address too long".into());
    }
    if opener.is_some_and(|o| active(app) != Some(o)) {
        return Err("opener is not the active tab".into());
    }
    // The cap is on live webviews. Restored placeholders cost almost nothing.
    if with(app, |i| i.tabs.iter().filter(|t| !t.lazy).count() >= max_tabs()) {
        return Err(TOO_MANY.into());
    }
    let id = with(app, |i| {
        let id = reserve(i, &url, opener, chain, false);
        if opener.is_none() {
            if let Some(t) = i.tabs.last_mut() {
                t.win = slot;
            }
        }
        if after.is_some() {
            // Only the bookmarks bar opens a tab this way: its visit is a bookmark visit.
            i.tabs.iter_mut().filter(|t| t.id == id).for_each(|t| t.hint = Some(("bookmark", Instant::now())));
        }
        // A bookmark is Ali's own action, not a page opening a tab: it sits right after the tab that is
        // active now, with no opener chain and no inherited seal (`reserve` got no opener).
        // The place is worked out first (the new tab is last); a missing target leaves it last.
        let to = after.and_then(|a| after_target(&i.tabs[..i.tabs.len() - 1], a));
        if let Some(to) = to {
            if let Some(tab) = i.tabs.pop() {
                i.tabs.insert(to, tab);
            }
        }
        id
    });
    let watch = match build(app, id, url, None, None) {
        Ok(w) => w,
        Err(e) => {
            with(app, |i| i.tabs.retain(|t| t.id != id));
            push(app);
            return Err(e);
        }
    };
    show_only(app, id)?;
    watch.run(app, id);
    Ok(id)
}

// A new tab in the list (no view yet). Under the tab lock.
fn reserve(i: &mut Inner, url: &Url, opener: Option<u32>, chain: Vec<u32>, popup: bool) -> u32 {
    i.next += 1;
    let target = url.as_str().to_string();
    // A page Iron filled a password in may hand it to a tab it opens: that tab is sealed too
    // (it never sleeps; Claude may use it like any tab).
    let from = match opener.and_then(|o| i.tabs.iter().find(|t| t.id == o)) {
        Some(t) => [t.from.as_slice(), &[t.id]].concat(),
        None => chain,
    };
    // A tab whose opener chain holds a sealed tab, open or closed, is sealed too (a popup, or a
    // reopened one). Under the same lock as the fill's seal, so one of the two sees the other.
    let sealed = from.iter().any(|f| i.sealed_ever.contains(f));
    if sealed {
        i.sealed_ever.insert(i.next);
    }
    // Multi-window: a tab a page opened goes in its opener's window; any other in the front window.
    let win = opener.and_then(|o| i.win_of(o)).unwrap_or_else(crate::wins::key);
    i.tabs.push(Tab { target, sealed, from, popup, win, ..Tab::blank(i.next) });
    i.next
}

/// Where a tab a page opened goes (Chrome): right after its opener, behind the tabs that opener
/// already opened (so several stack in order, and the tabs they open too: 2, 10, 12, 11, 13). A pinned opener's tabs start after the pinned group.
fn after_opener(tabs: &[Tab], opener: u32) -> usize {
    let Some(at) = tabs.iter().position(|t| t.id == opener) else { return tabs.len() };
    let mut to = if tabs[at].pinned { first_unpinned(tabs, tabs[at].win) } else { at + 1 };
    while tabs.get(to).is_some_and(|t| t.from.contains(&opener)) {
        to += 1;
    }
    to
}

/// Where a tab Ali opened from the bookmarks bar goes: right after tab `target`, or after the whole pinned
/// group if `target` is pinned (as `duplicate` does), so pins stay together. `tabs` is the list without the new tab.
fn after_target(tabs: &[Tab], target: u32) -> Option<usize> {
    let at = tabs.iter().position(|t| t.id == target)?;
    Some(if tabs[at].pinned { first_unpinned(tabs, tabs[at].win) } else { at + 1 })
}

/// Where window `win`'s pinned group ends in the list: its first visible unpinned tab (the end if none).
fn first_unpinned(tabs: &[Tab], win: u8) -> usize {
    tabs.iter().position(|t| !t.hidden && !t.pinned && t.win == win).unwrap_or(tabs.len())
}

/// `reserve`, then move the new tab to `after_opener` (links, target=_blank and window.open; a typed
/// Cmd+T, a reopened or a duplicated tab keep their own places).
fn reserve_after(i: &mut Inner, url: &Url, opener: u32, popup: bool) -> u32 {
    let id = reserve(i, url, Some(opener), vec![], popup);
    if let Some(tab) = i.tabs.pop() {
        let to = after_opener(&i.tabs, opener);
        i.tabs.insert(to, tab);
    }
    id
}

#[cfg(target_os = "macos")]
type Pre = crate::shield::TabConfig;
#[cfg(not(target_os = "macos"))]
type Pre = ();

// Build the webview for a tab that is already in the list. Needs the operation lock. `hidden` is
// Some((owner, store number)) for a hidden page, from the caller (open_agent), never read back.
// `pre`: a popup's configuration, already made (`popup`); None for every other tab.
fn build(app: &AppHandle, id: u32, url: Url, hidden: Option<(u64, u64)>, pre: Option<Pre>) -> Result<Watch, String> {
    let watch = Watch::start(app, id);
    let new_window_app = app.clone();
    let nav_app = app.clone();
    let perm_app = app.clone();
    let origins = ipc_guard::app_origins(app);
    let is_hidden = hidden.is_some();
    // A borrowed sign-in's page (Phase 4 step 3): the exact host it may load, taken once here.
    let lent_host = hidden.and_then(|(_, gen)| crate::hidden::host_of(gen));
    let commit_host = lent_host.clone();
    // Files dropped on a page go to the page (drop zones, file inputs), as in Chrome. Tauri's own
    // drop handler would take every drop for the app and the site would see nothing.
    let b = WebviewBuilder::new(label(id), WebviewUrl::External(url)).disable_drag_drop_handler();
    #[cfg(target_os = "macos")]
    let b = b.user_agent(SAFARI_UA);
    let b = b
        .on_navigation(move |u| {
            // An app link (mailto:, discord:, a page, frame or redirect) never loads in WebKit: Iron
            // may ask Ali and hand it to its app (applinks.rs), never waiting here.
            if crate::applinks::is_app_link(u) {
                crate::applinks::request(&nav_app, id, u, &app_nav());
                return false;
            }
            // A frozen agent tab cancels every navigation (frames too) until Ali answers or unshares it.
            // In the 2 s after an agent click that did not ask, a purchase, send or delete path is
            // cancelled too (the tool then asks Ali, who can Continue).
            // An agent tab also cancels, before the request, every navigation (page, frame, redirect)
            // to a site Ali blocked or to a host with a trailing dot, and every web one while the site
            // list is not in memory (from memory only, grants::nav_refusal).
            let refusal = crate::grants::nav_refusal(u);
            let main = main_frame();
            // Cmd+click and middle click on a link open it in a new tab, Cmd+Shift+click in front (Chrome).
            // Only Ali's own press counts (the monitor in mac.rs), once, and only for a link followed in the
            // top frame of an ordinary tab. The page's own address is cancelled and the link opens next to it.
            #[cfg(target_os = "macos")]
            if main && !is_hidden && matches!(u.scheme(), "http" | "https") && tauri_runtime_wry::wry::navigation_link_activated() && link_click_opens(&nav_app, id, u) {
                return false;
            }
            // Fix round 3: a scripted page's back-forward cache could not be cleared in this view.
            #[cfg(target_os = "macos")]
            if main && tauri_runtime_wry::wry::navigation_history() && crate::mac::channel::history_blocked(&label(id)) {
                return false;
            }
            let mut park = None;
            let (found, frozen, stopped, blocked, file_ok, from) = with(&nav_app, |i| {
                let r = i.tabs.iter_mut().find(|t| t.id == id).map_or((false, false, false, None, false, None), |t| {
                    t.requests += 1;
                    let stop = t.agent && !t.frozen && guard_stops(t.guard, Instant::now(), &mut t.nav_pass, u, resubmits());
                    if stop {
                        t.stopped = Some(cap(u.as_str(), MAX_URL));
                        STEPS_STOPPED.fetch_add(1, Ordering::SeqCst);
                    }
                    let was_frozen = t.agent && t.frozen;
                    // A Claude popup that has shown no page of its own yet (WebKit's view, so it has
                    // window.opener) heading for a site it was not let into: cancelled before the
                    // request (a redirect too) and parked like `claude_popup`'s, then decided.
                    if !stop && main && popup_hop(t, u) {
                        (t.frozen, t.freeze) = (true, next_freeze());
                        park = Some((t.freeze, t.job));
                    }
                    (true, was_frozen, stop, if t.agent { refusal } else { None }, file_allowed(u, t.file.as_deref()), t.guard_from.filter(|_| stop))
                });
                // A popup's stop belongs to the opener's click (a redirect, or window.open('') then a
                // new address): that click asks Continue or Leave it, and this popup goes.
                if let Some(o) = r.5.and_then(|o| i.tabs.iter_mut().find(|t| t.id == o && t.agent)) {
                    (o.stopped, o.popped) = (Some(cap(u.as_str(), MAX_URL)), None);
                }
                r
            });
            if from.is_some() {
                close_unused(&nav_app, vec![id]);
            }
            // Park first (its view goes, so no answer can let the cancelled view on with its opener),
            // then decide. Off this thread: parking takes the operation lock.
            if let Some((freeze, job)) = park {
                let (app, url) = (nav_app.clone(), u.as_str().to_string());
                std::thread::spawn(move || {
                    if park_popup(&app, id, &url) {
                        crate::agent_tools::frozen(&app, &label(id), &url, 0, freeze, false, job, 0);
                    }
                });
                return false;
            }
            // A hidden page that left the list, or whose store was torn down, loads nothing more. Every
            // load of the page passes here on the main thread before its request.
            if hidden.is_some_and(|(_, gen)| !found || !crate::hidden::is_live(gen)) {
                return false;
            }
            // A borrowed page loads only its own host: every page, frame and redirect to another is
            // cancelled before its request (its one-host rule list also blocks every subresource).
            if lent_host.as_deref().is_some_and(|h| !crate::borrow::same_host(u, h)) && host_check() {
                crate::agent_tools::note("blocked a request", u.as_str(), "A signed-in page may load only its own site.");
                return false;
            }
            if let Some(why) = blocked {
                // The missing list is logged once, not at every request.
                static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if why != crate::grants::NOT_LOADED || !SAID.swap(true, Ordering::SeqCst) {
                    crate::agent_tools::note("blocked a request", u.as_str(), why);
                }
            }
            let ok = !frozen && !stopped && blocked.is_none() && (tab_may_load(u, &origins) || file_ok);
            #[cfg(feature = "selftest")]
            if !ok && crate::selftest::probe_on() {
                eprintln!("PROBE refused {u}");
            }
            let shield = || {
                if ok && !no_init() {
                    // Scripts for this frame's site, before its request starts (shield.rs).
                    crate::shield::on_navigation(&nav_app, &label(id), u);
                }
                ok
            };
            // A hidden page: the last look at its store, the shield's scripts and the answer under the
            // retire gate, so a retire either comes first (no scripts, no load) or finds this load
            // already let through. The shield takes only its own leaf locks (shield state, rule log).
            let allowed = match hidden {
                Some((_, gen)) => last_look(|| crate::hidden::admit(gen, shield).unwrap_or(false)),
                None => shield(),
            };
            // A top-frame web load not yet committed: a server redirect from it to an app link is its
            // site's, not the page's (applinks.rs). Cleared at the next commit.
            if allowed && main && matches!(u.scheme(), "http" | "https") {
                with(&nav_app, |i| i.tabs.iter_mut().filter(|t| t.id == id).for_each(|t| t.app_pending = Some(u.to_string())));
            }
            allowed
        })
        .on_permission_request(move |wv, kind| {
            if hidden.is_some() {
                return crate::permissions::decide_hidden(kind);
            }
            // Ali's saved camera and microphone choice, decided from the requesting frame's own origin as
            // WebKit gave it (wry patch `media_source`), never from the page's address. Only the top
            // frame can be allowed; a Claude tab never gets an Allow.
            #[cfg(target_os = "macos")]
            let src = tauri_runtime_wry::wry::media_source();
            #[cfg(target_os = "macos")]
            let src = src.as_ref().map(|s| crate::permissions::Req {
                main: s.main_frame,
                frame: (s.frame.scheme.as_str(), s.frame.host.as_str(), s.frame.port),
                page: (s.page.scheme.as_str(), s.page.host.as_str(), s.page.port),
            });
            #[cfg(not(target_os = "macos"))]
            let src = None;
            // Whether this is a Claude tab is read inside the store's lock (permissions.rs), not before it.
            crate::permissions::decide_for(&perm_app, wv.label(), src, &|| with(&perm_app, |i| i.tabs.iter().any(|t| t.id == id && t.agent)), kind)
        })
        // Downloads land only in the downloads folder, under a cleaned name (downloads.rs).
        .on_download(|wv, event| match event {
            DownloadEvent::Requested { url, destination } => crate::downloads::requested(wv.app_handle(), wv.label(), &url, destination),
            DownloadEvent::Finished { url, success, .. } => {
                crate::downloads::finished(wv.app_handle(), &url, success);
                true
            }
            _ => false,
        })
        .initialization_script_for_all_frames(if no_init() { "" } else { crate::permissions::GEO_DENY_JS })
        // A good request becomes a tab that is WebKit's own popup (`popup`), built here like any tab.
        // The answer is always Deny; the patched runtime then hands WebKit the popup's view, if one
        // was named. Every refusal is a plain Deny: the page gets null, nothing loads.
        .on_new_window(move |url, features| {
            popup(&new_window_app, id, url, features);
            NewWindowResponse::Deny
        })
        // On the Mac "Started" fires when the page commits, so the address changes only then.
        // shortcut: on Windows "Started" fires on the request; 2c must use the commit event.
        // `is_hidden` is captured, not read from the list: a late callback after the page left the list
        // must still skip history.
        .on_page_load(move |wv, p| {
            let (url, done) = (cap(p.url().as_str(), MAX_URL), matches!(p.event(), PageLoadEvent::Finished));
            // A freeze at this commit: (commit, freeze number, was frozen, job, store number).
            let mut froze: Option<(u32, u64, bool, u64, u64)> = None;
            let (mut revive, mut title, mut quiet, mut ended) = (false, String::new(), false, false);
            let mut commit_now = 0;
            let mut transition = "link";
            // A new page in a full-screen tab ends the full screen (before the tab lock is taken).
            if !done {
                if let Some(n) = wv.label().strip_prefix("tab-").and_then(|s| s.parse::<u32>().ok()) {
                    crate::fullscreen::tab_gone(wv.app_handle(), n);
                }
            }
            // A new page: grants noted for another origin belonged to the old document (permissions.rs).
            if !done {
                crate::permissions::tab_moved(wv.label(), &url);
            }
            let hidden = is_hidden;
            update(wv.app_handle(), wv.label(), |t| {
                t.url = url.clone();
                t.loaded = done;
                commit_now = t.commits;
                // A new page ends "looks like an article". A reader view stays one only while it shows its own page (about:blank).
                if !done && (t.reader == 1 || (t.reader == 2 && url != "about:blank")) {
                    (t.reader, t.reader_of) = (0, 0);
                }
                // Only a commit counts. A late "Finished" of the previous load must not
                // cancel the watch of the new one.
                if !done {
                    t.commits += 1;
                    t.touched = false;
                    t.app_pending = None;
                    ended = std::mem::take(&mut t.app_asking);
                    // A web page here may not go back to the handed-over file.
                    if url.starts_with("http:") || url.starts_with("https:") {
                        t.file = None;
                    }
                    quiet = std::mem::take(&mut t.woke);
                    transition = t.hint.take().filter(|(_, at)| at.elapsed().as_secs() < HINT_SECS).map_or("link", |(k, _)| k);
                    // An agent tab that commits an origin Claude was not let into is frozen at once,
                    // in the same step as the commit, so no tool call can see it unfrozen.
                    // A view's first commit on about:blank is Iron's own blank start (a wake's view starts
                    // there) or a window.open('') popup's (WebKit loads any other popup's address straight
                    // into its view): nothing loaded yet, so it neither freezes nor spends a single-use
                    // approval. A later about:blank can be a page's (it takes that page's origin): it freezes.
                    let blank_start = url == "about:blank" && (quiet || t.commits == 1 || popup_control("anyblank"));
                    if t.agent && !blank_start {
                        let origin = Url::parse(&url).ok().and_then(|u| crate::grants::origin_key(&u));
                        let was_frozen = t.frozen;
                        (t.frozen, t.allowed) = commit_state(t.frozen, t.allowed.as_deref(), t.once, origin.as_deref());
                        if t.frozen {
                            t.freeze = next_freeze();
                            froze = Some((t.commits, t.freeze, was_frozen, t.job, t.store));
                        }
                    }
                }
                title = t.title.clone();
                revive = std::mem::take(&mut t.failed);
                if revive {
                    t.crashed = false;
                }
            });
            // A new page ends this tab's app link question (outside the tab lock: the sheet's end runs its answer).
            if ended {
                crate::applinks::end_question(wv.app_handle(), id);
            }
            // History: a visit at commit; the title is filled in once the page has one.
            if done {
                // Reader mode: one cheap read when a web page has finished loading, in Iron's own world.
                #[cfg(target_os = "macos")]
                if !hidden && (url.starts_with("http://") || url.starts_with("https://")) {
                    let app = wv.app_handle().clone();
                    let _ = wv.with_webview(move |pw| {
                        crate::mac::devtools::read_in_page(pw.inner() as usize, crate::reader::CHECK_JS, move |ans| {
                            if ans.as_deref() == Some("y") {
                                with(&app, |i| i.tabs.iter_mut().find(|t| t.id == id && t.commits == commit_now && t.reader == 0).map(|t| t.reader = 1));
                                push(&app);
                            }
                        });
                    });
                }
                crate::shield::load_ended(wv.app_handle(), wv.label());
                if !hidden {
                    crate::history::title(wv.app_handle(), &url, &title);
                }
            } else {
                if !hidden && !quiet {
                    crate::history::visit(wv.app_handle(), &url, transition);
                }
                if !hidden {
                    crate::favicon::committed(wv.app_handle(), &url);
                }
                // Clicks from before this page may no longer start a download.
                crate::downloads::committed(wv.app_handle(), wv.label());
                crate::shield::committed(wv.app_handle(), wv.label(), &url);
                if !hidden {
                    apply_site_zoom(&wv, &url);
                }
            }
            // A borrowed page that committed another host closes (the backstop behind the list).
            if !done && commit_host.as_deref().is_some_and(|h| !Url::parse(&url).is_ok_and(|u| crate::borrow::same_host(&u, h))) {
                close_foreign(wv.app_handle(), id, &url);
                return;
            }
            if let Some((nav, freeze, was_frozen, job, store)) = froze {
                crate::agent_tools::frozen(wv.app_handle(), wv.label(), &url, nav, freeze, was_frozen, job, store);
            }
            if revive {
                let app = wv.app_handle().clone();
                std::thread::spawn(move || sync_visibility(&app)); // shows the tab again
            }
        })
        .on_document_title_changed(move |wv, title| {
            #[cfg(feature = "selftest")]
            if title.starts_with("IRONPROBE ") {
                println!("{title}"); // --probe: the page report arrives as a title, longer than MAX_TITLE
            }
            let title = cap(&title, MAX_TITLE);
            let mut url = String::new();
            let hidden = is_hidden;
            update(wv.app_handle(), wv.label(), |t| {
                t.title = title.clone();
                url = t.url.clone();
            });
            if !hidden {
                crate::history::title(wv.app_handle(), &url, &title);
            }
        });
    #[cfg(feature = "selftest")]
    let b = crate::selftest::probe_init(b);
    // The tab's own window (multi-window).
    let slot = with(app, |i| i.win_of(id)).ok_or("no such tab")?;
    let content = content_size(app, slot)?;
    let agent = with(app, |i| i.tabs.iter().any(|t| t.id == id && t.agent));
    let (pos, size) = placed(framed(left(app, slot), top(app, slot), content.width, content.height, agent), hidden.is_some());
    let win = crate::wins::window(app, slot).ok_or("no window")?;
    // Mac: a configuration with the rule lists already attached, so the first load is covered.
    #[cfg(target_os = "macos")]
    let config = match pre {
        Some(c) => c,
        None => crate::shield::tab_config(app, &label(id), hidden)?,
    };
    #[cfg(target_os = "macos")]
    let b = b.with_webview_configuration(config.for_builder());
    // A hidden page is never focused: wry activates the app only for a visible, focused view.
    let b = if hidden.is_some() { b.focused(false) } else { b };
    // A store torn down while the config was made: no view. (One torn down after this look gets a
    // view that loads nothing, on_navigation, and is closed by the teardown.) Not under the retire
    // gate: this runs on a tool thread and `add_child` waits for the main thread, which may itself be
    // waiting for the gate. The view alone loads nothing; its every load passes on_navigation.
    if hidden.is_some_and(|(_, gen)| !crate::hidden::is_live(gen)) {
        crate::shield::forget(app, &label(id));
        return Err(STORE_GONE.into());
    }
    if let Err(e) = win.add_child(b, pos, size) {
        crate::shield::forget(app, &label(id));
        return Err(e.to_string());
    }
    crate::shield::tab_built(app, &label(id));
    // Swipe back and forward on a visible tab. A hidden page has no one to swipe.
    #[cfg(target_os = "macos")]
    if hidden.is_none() && !crate::links::control("nogesture") {
        if let Some(w) = app.get_webview(&label(id)) {
            let _ = w.with_webview(|pw| crate::mac::allow_gestures(pw.inner()));
        }
    }
    // Sound: watch the view and give it its tab's mute choice (a woken tab keeps it). Visible tabs only.
    #[cfg(target_os = "macos")]
    if hidden.is_none() && crate::mac::audio::supported() {
        if let Some(w) = app.get_webview(&label(id)) {
            let muted = with(app, |i| i.tabs.iter().any(|t| t.id == id && t.muted));
            let app = app.clone();
            let _ = w.with_webview(move |pw| {
                if let Some(mtm) = objc2::MainThreadMarker::new() {
                    crate::mac::audio::attach(&app, id, pw.inner(), mtm);
                }
                if muted {
                    crate::mac::audio::set_muted(pw.inner(), true);
                }
            });
        }
    }
    // The page menu's link items (mac/pagemenu.rs); added once, to the class every tab shares.
    #[cfg(target_os = "macos")]
    if hidden.is_none() {
        if let Some(w) = app.get_webview(&label(id)) {
            let app = app.clone();
            let _ = w.with_webview(move |pw| {
                crate::mac::pagemenu::ensure_hook(&app, pw.inner().cast());
            });
        }
    }
    // Web Inspector (View > Developer Tools): off unless the switch is on, and never for a hidden page. Set on
    // every view, since wry turns it on by itself in a debug build.
    #[cfg(target_os = "macos")]
    if let Some(w) = app.get_webview(&label(id)) {
        let on = hidden.is_none() && crate::mac::devtools::inspector_on();
        let _ = w.with_webview(move |pw| crate::mac::devtools::set_inspectable(pw.inner(), on));
    }
    // A popover that is open stays above the new page.
    crate::overlay::raise(app);
    // A hidden page's view goes out of sight in the same step it was made (it never takes focus).
    // If it cannot be hidden there is no page: the view is closed and the caller gets the error.
    if hidden.is_some() {
        let hid = app.get_webview(&label(id)).ok_or("no hidden view").and_then(|w| w.hide().map_err(|_| "could not hide the view"));
        if let Err(e) = hid {
            if let Some(w) = app.get_webview(&label(id)) {
                let _ = close_view(&w);
            }
            crate::shield::forget(app, &label(id));
            return Err(e.into());
        }
    }
    Ok(watch)
}

// --probe --no-init: leave out our own injected scripts (geolocation stub, shield scriptlets).
fn no_init() -> bool {
    #[cfg(feature = "selftest")]
    return crate::selftest::probe_no_init();
    #[cfg(not(feature = "selftest"))]
    false
}

// A restored tab has no webview until the first time it is shown. Needs the operation lock.
// A sleeping tab wakes the same way, but with its saved history: the view starts on about:blank (no
// network), and when that has stopped loading the saved list goes to WebKit, which loads the saved page
// once (spike 16). The saved bytes and the asleep mark stay until the view shows the saved address
// loaded (`confirm_wake`). A failed wake closes the view and keeps the bytes for the next select.
fn materialize(app: &AppHandle, id: u32) -> Result<(), String> {
    let found = with(app, |i| i.tabs.iter().find(|t| t.id == id && t.lazy).map(|t| (t.target.clone(), t.slept.clone(), t.slept_url.clone(), t.zoom)));
    let Some((target, saved, expect, zoom)) = found else { return Ok(()) };
    let url = Url::parse(&target).map_err(|e| e.to_string())?;
    check_target(app, &url)?;
    let started = Instant::now();
    let watch = build(app, id, if saved.is_some() { Url::parse("about:blank").map_err(|e| e.to_string())? } else { url }, None, None)?;
    let wake = with(app, |i| {
        i.tabs.iter_mut().find(|t| t.id == id).map_or(0, |t| {
            t.lazy = false;
            t.seen = started;
            if saved.is_some() {
                // Still asleep, with its bytes, until the wake is confirmed.
                t.woke = true;
                t.wake_gen += 1;
            } else {
                t.asleep = false;
            }
            t.wake_gen
        })
    });
    if let (Some(list), Some(expect)) = (saved, expect.clone()) {
        let w = webview(app, id)?;
        if !restore_list(&w, list) {
            return if wake_failed(app, id) { Ok(()) } else { Err("This tab could not wake. Select it again to try once more.".into()) };
        }
        if (zoom - 1.0).abs() > f64::EPSILON {
            let _ = w.set_zoom(zoom);
        }
        confirm_wake(app, id, wake, expect);
    } else if with(app, |i| i.tabs.iter().any(|t| t.id == id && t.asleep)) {
        // Saved bytes with no address (never made like that): treat as a failed wake, not as success.
        return if wake_failed(app, id) { Ok(()) } else { Err("This tab could not wake. Select it again to try once more.".into()) };
    }
    watch.run(app, id);
    Ok(())
}

#[cfg(feature = "selftest")]
pub static FORCE_WAKE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
#[cfg(feature = "selftest")]
pub static WAKE_TIMEOUT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn wake_timeout() -> Duration {
    #[cfg(feature = "selftest")]
    if WAKE_TIMEOUT_MS.load(Ordering::SeqCst) > 0 {
        return Duration::from_millis(WAKE_TIMEOUT_MS.load(Ordering::SeqCst));
    }
    Duration::from_secs(20)
}

/// Give the blank view its saved list. False if it could not be done (no view, never stopped loading,
/// or the hand-over failed): the caller then keeps the bytes.
#[cfg(target_os = "macos")]
fn restore_list(w: &Webview, list: Vec<u8>) -> bool {
    // Selftest: 1 = the hand-over fails, 2 = it "works" but nothing is restored.
    #[cfg(feature = "selftest")]
    match FORCE_WAKE.load(Ordering::SeqCst) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    let end = Instant::now() + Duration::from_secs(2);
    while loading(w) == Some(true) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    if loading(w) != Some(false) {
        return false;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    if w.with_webview(move |pw| {
        crate::mac::put_state(pw.inner(), &list);
        let _ = tx.send(());
    })
    .is_err()
    {
        return false;
    }
    rx.recv_timeout(Duration::from_secs(2)).is_ok()
}

#[cfg(not(target_os = "macos"))]
fn restore_list(_: &Webview, _: Vec<u8>) -> bool {
    false
}

/// (loading, address) of the view right now.
#[cfg(target_os = "macos")]
fn view_state(w: &Webview) -> Option<(bool, Option<String>)> {
    let (tx, rx) = std::sync::mpsc::channel();
    w.with_webview(move |pw| {
        let _ = tx.send((crate::mac::is_loading(pw.inner()), crate::mac::current_url(pw.inner())));
    })
    .ok()?;
    rx.recv_timeout(Duration::from_secs(2)).ok()
}

#[cfg(not(target_os = "macos"))]
fn view_state(_: &Webview) -> Option<(bool, Option<String>)> {
    None
}

/// A wake did not come back right (operation lock held). The first time: close the view, keep the tab
/// asleep with its bytes, so the next select tries again; returns false. The second time in a row: give
/// up on the saved list, keep the blank view and show the failed page (its Retry loads the address);
/// returns true.
fn wake_failed(app: &AppHandle, id: u32) -> bool {
    let second = with(app, |i| i.tabs.iter_mut().find(|t| t.id == id).is_some_and(|t| {
        t.wake_fails += 1;
        t.wake_fails >= 2
    }));
    if second {
        with(app, |i| {
            i.tabs.iter_mut().find(|t| t.id == id).map(|t| {
                (t.asleep, t.slept, t.slept_url, t.woke, t.wake_fails) = (false, None, None, false, 0);
                t.failed = true;
            })
        });
    } else {
        if let Ok(w) = webview(app, id) {
            let _ = close_view(&w);
        }
        crate::shield::forget(app, &label(id));
        with(app, |i| i.tabs.iter_mut().find(|t| t.id == id).map(|t| (t.lazy, t.woke, t.loaded) = (true, false, false)));
    }
    push(app);
    second
}

/// After the saved list was handed over: wait for the view to show the saved address, loaded. Then the
/// wake is real (the bytes and the asleep mark go). A timeout or a different address is a failed wake.
fn confirm_wake(app: &AppHandle, id: u32, wake: u32, expect: String) {
    let app = app.clone();
    std::thread::spawn(move || {
        let end = Instant::now() + wake_timeout();
        let current = |app: &AppHandle| with(app, |i| i.tabs.iter().find(|t| t.id == id).is_some_and(|t| t.asleep && !t.lazy && t.wake_gen == wake));
        let mut ok = false;
        while Instant::now() < end && current(&app) {
            std::thread::sleep(Duration::from_millis(50));
            let loaded = with(&app, |i| i.tabs.iter().any(|t| t.id == id && t.loaded));
            if let Some((false, Some(u))) = app.get_webview(&label(id)).and_then(|w| view_state(&w)) {
                if loaded && u == expect {
                    ok = true;
                    break;
                }
            }
        }
        let _op = op_lock(&app);
        if !current(&app) {
            return;
        }
        if ok {
            with(&app, |i| i.tabs.iter_mut().find(|t| t.id == id).map(|t| (t.asleep, t.slept, t.slept_url, t.wake_fails) = (false, None, None, 0)));
            push(&app);
        } else {
            wake_failed(&app, id);
        }
    });
}

/// How long a real click or key press lets its tab open one popup (Chromium's transient activation
/// lasts 5 s too, so a page may wait for a fetch first). Iron's own rule, weaker than WebKit's
/// frame-aware activation: any frame of the page may spend it, once.
const ACTIVATION: Duration = Duration::from_secs(5);
/// A popup from a frame of another site must follow the click this closely.
const FRAME_ACTIVATION: Duration = Duration::from_secs(1);

/// Selftest negative controls (IRON_POPUP_CONTROL): `fake` builds the tab but never hands its view
/// to WebKit (the old refusal), `token` skips the activation rule, `close` lets any tab close itself,
/// `frame` skips the frame rule, `reseal` leaves the closed tab out of a reopened tab's chain.
/// CiC round 2: `noclaude` gives Claude's clicks no popup token, `claudetoken` lets a Claude tab's
/// popup skip the token rule, `noguard` lets it skip the opener's navigation stop, `noblock` lets it
/// skip the blocked-site rule, `anyblank` lets any about:blank commit in a Claude tab skip the freeze.
/// Fix round 1: `noguardcopy` gives a Claude popup no navigation stop of its own, `keepdenied` keeps a
/// denied Claude popup open, `anyframe` lets a frame of another site spend Claude's click like the top
/// frame, `endkeep` keeps Claude's undecided tabs when its job ends, `nopark` lets a same-site popup
/// that moved to another site keep its view (and window.opener) while Ali is asked.
/// Fix round 2: `nonavpark` lets such a popup's load to another site go (it freezes only at commit),
/// `oldunsettled` closes Claude's tabs still on their first load at the job's end (round 1's rule),
/// `reuse` lets Claude's click open more than one popup, `nowakeguard` wakes a parked popup with no
/// navigation stop, `framenav` reads every navigation as the top frame's. CiC round 3: `closefail`
/// makes every close at a job's end fail (the unshare fallback runs), `stopsettled` lets a tab still
/// waiting on its stop question count as settled. CiC round 3 fix round 1: `anystopped` counts any
/// stop as unsettled (a click's too), `noblank` leaves a frozen tab whose close failed on its page.
#[cfg(feature = "selftest")]
fn popup_control(name: &str) -> bool {
    std::env::var("IRON_POPUP_CONTROL").is_ok_and(|v| v == name)
}

/// Selftest only: the next closes of Claude's unused tabs fail, so the unshare fallback runs (the
/// `closefail` control, for one selftest line inside a normal run).
#[cfg(feature = "selftest")]
pub static CLOSE_FAIL: AtomicBool = AtomicBool::new(false);
#[cfg(not(feature = "selftest"))]
fn popup_control(_: &str) -> bool {
    false
}

/// Selftest only: every opener counts as a Canvas page (a fixture cannot be on a real Canvas host).
#[cfg(feature = "selftest")]
pub static CANVAS_FOR_TESTS: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "selftest")]
fn canvas_for_tests() -> bool {
    CANVAS_FOR_TESTS.load(Ordering::SeqCst)
}
#[cfg(not(feature = "selftest"))]
fn canvas_for_tests() -> bool {
    false
}

/// Popups that closed themselves (window.close), and close requests ignored (not a popup). For the selftest.
pub static POPUPS_CLOSED: AtomicUsize = AtomicUsize::new(0);
pub static CLOSES_IGNORED: AtomicUsize = AtomicUsize::new(0);

/// Schemeful same-site: the same scheme and the same registrable domain, or the same host when there
/// is none (an IP address, localhost). Pure, so it has tests.
fn same_site(scheme: &str, host: &str, page: &Url) -> bool {
    let norm = |h: &str| h.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    let (a, b) = (norm(host), norm(page.host_str().unwrap_or("")));
    if a.is_empty() || b.is_empty() || !scheme.eq_ignore_ascii_case(page.scheme()) {
        return false;
    }
    let ip = |h: &str| h.parse::<std::net::IpAddr>().is_ok();
    if ip(&a) || ip(&b) {
        return a == b;
    }
    match (psl::domain_str(&a), psl::domain_str(&b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// Is this activation still good for a popup: minted on the page that is there now, after the tab
/// was last shown, and at most ACTIVATION ago? Pure, so it has tests.
fn activation_fresh(act: Option<(Instant, u32)>, commits: u32, seen: Instant, now: Instant) -> bool {
    act.is_some_and(|(at, c)| c == commits && at >= seen && now.saturating_duration_since(at) <= ACTIVATION)
}

/// May tab `opener` open a popup now? It must be the active tab, a plain visible one (never an agent,
/// hidden, frozen, home or unbuilt tab), with a fresh activation, which this spends. Under the tab lock.
fn may_popup(i: &mut Inner, opener: u32, now: Instant, pretend: bool) -> bool {
    // Gate: only the front window's active tab may open a popup.
    let active = i.key_active();
    let Some(t) = i.tabs.iter_mut().find(|t| t.id == opener) else { return false };
    if Some(t.id) != active || t.agent || t.hidden || t.frozen || t.home || t.lazy {
        return false;
    }
    if !pretend && !activation_fresh(t.act, t.commits, t.seen, now) {
        return false;
    }
    t.act = None;
    true
}

/// Is this activation good for an app link (applinks.rs)? The popup rule (same page, after the tab
/// was shown, ACTIVATION), and for a frame, which may be another site's, only FRAME_ACTIVATION. Pure.
fn app_gesture(act: Option<(Instant, u32)>, commits: u32, seen: Instant, now: Instant, main: bool) -> bool {
    activation_fresh(act, commits, seen, now) && (main || act.is_some_and(|(at, _)| now.saturating_duration_since(at) <= FRAME_ACTIVATION))
}

/// May tab `id` ask Ali about an app link now (applinks.rs `request`)? Claude's tabs and hidden pages
/// never (marked, so Claude's click result says so). Otherwise the active, plain tab, with no question
/// up already. Who asks: a top-frame load that a web load not yet committed led to (a server
/// redirect) is that site's (`via`); otherwise the top page only if WebKit's source frame is this
/// view's top frame with the page's own origin, else a frame (named by its origin). A fresh click or
/// key press on this page, which this spends, gives Click (a followed link on the top frame), Gestured
/// (anything else the top frame asked) or Frame. With none, the top page's own load gives NoClick
/// once per page (commit). Under the tab lock.
pub fn app_link_attempt(app: &AppHandle, id: u32, nav: &crate::applinks::Nav) -> Result<crate::applinks::Attempt, &'static str> {
    use crate::applinks::{control, How};
    let key = |s: &str| Url::parse(s).ok().and_then(|u| crate::grants::origin_key(&u));
    let now = Instant::now();
    with(app, |i| {
        // Gate (app link, gesture credit, full screen): the front window's active tab only.
        let active = i.key_active();
        let t = i.tabs.iter_mut().find(|t| t.id == id).ok_or("the tab is gone")?;
        if (t.agent || t.hidden) && !control("agent") {
            t.app_refused = true;
            return Err("app links are not allowed in Claude's tabs");
        }
        if Some(t.id) != active || t.frozen || t.home || t.lazy {
            return Err("not the tab on screen");
        }
        if t.app_asking {
            return Err("a question is already up for this tab");
        }
        let page = key(&t.url);
        // Taken: a redirect's start is used once.
        let via = if nav.top_load { t.app_pending.take().filter(|p| key(p) != page && !control("nopending")) } else { None };
        let same_origin = page.is_some() && nav.source.as_ref().and_then(crate::grants::origin_key) == page;
        let main = via.is_some() || (nav.main && (same_origin || control("framemain")));
        let top_load = nav.top_load;
        let how = if app_gesture(t.act, t.commits, t.seen, now, main) || control("nogesture") {
            t.act = None;
            match (main, nav.link) {
                (true, true) => How::Click,
                (true, false) => How::Gestured,
                (false, _) => How::Frame,
            }
        } else if main && top_load && !control("clickonly") && (t.app_noclick != Some(t.commits) || control("noclickrepeat")) {
            t.app_noclick = Some(t.commits);
            How::NoClick
        } else {
            return Err("no click or key press on this page just before, and not the page's first try");
        };
        t.app_asking = true;
        let asker = nav.source.as_ref().filter(|_| !main).and_then(crate::grants::display_origin);
        Ok(crate::applinks::Attempt { page: t.url.clone(), commits: t.commits, how, asker, via: via.and_then(|v| Url::parse(&v).ok()) })
    })
}

/// Ali typed an app link in tab `id`'s address bar (applinks.rs `typed`). Not in Claude's tabs or
/// hidden pages, and not while a question is up. Ok((page address, commit count)). Under the tab lock.
pub fn app_link_typed(app: &AppHandle, id: u32) -> Result<(String, u32), &'static str> {
    with(app, |i| {
        let t = i.tabs.iter_mut().find(|t| t.id == id).ok_or("The tab is gone.")?;
        if t.agent || t.hidden {
            return Err("App links are not allowed in Claude's tabs.");
        }
        if t.app_asking {
            return Err("A question about an app link is already up.");
        }
        t.app_asking = true;
        Ok((t.url.clone(), t.commits))
    })
}

/// After Ali's answer: is tab `id` still on that page, and still not Claude's or hidden?
pub fn app_link_still(app: &AppHandle, id: u32, commits: u32) -> bool {
    with(app, |i| i.tabs.iter().any(|t| t.id == id && t.commits == commits && !t.agent && !t.hidden))
}

/// The app link question for tab `id` is over.
pub fn app_link_done(app: &AppHandle, id: u32) {
    with(app, |i| i.tabs.iter_mut().filter(|t| t.id == id).for_each(|t| t.app_asking = false));
}

/// Did Claude's tab `id` try an app link since the last call? (agent_tools.rs `finish`, taken once.)
pub fn take_app_refused(app: &AppHandle, id: u32) -> bool {
    with(app, |i| i.tabs.iter_mut().find(|t| t.id == id).is_some_and(|t| std::mem::take(&mut t.app_refused)))
}

/// At least POPUP_GAP since the last popup (any tab's)? If so, this one counts as the last.
fn popup_gap_ok() -> bool {
    let mut last = LAST_POPUP.lock().unwrap_or_else(|e| e.into_inner());
    let ok = last.is_none_or(|t| t.elapsed() >= POPUP_GAP);
    if ok {
        *last = Some(Instant::now());
    }
    ok
}

/// A popup from Claude tab `opener` (CiC round 2), decided and added in one step under the tab lock,
/// so a Stop or the job's end (which unshare under it) either comes first and refuses, or finds the
/// new tab and unshares it too. It needs Claude's own token from a checked click on the page that is
/// there now, at most ACTIVATION old (spent here), the call not stopped and its job still the owner,
/// room in the group and the window, an address Claude may visit, and no navigation stop catching it.
/// `same`: the top frame or a frame of the page's own site asked (popup_try).
/// The opener's own site, asked by such a frame: a real popup (WebKit loads it, with window.opener)
/// that carries the opener's 2 s navigation stop and Ali's Continue pass, if any. Anything else
/// (another site, or any frame of another site): a sleeping, frozen tab with no view and no opener,
/// decided before any request (`Parked`: its freeze number, whether it always asks, its job).
fn claude_popup(i: &mut Inner, opener: u32, url: &Url, same: bool, now: Instant) -> Result<(u32, Parked), &'static str> {
    if i.tabs.iter().filter(|t| !t.lazy).count() >= max_tabs() || i.tabs.iter().filter(|t| t.agent).count() >= MAX_AGENT_TABS {
        return Err("refused: Claude's tab has no room for another");
    }
    let any = popup_control("claudetoken");
    let t = i.tabs.iter_mut().find(|t| t.id == opener && t.agent && !t.hidden && !t.frozen && !t.lazy).ok_or("refused: not a Claude tab that may open one")?;
    let token = if popup_control("reuse") { t.claude_act } else { t.claude_act.take() };
    let (at, commits, seen) = match token {
        Some(c) => c,
        None if any => (now, t.commits, crate::agent::mark(t.job)),
        None => return Err("refused: no click by Claude"),
    };
    if !any && (commits != t.commits || now.saturating_duration_since(at) > ACTIVATION) {
        return Err("refused: Claude's click is too old or was on another page");
    }
    // A blocked site (or no site list in memory): no tab at all (memory only, main thread).
    if crate::grants::nav_refusal(url).is_some() && !popup_control("noblock") {
        return Err("refused: a site Claude may not visit");
    }
    if crate::agent::stopped(seen) || !owned_by_caller(t.job, seen) {
        return Err("refused: Claude was stopped");
    }
    // The 2 s navigation stop lives on the opener: a new tab must not carry a purchase, send or
    // delete address past it. The tool then asks Continue or Leave it, as for its own tab. Checked on
    // a copy of Ali's Continue pass: the pass itself goes to the new tab, whose own load checks it.
    let mut probe = t.nav_pass.clone();
    if !popup_control("noguard") && guard_stops(t.guard, now, &mut probe, url, false) {
        t.stopped = Some(cap(url.as_str(), MAX_URL));
        STEPS_STOPPED.fetch_add(1, Ordering::SeqCst);
        return Err("refused: the navigation stop caught it");
    }
    let blank = url.as_str() == "about:blank";
    let same = same || popup_control("anyframe");
    if blank && !same {
        return Err("refused: a blank window from a frame of another site");
    }
    let origin = crate::grants::origin_key(url);
    let allowed = t.allowed.clone().filter(|a| !t.once && (blank || origin.as_deref() == Some(a.as_str())));
    let park = !blank && (allowed.is_none() || !same);
    let (job, guard) = (t.job, if popup_control("noguardcopy") { None } else { t.guard });
    // A job's new tab shows the same sidebar as its opener (Ali's tabs keep their own).
    let side = match (job, t.side) {
        (0, _) => 0,
        _ if crate::claude::side_control("nogroup") => 0,
        (_, 0) => opener,
        (_, s) => s,
    };
    if !popup_gap_ok() {
        return Err("refused: too soon after the last popup");
    }
    let id = reserve(i, url, Some(opener), vec![], !park);
    let mut pass = None;
    if let Some(o) = i.tabs.iter_mut().find(|t| t.id == opener) {
        o.popped = Some(id);
        if !park {
            pass = o.nav_pass.take();
        }
    }
    let freeze = next_freeze();
    let t = i.tabs.iter_mut().find(|t| t.id == id).expect("reserved above");
    (t.agent, t.job, t.side, t.added, t.opened) = (true, job, side, job != 0, true);
    if park {
        (t.lazy, t.url, t.frozen, t.freeze) = (true, url.as_str().to_string(), true, freeze);
        // A frame of another site asked: even the opener's own site asks, never a standing grant alone.
        return Ok((id, Some((freeze, !same, job))));
    }
    (t.allowed, t.guard, t.nav_pass, t.guard_from) = (allowed, guard, pass, Some(opener));
    Ok((id, None))
}

/// A parked Claude popup: (freeze number, always ask, job). See `claude_popup`.
type Parked = Option<(u64, bool, u64)>;

/// A page asked for a new window (window.open, a target=_blank or named link or form). Runs on the
/// main thread inside WebKit's call. If allowed, the new tab's view is built here, on WebKit's offered
/// configuration (with a fresh controller, so it gets every check a tab gets), and named for the
/// patched runtime, which hands it to WebKit. WebKit then loads the request into it itself, so the
/// POST body, the window name and window.opener are kept. Every refusal leaves no tab and no view,
/// and the page gets null.
fn popup(app: &AppHandle, opener: u32, url: Url, features: tauri::webview::NewWindowFeatures) {
    // Ali chose "Open Link in New Tab" in the page menu a moment ago: this request is that choice.
    if let Some(opened) = link_pick(app, opener, &url) {
        (if opened { &TAB_POPUPS_OPENED } else { &TAB_POPUPS_REFUSED }).fetch_add(1, Ordering::SeqCst);
        return;
    }
    let opened = popup_try(app, opener, url, features);
    (if opened { &TAB_POPUPS_OPENED } else { &TAB_POPUPS_REFUSED }).fetch_add(1, Ordering::SeqCst);
}

#[cfg(target_os = "macos")]
fn popup_try(app: &AppHandle, opener: u32, url: Url, features: tauri::webview::NewWindowFeatures) -> bool {
    // about:blank is window.open('', name), often followed by a form posting to that name. Every later
    // load of the popup passes its own on_navigation like any tab's.
    let blank = url.as_str() == "about:blank";
    // window.open or a target=_blank link to an app link: no tab, the app link rules instead.
    if crate::applinks::is_app_link(&url) {
        let src = tauri_runtime_wry::wry::new_window_source();
        let nav = crate::applinks::Nav { main: src.as_ref().is_some_and(source_is_top), top_load: false, link: false, source: src.as_ref().and_then(frame_origin) };
        crate::applinks::request(app, opener, &url, &nav);
        return false;
    }
    if url.as_str().len() > MAX_URL || !(blank || check_target(app, &url).is_ok()) {
        crate::crumbs::note("popup", "refused: the address is not allowed");
        return false;
    }
    // The frame that asked must be the top frame, or a frame of the same site as the page there: a
    // frame from another site (an ad, an embed) must not spend a click made on the page.
    let page = with(app, |i| i.tabs.iter().find(|t| t.id == opener).and_then(|t| Url::parse(&t.url).ok()));
    // A frame of another site (Canvas embeds Pearson and the UTSA hub embeds Canvas links this way)
    // may open one only right after the click, so a slow ad script in a frame cannot spend it.
    let src = tauri_runtime_wry::wry::new_window_source();
    let same = match &src {
        Some(src) => src.main_frame || page.as_ref().is_some_and(|p| same_site(&src.scheme, &src.host, p)),
        None => false,
    };
    if src.is_none() && !popup_control("frame") {
        crate::crumbs::note("popup", "refused: no source frame");
        return false;
    }
    // A Claude tab's popup rides only on Claude's own checked click (`claude_act`), any other tab's
    // only on Ali's (`act`).
    let claude = with(app, |i| i.tabs.iter().any(|t| t.id == opener && t.agent));
    let clicked = |t: &Tab| if t.agent { t.claude_act.map(|(at, ..)| at) } else { t.act.map(|(at, _)| at) };
    if !same && !popup_control("frame") && !with(app, |i| i.tabs.iter().any(|t| t.id == opener && clicked(t).is_some_and(|at| at.elapsed() <= FRAME_ACTIVATION))) {
        crate::crumbs::note("popup", "refused: a frame of another site, too long after the click");
        return false;
    }
    // Never wait here: another thread may hold the lock while it waits for this (the main) thread.
    let Some(_op) = try_op_lock(app) else {
        crate::crumbs::note("popup", "refused: Iron was busy with another tab change");
        return false;
    };
    let id = if claude {
        match with(app, |i| claude_popup(i, opener, &url, same, Instant::now())) {
            Ok((id, None)) => id,
            // No view for WebKit (the page gets null, so no window.opener): the tab waits asleep and
            // frozen while Iron decides its site, before any request. Counted as opened.
            Ok((id, Some((freeze, always_ask, job)))) => {
                push(app);
                crate::agent_tools::frozen(app, &label(id), url.as_str(), 0, freeze, always_ask, job, 0);
                return true;
            }
            Err(why) => {
                crate::crumbs::note("popup", why);
                return false;
            }
        }
    } else {
        // Canvas pages (always off, Ali 03/12/26): no click or rate rule, the tab limit stays.
        let canvas = page.as_ref().and_then(|p| p.host_str()).is_some_and(crate::filters::always_off) || canvas_for_tests();
        let pretend = gesture_for_tests() || popup_control("token") || canvas;
        let allowed = with(app, |i| i.tabs.iter().filter(|t| !t.lazy).count() < max_tabs() && may_popup(i, opener, Instant::now(), pretend)) && (canvas || popup_gap_ok());
        if !allowed {
            crate::crumbs::note("popup", "refused: no fresh click in the active tab, too many tabs, or too soon after the last popup");
            return false;
        }
        with(app, |i| reserve_after(i, &url, opener, true))
    };
    // Any step that fails takes the tab back out: its view if one was made, its shield and controller
    // entries (forget is harmless when there are none), and its place in the list.
    let undo = || {
        if let Some(w) = app.get_webview(&label(id)) {
            let _ = close_view(&w);
        }
        crate::shield::forget(app, &label(id));
        with(app, |i| {
            i.tabs.retain(|t| t.id != id);
            for t in i.tabs.iter_mut().filter(|t| t.popped == Some(id)) {
                t.popped = None;
            }
        });
        push(app);
        false
    };
    let opener_view = objc2::rc::Retained::as_ptr(&features.opener().webview) as *mut objc2::runtime::AnyObject;
    crate::mac::popup::ensure_close_hook(app, opener_view); // without it window.close() just does nothing
    let Ok(config) = crate::shield::popup_config(app, &label(id), features.opener().target_configuration.clone()) else {
        crate::crumbs::note("popup", "failed: the popup's settings could not be made (another profile's store?)");
        return undo();
    };
    // about:blank, so the runtime starts no load of its own (WebKit loads the request).
    let Ok(watch) = build(app, id, Url::parse("about:blank").expect("about:blank parses"), None, Some(config)) else { return undo() };
    // Claude's new tab stays in the background, like open_url's: the tab Ali looks at in that window stays.
    let shown = match with(app, |i| i.win_of(id).and_then(|w| i.active_in(w))) {
        Some(a) if claude => show_only(app, a),
        _ => show_only(app, id),
    };
    if shown.is_err() {
        return undo();
    }
    if !popup_control("fake") {
        tauri_runtime_wry::use_popup_webview(&label(id));
    }
    watch.run(app, id);
    true
}

/// Windows: a page's new window (a target=_blank link or window.open) opens as a new tab right after
/// its opener, in front. Only from an ordinary tab: a Claude tab's popups are refused for now.
/// shortcut: the new tab has no window.opener (WebView2's NewWindow hand-over is not wired yet), so a
/// sign-in popup that posts back to its opener does not finish; the page can still be used in the tab.
#[cfg(windows)]
fn popup_try(app: &AppHandle, opener: u32, url: Url, _: tauri::webview::NewWindowFeatures) -> bool {
    if crate::applinks::is_app_link(&url) {
        let nav = crate::applinks::Nav { main: true, top_load: false, link: false, source: None };
        crate::applinks::request(app, opener, &url, &nav);
        return false;
    }
    if url.as_str().len() > MAX_URL || check_target(app, &url).is_err() {
        crate::crumbs::note("popup", "refused: the address is not allowed");
        return false;
    }
    if with(app, |i| i.tabs.iter().any(|t| t.id == opener && (t.agent || t.hidden))) {
        crate::crumbs::note("popup", "refused: a Claude tab (Windows)");
        return false;
    }
    let Some(slot) = win_of(app, opener) else { return false };
    // Never build a tab inside WebView2's callback: on its own thread, after the callback returns.
    let app = app.clone();
    std::thread::spawn(move || {
        let _op = op_lock(&app);
        if let Err(e) = live(slot).and_then(|slot| open_locked(&app, url, None, vec![], Some(opener), slot)) {
            crate::crumbs::note("popup", &e);
        }
    });
    true
}

#[cfg(not(any(target_os = "macos", windows)))]
fn popup_try(_: &AppHandle, _: u32, _: Url, _: tauri::webview::NewWindowFeatures) -> bool {
    false
}

// Ali's own choice of "Open Link in New Tab" or "Open Link in Background Tab" in a page's menu
// (mac/pagemenu.rs): (when, the tab's view, background?, the exact link address under his click, read
// at menu time in a private content world). Only a new-window request from the top frame of that
// view for exactly that address, within PICK_LIFE, is the choice, once. Only a native menu click
// arms it, never a page. A request for any other address does nothing and leaves the pick as it is
// (the exact address is what binds it; a page can at most ask for the link Ali picked anyway).
static PICK: Mutex<Option<(Instant, usize, bool, Url)>> = Mutex::new(None);
const PICK_LIFE: Duration = Duration::from_secs(3);

pub fn arm_pick(view: usize, background: bool, link: Url) {
    *PICK.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), view, background, link));
}

pub fn disarm_pick() {
    *PICK.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

#[cfg(feature = "selftest")]
pub fn pick_control(name: &str) -> bool {
    std::env::var("IRON_QOLD_CONTROL").is_ok_and(|v| v == name)
}
#[cfg(not(feature = "selftest"))]
pub fn pick_control(_: &str) -> bool {
    false
}

/// How many pages tab `id` has committed (a navigation makes it grow). None if the tab is gone.
pub fn commits(app: &AppHandle, id: u32) -> Option<u32> {
    with(app, |i| i.tabs.iter().find(|t| t.id == id).map(|t| t.commits))
}

/// The tab a page menu may be changed for: an ordinary shown web tab (not Claude's, hidden, asleep
/// or the home screen) whose live view is `view`. Main thread.
#[cfg(target_os = "macos")]
pub fn menu_tab(app: &AppHandle, view: usize) -> Option<u32> {
    let ids: Vec<u32> = with(app, |i| i.tabs.iter().filter(|t| !t.agent && !t.hidden && !t.lazy && !t.home).map(|t| t.id).collect());
    ids.into_iter().find(|&id| app.get_webview(&label(id)).is_some_and(|w| view_ptr(&w) == Some(view)))
}

/// A link followed in tab `id` with a Cmd or middle press (mac.rs `modified_click`): open it as a new tab next
/// to the page and say the page itself must not navigate. False for a plain click, or a tab that is not an
/// ordinary shown web tab (Claude's, hidden, asleep, home). Main thread, inside the navigation question.
#[cfg(target_os = "macos")]
fn link_click_opens(app: &AppHandle, id: u32, url: &Url) -> bool {
    // What WebKit's own navigation action says (wry patch `navigation_click`): the Cmd and Shift bits, and button 4 (other).
    let (flags, button) = tauri_runtime_wry::wry::navigation_click();
    let (cmd, shift, middle) = (flags & (1 << 20) != 0, flags & (1 << 17) != 0, button == 4);
    // Selftest: AppKit gives a made "other" mouse event button 0, so a line can say the action was a middle one.
    #[cfg(feature = "selftest")]
    let middle = middle || FORCE_MIDDLE.load(Ordering::SeqCst);
    #[cfg(feature = "selftest")]
    {
        *LAST_ACTION.lock().unwrap_or_else(|e| e.into_inner()) = Some((flags, button));
    }
    if !(cmd || middle) {
        return false;
    }
    let background = middle || !shift;
    let Some(view) = app.get_webview(&label(id)).and_then(|w| view_ptr(&w)) else { return false };
    // Second gate: Ali's own press, seen by the event monitor, said the same thing (view checked before it is taken).
    if crate::mac::modified_click(view) != Some(background) {
        return false;
    }
    if menu_tab(app, view) != Some(id) {
        return false;
    }
    if !open_link(app, id, url, background) {
        crate::crumbs::note("link", "a Cmd or middle click link did not open as a tab");
    }
    true
}

/// Selftest: treat the navigation action as a middle-button one (a made event cannot be).
#[cfg(feature = "selftest")]
pub static FORCE_MIDDLE: AtomicBool = AtomicBool::new(false);

/// Selftest: the (modifier flags, button) of the latest top-frame link navigation WebKit decided.
#[cfg(feature = "selftest")]
pub static LAST_ACTION: Mutex<Option<(usize, isize)>> = Mutex::new(None);

/// A new-window request from tab `opener`: if a pick is armed for its view, spend it and open the
/// link. None when there is no pick (the normal popup rules apply); Some(opened) when there was.
/// Main thread.
#[cfg(target_os = "macos")]
fn link_pick(app: &AppHandle, opener: u32, url: &Url) -> Option<bool> {
    let armed = PICK.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    let (at, view, background, want) = armed;
    if at.elapsed() > PICK_LIFE {
        disarm_pick();
        return None;
    }
    let mine = app.get_webview(&label(opener)).is_some_and(|w| view_ptr(&w) == Some(view));
    let top = tauri_runtime_wry::wry::new_window_source().is_some_and(|s| s.main_frame && s.same_view);
    if !mine || !top || (want != *url && !pick_control("anyurl")) {
        return None;
    }
    disarm_pick();
    // An app link (mailto:, zoommtg:) goes through the app link question like a typed one, never straight to an app.
    if crate::applinks::is_app_link(url) {
        return Some(crate::applinks::typed(app, opener, url.as_str()).is_some_and(|r| r.is_ok()));
    }
    Some(open_link(app, opener, url, background))
}

#[cfg(not(target_os = "macos"))]
fn link_pick(_: &AppHandle, _: u32, _: &Url) -> Option<bool> {
    None
}

/// Open `url` as a new tab next to the page it came from: shown, or behind it. A normal tab: no
/// capabilities, and the opener's sealed chain carries over. Never waits for the tab lock (this runs
/// on the main thread). Main thread.
#[cfg(target_os = "macos")]
pub(crate) fn open_link(app: &AppHandle, opener: u32, url: &Url, background: bool) -> bool {
    if check_target(app, url).is_err() || url.as_str().len() > MAX_URL || active(app) != Some(opener) {
        return false;
    }
    let Some(_op) = try_op_lock(app) else { return false };
    if with(app, |i| i.tabs.iter().filter(|t| !t.lazy).count() >= max_tabs()) {
        return false;
    }
    let id = with(app, |i| reserve_after(i, url, opener, false));
    let undo = || {
        crate::shield::forget(app, &label(id));
        with(app, |i| i.tabs.retain(|t| t.id != id));
        push(app);
        false
    };
    let Ok(watch) = build(app, id, url.clone(), None, None) else { return undo() };
    if show_only(app, if background { opener } else { id }).is_err() {
        if let Some(w) = app.get_webview(&label(id)) {
            let _ = close_view(&w);
        }
        return undo();
    }
    watch.run(app, id);
    true
}

/// WebKit's window.close() for a view (mac/popup.rs, main thread). Only a tab Iron opened as a popup
/// closes, found by its live view, through the normal close path off this thread.
pub fn popup_closed(app: &AppHandle, view: usize) {
    let any = popup_control("close");
    let ids: Vec<u32> = with(app, |i| i.tabs.iter().filter(|t| (t.popup || any) && !t.lazy && !t.hidden && !t.home).map(|t| t.id).collect());
    let hit = ids.into_iter().find(|&id| app.get_webview(&label(id)).is_some_and(|w| view_ptr(&w) == Some(view)));
    let Some(id) = hit else {
        CLOSES_IGNORED.fetch_add(1, Ordering::SeqCst);
        return;
    };
    POPUPS_CLOSED.fetch_add(1, Ordering::SeqCst);
    let app = app.clone();
    std::thread::spawn(move || {
        if let Err(e) = close(&app, id) {
            eprintln!("tabs: window.close of a popup: {e}");
        }
    });
}

// The view's WKWebView address. Main thread (with_webview runs inline there).
#[cfg(target_os = "macos")]
fn view_ptr(w: &Webview) -> Option<usize> {
    let cell = std::sync::Arc::new(AtomicUsize::new(0));
    let c = cell.clone();
    w.with_webview(move |pw| c.store(pw.inner() as usize, Ordering::SeqCst)).ok()?;
    Some(cell.load(Ordering::SeqCst)).filter(|&p| p != 0)
}
#[cfg(not(target_os = "macos"))]
fn view_ptr(_: &Webview) -> Option<usize> {
    None
}

// The selftest cannot make a real click while hidden, so it can pretend there was one.
fn gesture_for_tests() -> bool {
    #[cfg(feature = "selftest")]
    return GESTURE_FOR_TESTS.load(Ordering::SeqCst);
    #[cfg(not(feature = "selftest"))]
    false
}

/// Hide the tab if its load failed (the chrome shows the error page there), else show it.
fn sync_visibility(app: &AppHandle) {
    let _op = op_lock(app);
    for id in with(app, |i| i.wins.iter().filter_map(|w| w.active).collect::<Vec<u32>>()) {
        let _ = show_only(app, id);
    }
}

// WebKit says nothing when a load fails, so we watch each load we start. Every load gets
// an id (`watches`); a newer load replaces an older watch. A load has failed when: its
// request reached on_navigation, no page committed since it began, and the view has
// stopped loading (or 60 s passed). Only commits ("Started") count, so the late "Finished"
// of the previous load cannot cancel it.
// shortcut: this is polling, not a native failure callback. Only loads we start (open,
// navigate, reload) are watched, not link clicks inside a page, because on_navigation
// cannot tell a frame from the top. A failure that finishes inside one 150 ms poll gap is
// still caught (we look for "not loading", not for the flip). Upgrade: a native
// didFailProvisionalNavigation hook, which needs a delegate wry does not expose.
struct Watch {
    watches: u32,
    commits: u32,
    requests: u32,
}

impl Watch {
    fn start(app: &AppHandle, id: u32) -> Watch {
        with(app, |i| {
            let t = i.tabs.iter_mut().find(|t| t.id == id);
            t.map_or(Watch { watches: 0, commits: 0, requests: 0 }, |t| {
                t.watches += 1;
                Watch { watches: t.watches, commits: t.commits, requests: t.requests }
            })
        })
    }

    fn run(self, app: &AppHandle, id: u32) {
        let app = app.clone();
        std::thread::spawn(move || {
            let same = |t: &Tab| t.watches == self.watches && t.commits == self.commits;
            let current = |app: &AppHandle| with(app, |i| i.tabs.iter().find(|t| t.id == id).is_some_and(same));
            let (begin, mut idle) = (Instant::now(), 0);
            std::thread::sleep(Duration::from_millis(250));
            while idle < 2 && begin.elapsed() < Duration::from_secs(60) {
                if !current(&app) {
                    return;
                }
                let started = with(&app, |i| i.tabs.iter().find(|t| t.id == id).is_some_and(|t| t.requests > self.requests));
                match app.get_webview(&label(id)).and_then(|w| loading(&w)) {
                    // Not loading before the request reached us means the load has not begun yet.
                    Some(false) if started => idle += 1,
                    Some(false) => {}
                    Some(true) => idle = 0,
                    None => return,
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            // (this load failed, and the tab was not already showing a failure)
            let (failed, fresh) = with(&app, |i| {
                let t = i.tabs.iter_mut().find(|t| t.id == id && same(t) && t.requests > self.requests);
                t.map_or((false, false), |t| (true, !std::mem::replace(&mut t.failed, true)))
            });
            if failed {
                crate::shield::load_failed(&app, &label(id));
            }
            if fresh {
                push(&app);
                sync_visibility(&app);
            }
        });
    }
}

#[cfg(target_os = "macos")]
fn loading(w: &Webview) -> Option<bool> {
    let (tx, rx) = std::sync::mpsc::channel();
    w.with_webview(move |pw| {
        let _ = tx.send(crate::mac::is_loading(pw.inner()));
    })
    .ok()?;
    rx.recv_timeout(Duration::from_secs(2)).ok()
}

/// Windows: from the view's NavigationStarting and NavigationCompleted events (winview.rs).
#[cfg(windows)]
fn loading(w: &Webview) -> Option<bool> {
    crate::winview::loading(w.label())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn loading(_: &Webview) -> Option<bool> {
    None
}

/// Show one tab, hide the rest.
pub fn switch(app: &AppHandle, id: u32) -> Result<(), String> {
    let _op = op_lock(app);
    show_only(app, id)
}

// Needs the operation lock held.
fn show_only(app: &AppHandle, id: u32) -> Result<(), String> {
    crate::fullscreen::shown(app, id);
    materialize(app, id)?;
    // A home tab has no webview: every page webview is hidden and the chrome shows the home screen.
    // A hidden page is never shown, whoever asks.
    if with(app, |i| i.tabs.iter().any(|t| t.id == id && t.hidden)) {
        return Err("no such tab".into());
    }
    if !with(app, |i| i.tabs.iter().find(|t| t.id == id).map(|t| t.home)).ok_or("no such tab")? {
        webview(app, id)?;
    }
    // Only the tab's own window changes; a closing window (no state left) shows nothing new.
    let slot = with(app, |i| i.win_of(id)).ok_or("no such tab")?;
    let covered = with(app, |i| i.win(slot).map(|w| w.overlay >= OVERLAY_FULL)).ok_or("no window")?;
    for t in all(app).into_iter().filter(|t| t.win == slot) {
        if let Some(w) = app.get_webview(&label(t.id)) {
            let r = if t.id == id && !t.failed && !covered { w.show() } else { w.hide() };
            r.map_err(|e| e.to_string())?;
        }
    }
    with(app, |i| {
        let now = Instant::now();
        let before = i.active_in(slot);
        // Idle time counts from the moment a tab stops being the active one, and from now for the new one.
        for t in i.tabs.iter_mut().filter(|t| Some(t.id) == before || t.id == id) {
            t.seen = now;
        }
        if let Some(w) = i.win_mut(slot) {
            if before.is_some() && before != Some(id) {
                w.prev = before;
            }
            w.active = Some(id);
        }
    });
    push(app);
    Ok(())
}

// What to save for a tab: a failed tab, or one that never committed, reopens on what we tried
// to load. A committed address that hit the display cap may be cut, so use the target then too.
fn saved_addr(t: &Tab) -> String {
    if t.home {
        crate::session::HOME.into()
    } else if (t.failed && !t.crashed) || t.url.is_empty() || t.url.chars().count() >= MAX_URL {
        t.target.clone()
    } else {
        t.url.clone()
    }
}

/// The tabs as a session file holds them.
pub fn session_snapshot(app: &AppHandle) -> crate::session::Session {
    // Local pages are never saved, so never restored.
    let kept = |t: &&Tab| !t.hidden && t.file.is_none();
    with(app, |i| crate::session::Session {
        tabs: {
            let mut ts: Vec<&Tab> = i.tabs.iter().filter(kept).collect();
            // Selftest control "sessionsort": the file keeps tabs in the order they were made.
            if crate::favicon::control("sessionsort") {
                ts.sort_by_key(|t| t.id);
            }
            ts.into_iter().map(saved_addr).collect()
        },
        // Every window's tabs, in one list (multi-window restore is P3: a restart folds them into one window);
        // the front window's active tab.
        active: i.key_active().and_then(|a| i.tabs.iter().filter(kept).position(|t| t.id == a)).unwrap_or(0),
        closed: i.closed.iter().map(|c| c.1.clone()).collect(),
        // Pinned tabs are always first, so a count says which ones (a local page is not saved, so not counted).
        pinned: if qol2_control("nopinsave") { 0 } else { i.tabs.iter().filter(kept).filter(|t| t.pinned).count() },
    })
}

/// Add a saved session's tabs as placeholders and show the active one (the only one that
/// gets a webview). All saved tabs are restored: the tab cap counts live webviews only.
/// `replace` is the tab opened at start: it is closed if it is still on its start
/// address, so a restore does not leave a spare tab. It is all or nothing: if the active
/// tab cannot be built, the added tabs are removed again and the old state is back.
pub fn restore(app: &AppHandle, session: &crate::session::Session, replace: Option<(u32, String)>) -> Result<(), String> {
    let _op = op_lock(app);
    let old_closed = with(app, |i| i.closed.clone());
    // Every saved tab comes back in the front window (multi-window restore is P3).
    let win = crate::wins::key();
    let ids: Vec<u32> = with(app, |i| {
        session
            .tabs
            .iter()
            .map(|u| {
                i.next += 1;
                i.tabs.push(if u == crate::session::HOME { Tab { win, ..Tab::home(i.next) } } else { Tab { url: u.clone(), target: u.clone(), lazy: true, win, ..Tab::blank(i.next) } });
                i.next
            })
            .collect()
    });
    // The first `pinned` saved tabs were pinned. Tabs already open (a restore after a crash offer) stay
    // behind them: a stable sort keeps every other order.
    with(app, |i| {
        for t in i.tabs.iter_mut().filter(|t| ids.iter().take(session.pinned).any(|p| *p == t.id)) {
            t.pinned = true;
        }
        i.tabs.sort_by_key(|t| !t.pinned);
    });
    let Some(&active_id) = ids.get(session.active.min(ids.len().saturating_sub(1))) else { return Ok(()) };
    // Build the active tab before touching anything else. Undo everything if that fails.
    let undo = |app: &AppHandle| {
        for id in &ids {
            if let Some(w) = app.get_webview(&label(*id)) {
                let _ = close_view(&w);
                crate::shield::forget(app, &label(*id));
            }
        }
        with(app, |i| {
            i.tabs.retain(|t| !ids.contains(&t.id));
            i.closed = old_closed.clone();
        });
        push(app);
    };
    if let Err(e) = materialize(app, active_id) {
        undo(app);
        return Err(e);
    }
    if let Err(e) = show_only(app, active_id) {
        undo(app);
        return Err(e);
    }
    // The restored tab is active now, so closing the start tab wakes no other placeholder.
    if let Some((id, start)) = replace {
        if with(app, |i| i.tabs.iter().any(|t| t.id == id && t.target == start)) {
            if let Err(e) = close_locked(app, id) {
                eprintln!("restore: could not close the start tab: {e}");
            }
        }
    }
    with(app, |i| i.closed = session.closed.iter().map(|u| (0, u.clone(), vec![])).collect());
    Ok(())
}

/// Make room for a chrome list (`px` high) under the address bar, or hide the tabs for a
/// full-page view (OVERLAY_FULL). 0 puts everything back. Tab webviews sit over the
/// chrome, so without this a list in the chrome would be drawn under the page.
/// `left` and `top` are the chrome's insets (sidebar width, toolbar + tab bar + slim bar).
/// `slot`: the calling chrome's window (only its own insets change).
pub fn set_overlay(app: &AppHandle, slot: impl Into<crate::ipc_guard::Caller>, px: u32, left: u32, top: u32) -> Result<(), String> {
    let _op = op_lock(app);
    let slot = live(slot)?;
    with(app, |i| {
        let w = i.win_mut(slot).ok_or("no window")?;
        w.overlay = if px >= OVERLAY_FULL { OVERLAY_FULL } else { px.min(OVERLAY_MAX) };
        w.left = left.min(MAX_LEFT);
        // Never above the toolbar, whatever the chrome sends.
        w.top = top.clamp(DEFAULT_TOP, MAX_TOP);
        Ok::<(), String>(())
    })?;
    layout_slot(app, slot).map_err(|e| e.to_string())?;
    match active_in(app, slot) {
        Some(id) => show_only(app, id),
        None => Ok(()),
    }
}

/// tabs_close refused: the tab is not one Claude opened (or not the caller's).
pub const NOT_OPENED: &str = "Claude may close only tabs it opened.";
/// tabs_close refused: the window would have no tab left.
pub const LAST_TAB: &str = "Iron does not close the last tab.";

/// tabs_close: close agent tab `id` if Claude opened it, the caller owns it and Stop was not pressed.
/// Never a tab Ali shared, never the window's last tab.
pub fn close_opened(app: &AppHandle, id: u32, seen: u64) -> Result<(), &'static str> {
    let _op = op_lock(app);
    let found = with(app, |i| {
        let shown = i.tabs.iter().filter(|t| !t.hidden).count();
        i.tabs.iter().find(|t| t.id == id).map(|t| (t.agent && t.opened && owned_by_caller(t.job, seen), t.hidden || shown > 1))
    });
    match found {
        None => Err(crate::agent_tools::GONE),
        Some((false, _)) => Err(NOT_OPENED),
        Some((_, false)) => Err(LAST_TAB),
        Some(_) if crate::agent::stopped(seen) => Err(crate::confirm::STOPPED),
        Some(_) => close_locked(app, id).map_err(|_| crate::agent_tools::GONE),
    }
}

/// Close tabs Claude opened that Ali has not used (`opened`), on another thread (the operation lock
/// may be held by the caller's caller). The window's last tab closes too: Home takes its place
/// (`close_locked`). One that cannot close is unshared instead, so no tab is left frozen with no owner.
fn close_unused(app: &AppHandle, ids: Vec<u32>) {
    if ids.is_empty() {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let _op = op_lock(&app);
        for id in ids {
            let ok = with(&app, |i| i.tabs.iter().any(|t| t.id == id && t.opened));
            #[cfg(feature = "selftest")]
            let forced = CLOSE_FAIL.load(Ordering::SeqCst) || popup_control("closefail");
            #[cfg(not(feature = "selftest"))]
            let forced = false;
            let failed = ok && (forced || close_locked(&app, id).is_err());
            if failed {
                // A frozen tab's page is on a site Claude was never let into: it must not run on as a
                // normal tab. Its load stops first, while it is still frozen (nothing new commits),
                // then it is unshared and sent to about:blank (a frozen tab cancels that load too).
                let (frozen, job) = with(&app, |i| i.tabs.iter().find(|t| t.id == id).map_or((false, 0), |t| (t.frozen, t.job)));
                if frozen {
                    stop_loading(&app, id);
                }
                with(&app, |i| i.tabs.iter_mut().find(|t| t.id == id).map(|t| (t.agent, t.allowed, t.frozen, t.once, t.opened, t.job, t.added) = (false, None, false, false, false, 0, false)));
                if frozen && !popup_control("noblank") && !blank_tab(&app, id) {
                    // about:blank could not start: the tab stays frozen (every load cancelled), and
                    // stays Claude's unused tab of the same job, so the next job end or Stop tries
                    // the close (or the blank) again.
                    with(&app, |i| i.tabs.iter_mut().find(|t| t.id == id).map(|t| (t.agent, t.frozen, t.opened, t.job) = (true, true, true, job)));
                }
                push(&app);
            }
        }
    });
}

/// Fix 1 (round 2 review): stop tab `id`'s load and send it to about:blank, or, with no view, keep it
/// a placeholder on about:blank, so nothing of a page that was never allowed is left live. Op lock
/// held. False if the blank load could not start (the caller keeps the tab frozen).
fn blank_tab(app: &AppHandle, id: u32) -> bool {
    let blank = Url::parse("about:blank").expect("about:blank parses");
    with(app, |i| i.tabs.iter_mut().find(|t| t.id == id).map(|t| t.target = blank.to_string()));
    match webview(app, id) {
        Ok(w) => {
            stop_loading(app, id);
            w.navigate(blank).is_ok()
        }
        Err(_) => {
            with(app, |i| i.tabs.iter_mut().find(|t| t.id == id).map(|t| (t.lazy, t.url, t.loaded) = (true, "about:blank".into(), false)));
            true
        }
    }
}

/// A Claude popup (opened by its click, never used by Ali) whose new site was refused or denied
/// stays shut: it is closed, so its page keeps no hold on Claude's tab.
pub fn close_denied(app: &AppHandle, id: u32) {
    let popup = with(app, |i| i.tabs.iter().any(|t| t.id == id && t.agent && t.opened && !t.from.is_empty()));
    if popup && !popup_control("keepdenied") {
        close_unused(app, vec![id]);
    }
}

/// A Claude popup (never used by Ali) froze on a site that is not allowed: before Ali is asked, drop
/// its view, so the page there has no window.opener into Claude's tab while he decides, and keep it as
/// a sleeping frozen tab on `url`. A later wake builds a fresh view with no opener. Takes the op lock.
/// True when Ali may be asked: the tab was parked, or there was nothing to park. If its view does
/// not close, the live page keeps its window.opener: the tab is not parked and nobody is asked; it
/// stays frozen and every tool refuses it (channel `mark_stuck`) until a fresh load of Iron's.
/// Control `parkask` (IRON_POPUP_CONTROL) asks anyway.
pub fn park_popup(app: &AppHandle, id: u32, url: &str) -> bool {
    let _op = op_lock(app);
    if popup_control("nopark") || !with(app, |i| i.tabs.iter().any(|t| t.id == id && t.agent && t.opened && t.frozen && !t.lazy && !t.from.is_empty())) {
        return true;
    }
    if let Ok(w) = webview(app, id) {
        #[cfg(feature = "selftest")]
        let closed = if PARK_FAIL.load(Ordering::SeqCst) { Err("held by the selftest".to_string()) } else { close_view(&w).map_err(|e| e.to_string()) };
        #[cfg(not(feature = "selftest"))]
        let closed = close_view(&w).map_err(|e| e.to_string());
        if let (Err(e), false) = (&closed, popup_control("parkask")) {
            eprintln!("tabs: a popup's view did not close ({e}); it stays frozen and refused to every tool");
            #[cfg(target_os = "macos")]
            crate::mac::channel::mark_stuck(&label(id));
            return false;
        }
    }
    crate::shield::forget(app, &label(id));
    with(app, |i| i.tabs.iter_mut().find(|t| t.id == id).map(|t| (t.lazy, t.loaded, t.popup, t.target, t.url) = (true, false, false, url.to_string(), url.to_string())));
    push(app);
    true
}

/// Selftest only: a popup's view does not close when it is parked (the park line).
#[cfg(feature = "selftest")]
pub static PARK_FAIL: AtomicBool = AtomicBool::new(false);

/// Selftest only: link tab `child` to `opener` as its popup (the family line).
#[cfg(feature = "selftest")]
pub fn test_link(app: &AppHandle, child: u32, opener: u32) {
    with(app, |i| i.tabs.iter_mut().find(|t| t.id == child).map(|t| t.from = vec![opener]));
}

/// Fix round 3: Iron's fresh load of a tab failed (mac/channel.rs `reset_failed`): a tab Claude
/// opened is closed. Off the main thread.
pub fn close_after_reset(app: &AppHandle, id: u32) {
    if with(app, |i| i.tabs.iter().any(|t| t.id == id && t.opened)) {
        let _ = close(app, id);
    }
}

/// Close a tab. If it was active, the tab that slides into its place (same index,
/// or the new last one) becomes active.
pub fn close(app: &AppHandle, id: u32) -> Result<(), String> {
    let _op = op_lock(app);
    close_locked(app, id)
}

// ---- Move Tab to New Window (multi-window P2a) ----

/// Selftest: the next move's reparent fails (once).
#[cfg(feature = "selftest")]
pub static MOVE_FAIL: AtomicBool = AtomicBool::new(false);

pub const MOVE_SHARED: &str = "Stop sharing this tab with Claude first.";
pub const MOVE_REFUSED: &str = "Iron cannot move this tab to a new window.";

/// May tab `id` move to a new window? Its window slot, or why not. Not a tab Claude uses (agent group,
/// a job's tab, a sidebar tab), not a hidden page, not a tab with a filled password (sealed), a hidden
/// store or a local file. Pure on the state, so the menu can grey the item out with the same rule.
fn movable(i: &Inner, id: u32) -> Result<u8, &'static str> {
    let t = i.tabs.iter().find(|t| t.id == id && !t.hidden).ok_or("no such tab")?;
    // Selftest negative control: no refusals (the MULTIWIN refusal line fails).
    #[cfg(feature = "selftest")]
    if std::env::var("IRON_MULTIWIN_CONTROL").is_ok_and(|v| v.split(',').any(|x| x == "movenocheck")) {
        return Ok(t.win);
    }
    if t.agent || t.job != 0 || t.side != 0 {
        return Err(MOVE_SHARED);
    }
    if t.sealed || t.store != 0 || t.file.is_some() {
        return Err(MOVE_REFUSED);
    }
    Ok(t.win)
}

/// Can tab `id` move to a new window now (the tab menu's item)?
pub fn can_move(app: &AppHandle, id: u32) -> bool {
    with(app, |i| movable(i, id).is_ok())
}

/// Move Tab to New Window: a new window, the tab's own view moved into it (the same WebKit view, so its
/// page, history and scroll stay), and the old window shows the tab next to it, as a close would. An
/// old window left with no tab closes. The new window's slot. Not on the main thread (a window is built).
pub fn move_to_new_window(app: &AppHandle, id: u32) -> Result<u8, String> {
    // Checked before a window is built for nothing, and again under the operation lock.
    with(app, |i| movable(i, id))?;
    let real = crate::wins::real_run();
    let to = crate::wins::new_window(app, real)?;
    let to_c = crate::ipc_guard::Caller::from(to);
    let moved = move_win_locked(app, id, to_c);
    let (from, was_active) = match moved {
        Ok(v) => v,
        Err(e) => {
            crate::wins::close(app, to);
            return Err(e);
        }
    };
    // A popover in the old window was about the page that just left it (site info, a picker).
    if was_active {
        crate::overlay::hide_for(app, crate::ipc_guard::Caller::from(from));
    }
    if real {
        crate::wins::set_key(app, to);
    }
    Ok(to)
}

/// The move's commit on the tab state, one step under the tab lock: the refusal check, the tab into
/// window `to` (active there, move count bumped), the old window's neighbour. (old window, was the tab
/// its active one, the neighbour to show.)
fn move_commit(i: &mut Inner, id: u32, to: u8) -> Result<(u8, bool, Option<u32>), &'static str> {
    let from = movable(i, id)?;
    let idx = i.tabs.iter().position(|t| t.id == id).ok_or("no such tab")?;
    let shown_before = i.tabs[..idx].iter().filter(|t| !t.hidden && t.win == from).count();
    i.tabs[idx].win = to;
    i.tabs[idx].moves += 1;
    if let Some(w) = i.win_mut(to) {
        w.active = Some(id);
    }
    if i.active_in(from) != Some(id) {
        return Ok((from, false, None));
    }
    if let Some(w) = i.win_mut(from) {
        w.active = None;
    }
    // The neighbour slides into its place (close_locked's rule).
    let shown: Vec<u32> = i.tabs.iter().filter(|t| !t.hidden && t.win == from).map(|t| t.id).collect();
    Ok((from, true, shown.get(shown_before.min(shown.len().saturating_sub(1))).copied()))
}

/// The move itself, under the operation lock: (the old window, was the tab its active one). An old
/// window left with no tab is closed before the lock is let go, so an open queued behind the lock is
/// refused (its window is no longer registered) rather than adding a tab that the close then takes.
fn move_win_locked(app: &AppHandle, id: u32, to: crate::ipc_guard::Caller) -> Result<(u8, bool), String> {
    let _op = op_lock(app);
    let to_slot = live(to)?;
    let win = crate::wins::window(app, to_slot).ok_or("no window")?;
    // The check and the commit in one step under the tab lock: a seal (seal_if_same, main thread, tab
    // lock only) lands either before (refused) or after (the move count no longer matches its spot).
    // From here the tab is in the new window and active there, so a tab list pushed meanwhile still
    // counts it as shown (claude::active_is).
    let (from, was_active, next) = with(app, |i| move_commit(i, id, to_slot)).map_err(str::to_string)?;
    // A question bar about this tab stays in the old window: it is answered no (confirm.rs also
    // catches a bar registered from a window read before this commit).
    #[cfg(feature = "selftest")]
    let keep_bar = std::env::var("IRON_MULTIWIN_CONTROL").is_ok_and(|v| v.split(',').any(|x| x == "movekeepbar"));
    #[cfg(not(feature = "selftest"))]
    let keep_bar = false;
    if !keep_bar {
        crate::confirm::tab_moved(app, id);
    }
    // Full screen ends for a tab that leaves its window (as a close ends it), before its view moves.
    crate::fullscreen::tab_gone(app, id);
    // A tab with a view takes it along (WKWebView moves between NSWindows; spike P0 (b)); a sleeping
    // tab has none and gets one in the new window when shown.
    // tauri 2.12.7 points the webview at `win` before it dispatches, and its runtime takes the view off
    // the old window's list first; wry's macOS reparent itself cannot fail (addSubview). The one native
    // failure that loses the view is a target window missing from the runtime, and `to` cannot be
    // destroyed while this lock is held (wins::close destroys after close_win, which takes it). Any
    // other error leaves the view where it was; the ref is pointed back below.
    if let Some(w) = app.get_webview(&label(id)) {
        #[cfg(feature = "selftest")]
        let forced = MOVE_FAIL.swap(false, Ordering::SeqCst);
        #[cfg(not(feature = "selftest"))]
        let forced = false;
        let r = w.hide().and_then(|_| if forced { Err(tauri::Error::FailedToReceiveMessage) } else { w.reparent(&win) });
        if let Err(e) = r {
            // Put it back: in its old window (Tauri's window ref too), active there again if it was.
            with(app, |i| {
                if let Some(t) = i.tabs.iter_mut().find(|t| t.id == id) {
                    t.win = from;
                }
                if let Some(w) = i.win_mut(to_slot) {
                    w.active = None;
                }
                if was_active {
                    if let Some(w) = i.win_mut(from) {
                        w.active = Some(id);
                    }
                }
            });
            if let Some(old) = crate::wins::window(app, from) {
                let _ = w.reparent(&old);
            }
            if was_active {
                let _ = w.show();
            }
            push(app);
            return Err(e.to_string());
        }
    }
    // A tab that cannot show now (a sleeping tab whose wake failed) stays in the new window, like a
    // switch to it would leave it.
    if let Err(e) = show_only(app, id) {
        eprintln!("tabs: move to a new window, showing the tab: {e}");
    }
    let _ = layout_slot(app, to_slot);
    if let Some(n) = next {
        if let Err(e) = show_only(app, n) {
            eprintln!("tabs: move to a new window, showing the neighbour: {e}");
        }
    }
    let _ = layout_slot(app, from);
    push(app);
    if with(app, |i| !i.tabs.iter().any(|t| !t.hidden && t.win == from)) {
        crate::wins::close(app, from);
    }
    Ok((from, was_active))
}

// Needs the operation lock held.
fn close_locked(app: &AppHandle, id: u32) -> Result<(), String> {
    crate::fullscreen::tab_gone(app, id);
    // Close the webview first: if that fails, the state still matches what is on screen.
    // A restored tab that was never shown has no webview to close.
    match with(app, |i| i.tabs.iter().find(|t| t.id == id).map(|t| t.lazy || t.home)) {
        None => return Err("no such tab".into()),
        Some(true) => {}
        Some(false) => {
            close_view(&webview(app, id)?).map_err(|e| e.to_string())?;
            crate::shield::forget(app, &label(id));
        }
    }
    let (mut freed, mut was_hidden, mut asked, mut slot) = (None, false, false, 0);
    let next = with(app, |i| {
        let idx = i.tabs.iter().position(|t| t.id == id)?;
        // Everything below is within the tab's own window.
        let win = i.tabs[idx].win;
        slot = win;
        let shown_before = i.tabs[..idx].iter().filter(|t| !t.hidden && t.win == win).count();
        let gone = i.tabs.remove(idx);
        // Its sidebar goes with it: tabs that shared it get their own again.
        for t in i.tabs.iter_mut().filter(|t| t.side == id) {
            t.side = 0;
        }
        asked = gone.app_asking;
        // A hidden page leaves no trace: no closed stack, no Home entry. Its store is let go with the
        // store's last page (release_store looks).
        if gone.hidden {
            was_hidden = true;
            remember_gone(&mut i.gone, gone.id, gone.job);
            freed = Some(gone.store);
        }
        // A failed tab, or one that never committed, reopens on what we tried to load. A
        // committed address that hit the display cap may be cut, so use the target then too.
        // A local page leaves none either: reopening it would fail and block the stack.
        // A view-source tab (about:blank with a page of text) leaves none for the same reason.
        if !gone.home && !gone.hidden && gone.file.is_none() && saved_addr(&gone) != "about:blank" {
            let url = saved_addr(&gone);
            push_recent(&mut i.recent, Recent { id: gone.id, url: url.clone(), title: gone.title.clone(), from: gone.from.clone(), win });
            push_closed(&mut i.closed, gone.id, url, gone.from.clone());
        }
        // A closing window has no state left (`close_win`): no neighbour, no Home.
        if i.active_in(win) != Some(id) {
            return None;
        }
        if let Some(w) = i.win_mut(win) {
            w.active = None;
        }
        // The tab that slides into its place in the same window, never a hidden page.
        let shown: Vec<u32> = i.tabs.iter().filter(|t| !t.hidden && t.win == win).map(|t| t.id).collect();
        shown.get(shown_before.min(shown.len().saturating_sub(1))).copied()
    });
    if let Some(gen) = freed {
        release_store(app, gen);
    }
    // Its Claude job ends the way Stop ends it: its tool calls stop before this close returns
    // (`tab_closing`, a leaf lock and an atomic), the kill and cleanup on a thread (the operation
    // lock is held here).
    crate::claude::tab_closing(id);
    std::thread::spawn(move || crate::claude::tab_gone(id));
    if asked {
        crate::applinks::end_question(app, id);
    }
    match next {
        Some(n) => show_only(app, n),
        // The last tab closed: show the home screen, never a blank window.
        // (Closing a hidden page changes nothing on screen, so it never opens Home.)
        None if !was_hidden && with(app, |i| i.win(slot).is_some() && !i.tabs.iter().any(|t| !t.hidden && t.win == slot)) => open_home_locked(app, slot).map(|_| ()),
        None => {
            push(app);
            Ok(())
        }
    }
}

// ---- Tab sleeping (Phase 7 item 4) ----
// A background tab idle for a while loses its view (its WebContent memory goes back to the system) and
// keeps its place in the strip, its title and address, and WebKit's saved back and forward list. It is not
// closed: the closed stack and the Home list are not touched (that is `close_locked`). Switching to it
// builds a view again (`materialize`). Spike 16 proved the saved list restores with one load.

/// A real click or key press reached the active tab's page (mac.rs's event monitor, main thread).
pub fn gestured(app: &AppHandle) {
    crate::applinks::real_input();
    with(app, |i| {
        // Gate (app link, gesture credit, full screen): the front window's active tab only.
        let active = i.key_active();
        let now = Instant::now();
        i.tabs.iter_mut().filter(|t| Some(t.id) == active).for_each(|t| {
            t.touched = true;
            t.act = Some((now, t.commits));
            // Ali used a tab Claude opened: it is his now, so tabs_close leaves it.
            t.opened = t.opened && crate::agent_tools::act_control("keepopened");
        });
    });
}

/// How long a click or key press can pay for a page's full-screen request (popups keep ACTIVATION).
const FS_ACTIVATION: Duration = Duration::from_secs(1);

/// Is this activation good for a full-screen request: same page, after the tab was last shown, at most
/// FS_ACTIVATION ago? Pure, so it has tests.
fn fs_fresh(act: Option<(Instant, u32)>, commits: u32, seen: Instant, now: Instant) -> bool {
    act.is_some_and(|(at, c)| c == commits && at >= seen && now.saturating_duration_since(at) <= FS_ACTIVATION)
}

/// May tab `id` take the window full screen now (fullscreen.rs)? The active, plain tab, after a real
/// click or key press on this page. The click is SPENT (one entry per click, like a popup).
pub fn may_fullscreen(app: &AppHandle, id: u32, need_gesture: bool) -> bool {
    with(app, |i| {
        // Gate (app link, gesture credit, full screen): the front window's active tab only.
        let active = i.key_active();
        i.tabs.iter_mut().find(|t| t.id == id).is_some_and(|t| {
            let ok = Some(t.id) == active && !(t.agent || t.hidden || t.frozen || t.home || t.lazy) && (!need_gesture || fs_fresh(t.act, t.commits, t.seen, Instant::now()));
            if ok {
                t.act = None;
            }
            ok
        })
    })
}

/// Drop the tab's click credit (fullscreen.rs: a leave, so the click that got the page there, or one
/// since, never buys a second entry).
pub fn clear_activation(app: &AppHandle, id: u32) {
    with(app, |i| i.tabs.iter_mut().filter(|t| t.id == id).for_each(|t| t.act = None));
}

/// Could this tab sleep, by what the tab list knows? Media and camera are asked later. Pure, so it has tests.
fn may_sleep(t: &Tab, active: Option<u32>, now: Instant, idle: Duration, pressure: bool) -> bool {
    // A local page never sleeps: the wake path takes web addresses only.
    let plain = !t.lazy && !t.asleep && !t.home && !t.hidden && !t.agent && !t.popup && !t.sealed && !t.frozen && !t.failed && !t.crashed && t.loaded && !t.url.is_empty() && t.file.is_none();
    plain && active != Some(t.id) && !t.touched && (pressure || now.saturating_duration_since(t.seen) >= idle)
}

/// Selftest: sleep rounds look only at tabs with this id or higher (0: all).
#[cfg(feature = "selftest")]
pub static SLEEP_MIN_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Selftest: runs after a tab said it is not busy and before the sleep takes the lock.
#[cfg(feature = "selftest")]
pub static SLEEP_GAP: Mutex<Option<Box<dyn Fn(u32) + Send>>> = Mutex::new(None);

/// One sleeping round: every background tab that has been idle `idle` (or any, under memory `pressure`)
/// and is not busy goes to sleep. Returns how many. Never call it on the main thread or under the
/// operation lock: it waits for WebKit. For each tab, WebKit is asked if media plays, and in the answer
/// (on the main thread) the last checks and the close run as ONE main-thread step (`sleep_step`): the
/// tab rules, the capture state and downloads (whose start is also handled on the main thread, so none
/// can slip in between) are looked at right before the view closes.
pub fn sleep_round(app: &AppHandle, idle: Duration, pressure: bool) -> usize {
    if crate::downloads::busy(app) {
        return 0;
    }
    // Selftest: only tabs made by the sleep lines (earlier groups leave idle tabs behind).
    #[cfg(feature = "selftest")]
    let min_id = SLEEP_MIN_ID.load(Ordering::SeqCst);
    #[cfg(not(feature = "selftest"))]
    let min_id = 0;
    let found: Vec<(u32, u32)> = with(app, |i| i.tabs.iter().filter(|t| t.id >= min_id && may_sleep(t, i.shown(t.id).then_some(t.id), Instant::now(), idle, pressure)).map(|t| (t.id, t.commits)).collect());
    let mut slept = 0;
    for (id, gen) in found {
        let Ok(w) = webview(app, id) else { continue };
        #[cfg(feature = "selftest")]
        if let Some(f) = SLEEP_GAP.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            f(id);
        }
        if sleep_try(app, &w, id, gen, idle, pressure) {
            slept += 1;
        }
    }
    slept
}

#[cfg(target_os = "macos")]
fn sleep_try(app: &AppHandle, w: &Webview, id: u32, gen: u32, idle: Duration, pressure: bool) -> bool {
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    let (app2, w2) = (app.clone(), w.clone());
    let sent = w.with_webview(move |pw| {
        crate::mac::busy(pw.inner(), move |busy| {
            if busy {
                let _ = tx.send(false);
                return;
            }
            let (app3, w3, tx3) = (app2.clone(), w2.clone(), tx.clone());
            // (On the main thread this runs at once. If not, it still runs on the main thread.)
            if w2.with_webview(move |pw| {
                let _ = tx3.send(sleep_step(&app3, &w3, pw.inner(), id, gen, idle, pressure));
            }).is_err() {
                let _ = tx.send(false);
            }
        })
    });
    sent.is_ok() && rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false)
}

/// Windows: the tab's view stays and WebView2 suspends its page (winview.rs `try_suspend`), after
/// the same last look as on the Mac (rules, downloads) on the main thread.
#[cfg(windows)]
fn sleep_try(app: &AppHandle, _: &Webview, id: u32, gen: u32, idle: Duration, pressure: bool) -> bool {
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    let app2 = app.clone();
    let sent = app.run_on_main_thread(move || {
        let same = with(&app2, |i| i.tabs.iter().any(|t| t.id == id && t.commits == gen && may_sleep(t, i.shown(t.id).then_some(t.id), Instant::now(), idle, pressure)));
        if !same || crate::downloads::busy(&app2) {
            let _ = tx.send(false);
            return;
        }
        crate::winview::try_suspend(&label(id), move |ok| drop(tx.send(ok)));
    });
    sent.is_ok() && rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn sleep_try(_: &AppHandle, _: &Webview, _: u32, _: u32, _: Duration, _: bool) -> bool {
    false
}

/// The last look and the close, in one step on the main thread. It never waits for the operation lock
/// (the main thread must not): if another tab operation holds it, the tab is skipped this round.
#[cfg(target_os = "macos")]
fn sleep_step(app: &AppHandle, w: &Webview, ptr: *mut std::ffi::c_void, id: u32, gen: u32, idle: Duration, pressure: bool) -> bool {
    let ops = &app.state::<Tabs>().inner().ops;
    let _op = match ops.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(_) => return false,
    };
    let same = with(app, |i| i.tabs.iter().any(|t| t.id == id && t.commits == gen && may_sleep(t, i.shown(t.id).then_some(t.id), Instant::now(), idle, pressure)));
    if !same || crate::downloads::busy(app) || !crate::mac::quiet(ptr) {
        return false;
    }
    // No saved list or address, no sleep: a wake would lose the history.
    let (Some(state), Some(url)) = (crate::mac::take_state(ptr), crate::mac::current_url(ptr)) else { return false };
    if close_view_now(&w, ptr).is_err() {
        return false;
    }
    crate::shield::forget(app, &label(id));
    with(app, |i| {
        i.tabs.iter_mut().find(|t| t.id == id).map(|t| {
            // The fallback if the list cannot be used: the committed address, as a saved session has it.
            let addr = saved_addr(t);
            t.target = addr;
            (t.lazy, t.asleep, t.loaded, t.touched, t.slept, t.slept_url, t.wake_fails) = (true, true, false, false, Some(state), Some(url), 0);
        })
    });
    push(app);
    true
}

/// Open the most recently closed tab again, as a new active tab. Pop and open happen
/// under one lock, and the entry goes back on the stack if the open fails.
/// Reopen the last closed tab (Cmd+Shift+T) in the front window. The closed stack is one for all windows.
pub fn reopen(app: &AppHandle) -> Result<u32, String> {
    reopen_in(app, crate::wins::key())
}

/// The same, in window `slot` (the chrome's own window).
pub fn reopen_in(app: &AppHandle, slot: impl Into<crate::ipc_guard::Caller>) -> Result<u32, String> {
    let _op = op_lock(app);
    let slot = live(slot)?;
    let (id, url, from) = with(app, |i| i.closed.pop()).ok_or("no closed tabs")?;
    let r = Url::parse(&url).map_err(|e| e.to_string()).and_then(|u| open_locked(app, u, None, reopen_chain(&from, id), None, slot));
    match &r {
        // Id 0: an entry from a restored session, which has no Home row of its own.
        Ok(_) => with(app, |i| i.recent.retain(|e| if id == 0 { e.url != url } else { e.id != id })),
        Err(_) => with(app, |i| i.closed.push((id, url, from))),
    }
    r
}

// A reopened tab's chain: the closed tab's own chain and the closed tab itself, so a seal on either
// (a sealed root tab, or a popup sealed after its opener closed) comes back with it. Id 0 is a
// restored session entry, which has no id of its own.
fn reopen_chain(from: &[u32], id: u32) -> Vec<u32> {
    let own = (id != 0 && !popup_control("reseal")).then_some(id);
    from.iter().copied().chain(own).collect()
}

/// Closed tabs for the home screen, newest first.
pub fn recent(app: &AppHandle) -> Vec<Recent> {
    with(app, |i| i.recent.clone())
}

/// Ali's recent tabs in tab `id`'s window, for the sidebar's agent prompt (claude.rs `recent_block`),
/// as (kind, title, address): the tab he used before ("previous", still open there), then the tabs
/// closed there lately ("closed", newest first), at most RECENT_MAX in all. Never `id` itself, a
/// hidden page, Home or a tab Iron sealed (filled a password in its family). Raw page strings: the
/// caller cleans them and leaves out blocked sites.
pub fn recent_in_window(app: &AppHandle, id: u32) -> Vec<(&'static str, String, String)> {
    with(app, |i| recent_of(i, id))
}

fn recent_of(i: &Inner, id: u32) -> Vec<(&'static str, String, String)> {
    let Some(slot) = i.win_of(id) else { return vec![] };
    let prev = i.win(slot).and_then(|w| w.prev).filter(|p| *p != id).and_then(|p| i.tabs.iter().find(|t| t.id == p && t.win == slot && !t.hidden && !t.home && !t.sealed && !i.sealed_ever.contains(&t.id)));
    let closed = i.recent.iter().filter(|r| r.win == slot && !i.sealed_ever.contains(&r.id)).map(|r| ("closed", r.title.clone(), r.url.clone()));
    prev.map(|t| ("previous", t.title.clone(), saved_addr(t))).into_iter().chain(closed).take(RECENT_MAX).collect()
}

/// Open one of the home screen's closed tabs again, as a new active tab. The address was
/// a web address when it was saved, and `open_locked` checks it again.
/// `slot`: the window it opens in (the chrome's own window).
pub fn reopen_recent(app: &AppHandle, id: u32, slot: impl Into<crate::ipc_guard::Caller>) -> Result<u32, String> {
    let _op = op_lock(app);
    let slot = live(slot)?;
    let (url, from) = with(app, |i| i.recent.iter().find(|e| e.id == id).map(|e| (e.url.clone(), e.from.clone()))).ok_or("that tab is no longer in the list")?;
    let opened = open_locked(app, Url::parse(&url).map_err(|e| e.to_string())?, None, reopen_chain(&from, id), None, slot)?;
    with(app, |i| {
        i.recent.retain(|e| e.id != id);
        i.closed.retain(|c| c.0 != id);
    });
    Ok(opened)
}

#[cfg(feature = "selftest")]
pub fn clear_closed(app: &AppHandle) {
    with(app, |i| i.closed.clear())
}

#[cfg(feature = "selftest")]
pub fn closed_len(app: &AppHandle) -> usize {
    with(app, |i| i.closed.len())
}

/// The front window's active tab (wins.rs KEY): "the tab Ali is using". Every gate reads this.
fn active(app: &AppHandle) -> Option<u32> {
    with(app, |i| i.key_active())
}

/// The tab the user is looking at: the front window's active tab.
pub fn active_id(app: &AppHandle) -> Option<u32> {
    active(app)
}

/// Window `slot`'s active tab.
pub fn active_in(app: &AppHandle, slot: u8) -> Option<u32> {
    with(app, |i| i.active_in(slot))
}

/// Is tab `id` the active tab of its own window (shown in some window)? (selftest)
#[cfg(feature = "selftest")]
pub fn shown(app: &AppHandle, id: u32) -> bool {
    with(app, |i| i.shown(id))
}

/// When tab `id` last got a gesture (a click or key while it was the front window's tab). Selftest.
#[cfg(feature = "selftest")]
pub fn act_of(app: &AppHandle, id: u32) -> Option<Instant> {
    with(app, |i| i.tabs.iter().find(|t| t.id == id).and_then(|t| t.act.map(|a| a.0)))
}

/// The window of tab `id` (hidden pages too).
pub fn win_of(app: &AppHandle, id: u32) -> Option<u8> {
    with(app, |i| i.win_of(id))
}

/// Is tab `id` in window `slot`? (Chrome commands act only on their own window's tabs.)
pub fn in_win(app: &AppHandle, id: u32, slot: u8) -> bool {
    win_of(app, id) == Some(slot)
}

/// wins.rs built window `slot`: its tab state, empty, with the default insets.
pub fn add_win(app: &AppHandle, slot: u8) {
    with(app, |i| {
        if i.win(slot).is_none() {
            i.wins.push(Win { slot, ..Win::default() });
        }
    });
}

/// wins.rs could not finish building window `slot`.
pub fn remove_win(app: &AppHandle, slot: u8) {
    with(app, |i| i.wins.retain(|w| w.slot != slot));
}

/// Window `slot` is closing (wins.rs `close`): its state goes first, so nothing opens there any more and
/// no close below picks a neighbour or opens Home there; then each of its tabs closes the normal way
/// (`close_locked`: Claude's job ends, Recently Closed fills). Hidden pages that live there close too.
pub fn close_win(app: &AppHandle, slot: u8) {
    let _op = op_lock(app);
    with(app, |i| i.wins.retain(|w| w.slot != slot));
    let ids: Vec<u32> = with(app, |i| i.tabs.iter().filter(|t| t.win == slot).map(|t| t.id).collect());
    for id in ids {
        if let Err(e) = close_locked(app, id) {
            eprintln!("tabs: closing window {slot}: tab {id} did not close ({e})");
        }
    }
    // A tab whose normal close failed must not stay in the list with the dead slot: the next window
    // built in that slot would adopt it. It is dropped (its view goes with the window anyway).
    let left: Vec<u32> = with(app, |i| i.tabs.iter().filter(|t| t.win == slot).map(|t| t.id).collect());
    for id in left {
        if let Some(w) = app.get_webview(&format!("tab-{id}")) {
            let _ = close_view(&w);
        }
        with(app, |i| i.tabs.retain(|t| t.id != id));
        eprintln!("tabs: closing window {slot}: tab {id} dropped");
    }
    push(app);
}

/// Close the active tab. The active tab is read under the operation lock.
pub fn close_active(app: &AppHandle) -> Result<(), String> {
    let _op = op_lock(app);
    close_locked(app, active(app).ok_or("no tab")?)
}

/// Run reload, back or forward on the active tab, read under the operation lock.
pub fn on_active(app: &AppHandle, f: fn(&AppHandle, u32) -> Result<(), String>) -> Result<(), String> {
    let _op = op_lock(app);
    f(app, active(app).ok_or("no tab")?)
}

/// Make the next (1) or previous (-1) tab active, wrapping around.
pub fn step(app: &AppHandle, delta: i32) -> Result<(), String> {
    let _op = op_lock(app);
    let s = snapshot_win(app, crate::wins::key());
    let n = s.tabs.len() as i32;
    let at = s.tabs.iter().position(|t| Some(t.id) == s.active).ok_or("no tabs")? as i32;
    show_only(app, s.tabs[(at + delta).rem_euclid(n) as usize].id)
}

/// Put tab `id` at place `index` of the tab strip (0 is the first; past the end means last). Hidden
/// pages are not in the strip and keep their own places. The session file follows the list order.
fn move_locked(app: &AppHandle, id: u32, index: usize) -> Result<(), String> {
    with(app, |i| {
        // Places count in the tab's own window's strip.
        let win = i.win_of(id).ok_or("no such tab")?;
        let shown: Vec<usize> = i.tabs.iter().enumerate().filter(|(_, t)| !t.hidden && t.win == win).map(|(n, _)| n).collect();
        let from = shown.iter().position(|&n| i.tabs[n].id == id).ok_or("no such tab")?;
        // Pinned and other tabs stay apart: a pinned tab moves only among the pinned, the rest only after them.
        let pins = shown.iter().filter(|&&n| i.tabs[n].pinned).count();
        let (lo, hi) = if qol2_control("noclamp") { (0, shown.len() - 1) } else if i.tabs[shown[from]].pinned { (0, pins - 1) } else { (pins, shown.len() - 1) };
        let dest = shown[index.clamp(lo, hi)];
        let tab = i.tabs.remove(shown[from]);
        i.tabs.insert(dest, tab);
        Ok::<(), String>(())
    })?;
    push(app);
    Ok(())
}

pub fn move_tab(app: &AppHandle, id: u32, index: usize) -> Result<(), String> {
    let _op = op_lock(app);
    move_locked(app, id, index)
}

/// Move the active tab one place left (-1) or right (1). The ends stay put (no wrap, like Chrome).
pub fn move_active(app: &AppHandle, delta: i32) -> Result<(), String> {
    let _op = op_lock(app);
    let s = snapshot_win(app, crate::wins::key());
    let at = s.tabs.iter().position(|t| Some(t.id) == s.active).ok_or("no tabs")?;
    let to = at as i32 + delta;
    if to < 0 || to >= s.tabs.len() as i32 {
        return Ok(());
    }
    move_locked(app, s.tabs[at].id, to as usize)
}

/// Selftest negative controls for the QoL C2 group (IRON_QOLC2_CONTROL=<name>): `nopinsort` pins a tab
/// without moving it, `nopinsave` leaves the pinned count out of the session, `nostate` makes a
/// duplicate without the back list, `closeself` lets Close Other Tabs close the kept tab too, `noclamp`
/// lets move_tab cross the pinned line, `closeleft` makes Close Tabs to the Right close the left side
/// (and the kept tab), `forgetclosed` and `forgetothers` empty Recently Closed after Close Tabs to the
/// Right and after Close Other Tabs, `sealslept` lets a sleeping sealed tab hand its list to a copy, `losepin` drops the pin when a Home tab opens a page.
#[cfg(feature = "selftest")]
pub fn qol2_control(name: &str) -> bool {
    std::env::var("IRON_QOLC2_CONTROL").is_ok_and(|v| v == name)
}
#[cfg(not(feature = "selftest"))]
pub fn qol2_control(_: &str) -> bool {
    false
}

/// Pin or unpin tab `id`. A pinned tab goes to the end of the pinned group (the front of the strip),
/// an unpinned one to the start of the others, like Chrome.
pub fn set_pinned(app: &AppHandle, id: u32, on: bool) -> Result<(), String> {
    let _op = op_lock(app);
    with(app, |i| {
        let at = i.tabs.iter().position(|t| t.id == id && !t.hidden).ok_or("no such tab")?;
        let mut tab = i.tabs.remove(at);
        tab.pinned = on;
        let win = tab.win;
        let to = if qol2_control("nopinsort") { at } else { first_unpinned(&i.tabs, win) };
        i.tabs.insert(to, tab);
        Ok::<(), String>(())
    })?;
    push(app);
    Ok(())
}

/// WebKit's saved back and forward list and address of a live tab (on the main thread, as sleep does).
#[cfg(target_os = "macos")]
fn live_state(app: &AppHandle, id: u32) -> Option<(Vec<u8>, String)> {
    let (tx, rx) = std::sync::mpsc::channel();
    webview(app, id).ok()?.with_webview(move |pw| {
        let _ = tx.send(crate::mac::take_state(pw.inner()).zip(crate::mac::current_url(pw.inner())));
    }).ok()?;
    rx.recv_timeout(Duration::from_secs(2)).ok().flatten()
}

#[cfg(not(target_os = "macos"))]
fn live_state(_: &AppHandle, _: u32) -> Option<(Vec<u8>, String)> {
    None
}

/// Duplicate tab `id`: a new active tab right after it (after the pinned ones if it is pinned) with the
/// same back and forward list, when WebKit gives one. The copy is built like a woken sleeping tab
/// (`materialize`): the saved list goes into a blank view and WebKit loads the page once. A tab Iron
/// cannot read the list of (not loaded yet, failed, or a page that Iron filled a password in, whose
/// list would carry form text) is copied as its address only.
pub fn duplicate(app: &AppHandle, id: u32) -> Result<u32, String> {
    let _op = op_lock(app);
    if with(app, |i| i.tabs.iter().filter(|t| !t.lazy).count() >= max_tabs()) {
        return Err(TOO_MANY.into());
    }
    let src = with(app, |i| i.tabs.iter().find(|t| t.id == id && !t.hidden && t.file.is_none()).cloned()).ok_or("no such tab")?;
    let addr = saved_addr(&src);
    // A sealed tab (a password was filled) never hands its list on, awake or asleep (`sealslept`: only a live one is checked).
    let state = if src.home || qol2_control("nostate") || (src.sealed && !qol2_control("sealslept")) {
        None
    } else if src.slept.is_some() {
        src.slept.clone().zip(src.slept_url.clone())
    } else if !src.lazy && src.loaded && !src.failed && !src.crashed && !src.sealed {
        live_state(app, id)
    } else {
        None
    };
    let new = with(app, |i| {
        let at = i.tabs.iter().position(|t| t.id == id)?;
        let url = Url::parse(&addr).ok();
        let nid = match &url {
            Some(u) => reserve(i, u, Some(id), vec![], false),
            None => {
                i.next += 1;
                i.tabs.push(Tab::blank(i.next));
                i.next
            }
        };
        let mut tab = i.tabs.pop()?;
        if src.home {
            tab = Tab::home(nid);
        } else {
            tab.title = src.title.clone();
            tab.url = addr.clone();
            tab.zoom = src.zoom;
            tab.lazy = true;
            if let Some((bytes, expect)) = state {
                (tab.asleep, tab.slept, tab.slept_url) = (true, Some(bytes), Some(expect));
            }
        }
        tab.win = src.win;
        let to = if src.pinned { first_unpinned(&i.tabs, src.win) } else { at + 1 };
        i.tabs.insert(to, tab);
        Some(nid)
    });
    let nid = new.ok_or("that tab changed, try again")?;
    if let Err(e) = show_only(app, nid) {
        if let Some(w) = app.get_webview(&label(nid)) {
            let _ = close_view(&w);
            crate::shield::forget(app, &label(nid));
        }
        with(app, |i| i.tabs.retain(|t| t.id != nid));
        push(app);
        return Err(e);
    }
    Ok(nid)
}

/// Close every tab of the strip that is not pinned and not `id`, or with `right`, every unpinned tab
/// after it. The kept tab becomes the active one first, so no close picks another tab to show. Each
/// close is the normal one (`close_locked`), so Recently Closed and Home fill as for any close.
/// Hidden pages stay.
pub fn close_many(app: &AppHandle, id: u32, right: bool) -> Result<usize, String> {
    let _op = op_lock(app);
    // Only the tab's own window's strip.
    let shown: Vec<(u32, bool)> = with(app, |i| {
        let win = i.win_of(id);
        i.tabs.iter().filter(|t| !t.hidden && Some(t.win) == win).map(|t| (t.id, t.pinned)).collect()
    });
    let at = shown.iter().position(|t| t.0 == id).ok_or("no such tab")?;
    show_only(app, id)?;
    let victims: Vec<u32> = shown.iter().enumerate().filter(|(n, t)| !t.1 && if right { (*n > at) != qol2_control("closeleft") } else { t.0 != id || qol2_control("closeself") }).map(|(_, t)| t.0).collect();
    for v in &victims {
        close_locked(app, *v)?;
    }
    if qol2_control(if right { "forgetclosed" } else { "forgetothers" }) {
        with(app, |i| (i.closed.clear(), i.recent.clear()));
    }
    Ok(victims.len())
}

/// Reload every tab that has a page (placeholders and sleeping tabs load when shown; Home has no page).
pub fn reload_all(app: &AppHandle) -> Result<(), String> {
    let _op = op_lock(app);
    let ids: Vec<u32> = with(app, |i| i.tabs.iter().filter(|t| !t.hidden && !t.lazy && !t.home).map(|t| t.id).collect());
    for id in ids {
        // One tab that cannot reload (a refused address) must not stop the rest.
        let _ = reload_with(app, id, false);
    }
    Ok(())
}

/// Make tab number `n` (0 is the first) active. `None` means the last tab.
pub fn nth(app: &AppHandle, n: Option<usize>) -> Result<(), String> {
    let _op = op_lock(app);
    let s = snapshot_win(app, crate::wins::key());
    let t = match n {
        Some(n) => s.tabs.get(n),
        None => s.tabs.last(),
    };
    show_only(app, t.ok_or("no such tab")?.id)
}

/// A hint older than this is ignored (a failed navigation can leave one behind).
const HINT_SECS: u64 = 30;

/// Note how tab `id`'s next commit was asked for (see `Tab::hint`).
pub fn set_hint(app: &AppHandle, id: u32, kind: &'static str) {
    update(app, &label(id), |t| t.hint = Some((kind, Instant::now())));
}

/// Navigate tab `id` from the chrome's address bar (Ali's own). The visit counts as typed.
pub fn navigate(app: &AppHandle, id: u32, url: Url) -> Result<(), String> {
    navigate_as(app, id, url, "typed")
}

/// Same, for a load Ali started from the chrome that is not typing: `kind` is "link" or "bookmark".
/// Anything else counts as typed (the address bar).
pub fn navigate_as(app: &AppHandle, id: u32, url: Url, kind: &str) -> Result<(), String> {
    let kind = match kind {
        "link" => "link",
        "bookmark" => "bookmark",
        _ => "typed",
    };
    set_hint(app, id, kind);
    navigate_tab(app, id, url, true)
}

/// Navigate tab `id`: Ali's address bar (`ali`) or Claude's `agent_navigate`. In a tab Iron blocks
/// for Claude (fix round 3, `channel::blocked`), only Ali's load is Iron's own recorded load, whose
/// commit ends the block (Claude's navigation never does).
fn navigate_tab(app: &AppHandle, id: u32, url: Url, ali: bool) -> Result<(), String> {
    check_target(app, &url)?;
    if url.as_str().len() > MAX_URL {
        return Err("address too long".into());
    }
    if with(app, |i| i.tabs.iter().any(|t| t.id == id && t.home)) {
        return leave_home(app, id, url);
    }
    let w = webview(app, id)?;
    update(app, &label(id), |t| t.target = url.as_str().to_string());
    let watch = Watch::start(app, id);
    #[cfg(target_os = "macos")]
    let url = match crate::mac::channel::blocked(&label(id)).filter(|_| ali) {
        Some(_) => {
            let l = label(id);
            w.with_webview(move |pw| crate::mac::channel::ali_load(&l, pw.inner(), url)).map_err(|e| e.to_string())?;
            None
        }
        None => Some(url),
    };
    #[cfg(not(target_os = "macos"))]
    let url = Some((url, ali).0);
    if let Some(url) = url {
        w.navigate(url).map_err(|e| e.to_string())?;
    }
    watch.run(app, id);
    Ok(())
}

// A home tab gets its page: it becomes a restored placeholder, and the usual wake-up builds
// the webview. On an error it is a home tab again.
fn leave_home(app: &AppHandle, id: u32, url: Url) -> Result<(), String> {
    let _op = op_lock(app);
    // The whole tab is replaced below, so a pin must be carried over by hand (a lost pin would break
    // "pinned tabs come first").
    let pinned = with(app, |i| i.tabs.iter().any(|t| t.id == id && t.pinned));
    let woke = with(app, |i| {
        i.tabs.iter_mut().find(|t| t.id == id && t.home).map(|t| *t = Tab { target: url.as_str().to_string(), lazy: true, pinned: pinned && !qol2_control("losepin"), hint: t.hint, ..Tab::blank(id) }).is_some()
    });
    if !woke {
        return Err("that tab changed, try again".into());
    }
    // The tab Ali looks at in that window stays shown.
    let shown = with(app, |i| i.active_in(i.win_of(id).unwrap_or(0))).unwrap_or(id);
    if let Err(e) = materialize(app, id).and_then(|()| show_only(app, shown)) {
        if let Some(w) = app.get_webview(&label(id)) {
            let _ = close_view(&w);
            crate::shield::forget(app, &label(id));
        }
        with(app, |i| i.tabs.iter_mut().find(|t| t.id == id).map(|t| *t = Tab { pinned, ..Tab::home(id) }));
        push(app);
        return Err(e);
    }
    Ok(())
}

pub fn back(app: &AppHandle, id: u32) -> Result<(), String> {
    let w = webview(app, id)?;
    set_hint(app, id, "back_forward");
    history(&w, false)
}

pub fn forward(app: &AppHandle, id: u32) -> Result<(), String> {
    let w = webview(app, id)?;
    set_hint(app, id, "back_forward");
    history(&w, true)
}

#[cfg(target_os = "macos")]
fn history(w: &Webview, forward: bool) -> Result<(), String> {
    w.with_webview(move |pw| crate::mac::history(pw.inner(), forward)).map_err(|e| e.to_string())
}

/// Windows: WebView2's own GoBack and GoForward.
#[cfg(windows)]
fn history(w: &Webview, forward: bool) -> Result<(), String> {
    crate::winview::history(w, forward)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn history(w: &Webview, forward: bool) -> Result<(), String> {
    w.eval(if forward { "history.forward()" } else { "history.back()" }).map_err(|e| e.to_string())
}

/// Reload the page. After a failed load (or before any page committed) there is nothing
/// to reload, so this is Retry: load the address we last asked for again.
/// Brave's zoom steps.
const ZOOMS: [f64; 15] = [0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];

/// The next zoom step up (`dir` 1), down (-1), or back to 100% (0).
fn next_zoom(now: f64, dir: i32) -> f64 {
    match dir {
        1 => ZOOMS.iter().copied().find(|&z| z > now + 0.001).unwrap_or(ZOOMS[ZOOMS.len() - 1]),
        -1 => ZOOMS.iter().rev().copied().find(|&z| z < now - 0.001).unwrap_or(ZOOMS[0]),
        _ => 1.0,
    }
}

fn zoom(app: &AppHandle, id: u32, dir: i32) -> Result<(), String> {
    let w = webview(app, id)?;
    let z = next_zoom(with(app, |i| i.tabs.iter().find(|t| t.id == id).map_or(1.0, |t| t.zoom)), dir);
    w.set_zoom(z).map_err(|e| e.to_string())?;
    let url = with(app, |i| i.tabs.iter_mut().filter(|t| t.id == id).map(|t| { t.zoom = z; t.url.clone() }).next());
    if let Some(url) = url {
        crate::sitezoom::save(app, &url, z);
    }
    push(app);
    Ok(())
}

/// A page committed: show the saved zoom of its site (100% for none, Home and files).
fn apply_site_zoom(wv: &Webview, url: &str) {
    let app = wv.app_handle();
    let Some(id) = wv.label().strip_prefix("tab-").and_then(|s| s.parse::<u32>().ok()) else { return };
    let z = crate::sitezoom::level_for(app, url);
    if with(app, |i| i.tabs.iter().find(|t| t.id == id).is_some_and(|t| (t.zoom - z).abs() > 0.001)) && wv.set_zoom(z).is_ok() {
        with(app, |i| i.tabs.iter_mut().filter(|t| t.id == id).for_each(|t| t.zoom = z));
    }
}

pub fn zoom_in(app: &AppHandle, id: u32) -> Result<(), String> {
    zoom(app, id, 1)
}
pub fn zoom_out(app: &AppHandle, id: u32) -> Result<(), String> {
    zoom(app, id, -1)
}
pub fn zoom_reset(app: &AppHandle, id: u32) -> Result<(), String> {
    zoom(app, id, 0)
}

/// The tab's WebContent process died (the hook in main.rs). Mark the tab failed so its page is
/// hidden and the chrome shows "This page stopped". Runs on the main thread: no waiting here.
pub fn crashed(app: &AppHandle, label: &str) {
    let Some(id) = label.strip_prefix("tab-").and_then(|s| s.parse::<u32>().ok()) else { return };
    let seen = with(app, |i| {
        i.tabs.iter_mut().find(|t| t.id == id && !t.hidden).map(|t| {
            t.failed = true;
            t.crashed = true;
        })
    });
    if seen.is_some() {
        push(app);
        let app = app.clone();
        std::thread::spawn(move || sync_visibility(&app)); // hides the dead view
    }
}

/// The active tab's view, if it shows a page (not home, not a failed or placeholder tab).
fn page_view(app: &AppHandle) -> Result<Webview, String> {
    page_view_in(app, crate::wins::key().into())
}

/// The same for window `c`'s active tab (the find bar acts on its own window's page). The window is
/// checked to be the build `c` saw in the same read of the tab list that picks the tab, so a window
/// closed and rebuilt in the slot meanwhile gives "no page", never the new window's page.
fn page_view_in(app: &AppHandle, c: crate::ipc_guard::Caller) -> Result<Webview, String> {
    let id = with(app, |i| {
        let id = i.active_in(c.slot).filter(|_| crate::ipc_guard::current(c))?;
        i.tabs.iter().any(|t| t.id == id && !t.home && !t.lazy && !t.failed && !t.hidden).then_some(id)
    })
    .ok_or("no page")?;
    webview(app, id)
}

/// Window `c`'s active tab, if `c` is still the window open in its slot (one read of the tab list).
pub fn active_of(app: &AppHandle, c: crate::ipc_guard::Caller) -> Option<u32> {
    with(app, |i| i.active_in(c.slot).filter(|_| crate::ipc_guard::current(c)))
}

/// The answer to a find: a match was found, which one the page is on (1 based, 0 if unknown) and how
/// many there are (0 if not counted). The count is a small script in Iron's private world (mac.rs).
#[derive(Clone, Copy, Default, serde::Serialize)]
pub struct FindOut {
    pub found: bool,
    pub index: u32,
    pub total: u32,
}

/// Find `text` in the active page (WKWebView's own search). Ok(true) if found.
/// Empty text clears the highlight. `backwards` searches up from the current match. (Selftest; the
/// find bar and the menu name their window through `find_counted`.)
#[cfg(feature = "selftest")]
pub fn find(app: &AppHandle, text: &str, backwards: bool) -> Result<bool, String> {
    find_counted(app, crate::wins::key().into(), text, backwards, false).map(|o| o.found)
}

/// `find`, and with `count` the match number and the total ("3 of 12" in the find bar).
#[cfg(target_os = "macos")]
/// In window `slot` (the find bar's own window; the menu's Find Next uses the front window).
pub fn find_counted(app: &AppHandle, c: crate::ipc_guard::Caller, text: &str, backwards: bool, count: bool) -> Result<FindOut, String> {
    let text = cap(text, MAX_FIND);
    if !text.is_empty() {
        *LAST_FIND.lock().unwrap_or_else(|e| e.into_inner()) = text.clone();
    }
    let w = page_view_in(app, c)?;
    let (tx, rx) = std::sync::mpsc::channel();
    w.with_webview(move |pw| crate::mac::find(pw.inner(), &text, backwards, count, move |found, index, total| {
        let _ = tx.send(FindOut { found, index, total });
    })).map_err(|e| e.to_string())?;
    rx.recv_timeout(Duration::from_secs(3)).map_err(|_| "find timed out".to_string())
}

/// Windows: WebView2's own find (winview.rs), with its count.
#[cfg(windows)]
pub fn find_counted(app: &AppHandle, c: crate::ipc_guard::Caller, text: &str, backwards: bool, _count: bool) -> Result<FindOut, String> {
    let text = cap(text, MAX_FIND);
    if !text.is_empty() {
        *LAST_FIND.lock().unwrap_or_else(|e| e.into_inner()) = text.clone();
    }
    let w = page_view_in(app, c)?;
    let (tx, rx) = std::sync::mpsc::channel();
    let empty = text.is_empty();
    crate::winview::find(&w, text, backwards, move |found, index, total| {
        let _ = tx.send(FindOut { found, index, total });
    })?;
    let mut out = rx.recv_timeout(Duration::from_secs(3)).map_err(|_| "find timed out".to_string())?;
    // WebView2 counts the matches a moment after a new find starts: look again a few times.
    for _ in 0..6 {
        if empty || out.total > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(80));
        let (tx, rx) = std::sync::mpsc::channel();
        crate::winview::find_status(&w, move |found, index, total| {
            let _ = tx.send(FindOut { found, index, total });
        })?;
        out = rx.recv_timeout(Duration::from_secs(3)).map_err(|_| "find timed out".to_string())?;
    }
    Ok(out)
}

/// The shown page's selected text as one line, at most MAX_FIND characters (Cmd+E). It becomes the
/// text of the next find. Empty if nothing is selected.
#[cfg(target_os = "macos")]
pub fn selection_text(app: &AppHandle) -> Result<String, String> {
    let w = page_view(app)?;
    let (tx, rx) = std::sync::mpsc::channel();
    w.with_webview(move |pw| crate::mac::selection(pw.inner(), move |s| {
        let _ = tx.send(s);
    })).map_err(|e| e.to_string())?;
    let raw = rx.recv_timeout(Duration::from_secs(3)).map_err(|_| "selection timed out".to_string())?;
    let t = cap(&raw.split_whitespace().collect::<Vec<_>>().join(" "), MAX_FIND);
    if !t.is_empty() {
        *LAST_FIND.lock().unwrap_or_else(|e| e.into_inner()) = t.clone();
    }
    Ok(t)
}

#[cfg(windows)]
pub fn selection_text(app: &AppHandle) -> Result<String, String> {
    let w = page_view(app)?;
    let (tx, rx) = std::sync::mpsc::channel();
    crate::winview::selection(&w, move |s| {
        let _ = tx.send(s);
    })?;
    let raw = rx.recv_timeout(Duration::from_secs(3)).map_err(|_| "selection timed out".to_string())?;
    let t = cap(&raw.split_whitespace().collect::<Vec<_>>().join(" "), MAX_FIND);
    if !t.is_empty() {
        *LAST_FIND.lock().unwrap_or_else(|e| e.into_inner()) = t.clone();
    }
    Ok(t)
}

const MAX_FIND: usize = 200;
/// The last text searched, for Find Next and Find Previous.
static LAST_FIND: Mutex<String> = Mutex::new(String::new());

pub fn last_find() -> String {
    LAST_FIND.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Close the find bar's search: clear the highlight and give the keyboard back to the page.
/// The find bar of window `slot` closed: its page's highlight goes.
pub fn find_close(app: &AppHandle, c: crate::ipc_guard::Caller) -> Result<(), String> {
    let _ = find_counted(app, c, "", false, false);
    // The chrome held the keyboard (the bar's field): the page takes it back (front window only, so a
    // background window never takes the keyboard).
    if let Some(id) = active_of(app, c) {
        focus_page(app, id);
    }
    Ok(())
}

/// Give the keyboard to tab `id`'s page, if it is the one on screen.
pub fn focus_page(app: &AppHandle, id: u32) {
    if active(app) == Some(id) {
        if let Ok(w) = webview(app, id) {
            let _ = w.set_focus();
        }
    }
}

/// Print the active page: the system print sheet, which also saves as PDF.
#[cfg(target_os = "macos")]
pub fn print(app: &AppHandle) -> Result<(), String> {
    let w = page_view(app)?;
    w.with_webview(|pw| crate::mac::print(pw.inner())).map_err(|e| e.to_string())
}

#[cfg(windows)]
pub fn print(app: &AppHandle) -> Result<(), String> {
    let w = page_view(app)?;
    crate::winview::print(&w)
}

/// The shown page's view, title and committed address.
#[cfg(target_os = "macos")]
fn shown_page(app: &AppHandle) -> Result<(Webview, String, String), String> {
    let w = page_view(app)?;
    let id = active(app).ok_or("no page")?;
    let (title, url) = with(app, |i| i.tabs.iter().find(|t| t.id == id).map(|t| (t.title.clone(), t.url.clone()))).ok_or("no page")?;
    Ok((w, title, url))
}

/// File > Save Page As: the shown page as a web archive, saved where Ali picks (mac/pagetools.rs).
#[cfg(target_os = "macos")]
pub fn save_page(app: &AppHandle) -> Result<(), String> {
    let (w, title, _) = shown_page(app)?;
    w.with_webview(move |pw| crate::mac::pagetools::save_page(pw.inner(), title)).map_err(|e| e.to_string())
}

/// View > Developer Tools: set the switch and every shown tab's view (hidden pages never).
#[cfg(target_os = "macos")]
pub fn set_inspector(app: &AppHandle, on: bool) {
    crate::mac::devtools::set_switch(on);
    let ids: Vec<u32> = with(app, |i| i.tabs.iter().filter(|t| !t.hidden && !t.lazy && !t.home).map(|t| t.id).collect());
    for w in ids.into_iter().filter_map(|id| app.get_webview(&label(id))) {
        let _ = w.with_webview(move |pw| crate::mac::devtools::set_inspectable(pw.inner(), on));
    }
}

/// View > View Page Source (Cmd+Alt+U, and the page menu): read the shown page's DOM as text (in Iron's
/// own world), then open it in a new tab right after the page as escaped text (`open_source`).
#[cfg(target_os = "macos")]
pub fn view_source(app: &AppHandle) -> Result<(), String> {
    let (w, _, url) = shown_page(app)?;
    let opener = active(app).ok_or("no page")?;
    let before = commits(app, opener).ok_or("no page")?;
    let app = app.clone();
    w.with_webview(move |pw| {
        crate::mac::devtools::read_source(pw.inner() as usize, move |text| {
            let Some(text) = text else { return eprintln!("view source: the page gave no text") };
            // Off the main thread: opening a tab takes the operation lock.
            std::thread::spawn(move || {
                if let Err(e) = open_source(&app, opener, before, &url, &text) {
                    eprintln!("view source: {e}");
                }
            });
        });
    })
    .map_err(|e| e.to_string())
}

/// A new tab right after `opener` showing `text` as plain escaped text (`devtools::source_page`). The view
/// starts on about:blank and gets the page as a string with no base address (like `open_file`), so it is
/// no site's origin and has no capability, so no IPC. Reload shows a blank page (shortcut: the text is not kept).
#[cfg(target_os = "macos")]
pub fn open_source(app: &AppHandle, opener: u32, seen: u32, url: &str, text: &str) -> Result<u32, String> {
    open_text_tab(app, opener, seen, crate::mac::devtools::source_page(url, text))
}

/// The tab behind `open_source` and `open_reader`: a new tab right after `opener` showing `page` (Iron's own html).
#[cfg(target_os = "macos")]
fn open_text_tab(app: &AppHandle, opener: u32, seen: u32, page: String) -> Result<u32, String> {
    let blank = Url::parse("about:blank").map_err(|e| e.to_string())?;
    let _op = op_lock(app);
    if with(app, |i| i.tabs.iter().filter(|t| !t.lazy).count() >= max_tabs()) {
        return Err(TOO_MANY.into());
    }
    // The page must still be the one that was read: shown, and not committed again since.
    if active(app) != Some(opener) || commits(app, opener) != Some(seen) {
        return Err("the page changed before its source could be shown".into());
    }
    let id = with(app, |i| i.tabs.iter().any(|t| t.id == opener).then(|| reserve_after(i, &blank, opener, false))).ok_or("the page is gone")?;
    if let Err(e) = build(app, id, blank, None, None) {
        with(app, |i| i.tabs.retain(|t| t.id != id));
        push(app);
        return Err(e);
    }
    show_only(app, id)?;
    let w = webview(app, id)?;
    let end = Instant::now() + Duration::from_secs(2);
    while loading(&w) == Some(true) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    let watch = Watch::start(app, id);
    w.with_webview(move |pw| crate::mac::devtools::load_text(pw.inner(), &page)).map_err(|e| e.to_string())?;
    watch.run(app, id);
    Ok(id)
}

/// What Ali is told when there is nothing to read.
const NO_ARTICLE: &str = "This page has no article to read.";

/// A short message for Ali (the app's own alert, the same one Inspect uses). Off the main thread.
#[cfg(target_os = "macos")]
fn reader_notice(app: &AppHandle, text: &'static str) {
    let app = app.clone();
    std::thread::spawn(move || {
        let _ = crate::mac::cookies::alert(&app, "Reader", text, &[]);
    });
}

/// View > Reader (`want` None) and the address bar button (`want` the tab the button was drawn for): from a page, read it and
/// open the reader view in a new tab right after it; from a reader view, go back to the page. The tab, its address and
/// its commit count are taken in one look at the list; a `want` that is no longer the shown tab does nothing.
#[cfg(target_os = "macos")]
pub fn reader_toggle(app: &AppHandle, want: Option<u32>) -> Result<(), String> {
    let (opener, is_reader, url, before) = with(app, |i| {
        let a = i.key_active()?;
        let t = i.tabs.iter().find(|t| t.id == a && want.is_none_or(|w| w == a) && !t.home && !t.lazy && !t.failed && !t.hidden)?;
        Some((a, t.reader == 2, t.url.clone(), t.commits))
    })
    .ok_or("no page")?;
    if is_reader {
        reader_leave(app, Some(opener));
        return Ok(());
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("no page".into());
    }
    let w = webview(app, opener)?;
    let app = app.clone();
    w.with_webview(move |pw| {
        crate::mac::devtools::read_with(pw.inner() as usize, crate::reader::EXTRACT_JS, move |json| {
            let Some(json) = json else { return reader_notice(&app, NO_ARTICLE) };
            // Off the main thread: opening a tab takes the operation lock.
            std::thread::spawn(move || {
                if let Err(e) = open_reader(&app, opener, before, &url, &json) {
                    eprintln!("reader: {e}");
                    if e == NO_ARTICLE {
                        reader_notice(&app, NO_ARTICLE);
                    }
                }
            });
        });
    })
    .map_err(|e| e.to_string())
}

/// The reader view (`reader::reader_page`) as a new tab after `opener`: the page itself is not touched, Back is not needed
/// (leaving closes this tab and shows the page again). Same safety as the source tab: about:blank, no base address, no IPC.
#[cfg(target_os = "macos")]
pub fn open_reader(app: &AppHandle, opener: u32, seen: u32, url: &str, json: &str) -> Result<u32, String> {
    let page = crate::reader::reader_page(json, url).ok_or(NO_ARTICLE)?;
    let id = open_text_tab(app, opener, seen, page)?;
    with(app, |i| i.tabs.iter_mut().find(|t| t.id == id).map(|t| (t.reader, t.reader_of) = (2, opener)));
    push(app);
    Ok(id)
}

/// Leave the reader view: close it and show the page it came from (if it is still there). `only`: the tab it must be
/// (None: the shown one). False if that tab is no reader view. Safe on the main thread (the work runs on another one).
#[cfg(target_os = "macos")]
pub fn reader_leave(app: &AppHandle, only: Option<u32>) -> bool {
    let Some((id, of)) = with(app, |i| i.key_active().and_then(|a| i.tabs.iter().find(|t| t.id == a && t.reader == 2 && only.is_none_or(|o| o == a)).map(|t| (t.id, t.reader_of)))) else { return false };
    let app = app.clone();
    std::thread::spawn(move || {
        let _op = op_lock(&app);
        // A link may have committed since (the tab then shows a site, not the reader): leave it alone.
        if !with(&app, |i| i.tabs.iter().any(|t| t.id == id && t.reader == 2)) {
            return;
        }
        if let Err(e) = close_locked(&app, id) {
            return eprintln!("reader: {e}");
        }
        if with(&app, |i| i.tabs.iter().any(|t| t.id == of && !t.lazy)) {
            let _ = show_only(&app, of);
        }
    });
    true
}

/// Esc in a reader view (mac.rs monitor). True if the shown tab is one (the key is swallowed). If a link is still loading in it,
/// Esc stops that load and the reader stays; else it leaves. Decided off the main thread.
#[cfg(target_os = "macos")]
pub fn reader_esc(app: &AppHandle) -> bool {
    let Some(id) = with(app, |i| i.key_active().filter(|a| i.tabs.iter().any(|t| t.id == *a && t.reader == 2))) else { return false };
    let app = app.clone();
    std::thread::spawn(move || {
        if webview(&app, id).ok().and_then(|w| loading(&w)) == Some(true) {
            let _ = stop(&app, id);
        } else {
            reader_leave(&app, Some(id));
        }
    });
    true
}

/// View > Picture in Picture and the page menu's item: the video under the click (page menu), else the shown page's
/// playing (or largest) video goes to Picture in Picture, or back if it is out. The word the script answers is only logged.
#[cfg(target_os = "macos")]
pub fn picture_in_picture(app: &AppHandle, at: Option<(f64, f64)>) -> Result<(), String> {
    let (w, _, _) = shown_page(app)?;
    w.with_webview(move |pw| crate::mac::devtools::pip(pw.inner() as usize, at, |word| eprintln!("picture in picture: {word}"))).map_err(|e| e.to_string())
}
#[cfg(not(target_os = "macos"))]
pub fn view_source(_: &AppHandle) -> Result<(), String> {
    Err("Not available on Windows yet.".into())
}
#[cfg(not(target_os = "macos"))]
pub fn reader_toggle(_: &AppHandle, _: Option<u32>) -> Result<(), String> {
    Err("Not available on Windows yet.".into())
}
#[cfg(not(target_os = "macos"))]
pub fn picture_in_picture(_: &AppHandle, _: Option<(f64, f64)>) -> Result<(), String> {
    Err("Not available on Windows yet.".into())
}

/// File > Take Screenshot: the visible page as a PNG, saved where Ali picks.
#[cfg(target_os = "macos")]
pub fn page_screenshot(app: &AppHandle) -> Result<(), String> {
    let (w, title, _) = shown_page(app)?;
    w.with_webview(move |pw| crate::mac::pagetools::screenshot(pw.inner(), title)).map_err(|e| e.to_string())
}

/// File > Share: the system share picker for the shown web page: its address and title only.
#[cfg(target_os = "macos")]
pub fn share_page(app: &AppHandle) -> Result<(), String> {
    let (w, title, url) = shown_page(app)?;
    if !Url::parse(&url).is_ok_and(|u| matches!(u.scheme(), "http" | "https")) {
        return Err("Share needs a web page.".into());
    }
    w.with_webview(move |pw| crate::mac::pagetools::share(pw.inner(), &url, &title)).map_err(|e| e.to_string())
}

#[cfg(not(target_os = "macos"))]
pub fn save_page(_: &AppHandle) -> Result<(), String> {
    Err("Not available on Windows yet.".into())
}
#[cfg(not(target_os = "macos"))]
pub fn page_screenshot(_: &AppHandle) -> Result<(), String> {
    Err("Not available on Windows yet.".into())
}
#[cfg(not(target_os = "macos"))]
pub fn share_page(_: &AppHandle) -> Result<(), String> {
    Err("Not available on Windows yet.".into())
}

pub fn reload(app: &AppHandle, id: u32) -> Result<(), String> {
    reload_with(app, id, false)
}

/// Cmd+Shift+R: reload skipping the cache. A failed, file or home tab reloads as for Reload.
pub fn reload_hard(app: &AppHandle, id: u32) -> Result<(), String> {
    reload_with(app, id, true)
}

/// Stop the load of tab `id` (Cmd+. and the stop button). The page stays as far as it got; the
/// load's watch is cancelled so the tab is not marked failed.
pub fn stop(app: &AppHandle, id: u32) -> Result<(), String> {
    // WebKit sends no "Finished" for a stopped load, so mark it done here.
    with(app, |i| i.tabs.iter_mut().filter(|t| t.id == id).for_each(|t| (t.watches, t.loaded) = (t.watches + 1, true)));
    if !crate::links::control("nostop") {
        stop_loading(app, id);
    }
    push(app);
    Ok(())
}

/// Selftest: how many navigation requests tab `id` has passed through `on_navigation`.
#[cfg(feature = "selftest")]
pub fn nav_requests(app: &AppHandle, id: u32) -> u32 {
    with(app, |i| i.tabs.iter().find(|t| t.id == id).map_or(0, |t| t.requests as u32))
}

fn reload_with(app: &AppHandle, id: u32, hard: bool) -> Result<(), String> {
    let w = webview(app, id)?;
    set_hint(app, id, "reload");
    let retry = with(app, |i| i.tabs.iter().find(|t| t.id == id).filter(|t| t.failed || t.url.is_empty()).map(|t| if t.crashed && !t.url.is_empty() { t.url.clone() } else { t.target.clone() }));
    // A local page (the tab has not committed a web page since it was handed over) always reloads
    // through `load_file`, failed or not, so the file checks run again. Never `navigate` or WebKit's
    // reload. Selftest control "plainreload": the old way (WebKit's reload unless the tab failed).
    let file = with(app, |i| i.tabs.iter().find(|t| t.id == id).and_then(|t| t.file.clone()));
    #[cfg(feature = "selftest")]
    let file = file.filter(|_| !crate::links::control("plainreload") || retry.is_some());
    if let Some(path) = &file {
        return load_file(app, id, path);
    }
    let watch = Watch::start(app, id);
    match retry {
        Some(target) => {
            let url = Url::parse(&target).map_err(|e| e.to_string())?;
            check_target(app, &url)?;
            w.navigate(url)
        }
        #[cfg(target_os = "macos")]
        None if hard && !crate::links::control("softreload") => w.with_webview(|pw| crate::mac::reload_from_origin(pw.inner())),
        None => w.reload(),
    }
    .map_err(|e| e.to_string())?;
    watch.run(app, id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{cap, push_closed, push_recent, tab_may_load, Recent, CLOSED_MAX, RECENT_MAX};
    use tauri::Url;

    #[test]
    fn bookmark_tabs_go_right_after_the_active_tab_or_its_pinned_group() {
        use super::{after_target, Tab};
        let tab = |id: u32, pinned: bool| Tab { pinned, ..Tab::blank(id) };
        let v = vec![tab(1, true), tab(2, true), tab(3, false), tab(4, false)];
        assert_eq!(after_target(&v, 3), Some(3), "after an unpinned tab: right behind it");
        assert_eq!(after_target(&v, 1), Some(2), "a pinned active tab: after the whole group, not between the pins");
        assert_eq!(after_target(&v, 2), Some(2));
        let all_pinned = vec![tab(1, true), tab(2, true)];
        assert_eq!(after_target(&all_pinned, 1), Some(2), "only pins: the end");
        assert_eq!(after_target(&v, 99), None, "no such tab: the caller leaves the new tab last");
    }

    #[test]
    fn links_open_after_their_opener_and_stack() {
        use super::{after_opener, Tab};
        let tab = |id: u32, from: &[u32], pinned: bool| Tab { from: from.to_vec(), pinned, ..Tab::blank(id) };
        // [pin 1] [2] [3] [4]; tab 2 opens 10, then 11: they sit 2, 10, 11, 3, 4.
        let mut v = vec![tab(1, &[], true), tab(2, &[], false), tab(3, &[], false), tab(4, &[], false)];
        for id in [10, 11] {
            let to = after_opener(&v, 2);
            v.insert(to, tab(id, &[2], false));
        }
        assert_eq!(v.iter().map(|t| t.id).collect::<Vec<_>>(), [1, 2, 10, 11, 3, 4]);
        // A tab opened from the pinned tab starts after the pinned group, not inside it.
        assert_eq!(after_opener(&v, 1), 1);
        // A tab opened from tab 10 goes right after 10, before 10's sibling 11.
        assert_eq!(after_opener(&v, 10), 3);
        // Chrome order: 10 opens 12, then 2 opens 13 (after 11, 12): 2, 10, 12, 11, 13.
        v.insert(3, tab(12, &[2, 10], false));
        assert_eq!(after_opener(&v, 2), 5);
        v.insert(5, tab(13, &[2], false));
        assert_eq!(v.iter().map(|t| t.id).collect::<Vec<_>>(), [1, 2, 10, 12, 11, 13, 3, 4]);
        // Unknown opener: the end (like Cmd+T).
        assert_eq!(after_opener(&v, 99), v.len());
    }

    #[test]
    fn local_pages_and_the_one_file_a_tab_may_load() {
        use super::{file_allowed, local_page};
        let dir = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("iron-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("folder.html")).unwrap();
        for f in ["a.html", "b.HTM", "c.xhtml", "d.txt", "e.html.txt", "noext"] {
            std::fs::write(dir.join(f), "<p>x").unwrap();
        }
        std::os::unix::fs::symlink(dir.join("d.txt"), dir.join("link.html")).unwrap();
        std::os::unix::fs::symlink(dir.join("a.html"), dir.join("alias.txt")).unwrap();
        let fu = |n: &str| Url::from_file_path(dir.join(n)).unwrap();
        for good in ["a.html", "b.HTM", "c.xhtml"] {
            assert_eq!(local_page(&fu(good)), Some(dir.join(good)), "{good}");
        }
        // A symlink in the same folder counts as what it points to.
        assert_eq!(local_page(&fu("alias.txt")), Some(dir.join("a.html")));
        // A file symlink into another folder would grant that folder: refused.
        let other = dir.with_file_name(format!("iron-local-{}-other", std::process::id()));
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("secret.html"), "<p>x").unwrap();
        std::os::unix::fs::symlink(other.join("secret.html"), dir.join("away.html")).unwrap();
        assert_eq!(local_page(&fu("away.html")), None);
        assert_eq!(local_page(&Url::from_file_path(other.join("secret.html")).unwrap()), Some(other.join("secret.html")));
        // A plain file reached through a symlinked folder still opens, as its real path.
        let via = dir.with_file_name(format!("iron-local-{}-via", std::process::id()));
        let _ = std::fs::remove_file(&via);
        std::os::unix::fs::symlink(&dir, &via).unwrap();
        assert_eq!(local_page(&Url::from_file_path(via.join("a.html")).unwrap()), Some(dir.join("a.html")));
        let _ = (std::fs::remove_file(&via), std::fs::remove_dir_all(&other));
        for bad in ["d.txt", "e.html.txt", "noext", "folder.html", "link.html", "missing.html"] {
            assert_eq!(local_page(&fu(bad)), None, "{bad}");
        }
        let a = format!("file://{}", dir.join("a.html").display());
        for bad in [a.replace("file://", "file://evil.test"), a.replace("file://", "https://x.test"), "file:///etc/passwd".into(), "about:blank".into(), "data:text/html,x".into()] {
            assert_eq!(local_page(&Url::parse(&bad).unwrap()), None, "{bad}");
        }
        // The tab's own file only: not a neighbour, not the folder, not a web address, not with no file.
        let own = dir.join("a.html");
        assert!(file_allowed(&fu("a.html"), Some(&own)));
        assert!(file_allowed(&Url::parse(&format!("{a}#part")).unwrap(), Some(&own)));
        for bad in [fu("b.HTM"), fu("folder.html"), Url::from_file_path(&dir).unwrap(), Url::parse("https://x.test/a.html").unwrap()] {
            assert!(!file_allowed(&bad, Some(&own)), "{bad}");
        }
        assert!(!file_allowed(&fu("a.html"), None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folders_too_broad_to_share() {
        use super::broad_folder;
        use std::path::Path;
        // Real folders on this Mac: identity checks need them to exist.
        let home = std::fs::canonicalize(crate::plat::home_os().unwrap()).unwrap();
        let h = Some(home.as_path());
        let hs = home.to_str().unwrap();
        let firm = format!("/System/Volumes/Data{hs}");
        let mut bad = vec![hs.to_string(), "/".into(), "/Users".into(), "/Volumes".into(), "/System/Volumes/Data".into(), "/System/Volumes/Data/Users".into()];
        // The firmlink spelling of the home folder (the bypass a name check let through).
        if Path::new(&firm).exists() {
            bad.push(firm);
        }
        // The top of any mounted drive.
        if let Some(d) = std::fs::read_dir("/Volumes").ok().and_then(|mut r| r.find_map(|e| e.ok())) {
            bad.push(d.path().to_string_lossy().into_owned());
        }
        for b in &bad {
            assert!(broad_folder(Path::new(b), h), "{b}");
        }
        // Time Machine paths are refused by name, even when missing; a missing folder is refused too.
        for b in ["/Volumes/.timemachine/x/2026.backup/Users", "/Volumes/T/Backups.backupdb/m", "/.MobileBackups/x", "/no/such/folder"] {
            assert!(broad_folder(Path::new(b), h), "{b}");
        }
        let tmp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        for ok in [home.join("Library"), tmp.clone()] {
            assert!(!broad_folder(&ok, h), "{}", ok.display());
        }
        // No home known: every folder is refused.
        assert!(broad_folder(&tmp, None));
    }

    #[test]
    fn popup_frame_same_site() {
        use super::{reopen_chain, same_site};
        let p = |s: &str| Url::parse(s).unwrap();
        assert!(same_site("https", "login.pearson.com", &p("https://mylab.pearson.com/x")), "same registrable domain");
        assert!(same_site("https", "a.example.co.uk", &p("https://b.example.co.uk/")), "under co.uk");
        assert!(!same_site("https", "ads.other.com", &p("https://mylab.pearson.com/")), "another site");
        assert!(!same_site("http", "mylab.pearson.com", &p("https://mylab.pearson.com/")), "another scheme");
        assert!(!same_site("https", "a.co.uk", &p("https://b.co.uk/")), "a public suffix is not a site");
        assert!(same_site("http", "127.0.0.1", &p("http://127.0.0.1:8080/")), "the same IP");
        assert!(!same_site("http", "10.0.0.1", &p("http://127.0.0.1/")), "another IP, though psl would call both 0.1");
        assert!(!same_site("http", "localhost", &p("http://127.0.0.1/")), "a name and an IP");
        assert!(!same_site("https", "", &p("https://a.com/")), "an opaque origin");
        assert!(same_site("https", "WWW.Example.com.", &p("https://example.com/")), "case and a trailing dot");
        assert_eq!(reopen_chain(&[3, 5], 9), vec![3, 5, 9], "the closed tab itself joins its chain");
        assert_eq!(reopen_chain(&[], 0), Vec::<u32>::new(), "a restored entry has no id");
    }

    #[test]
    fn full_screen_credit_is_one_second() {
        use super::fs_fresh;
        use std::time::{Duration, Instant};
        let (seen, at) = (Instant::now(), Instant::now() + Duration::from_millis(5));
        assert!(fs_fresh(Some((at, 1)), 1, seen, at + Duration::from_millis(900)));
        assert!(!fs_fresh(Some((at, 1)), 1, seen, at + Duration::from_millis(1100)), "older than 1 s");
        assert!(!fs_fresh(Some((at, 1)), 2, seen, at), "a new page");
        assert!(!fs_fresh(None, 1, seen, at));
    }

    #[test]
    fn popup_activation() {
        use super::{activation_fresh, ACTIVATION};
        use std::time::{Duration, Instant};
        let seen = Instant::now();
        let at = seen + Duration::from_millis(10);
        assert!(activation_fresh(Some((at, 3)), 3, seen, at + Duration::from_secs(2)), "same page, 2 s later");
        assert!(activation_fresh(Some((at, 3)), 3, seen, at + ACTIVATION), "at the limit");
        assert!(!activation_fresh(Some((at, 3)), 3, seen, at + ACTIVATION + Duration::from_millis(1)), "too old");
        assert!(!activation_fresh(Some((at, 3)), 4, seen, at), "a commit since");
        assert!(!activation_fresh(Some((at, 3)), 3, at + Duration::from_millis(1), at + Duration::from_millis(2)), "shown again since");
        assert!(!activation_fresh(None, 3, seen, at), "no click");
    }

    #[test]
    fn app_link_activation() {
        use super::{app_gesture, ACTIVATION, FRAME_ACTIVATION};
        use std::time::{Duration, Instant};
        let seen = Instant::now();
        let at = seen + Duration::from_millis(10);
        let late = at + FRAME_ACTIVATION + Duration::from_millis(1);
        assert!(app_gesture(Some((at, 3)), 3, seen, late, true), "the top frame keeps the popup's 5 s");
        assert!(!app_gesture(Some((at, 3)), 3, seen, late, false), "a frame only right after the click");
        assert!(app_gesture(Some((at, 3)), 3, seen, at + FRAME_ACTIVATION, false), "a frame at its limit");
        assert!(!app_gesture(Some((at, 3)), 3, seen, at + ACTIVATION + Duration::from_millis(1), true), "too old");
        assert!(!app_gesture(Some((at, 3)), 4, seen, at, true), "a commit since");
        assert!(!app_gesture(None, 3, seen, at, true), "no click");
    }

    #[test]
    fn the_navigation_stop() {
        use super::{guard_stops, GUARD};
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let u = |s: &str| Url::parse(s).unwrap();
        let on = Some(now + GUARD);
        let mut none: Option<String> = None;
        assert!(guard_stops(on, now, &mut none, &u("http://a.test/checkout/pay?x=1"), false), "a purchase path inside the 2 s");
        assert!(guard_stops(on, now, &mut none, &u("http://a.test/t/1/reply"), false), "a send path");
        assert!(guard_stops(on, now, &mut none, &u("http://a.test/%63heckout"), false), "an encoded path");
        let mut other = Some("http://b.test/checkout/pay?x=1".to_string());
        assert!(guard_stops(on, now, &mut other, &u("http://a.test/checkout/pay?x=1"), false), "another host is not the same place");
        assert!(!guard_stops(on, now, &mut none, &u("http://a.test/items/7"), false), "a plain path goes");
        assert!(!guard_stops(on, now + Duration::from_secs(3), &mut none, &u("http://a.test/checkout"), false), "after the 2 s");
        assert!(!guard_stops(None, now, &mut none, &u("http://a.test/checkout"), true), "not armed");
        assert!(guard_stops(on, now, &mut none, &u("http://a.test/items/7"), true), "a form sent again on a plain path");
        assert!(!guard_stops(on, now + Duration::from_secs(3), &mut none, &u("http://a.test/items/7"), true), "a form sent again after the 2 s");
        // Continue: that one address passes once.
        let mut pass = Some("http://a.test/checkout/pay?x=1".to_string());
        assert!(guard_stops(on, now, &mut pass, &u("http://a.test/checkout/other"), false), "another address is still stopped");
        assert!(guard_stops(on, now, &mut pass, &u("http://a.test/checkout/pay?x=2&t=9"), false), "the same place, another query");
        assert!(!guard_stops(on, now, &mut pass, &u("http://a.test/checkout/pay?x=1#top"), false), "the same address, another fragment");
        assert!(pass.is_none() && guard_stops(on, now, &mut pass, &u("http://a.test/checkout/pay?x=1"), false), "used once");
    }

    #[test]
    fn only_an_idle_plain_background_tab_may_sleep() {
        use super::{may_sleep, Tab};
        use std::time::{Duration, Instant};
        let idle = Duration::from_secs(1800);
        let long_ago = Instant::now();
        let now = long_ago + Duration::from_secs(1801);
        let plain = || Tab { url: "https://example.com/".into(), loaded: true, ..Tab::blank(7) };
        let mut t = plain();
        t.seen = long_ago;
        assert!(may_sleep(&t, Some(1), now, idle, false));
        // Not idle long enough, unless the Mac is short of memory.
        assert!(!may_sleep(&t, Some(1), long_ago + Duration::from_secs(1799), idle, false));
        assert!(may_sleep(&t, Some(1), long_ago, idle, true));
        // Each reason on its own, with and without memory pressure.
        let reasons: [fn(&mut Tab); 12] = [
            |t| t.file = Some("/tmp/a.html".into()),
            |t| t.agent = true,
            |t| t.sealed = true,
            |t| t.hidden = true,
            |t| t.home = true,
            |t| t.lazy = true,
            |t| t.frozen = true,
            |t| t.failed = true,
            |t| t.crashed = true,
            |t| t.loaded = false,
            |t| t.url.clear(),
            |t| t.touched = true,
        ];
        for (n, f) in reasons.iter().enumerate() {
            let mut t = plain();
            t.seen = long_ago;
            f(&mut t);
            assert!(!may_sleep(&t, Some(1), now, idle, false), "reason {n}");
            assert!(!may_sleep(&t, Some(1), now, idle, true), "reason {n} under pressure");
        }
        // The active tab never sleeps.
        assert!(!may_sleep(&t, Some(7), now, idle, true));
    }

    #[test]
    fn commits_freeze_unless_approved_and_frozen_is_sticky() {
        use super::commit_state;
        let (a, b) = (Some("https://a.test:443"), Some("https://b.test:443"));
        let own = |s: Option<&str>| s.map(str::to_string);
        // The approved origin: fine, and a lasting approval stays.
        assert_eq!(commit_state(false, a, false, a), (false, own(a)));
        // A single-use approval is spent by its commit; the next commit, same origin, freezes.
        assert_eq!(commit_state(false, a, true, a), (false, None));
        assert_eq!(commit_state(false, None, true, a), (true, None));
        // Another origin, or no web origin at all, freezes. A tab shared with nothing approved freezes.
        assert_eq!(commit_state(false, a, false, b), (true, own(a)));
        assert_eq!(commit_state(false, a, false, None), (true, own(a)));
        assert_eq!(commit_state(false, None, false, a), (true, None));
        // Sticky: a frozen tab stays frozen on a commit back to the allowed origin.
        assert_eq!(commit_state(true, a, false, a), (true, own(a)));
        assert_eq!(commit_state(true, a, true, a), (true, own(a)));
    }

    #[test]
    fn a_share_during_start_is_frozen() {
        use super::share_freezes;
        assert!(share_freezes(true, true, false), "agent on");
        assert!(share_freezes(true, false, true), "between freeze_shared and the start: still frozen");
        assert!(!share_freezes(true, false, false), "agent off");
        assert!(!share_freezes(false, true, true), "unsharing never freezes");
    }

    #[test]
    fn an_answer_unfreezes_only_its_own_freeze() {
        use super::freeze_current;
        assert!(freeze_current(true, 7, 7));
        assert!(!freeze_current(true, 8, 7), "a newer freeze has its own question");
        assert!(!freeze_current(false, 7, 7), "not frozen: nothing to unfreeze");
    }

    #[test]
    fn agent_tabs_sit_inside_their_frame() {
        use super::{framed, AGENT_FRAME};
        let (p, s) = framed(10.0, 80.0, 500.0, 300.0, false);
        assert_eq!((p.x, p.y, s.width, s.height), (10.0, 80.0, 500.0, 300.0));
        let (p, s) = framed(10.0, 80.0, 500.0, 300.0, true);
        assert_eq!((p.x, p.y, s.width, s.height), (10.0 + AGENT_FRAME, 80.0 + AGENT_FRAME, 494.0, 294.0));
        assert_eq!(framed(0.0, 0.0, 2.0, 2.0, true).1.width, 1.0, "never smaller than one pixel");
    }

    #[test]
    fn zoom_steps() {
        use super::next_zoom;
        assert_eq!(next_zoom(1.0, 1), 1.1);
        assert_eq!(next_zoom(1.0, -1), 0.9);
        assert_eq!(next_zoom(3.0, 1), 3.0);
        assert_eq!(next_zoom(0.25, -1), 0.25);
        assert_eq!(next_zoom(1.75, 0), 1.0);
    }

    #[test]
    fn tab_navigation_policy() {
        let origins = [Url::parse("tauri://localhost").unwrap(), Url::parse("http://127.0.0.1:1420").unwrap()];
        for ok in ["https://example.com/", "http://127.0.0.1:8080/x", "http://localhost:3000/", "about:blank", "about:srcdoc"] {
            assert!(tab_may_load(&Url::parse(ok).unwrap(), &origins), "{ok}");
        }
        for bad in [
            "data:text/html,hi",
            "blob:https://example.com/0b1c",
            "about:config",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "tauri://localhost/index.html",
            "ipc://localhost/new_tab",
            "ftp://example.com/",
            "http://tauri.localhost/index.html",
            "http://ipc.localhost/new_tab",
            "https://asset.localhost/x",
            "http://127.0.0.1:1420/index.html",
        ] {
            assert!(!tab_may_load(&Url::parse(bad).unwrap(), &origins), "{bad}");
        }
    }

    #[test]
    fn closed_stack_is_newest_last_and_capped() {
        let mut s = vec![];
        push_closed(&mut s, 1, String::new(), vec![]);
        assert!(s.is_empty());
        for n in 0..CLOSED_MAX + 5 {
            push_closed(&mut s, n as u32 + 1, format!("https://e.com/{n}"), vec![n as u32]);
        }
        assert_eq!(s.len(), CLOSED_MAX);
        assert_eq!(s.first().unwrap().1, "https://e.com/5");
        assert_eq!(s.pop().unwrap(), (CLOSED_MAX as u32 + 5, format!("https://e.com/{}", CLOSED_MAX + 4), vec![CLOSED_MAX as u32 + 4]));
    }

    #[test]
    fn recent_list_is_newest_first_one_per_address_and_capped_at_10() {
        let mut l = vec![];
        for n in 0..RECENT_MAX + 4 {
            push_recent(&mut l, Recent { id: n as u32, url: format!("https://e.com/{n}"), title: format!("T{n}"), from: vec![], win: 1 });
        }
        assert_eq!(l.len(), 10);
        assert_eq!(l[0].url, "https://e.com/13");
        assert_eq!(l[9].url, "https://e.com/4");
        push_recent(&mut l, Recent { id: 99, url: "https://e.com/6".into(), title: "again".into(), from: vec![], win: 1 });
        assert_eq!((l.len(), l[0].id, l[0].title.as_str()), (10, 99, "again"), "the same address moves to the front");
    }

    // Fix round 2: which loads of a Claude popup are parked before their request, and which of its
    // tabs close at the job's end.
    #[test]
    fn popup_hop_and_unsettled() {
        use super::{popup_hop, unsettled, Tab, Url};
        let u = |s: &str| Url::parse(s).unwrap();
        let mut t = Tab { agent: true, opened: true, popup: true, allowed: Some("https://a.test:443".into()), ..Tab::blank(2) };
        assert!(popup_hop(&t, &u("https://b.test/x")), "another site before any commit (a redirect too)");
        assert!(!popup_hop(&t, &u("https://a.test/x")), "its own site goes");
        assert!(!popup_hop(&t, &u("about:blank")), "the blank start goes");
        (t.commits, t.url, t.loaded) = (2, "https://a.test/p".into(), true);
        assert!(popup_hop(&t, &u("https://b.test/")), "a loaded page that leaves later (script, timer)");
        t.frozen = true;
        assert!(!popup_hop(&t, &u("https://b.test/")), "already frozen: every load is cancelled anyway");
        (t.frozen, t.popup) = (false, false);
        assert!(!popup_hop(&t, &u("https://b.test/")), "no WebKit popup view (parked, woken, or not a popup)");
        (t.popup, t.opened) = (true, false);
        assert!(!popup_hop(&t, &u("https://b.test/")), "not a tab Claude opened");
        let mut t = Tab { agent: true, opened: true, ..Tab::blank(3) };
        assert!(unsettled(&t), "nothing committed yet: closes");
        (t.commits, t.url) = (1, "https://a.test/".into());
        assert!(!unsettled(&t), "committed and still loading: stays");
        t.frozen = true;
        assert!(unsettled(&t), "frozen: closes");
        (t.frozen, t.lazy, t.commits) = (false, true, 0);
        assert!(!unsettled(&t), "allowed and asleep: stays");
        t.opened = false;
        (t.lazy, t.frozen) = (false, true);
        assert!(!unsettled(&t), "a tab Claude did not open never closes");
        let mut t = Tab { agent: true, opened: true, commits: 2, url: "https://a.test/".into(), ..Tab::blank(4) };
        assert!(!unsettled(&t), "committed: stays");
        t.stopped = Some("https://a.test/checkout".into());
        assert!(!unsettled(&t), "a click's stop on a committed page: stays (fix round 1)");
        t.asking = true;
        assert!(unsettled(&t), "a woken popup's stopped load while Ali is asked: closes");
    }

    // CiC round 2: a Claude tab's popup needs Claude's own fresh token from this page, used once,
    // room in the group, and a site Claude may visit (a trailing dot never is, so a good token is spent and refused).
    #[test]
    fn claude_popup_rules() {
        use super::{claude_popup, Inner, Tab, ACTIVATION, MAX_AGENT_TABS};
        use std::time::{Duration, Instant};
        // A trailing-dot host: refused by the site check whatever the site list holds (other tests change it).
        let url = super::Url::parse("https://example.com./next").unwrap();
        let now = Instant::now();
        let seen = crate::agent::stops();
        let claude = |id: u32| Tab { url: "https://example.com/".into(), commits: 2, loaded: true, agent: true, ..Tab::blank(id) };
        let with_token = |at: Instant, commits: u32| {
            let mut t = claude(1);
            t.claude_act = Some((at, commits, seen));
            Inner { tabs: vec![t], wins: vec![super::Win { slot: 1, active: Some(1), ..Default::default() }], next: 1, ..Default::default() }
        };
        let mut none = Inner { tabs: vec![claude(1)], wins: vec![super::Win { slot: 1, active: Some(1), ..Default::default() }], next: 1, ..Default::default() };
        assert_eq!(claude_popup(&mut none, 1, &url, true, now), Err("refused: no click by Claude"));
        let mut old = with_token(now - ACTIVATION - Duration::from_millis(1), 2);
        assert!(claude_popup(&mut old, 1, &url, true, now).unwrap_err().contains("too old"));
        let mut other_page = with_token(now, 1);
        assert!(claude_popup(&mut other_page, 1, &url, true, now).unwrap_err().contains("another page"));
        let mut plain = with_token(now, 2);
        plain.tabs[0].agent = false;
        assert!(claude_popup(&mut plain, 1, &url, true, now).unwrap_err().contains("not a Claude tab"));
        let mut full = with_token(now, 2);
        full.tabs.extend((2..=MAX_AGENT_TABS as u32).map(claude));
        assert!(claude_popup(&mut full, 1, &url, true, now).unwrap_err().contains("no room"));
        // A fresh token: spent by this request, which the site check (before the Stop check, so no
        // other test's Stop can change the answer) refuses.
        let mut good = with_token(now, 2);
        assert_eq!(claude_popup(&mut good, 1, &url, true, now), Err("refused: a site Claude may not visit"));
        assert!(good.tabs[0].claude_act.is_none() && good.tabs.len() == 1, "token spent, no tab made");
        assert_eq!(claude_popup(&mut good, 1, &url, true, now), Err("refused: no click by Claude"));
    }

    // 10/12/26: the sidebar's recent tabs are the window's own: the tab used before (still open, not
    // hidden, not Home, not the asking tab), then tabs closed there, at most 10.
    #[test]
    fn recent_tabs_are_this_windows() {
        use super::{recent_of, Inner, Recent, Tab, Win, RECENT_MAX};
        let page = |id: u32, win: u8| Tab { title: format!("T{id}"), url: format!("https://example.com/{id}"), win, ..Tab::blank(id) };
        let gone = |id: u32, win: u8| Recent { id, url: format!("https://closed.test/{id}"), title: format!("C{id}"), from: vec![], win };
        let mut i = Inner {
            tabs: vec![page(1, 1), page(2, 1), page(3, 2), Tab { hidden: true, ..page(4, 1) }],
            wins: vec![Win { slot: 1, active: Some(1), prev: Some(2), ..Default::default() }, Win { slot: 2, active: Some(3), prev: Some(1), ..Default::default() }],
            recent: vec![gone(10, 1), gone(11, 2), gone(12, 1)],
            ..Default::default()
        };
        let want = |v: &[(&'static str, &str, &str)]| v.iter().map(|(k, t, u)| (*k, t.to_string(), u.to_string())).collect::<Vec<_>>();
        assert_eq!(recent_of(&i, 1), want(&[("previous", "T2", "https://example.com/2"), ("closed", "C10", "https://closed.test/10"), ("closed", "C12", "https://closed.test/12")]));
        assert_eq!(recent_of(&i, 3), want(&[("closed", "C11", "https://closed.test/11")]), "window 2's previous tab is in window 1 now");
        assert_eq!(recent_of(&i, 2).first().map(|r| r.0), Some("closed"), "never the asking tab itself");
        i.wins[0].prev = Some(4);
        assert_eq!(recent_of(&i, 1).len(), 2, "never a hidden page");
        i.wins[0].prev = Some(2);
        i.sealed_ever.extend([2, 12]);
        assert_eq!(recent_of(&i, 1), want(&[("closed", "C10", "https://closed.test/10")]), "never a sealed tab, open or closed");
        i.sealed_ever.clear();
        assert!(recent_of(&i, 99).is_empty());
        i.recent = (0..20).map(|n| gone(n, 1)).collect();
        assert_eq!(recent_of(&i, 1).len(), RECENT_MAX);
    }

    // P2a fix round 1: a fill spot taken before a move never matches after it, even when the tab is back
    // in front (moved out and back); the refusal check is part of the same commit.
    #[test]
    fn a_move_changes_the_fill_spot() {
        use super::{move_commit, spot_of, Inner, Tab, Win, MOVE_REFUSED};
        let page = |id: u32| Tab { url: format!("https://example.com/{id}"), commits: 1, loaded: true, ..Tab::blank(id) };
        let mut i = Inner { tabs: vec![page(1), page(2)], wins: vec![Win { slot: 1, active: Some(1), ..Default::default() }, Win { slot: 2, ..Default::default() }], ..Default::default() };
        let before = spot_of(&i, 1, None).unwrap();
        assert_eq!(move_commit(&mut i, 1, 2), Ok((1, true, Some(2))), "window 1 shows its neighbour");
        assert_eq!((i.win(2).and_then(|w| w.active), i.tabs[0].win), (Some(1), 2), "active in its new window at once");
        assert_eq!(move_commit(&mut i, 1, 1), Ok((2, true, None)));
        i.win_mut(1).unwrap().active = Some(1);
        let after = spot_of(&i, 1, None).unwrap();
        assert_eq!((after.id, &after.url, after.commits), (before.id, &before.url, before.commits), "only the move count differs");
        assert_ne!(after, before, "a spot from before the move does not match");
        i.tabs[1].sealed = true;
        assert_eq!(move_commit(&mut i, 2, 2), Err(MOVE_REFUSED), "a sealed tab is refused in the commit itself");
        assert_eq!(i.tabs[1].win, 1);
    }

    #[test]
    fn fill_spot_rules() {
        use super::{spot_of, FillSpot, Inner, Tab, FILL_CLAUDE, FILL_NOT_HERE};
        let page = |id: u32| Tab { url: format!("https://example.com/{id}"), commits: 1, loaded: true, ..Tab::blank(id) };
        let mut i = Inner { tabs: vec![page(1), page(2)], wins: vec![super::Win { slot: 1, active: Some(1), ..Default::default() }], ..Default::default() };
        let spot = spot_of(&i, 1, None).unwrap();
        assert_eq!(spot, FillSpot { id: 1, url: "https://example.com/1".into(), commits: 1, moves: 0 });
        assert_eq!(spot_of(&i, 2, None), Err(FILL_NOT_HERE), "not the active tab");
        assert_eq!(spot_of(&i, 3, None), Err(FILL_NOT_HERE), "no such tab");
        assert_eq!(spot_of(&i, 1, Some(1)), Err(FILL_CLAUDE), "a Claude answer runs on it");
        for f in [|t: &mut Tab| t.agent = true, |t: &mut Tab| t.job = 4, |t: &mut Tab| t.hidden = true] {
            let mut j = Inner { tabs: vec![page(1)], wins: vec![super::Win { slot: 1, active: Some(1), ..Default::default() }], ..Default::default() };
            f(&mut j.tabs[0]);
            assert_eq!(spot_of(&j, 1, None), Err(FILL_CLAUDE));
        }
        for f in [|t: &mut Tab| t.home = true, |t: &mut Tab| t.lazy = true, |t: &mut Tab| t.failed = true, |t: &mut Tab| t.url.clear()] {
            let mut j = Inner { tabs: vec![page(1)], wins: vec![super::Win { slot: 1, active: Some(1), ..Default::default() }], ..Default::default() };
            f(&mut j.tabs[0]);
            assert_eq!(spot_of(&j, 1, None), Err(FILL_NOT_HERE));
        }
        // A sealed tab may get another fill (it is Ali's own tab); a commit makes it another spot.
        i.tabs[0].sealed = true;
        assert_eq!(spot_of(&i, 1, None).as_ref(), Ok(&spot));
        i.tabs[0].commits = 2;
        assert_ne!(spot_of(&i, 1, None).as_ref(), Ok(&spot));
    }

    // Multi-window P1: "active" for a gate is the FRONT window's active tab (KEY, 1 in unit tests). A
    // tab that is active in a background window is shown there, but no gate takes it.
    #[test]
    fn gates_read_the_front_window_only() {
        use super::{after_opener, first_unpinned, spot_of, Inner, Tab, Win, FILL_NOT_HERE};
        let page = |id: u32, win: u8| Tab { url: format!("https://example.com/{id}"), commits: 1, loaded: true, win, ..Tab::blank(id) };
        let w = |slot: u8, active: u32| Win { slot, active: Some(active), ..Default::default() };
        let i = Inner { tabs: vec![page(1, 1), page(2, 2), page(3, 2)], wins: vec![w(1, 1), w(2, 2)], ..Default::default() };
        assert_eq!(crate::wins::key(), 1);
        assert_eq!(i.key_active(), Some(1));
        assert!(i.shown(1) && i.shown(2) && !i.shown(3), "each window shows its own active tab");
        assert!(spot_of(&i, 1, None).is_ok());
        assert_eq!(spot_of(&i, 2, None), Err(FILL_NOT_HERE), "active in window 2, which is not in front");
        assert_eq!((i.win_of(3), i.win_of(9)), (Some(2), None));
        // No state for a window: nothing is active there.
        assert_eq!(i.active_in(5), None);
        // Places count within one window: window 1's pinned group ends at its own first unpinned tab,
        // even when window 2's unpinned tabs come first in the list.
        let pinned = |id: u32, win: u8| Tab { pinned: true, ..page(id, win) };
        let tabs = vec![page(10, 2), pinned(11, 1), page(12, 1)];
        assert_eq!(first_unpinned(&tabs, 1), 2);
        assert_eq!(first_unpinned(&tabs, 2), 0);
        assert_eq!(first_unpinned(&tabs, 3), 3, "no such window: the end");
        assert_eq!(after_opener(&tabs, 11), 2, "a pinned opener's tab goes after its own window's pins");
    }

    #[test]
    fn cap_counts_characters() {
        assert_eq!(cap("abc", 2), "ab");
        assert_eq!(cap("مرحبا", 2), "مر");
        assert_eq!(cap(&"x".repeat(1000), 300).len(), 300);
    }
}
