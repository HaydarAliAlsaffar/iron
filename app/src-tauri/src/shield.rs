// The shield: ties the filter lists (filters.rs), the Mac blocker (mac/blocker.rs) and the
// scriptlets (cosmetics.rs) to the app. It owns the hourly update, the site modes and the
// per-frame scripts for Full sites. Commands call the two `*_site_mode` functions.
//
// Modes are compiled into the lists by host (see MODULES.md), so every tab gets both lists and
// a mode change only needs a rebuild and a swap. Threads: everything slow runs on worker
// threads. WebKit objects are only touched on the main thread, inside mac/blocker.rs.
use adblock::Engine;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;
use tauri::{AppHandle, Manager, Url};

use crate::{filters, tabs};

const HOUR: Duration = Duration::from_secs(3600);
/// Longest a new tab waits for the saved lists to be attached (start-up only).
const READY_WAIT: Duration = Duration::from_secs(10);
/// WebKit takes about 2.4 s for 133,000 rules. This is the give-up point.
const COMPILE_WAIT: Duration = Duration::from_secs(120);

/// Counts finished list swaps (selftest waits on it).
pub static GENERATION: AtomicUsize = AtomicUsize::new(0);
static TOKEN: AtomicU64 = AtomicU64::new(0);

/// Is protection really on? Shown to the user through the tab snapshot (see `mode_of_url`).
#[derive(Clone, Copy, PartialEq)]
enum Protection {
    /// Nothing attached yet (first run: lists still downloading).
    Loading,
    /// Lists compiled and attached to every tab.
    Ready,
    /// The first lists could not be built or compiled.
    Failed,
}

#[derive(Default)]
struct State {
    modes: BTreeMap<String, String>,
    engine: Option<Arc<Engine>>,
}

pub struct Shield {
    /// Lists, custom.txt, sites.json and the compiled output.
    dir: PathBuf,
    /// WebKit's compiled rule lists.
    store: PathBuf,
    state: Mutex<State>,
    protection: Mutex<Protection>,
    ready: (Mutex<bool>, Condvar),
    /// One rebuild at a time.
    refreshing: Mutex<()>,
    /// The host of the page each tab last committed (the top site its frames belong to).
    tops: Mutex<HashMap<String, String>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn shield(app: &AppHandle) -> Option<tauri::State<'_, Shield>> {
    app.try_state::<Shield>()
}

/// The folder of WebKit's compiled rule lists (a borrowed page's one-host list is compiled there,
/// then removed from it at once, mac/blocker.rs `compile_one`).
pub fn rule_dir(app: &AppHandle) -> Option<std::path::PathBuf> {
    shield(app).map(|s| s.store.clone())
}

/// Set up the state, then load the saved lists and start the hourly update on a worker
/// thread. `updates` is false in hidden test runs, which must never use the network.
pub fn start(app: &AppHandle, data: &std::path::Path, updates: bool) {
    let dir = data.join("filters");
    let store = data.join("rulelists");
    for d in [&dir, &store] {
        if let Err(e) = crate::db::make_private_dir(d) {
            eprintln!("shield: {}: {e}", d.display());
        }
    }
    if let Err(e) = filters::seed(&dir) {
        eprintln!("shield: seeding the filters folder failed: {e}");
    }
    app.manage(Shield {
        dir,
        store,
        state: Mutex::default(),
        protection: Mutex::new(Protection::Loading),
        ready: (Mutex::new(false), Condvar::new()),
        refreshing: Mutex::new(()),
        tops: Mutex::default(),
    });
    #[cfg(target_os = "macos")]
    {
        // A borrowed page's one-host list left on disk by a failed removal or a quit goes now.
        let store = data.join("rulelists");
        let _ = app.run_on_main_thread(move || crate::mac::blocker::sweep_borrowed(&store));
    }
    let app = app.clone();
    std::thread::spawn(move || {
        // The engine and the compile take a second or two each, so they run side by side. Tabs
        // wait for both (up to READY_WAIT) so the first page already has its rules and scripts.
        std::thread::scope(|sc| {
            sc.spawn(|| {
                if let Err(e) = load_engine(&app) {
                    eprintln!("shield: scriptlets not ready: {e}");
                }
            });
            if let Err(e) = load_saved(&app) {
                eprintln!("shield: saved lists not loaded: {e}");
            }
        });
        set_ready(&app);
        if updates {
            loop {
                update_once(&app);
                std::thread::sleep(HOUR);
            }
        }
    });
}

fn set_ready(app: &AppHandle) {
    if let Some(s) = shield(app) {
        *lock(&s.ready.0) = true;
        s.ready.1.notify_all();
    }
}

/// Block until the saved lists are attached (or gave up), so the first tab is covered.
/// Never call on the main thread: WebKit's answer arrives there.
pub fn wait_ready(app: &AppHandle) {
    let Some(s) = shield(app) else { return };
    let (m, cv) = &s.ready;
    let g = lock(m);
    let _ = cv.wait_timeout_while(g, READY_WAIT, |ready| !*ready);
}

fn set_protection(s: &Shield, p: Protection) {
    *lock(&s.protection) = p;
}

// Start-up: attach the last compiled lists. No download, no conversion.
fn load_saved(app: &AppHandle) -> Result<(), String> {
    let s = shield(app).ok_or("no shield")?;
    let _one = lock(&s.refreshing);
    // Lists compiled by an older converter: rebuild from the saved lists (no download).
    if s.dir.join("compiled/full.json").exists() && filters::compiled_is_stale(&s.dir.join("compiled")) {
        return refresh_locked(app, &s);
    }
    let (full, light) = (std::fs::read_to_string(s.dir.join("compiled/full.json")), std::fs::read_to_string(s.dir.join("compiled/light.json")));
    let (Ok(full), Ok(light)) = (full, light) else { return Ok(()) }; // first run: the update thread builds them
    match attach_with(app, &s, &full, &light, || Ok(())) {
        Ok(()) => {
            set_protection(&s, Protection::Ready);
            Ok(())
        }
        Err(e) => {
            set_protection(&s, Protection::Failed);
            Err(e)
        }
    }
}

// Start-up: the scriptlet engine and the site modes, from the saved lists.
fn load_engine(app: &AppHandle) -> Result<(), String> {
    let s = shield(app).ok_or("no shield")?;
    let mut inputs = filters::read_inputs(&s.dir)?;
    inputs.modes = filters::read_modes(&s.dir)?;
    *lock(&s.state) = State { modes: inputs.modes.clone(), engine: make_engine(&inputs)? };
    Ok(())
}

fn make_engine(inputs: &filters::EngineInputs) -> Result<Option<Arc<Engine>>, String> {
    if inputs.lists.is_empty() {
        return Ok(None);
    }
    crate::cosmetics::build_engine(&inputs.trusted, &inputs.lists, &inputs.custom).map(|e| Some(Arc::new(e)))
}

// Compile both lists in WebKit (nothing attached yet), run `prepare` (build the engine, publish the
// files), and only if that worked swap the lists into every tab. Blocks until WebKit answers.
// A compile that takes too long is cancelled, so its late answer can never be swapped in.
#[cfg(target_os = "macos")]
fn attach_with<T>(app: &AppHandle, s: &Shield, full: &str, light: &str, prepare: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    use crate::mac::blocker;
    let (tx, rx) = std::sync::mpsc::channel();
    let token = TOKEN.fetch_add(1, Ordering::SeqCst) + 1;
    let (store, full, light) = (s.store.clone(), full.to_string(), light.to_string());
    app.run_on_main_thread(move || blocker::compile(&store, token, &full, &light, tx)).map_err(|e| e.to_string())?;
    let cancel = || {
        let _ = app.run_on_main_thread(move || blocker::cancel(token));
    };
    match rx.recv_timeout(COMPILE_WAIT) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e),
        Err(_) => {
            cancel();
            return Err("WebKit did not answer".into());
        }
    }
    let out = match prepare() {
        Ok(v) => v,
        Err(e) => {
            cancel();
            return Err(e);
        }
    };
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let ok = blocker::commit(token);
        if ok {
            blocker::clear_all(); // scripts were made for the old modes
        }
        let _ = tx.send(ok);
    })
    .map_err(|e| e.to_string())?;
    if !rx.recv_timeout(Duration::from_secs(10)).unwrap_or(false) {
        cancel();
        return Err("the compiled lists were not swapped in".into());
    }
    GENERATION.fetch_add(1, Ordering::SeqCst);
    Ok(out)
}

// Windows: no WebKit lists to compile. Network blocking uses the same adblock engine as the page
// scripts (winview.rs asks `win_blocks` for every request), so `prepare` (which builds the engine and
// publishes the files) is the whole job; then every tab's scripts are made again.
#[cfg(windows)]
fn attach_with<T>(app: &AppHandle, _: &Shield, _: &str, _: &str, prepare: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let _ = (&COMPILE_WAIT, &TOKEN);
    let out = prepare()?;
    let _ = app.run_on_main_thread(crate::winview::clear_all);
    GENERATION.fetch_add(1, Ordering::SeqCst);
    Ok(out)
}

/// Windows: should the request `url` of `kind` that tab `label` makes be blocked? The top site's
/// mode decides (off: never; light and full: the network rules). Main thread, quick (memory only).
#[cfg(windows)]
pub fn win_blocks(app: &AppHandle, label: &str, url: &str, kind: &str) -> bool {
    let Some(s) = shield(app) else { return false };
    let top = lock(&s.tops).get(label).cloned();
    let (engine, mode) = {
        let st = lock(&s.state);
        let host = top.clone().or_else(|| host_of(url));
        (st.engine.clone(), host.map_or("full", |h| filters::effective_mode(&st.modes, &h)))
    };
    let Some(engine) = engine.filter(|_| mode != "off") else { return false };
    let source = top.map(|h| format!("https://{h}/")).unwrap_or_else(|| url.to_string());
    let Ok(req) = adblock::request::Request::new(url, &source, kind, "GET") else { return false };
    engine.check_network_request(&req).should_block()
}

/// Convert the saved lists and the site modes, compile them in WebKit, build the scriptlet engine,
/// publish the compiled files, and only then swap everything in. If any step fails the lists in use
/// (and the published files) stay as they are.
pub fn refresh(app: &AppHandle) -> Result<(), String> {
    let s = shield(app).ok_or("no shield")?;
    let _one = lock(&s.refreshing);
    refresh_locked(app, &s)
}

// Needs the `refreshing` lock held.
fn refresh_locked(app: &AppHandle, s: &Shield) -> Result<(), String> {
    let r = (|| {
        let staged = s.dir.join("staged");
        let inputs = filters::build_to(&s.dir, &staged)?;
        let full = std::fs::read_to_string(staged.join("full.json")).map_err(|e| e.to_string())?;
        let light = std::fs::read_to_string(staged.join("light.json")).map_err(|e| e.to_string())?;
        let engine = attach_with(app, s, &full, &light, || {
            let engine = make_engine(&inputs)?;
            filters::publish(&staged, &s.dir.join("compiled"))?;
            Ok(engine)
        })?;
        *lock(&s.state) = State { modes: inputs.modes, engine };
        set_protection(s, Protection::Ready);
        Ok(())
    })();
    if r.is_err() && *lock(&s.protection) != Protection::Ready {
        set_protection(s, Protection::Failed);
    }
    r
}

// One round of the hourly job: fetch what is due, rebuild if a list changed (or nothing was built yet).
fn update_once(app: &AppHandle) {
    let Some(s) = shield(app) else { return };
    let changed = match filters::update_all(&s.dir, crate::db::now_ms().max(0) as u64) {
        Ok(results) => results.iter().fold(false, |any, r| {
            if let Err(e) = &r.result {
                eprintln!("filters: {}: {e}", r.name);
            }
            any || matches!(&r.result, Ok(m) if m == "updated")
        }),
        Err(e) => {
            eprintln!("filters: update failed: {e}");
            false
        }
    };
    if changed || !s.dir.join("compiled/full.json").exists() {
        if let Err(e) = refresh(app) {
            eprintln!("filters: rebuild failed, keeping the current lists: {e}");
        }
    }
}

/// What the address bar's shield button shows for a site.
pub fn get_site_mode(app: &AppHandle, host: &str) -> Result<String, String> {
    let s = shield(app).ok_or("no shield")?;
    let host = filters::normalize_host(host).ok_or("not a valid site name")?;
    Ok(filters::effective_mode(&filters::read_modes(&s.dir)?, &host).into())
}

/// The mode in force for the site of `url`, or why there is no protection: "loading" (first lists
/// not ready), "failed" (they could not be built), "unavailable" (Windows).
pub fn mode_of_url(app: &AppHandle, url: &str) -> &'static str {
    let Some(s) = shield(app) else { return "loading" };
    let p = *lock(&s.protection);
    match p {
        Protection::Loading => "loading",
        Protection::Failed => "failed",
        Protection::Ready => host_of(url).map_or("full", |host| filters::effective_mode(&lock(&s.state).modes, &host)),
    }
}

/// Save a site's mode and apply it: one lock covers writing sites.json, building, compiling and
/// installing, all from that one file. If the rebuild fails the old setting is put back and the
/// error is returned. On success the tabs on that site reload in the background.
pub fn set_site_mode(app: &AppHandle, host: &str, mode: &str) -> Result<(), String> {
    let s = shield(app).ok_or("no shield")?;
    let _one = lock(&s.refreshing);
    let backup = filters::sites_backup(&s.dir)?;
    filters::set_site(&s.dir, host, mode)?;
    if let Err(e) = refresh_locked(app, &s) {
        if let Err(e2) = filters::sites_restore(&s.dir, &backup) {
            eprintln!("filters: could not put sites.json back: {e2}");
        }
        return Err(format!("could not apply the change: {e}"));
    }
    let host = filters::normalize_host(host).ok_or("not a valid site name")?;
    let app = app.clone();
    std::thread::spawn(move || reload_site(&app, &host));
    Ok(())
}

/// The host of the page tab `label` last committed (what its site mode applies to).
pub fn top_host(app: &AppHandle, label: &str) -> Option<String> {
    lock(&shield(app)?.tops).get(label).cloned()
}

fn host_of(url: &str) -> Option<String> {
    Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase))
}

fn on_site(url: &str, host: &str) -> bool {
    host_of(url).is_some_and(|h| h == host || h.ends_with(&format!(".{host}")))
}

// Reload every open tab whose page is on `host` or one of its subdomains.
pub(crate) fn reload_site(app: &AppHandle, host: &str) {
    for t in tabs::snapshot(app).tabs {
        if !t.lazy && on_site(&t.url, host) {
            if let Err(e) = tabs::reload(app, t.id) {
                eprintln!("filters: reload of tab {} failed: {e}", t.id);
            }
        }
    }
}

/// Selftest only: while true, the "reload without blocking" timer has not started counting.
#[cfg(feature = "selftest")]
pub static WD_GATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The watchdog bar's button: reload tab `id` once with the network lists and the scriptlets and
/// hide rules off for that load. The saved site mode is not touched. The lists come back at the
/// next navigation (mac/blocker.rs). The rule log says what was off.
pub fn reload_unblocked(app: &AppHandle, id: u32) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let label = format!("tab-{id}");
        let (tx, rx) = std::sync::mpsc::channel();
        let l = label.clone();
        app.run_on_main_thread(move || {
            let _ = tx.send(crate::mac::blocker::go_bare(&l));
        })
        .map_err(|e| e.to_string())?;
        let Some(since) = rx.recv_timeout(Duration::from_secs(10)).ok().flatten() else { return Err("could not turn blocking off for this load".into()) };
        // The timer: the lists come back after the limit whatever the page or the user does.
        let (app2, l2) = (app.clone(), label.clone());
        std::thread::spawn(move || {
            #[cfg(feature = "selftest")]
            {
                // The selftest holds the timer until it has looked (at most 20 s, so it cannot hang).
                let t = std::time::Instant::now();
                while WD_GATE.load(Ordering::SeqCst) && t.elapsed() < Duration::from_secs(20) {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            std::thread::sleep(crate::mac::blocker::bare_max());
            let _ = app2.run_on_main_thread(move || crate::mac::blocker::expire_bare(&l2, since));
        });
        // The commit clears the log, so this waits for the page's own host (see rulelog.rs).
        if let Some(host) = top_host(app, &label) {
            crate::rulelog::record_pending(&label, crate::rulelog::Kind::Watchdog, &host, "Reloaded without blocking: lists and scripts off for this load");
        }
        let r = tabs::reload(app, id);
        if r.is_err() {
            let _ = app.run_on_main_thread(move || crate::mac::blocker::end_bare(&label));
        }
        r
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, id);
        Err("not available on Windows yet".into())
    }
}

/// The tab's page finished loading, or its load failed: a "reload without blocking" is over.
pub fn load_ended(app: &AppHandle, label: &str) {
    #[cfg(target_os = "macos")]
    {
        let label = label.to_string();
        on_main(app, move || crate::mac::blocker::page_finished(&label));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, label);
}

/// The tab's load failed (see tabs.rs `Watch`): the lists come back at once.
pub fn load_failed(app: &AppHandle, label: &str) {
    #[cfg(target_os = "macos")]
    {
        let label = label.to_string();
        on_main(app, move || crate::mac::blocker::end_bare(&label));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, label);
}

/// A tab's page committed: remember its host (frames loaded after this belong to that site) and
/// forget the scripts made for the page before.
pub fn committed(app: &AppHandle, label: &str, url: &str) {
    let host = host_of(url);
    if let (Some(s), Some(host)) = (shield(app), host.clone()) {
        lock(&s.tops).insert(label.to_string(), host);
    }
    crate::rulelog::committed(label, host.as_deref());
    crate::claude::page_changed(label);
    crate::watchdog::committed(label);
    #[cfg(windows)]
    {
        let (label, host, url) = (label.to_string(), host.clone(), url.to_string());
        let _ = app.run_on_main_thread(move || {
            crate::winview::committed(&label, host.as_deref());
            crate::wincap::commit(&label, &url);
        });
    }
    #[cfg(target_os = "macos")]
    on_main(app, {
        let label = label.to_string();
        let url = url.to_string();
        move || {
            crate::mac::blocker::clear(&label);
            crate::mac::blocker::page_committed(&label);
            crate::mac::channel::committed(&label, &url);
        }
    });
}

// Run now if already on the main thread (keeps the order with `on_navigation`), else queue it.
#[cfg(target_os = "macos")]
fn on_main(app: &AppHandle, f: impl FnOnce() + Send + 'static) {
    if objc2::MainThreadMarker::new().is_some() {
        f();
    } else {
        let _ = app.run_on_main_thread(f);
    }
}

/// The tab's webview is built (Tauri's own scripts are in). Call right after `add_child`.
pub fn tab_built(app: &AppHandle, label: &str) {
    #[cfg(target_os = "macos")]
    {
        let label = label.to_string();
        // The bridge keeps a weak reference to the view (to run its private-world script).
        if let Some(w) = app.get_webview(&label) {
            let l = label.clone();
            let _ = w.with_webview(move |pw| crate::mac::channel::bind(&l, pw.inner()));
        }
        let _ = app.run_on_main_thread(move || crate::mac::blocker::ready(&label));
    }
    #[cfg(windows)]
    {
        let (a, label) = (app.clone(), label.to_string());
        let _ = app.run_on_main_thread(move || crate::winview::attach(&a, &label));
    }
}

/// A tab closed: drop what we keep for it. Call after its webview is closed.
pub fn forget(app: &AppHandle, label: &str) {
    crate::rulelog::forget(label);
    crate::claude::tab_closed(label);
    crate::watchdog::forget(label);
    // Its view is gone (a close, a sleep, a park): a ref to it must not reach the next view, whose
    // page numbers start again at 1. Selftest control `refkeep`: kept.
    if let Some(id) = label.strip_prefix("tab-").and_then(|s| s.parse().ok()).filter(|_| !crate::agent_tools::read_control("refkeep")) {
        crate::agent_tools::forget_refs(id);
    }
    // Its GIF recording goes with the view (a close, a sleep, a park).
    if let Some(id) = label.strip_prefix("tab-").and_then(|s| s.parse::<u32>().ok()) {
        crate::agent_tools::drop_recordings(&[id]);
    }
    if let Some(s) = shield(app) {
        lock(&s.tops).remove(label);
    }
    #[cfg(target_os = "macos")]
    {
        let label = label.to_string();
        let _ = app.run_on_main_thread(move || crate::mac::blocker::forget(&label));
    }
    #[cfg(windows)]
    {
        let label = label.to_string();
        let _ = app.run_on_main_thread(move || crate::winview::forget(&label));
    }
}

/// A frame in tab `label` is about to load `url` (called from `on_navigation`, main thread,
/// for the top page and for frames; WebKit does not say which). Adds the scripts that frame should
/// run, if its site is Full. Two entries are possible: as a top page (key "host|host", the host's
/// own mode) and as a frame in the page the tab shows (key "host|top", the top page's mode). The
/// script in the frame picks the one that matches its real top host, so an entry made for another
/// top page is never used.
#[cfg(target_os = "macos")]
pub fn on_navigation(app: &AppHandle, label: &str, url: &Url) {
    let (Some(s), Some(host)) = (shield(app), url.host_str().map(str::to_ascii_lowercase)) else { return };
    let top = lock(&s.tops).get(label).cloned();
    // A "reload without blocking" load (watchdog.rs): no scripts for it, and the lists come back at the next navigation.
    if crate::mac::blocker::bare_navigation(label) {
        return;
    }
    let (engine, as_main, as_sub) = {
        let st = lock(&s.state);
        let full = |h: &str| filters::effective_mode(&st.modes, h) == "full";
        (st.engine.clone(), full(&host), top.as_deref().is_some_and(full))
    };
    let Some(frame) = engine.filter(|_| as_main || as_sub).and_then(|e| crate::cosmetics::frame_js(&e, url.as_str())) else { return };
    // What we installed for this frame goes in the rule log (as_main ones wait for the commit).
    {
        use crate::rulelog::{record, record_pending, Kind};
        let mut kinds = vec![];
        if frame.hides > 0 {
            kinds.push((Kind::Hide, format!("{} hide rule{}", frame.hides, if frame.hides == 1 { "" } else { "s" })));
        }
        if frame.scriptlets {
            kinds.push((Kind::Scriptlet, "installed for this page".to_string()));
        }
        for (kind, detail) in &kinds {
            // Only the page's own host can be switched off from the log (modes are per top site).
            if as_sub {
                record(label, *kind, &host, detail, top.as_deref() == Some(host.as_str()));
            }
            if as_main {
                record_pending(label, *kind, &host, detail);
            }
        }
    }
    let js = frame.js;
    let mut items = vec![];
    if as_main {
        items.push((format!("{host}|{host}"), js.clone()));
    }
    if let (true, Some(top)) = (as_sub, top) {
        items.push((format!("{host}|{top}"), js));
    }
    crate::mac::blocker::add_entries(label, items);
}

/// Windows: the same scripts as the Mac's `on_navigation`, into the tab's WebView2 dispatcher.
#[cfg(windows)]
pub fn on_navigation(app: &AppHandle, label: &str, url: &Url) {
    let (Some(s), Some(host)) = (shield(app), url.host_str().map(str::to_ascii_lowercase)) else { return };
    let top = lock(&s.tops).get(label).cloned();
    let (engine, as_main, as_sub) = {
        let st = lock(&s.state);
        let full = |h: &str| filters::effective_mode(&st.modes, h) == "full";
        (st.engine.clone(), full(&host), top.as_deref().is_some_and(full))
    };
    let Some(frame) = engine.filter(|_| as_main || as_sub).and_then(|e| crate::cosmetics::frame_js(&e, url.as_str())) else { return };
    {
        use crate::rulelog::{record, record_pending, Kind};
        let mut kinds = vec![];
        if frame.hides > 0 {
            kinds.push((Kind::Hide, format!("{} hide rule{}", frame.hides, if frame.hides == 1 { "" } else { "s" })));
        }
        if frame.scriptlets {
            kinds.push((Kind::Scriptlet, "installed for this page".to_string()));
        }
        for (kind, detail) in &kinds {
            if as_sub {
                record(label, *kind, &host, detail, top.as_deref() == Some(host.as_str()));
            }
            if as_main {
                record_pending(label, *kind, &host, detail);
            }
        }
    }
    let js = frame.js;
    let mut items = vec![];
    if as_main {
        items.push((format!("{host}|{host}"), js.clone()));
    }
    if let (true, Some(top)) = (as_sub, top) {
        items.push((format!("{host}|{top}"), js));
    }
    crate::winview::add_entries(label, items);
}

/// A configuration for a new tab with the rule lists attached before the first load (Mac).
///
/// The WebKit object is main-thread only. It is made on the main thread, then handed to the thread
/// that builds the tab, which only takes a clone for Tauri (`for_builder`; retain and release are
/// atomic, and nothing is sent to the object). Our own reference is released on the main thread
/// whatever happens: this value's Drop posts the release there (also after a timeout or an error).
#[cfg(target_os = "macos")]
pub struct TabConfig {
    cfg: Option<objc2::rc::Retained<objc2_web_kit::WKWebViewConfiguration>>,
    app: AppHandle,
}

#[cfg(target_os = "macos")]
impl TabConfig {
    pub fn for_builder(&self) -> objc2::rc::Retained<objc2_web_kit::WKWebViewConfiguration> {
        self.cfg.clone().expect("configuration is only taken in Drop")
    }
}

// SAFETY: see the type's comment. The Retained is never messaged off the main thread (only cloned,
// which is an atomic retain) and is never dropped off it (Drop below).
#[cfg(target_os = "macos")]
unsafe impl Send for TabConfig {}

#[cfg(target_os = "macos")]
impl Drop for TabConfig {
    fn drop(&mut self) {
        let Some(cfg) = self.cfg.take() else { return };
        if objc2::MainThreadMarker::new().is_some() {
            return; // dropped here, on the main thread
        }
        struct Hand(std::mem::ManuallyDrop<objc2::rc::Retained<objc2_web_kit::WKWebViewConfiguration>>);
        // SAFETY: the value only travels to the main thread, where it is released. If the closure
        // never runs (app exiting) it is leaked, never released on this thread.
        unsafe impl Send for Hand {}
        impl Hand {
            // Whole-value method, so a closure captures the Send wrapper and not the field.
            fn release(mut self) {
                // SAFETY: called once, on the main thread.
                unsafe { std::mem::ManuallyDrop::drop(&mut self.0) }
            }
        }
        let hand = Hand(std::mem::ManuallyDrop::new(cfg));
        let _ = self.app.run_on_main_thread(move || hand.release());
    }
}

#[cfg(target_os = "macos")]
/// `hidden` is Some((owner, store number)) for a hidden page (mac/stores.rs).
pub fn tab_config(app: &AppHandle, label: &str, hidden: Option<(u64, u64)>) -> Result<TabConfig, String> {
    wait_ready(app);
    let (tx, rx) = std::sync::mpsc::channel();
    let (name, handle) = (label.to_string(), app.clone());
    app.run_on_main_thread(move || {
        // If nobody is waiting any more, the failed send drops the value here, on the main thread.
        let _ = tx.send(crate::mac::blocker::new_config(&name, hidden).map(|cfg| TabConfig { cfg: Some(cfg), app: handle }));
    })
    .map_err(|e| e.to_string())?;
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Some(cfg)) => Ok(cfg),
        _ => {
            forget(app, label); // the main thread may still register the tab later; this queues behind it
            Err("no configuration".into())
        }
    }
}

/// A popup's configuration: WebKit's offered one with a fresh controller (mac/blocker.rs
/// `popup_config`). Called on the main thread inside WebKit's new-window call, so it never waits:
/// lists not ready yet, a store that is not the profile's, or no shield, and there is no popup.
#[cfg(target_os = "macos")]
pub fn popup_config(app: &AppHandle, label: &str, offered: objc2::rc::Retained<objc2_web_kit::WKWebViewConfiguration>) -> Result<TabConfig, String> {
    let ready = shield(app).is_some_and(|s| *lock(&s.ready.0));
    if !ready || !crate::mac::blocker::popup_config(label, &offered) {
        forget(app, label);
        return Err("no popup configuration".into());
    }
    Ok(TabConfig { cfg: Some(offered), app: app.clone() })
}

#[cfg(test)]
mod tests {
    use super::host_of;

    #[test]
    fn host_of_lowercases_and_rejects_junk() {
        assert_eq!(host_of("https://WWW.Example.com:8080/x").as_deref(), Some("www.example.com"));
        assert_eq!(host_of("http://127.0.0.1:1/").as_deref(), Some("127.0.0.1"));
        assert_eq!(host_of("about:blank"), None);
        assert_eq!(host_of("not a url"), None);
    }
}
