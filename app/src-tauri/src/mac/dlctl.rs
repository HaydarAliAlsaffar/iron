// The WebKit side of a running download (main thread only): its WKDownload object, read for progress,
// cancelled on Ali's Cancel, and downloads Iron starts itself (Retry, the page menu's download items).
//
// wry gives the WKDownload only inside its started and completed callbacks (`wry::current_download`, an
// Iron patch). `track` keeps it by row id from the started callback until the completed one.
use objc2::rc::Retained;
use objc2_foundation::{MainThreadMarker, NSProgressReporting, NSString, NSURLRequest, NSURL};
use objc2_web_kit::{WKDownload, WKWebView};
use std::cell::RefCell;
use std::time::{Duration, Instant};
use tauri::AppHandle;
use tauri_runtime_wry::wry;

/// Progress is read at most this often (about 4 times a second), and only while a download runs.
const TICK_MS: u64 = 250;
/// A download Iron started (Retry, the page menu) must reach its started callback within this time.
const GRANT_LIFE: Duration = Duration::from_secs(30);
/// Starts Iron may have waiting at once.
const MAX_GRANTS: usize = 8;

struct Grant {
    download: Retained<WKDownload>,
    url: String,
    tab: u32,
    at: Instant,
    /// The failed or stopped row a Retry replaces.
    replaces: Option<i64>,
}

thread_local! {
    static TRACKED: RefCell<Vec<(i64, Retained<WKDownload>)>> = const { RefCell::new(Vec::new()) };
    static GRANTS: RefCell<Vec<Grant>> = const { RefCell::new(Vec::new()) };
    static TICKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The last numbers sent, so an unchanged tick sends nothing.
    static SENT: RefCell<Vec<(i64, i64, i64)>> = const { RefCell::new(Vec::new()) };
    /// Downloads Iron cancelled (newest last), so a late report about one never ends another download.
    static CANCELLED: RefCell<Vec<Retained<WKDownload>>> = const { RefCell::new(Vec::new()) };
}

/// Cancelled downloads remembered at most.
const MAX_CANCELLED: usize = 32;

/// From the started callback: keep the download being started as row `id`, and start the progress tick.
pub fn track(app: &AppHandle, id: i64) {
    let Some(d) = wry::current_download() else { return };
    TRACKED.with(|t| t.borrow_mut().push((id, d)));
    start_tick(app);
}

fn start_tick(app: &AppHandle) {
    if !TICKING.with(|t| t.replace(true)) {
        let app = app.clone();
        crate::mac::names::later(TICK_MS, move || tick(&app));
    }
}

/// Selftest: skip the scan for not yet tracked downloads, so the kept delegate's redirect check is
/// what the test sees.
#[cfg(feature = "selftest")]
pub static NO_ORPHAN_SCAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Downloads not yet tracked (no destination yet) that were stopped because their tab closed (selftest).
#[cfg(feature = "selftest")]
pub static UNTRACKED_ORPHANS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What a completed report is about.
pub enum Report {
    /// A download Iron tracks, by row id (it is let go now).
    Tracked(i64),
    /// A download Iron cancelled itself, already ended: the report is dropped.
    Cancelled,
    /// Any other download (a refused one): the caller goes by address.
    Other,
}

/// From the completed callback: which download ended.
pub fn untrack_current() -> Report {
    let Some(d) = wry::current_download() else { return Report::Other };
    if CANCELLED.with(|c| c.borrow().contains(&d)) {
        return Report::Cancelled;
    }
    TRACKED.with(|t| {
        let mut t = t.borrow_mut();
        match t.iter().position(|(_, x)| *x == d) {
            Some(at) => Report::Tracked(t.remove(at).0),
            None => Report::Other,
        }
    })
}

/// Read every tracked download's bytes; send them if they changed. Runs again only while one is tracked:
/// with nothing downloading there is no timer at all.
fn tick(app: &AppHandle) {
    // A download whose tab is gone is stopped and ends as failed (it can be retried). It cannot outlive
    // its tab: measured with wry keeping the delegate, WebKit reported no end once the view was freed,
    // so the row stayed running (SPIKES 22).
    // SAFETY: main thread; `webView` is a weak property read.
    let orphans: Vec<i64> = TRACKED.with(|t| t.borrow().iter().filter(|(_, d)| unsafe { d.webView() }.is_none()).map(|(id, _)| *id).collect());
    for id in orphans {
        eprintln!("download: its tab closed; it is stopped");
        cancel(app, id);
    }
    // Downloads with no destination yet (not tracked: an Iron start waiting for its answer, or a
    // page's own): stop them too once their tab is gone.
    #[cfg(feature = "selftest")]
    let scan = !NO_ORPHAN_SCAN.load(std::sync::atomic::Ordering::SeqCst);
    #[cfg(not(feature = "selftest"))]
    let scan = true;
    if scan {
        for d in wry::live_downloads() {
            // SAFETY: main thread; `webView` is a weak property read.
            if TRACKED.with(|t| t.borrow().iter().any(|(_, x)| *x == d)) || CANCELLED.with(|c| c.borrow().contains(&d)) {
                continue;
            }
            // WebKit may keep the view alive while a download waits for its answer, so an Iron start
            // also goes by its grant's tab.
            let view_gone = unsafe { d.webView() }.is_none();
            let tab_gone = GRANTS.with(|g| g.borrow().iter().any(|x| x.download == d && !crate::tabs::has_tab(app, x.tab)));
            if !view_gone && !tab_gone {
                continue;
            }
            eprintln!("download: its tab closed before it had a place; it is stopped (view gone {view_gone}, tab gone {tab_gone})");
            #[cfg(feature = "selftest")]
            UNTRACKED_ORPHANS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            GRANTS.with(|g| g.borrow_mut().retain(|x| x.download != d));
            stop_untracked(&d);
        }
    }
    let now: Vec<(i64, i64, i64)> = TRACKED.with(|t| {
        t.borrow()
            .iter()
            .map(|(id, d)| {
                // Main thread; NSProgress counts are plain reads. A total of -1 means "not known".
                let p = d.progress();
                (*id, p.completedUnitCount(), p.totalUnitCount())
            })
            .collect()
    });
    if SENT.with(|s| *s.borrow() != now) {
        SENT.with(|s| *s.borrow_mut() = now.clone());
        crate::downloads::progress(app, now.iter().map(|&(id, done, total)| crate::downloads::Progress { id, done, total }).collect());
    }
    // Iron's own starts waiting for an answer keep the tick too (until their grant runs out).
    prune_grants(false, None);
    if TRACKED.with(|t| t.borrow().is_empty()) && GRANTS.with(|g| g.borrow().is_empty()) {
        TICKING.with(|t| t.set(false));
        SENT.with(|s| s.borrow_mut().clear());
        return;
    }
    let app = app.clone();
    crate::mac::names::later(TICK_MS, move || tick(&app));
}

/// Is the progress tick scheduled (selftest: no timer when nothing downloads)?
#[cfg(feature = "selftest")]
pub fn ticking() -> bool {
    TICKING.with(|t| t.get())
}

/// Cancel the WebKit download of row `id`. WebKit sends no failure report after `cancel:` (measured,
/// SPIKES 22), so the download is let go here and ended by id once WebKit has stopped writing (the
/// cancel's own answer). A late report for it would be dropped (`Report::Cancelled`). False if it is not
/// tracked (already ended).
pub fn cancel(app: &AppHandle, id: i64) -> bool {
    let d = TRACKED.with(|t| {
        let mut t = t.borrow_mut();
        let at = t.iter().position(|(i, _)| *i == id)?;
        Some(t.remove(at).1)
    });
    let Some(d) = d else { return false };
    CANCELLED.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= MAX_CANCELLED {
            c.remove(0);
        }
        c.push(d.clone());
    });
    let app = app.clone();
    let once = std::cell::Cell::new(true);
    let block = block2::RcBlock::new(move |_resume: *mut objc2_foundation::NSData| {
        // No pause or resume in Iron: the resume data is dropped.
        if once.replace(false) {
            crate::downloads::ended(&app, id, false);
        }
    });
    // SAFETY: main thread; WebKit copies the block and calls it once.
    unsafe { d.cancel(Some(&block)) };
    // No report comes after cancel, so wry would keep its delegate forever.
    wry::release_download(&d);
    true
}

/// Start a download of `url` in the tab view `view` (tab `tab`), as Ali's own choice: Retry in the
/// downloads list, or a download item in the page menu. WebKit uses the tab's cookies. The started
/// callback then finds a grant for this very WKDownload object (`take_grant`), so it needs no page click,
/// while a download the page starts itself, even of the same address, does not get it. Main thread.
pub fn start(app: &AppHandle, view: usize, url: &tauri::Url, tab: u32, replaces: Option<i64>) -> bool {
    // Only http and https web addresses, never the app's own (the address may come from a page).
    if MainThreadMarker::new().is_none() || !crate::tabs::web_target(url, &crate::ipc_guard::app_origins(app)) || url.as_str().len() > crate::nav::MAX_INPUT {
        return false;
    }
    // SAFETY: `view` is the live WKWebView of a tab, read on the main thread.
    let Some(wk) = (unsafe { (view as *const WKWebView).as_ref() }) else { return false };
    let Some(ns) = NSURL::URLWithString(&NSString::from_str(url.as_str())) else { return false };
    let request = NSURLRequest::requestWithURL(&ns);
    // A zeroing weak reference: the tab may close before WebKit calls back.
    let weak = objc2::rc::Weak::new(wk);
    let (app, url) = (app.clone(), url.as_str().to_string());
    let block = block2::RcBlock::new(move |d: std::ptr::NonNull<WKDownload>| {
        // SAFETY: WebKit passes a live download on the main thread.
        let d: Retained<WKDownload> = objc2::Message::retain(unsafe { d.as_ref() });
        let (app, weak, url) = (app.clone(), weak.clone(), url.clone());
        #[cfg(feature = "selftest")]
        if LATE_ADOPT.load(std::sync::atomic::Ordering::SeqCst) {
            // Selftest: run the adopt step late, so a tab closed in between is exercised.
            crate::mac::names::later(3000, move || adopt(&app, &weak, view, tab, &d, url, replaces));
            return;
        }
        adopt(&app, &weak, view, tab, &d, url, replaces);
    });
    // SAFETY: main thread; WebKit copies the block and calls it once with the new download.
    unsafe { wk.startDownloadUsingRequest_completionHandler(&request, &block) };
    true
}

/// Selftest: run `start`'s callback work 3 s late, so the test can close the tab first.
#[cfg(feature = "selftest")]
pub static LATE_ADOPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Downloads `start` dropped because their tab was gone when WebKit called back (selftest).
#[cfg(feature = "selftest")]
pub static DROPPED_STARTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The start callback's work: hand the new download to the tab's own delegate and leave its grant.
/// Cancelled when the view or its tab is gone. Main thread.
fn adopt(app: &AppHandle, weak: &objc2::rc::Weak<WKWebView>, view: usize, tab: u32, d: &WKDownload, url: String, replaces: Option<i64>) {
    let live = weak.load().filter(|_| crate::tabs::menu_tab(app, view) == Some(tab));
    let Some(wk) = live else {
        eprintln!("download: its tab closed before it started; it is cancelled");
        #[cfg(feature = "selftest")]
        DROPPED_STARTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // SAFETY: main thread; nothing to resume.
        unsafe { d.cancel(None) };
        return;
    };
    if !wry::adopt_download(&wk, d) {
        eprintln!("download: wry has no download delegate for this tab; the download goes nowhere");
        // SAFETY: main thread; nothing to resume.
        unsafe { d.cancel(None) };
        return;
    }
    prune_grants(true, None);
    GRANTS.with(|g| g.borrow_mut().push(Grant { download: objc2::Message::retain(d), url, tab, at: Instant::now(), replaces }));
    start_tick(app);
}

fn grant_life() -> Duration {
    #[cfg(feature = "selftest")]
    match GRANT_LIFE_MS.load(std::sync::atomic::Ordering::SeqCst) {
        0 => {}
        ms => return Duration::from_millis(ms),
    }
    GRANT_LIFE
}

/// Selftest: a shorter grant life in ms (0: the usual 30 s).
#[cfg(feature = "selftest")]
pub static GRANT_LIFE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Downloads stopped because their grant ran out or was pushed out before they had a place (selftest).
#[cfg(feature = "selftest")]
pub static EXPIRED_GRANTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Drop grants past their life, and with `room` the oldest when full. A dropped grant's download that
/// has no place yet is stopped and its delegate let go: nothing could tie it to its tab any more.
/// `current`: the download whose started callback is running (it is refused there instead). Main thread.
fn prune_grants(room: bool, current: Option<&WKDownload>) {
    let life = grant_life();
    let dropped: Vec<Retained<WKDownload>> = GRANTS.with(|g| {
        let mut g = g.borrow_mut();
        let (old, keep): (Vec<Grant>, Vec<Grant>) = g.drain(..).partition(|x| x.at.elapsed() >= life);
        *g = keep;
        let mut out: Vec<_> = old.into_iter().map(|x| x.download).collect();
        if room && g.len() >= MAX_GRANTS {
            out.push(g.remove(0).download);
        }
        out
    });
    let live = wry::live_downloads();
    for d in dropped {
        // Only a download still waiting: one that ended (refused redirect) or has a place is left alone.
        if !live.contains(&d) || current.is_some_and(|c| *c == *d) || TRACKED.with(|t| t.borrow().iter().any(|(_, x)| *x == d)) || CANCELLED.with(|c| c.borrow().contains(&d)) {
            continue;
        }
        eprintln!("download: its start ran out of time before it had a place; it is stopped");
        #[cfg(feature = "selftest")]
        EXPIRED_GRANTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        stop_untracked(&d);
    }
}

/// Stop a download that has no place yet. `cancel:` alone does not stop it then (measured: WebKit still
/// asked for its place later), so it is also remembered and refused when it asks (`stopped_current`).
/// Its delegate stays held: the redirect check must keep running until WebKit ends it, and the refusal
/// lets go of it.
fn stop_untracked(d: &Retained<WKDownload>) {
    CANCELLED.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= MAX_CANCELLED {
            c.remove(0);
        }
        c.push(d.clone());
    });
    // WebKit sends no report after `cancel:`; its own answer is when the delegate can go.
    let gone = d.clone();
    let block = block2::RcBlock::new(move |_resume: *mut objc2_foundation::NSData| wry::release_download(&gone));
    // SAFETY: main thread; WebKit copies the block and calls it once.
    unsafe { d.cancel(Some(&block)) };
}

/// In the started callback: did Iron already stop this download?
pub fn stopped_current() -> bool {
    wry::current_download().is_some_and(|d| CANCELLED.with(|c| c.borrow().contains(&d)))
}

/// Set wry's check for download redirects: a redirect must go to an http or https web address, never
/// to Iron's own origins (`tabs::web_target`). Anything else cancels the download.
pub fn guard_redirects(app: &AppHandle) {
    let origins = crate::ipc_guard::app_origins(app);
    wry::set_download_redirect_check(Box::new(move |s| {
        let ok = crate::downloads::control("redirectall") || tauri::Url::parse(s).is_ok_and(|u| crate::tabs::web_target(&u, &origins));
        if !ok {
            eprintln!("download: a redirect to a non-web address was refused");
            #[cfg(feature = "selftest")]
            REDIRECTS_REFUSED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        ok
    }));
}

/// Download redirects refused (selftest).
#[cfg(feature = "selftest")]
pub static REDIRECTS_REFUSED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// In the started callback: was this download started by `start` for exactly `url` in `tab`? Used up once.
/// Some(row it replaces) when it was.
pub fn take_grant(url: &str, tab: u32) -> Option<Option<i64>> {
    let d = wry::current_download()?;
    prune_grants(false, Some(&d));
    GRANTS.with(|g| {
        let mut g = g.borrow_mut();
        let at = g.iter().position(|x| x.download == d || (crate::downloads::control("urlgrant") && x.url == url && x.tab == tab))?;
        let grant = g.remove(at);
        (grant.url == url && grant.tab == tab).then_some(grant.replaces)
    })
}
