// One check that every command runs first. Tauri's capability (capabilities/chrome.json)
// already limits commands to the chrome webview on the app origin. This is a second,
// independent lock in our own code, so one config mistake cannot open IPC to web pages.
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Manager, Runtime, Url, Webview};

/// Label of the webview that runs our own UI.
pub const CHROME: &str = "chrome";
/// The popover webview (overlay.rs): also our own UI, loaded from the same bundle, but it may call
/// only the few commands the popovers need (capabilities/overlay.json) and uses `guard_ui`.
pub const OVERLAY: &str = "overlay";

/// Counters for the selftest: how many calls passed and how many were refused.
pub static PASSED: AtomicUsize = AtomicUsize::new(0);
pub static DENIED: AtomicUsize = AtomicUsize::new(0);

/// Origins our own UI is served from. In a release build that is only the tauri
/// protocol. In `tauri dev` it is also the Vite dev server from tauri.conf.json.
pub fn app_origins<R: Runtime>(app: &AppHandle<R>) -> Vec<Url> {
    let proto = if cfg!(windows) { "http://tauri.localhost" } else { "tauri://localhost" };
    #[allow(unused_mut)]
    let mut v = vec![Url::parse(proto).expect("static url")];
    #[cfg(dev)]
    if let Some(u) = app.config().build.dev_url.clone() {
        v.push(u);
    }
    let _ = app;
    v
}

/// Same scheme, host and port. `Url::origin()` is not used because custom schemes
/// like tauri:// give an opaque origin that never equals anything.
pub fn is_app_origin(url: &Url, origins: &[Url]) -> bool {
    origins.iter().any(|o| {
        o.scheme() == url.scheme()
            && o.host_str().is_some()
            && o.host_str() == url.host_str()
            && o.port_or_known_default() == url.port_or_known_default()
    })
}

/// The pure rule: the caller must be one of the `allowed` webviews and must be on the app origin.
pub fn check_in(allowed: &[&str], label: &str, url: &Url, origins: &[Url]) -> Result<(), String> {
    if allowed.contains(&label) && is_app_origin(url, origins) {
        Ok(())
    } else {
        Err("not allowed".into())
    }
}

/// The chrome only (the tests; commands use `guard`).
#[cfg(test)]
pub fn check(label: &str, url: &Url, origins: &[Url]) -> Result<(), String> {
    check_in(&[CHROME], label, url, origins)
}

// ---- Windows (multi-window P1) ----
// Every window has its own chrome webview: slot 1 is "chrome" (in window "main"), slots 2..8 are
// "chrome-2".."chrome-8" (in "win-2".."win-8"). capabilities/chrome.json lists exactly these eight
// labels, no glob. The ACL alone would admit a listed label that Iron never built, so the guard also
// keeps its own list of the chromes wins.rs built and has not closed (the registry below).

/// The most windows Iron opens. Slot numbers are 1..=MAX_WINDOWS and are reused.
pub const MAX_WINDOWS: u8 = 8;

/// The chrome label of a slot (1..=MAX_WINDOWS).
pub fn chrome_label(slot: u8) -> String {
    if slot == 1 {
        CHROME.to_string()
    } else {
        format!("chrome-{slot}")
    }
}

/// The slot of an exact chrome label, by comparing with every label Iron can build (no parsing, so
/// "chrome-02", "chrome-2 ", "Chrome-2", "chrome-1", "chrome-9" and "chrome-22" are no chrome).
pub fn chrome_slot_of(label: &str) -> Option<u8> {
    (1..=MAX_WINDOWS).find(|&s| chrome_label(s) == label)
}

/// Which chrome slots are built and open, by slot number (index 0 unused): 0 for closed, else the
/// generation of the build in that slot. A slot reused by a new window gets a new number, so a call
/// that started for the old window is refused once it reaches the op lock (`current`). A leaf lock:
/// nothing else is taken while it is held, and nothing is emitted under it.
static BUILT: Mutex<[u32; MAX_WINDOWS as usize + 1]> = Mutex::new([0; MAX_WINDOWS as usize + 1]);
static NEXT_GEN: AtomicU32 = AtomicU32::new(1);

fn gens() -> [u32; MAX_WINDOWS as usize + 1] {
    *BUILT.lock().unwrap_or_else(|e| e.into_inner())
}

fn built() -> [bool; MAX_WINDOWS as usize + 1] {
    gens().map(|g| g != 0)
}

/// wins.rs built this slot's chrome: the guard admits its label from now on. Its new generation.
pub fn register(slot: u8) -> u32 {
    if !(1..=MAX_WINDOWS).contains(&slot) {
        return 0;
    }
    let gen = NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    BUILT.lock().unwrap_or_else(|e| e.into_inner())[slot as usize] = gen;
    gen
}

/// The slot's window is closing: its chrome label is refused from now on (before the window goes).
pub fn unregister(slot: u8) {
    if (1..=MAX_WINDOWS).contains(&slot) {
        BUILT.lock().unwrap_or_else(|e| e.into_inner())[slot as usize] = 0;
    }
}

/// The closed slot's event channel is let go (wins::close, after its KEY lock: dropping a Channel runs a
/// script in its webview, so never under a lock). A stale one is never used anyway (`emit_caller`).
pub fn drop_channel(slot: u8) {
    if (1..=MAX_WINDOWS).contains(&slot) {
        let old = CHANNELS.lock().unwrap_or_else(|e| e.into_inner())[slot as usize].take();
        drop(old);
    }
}

// ---- Events to a chrome ----
// Tauri's event bus cannot keep one window's news from another chrome: a JS listener names its own target
// (`plugin:event|listen`), Any matches every emit_to, and a listener can also claim another chrome's label.
// So every event to a chrome goes on the Channel that chrome handed Iron (`chrome_events`), which only
// that webview can read, and capabilities/chrome.json grants no event listening at all.

/// Each slot's event channel and the generation of the chrome that sent it (index 0 unused). A leaf lock:
/// the channel is cloned out and sent to after the lock is let go (a send runs a script in the webview).
static CHANNELS: Mutex<[Option<(u32, Channel)>; MAX_WINDOWS as usize + 1]> = Mutex::new([const { None }; MAX_WINDOWS as usize + 1]);

/// `chrome_events`: the calling chrome's channel for its own window's events. Call after the guard.
pub fn set_channel<R: Runtime>(w: &Webview<R>, ch: Channel) -> Result<(), String> {
    let c = caller_slot(w)?;
    // The window is checked again under the lock: a call from a chrome whose window closed (and maybe was
    // rebuilt) since it was read must not replace the new chrome's channel. Whatever is let go (the old
    // channel, or this one when refused) is dropped after the lock (a drop runs a script in its webview).
    let r = {
        let mut t = CHANNELS.lock().unwrap_or_else(|e| e.into_inner());
        let live = current(c);
        install(&mut t[c.slot as usize], c, live, ch)
    };
    match r {
        Ok(old) => {
            drop(old);
            Ok(())
        }
        Err(refused) => {
            drop(refused);
            Err("no window".into())
        }
    }
}

/// The pure rule of `set_channel`: put `ch` in a slot's entry only if `c` is still the window open there
/// (`live`, read under the same lock). Ok: what it replaced. Err: `ch` back, the entry untouched.
fn install<T>(entry: &mut Option<(u32, T)>, c: Caller, live: bool, ch: T) -> Result<Option<(u32, T)>, T> {
    if !live || c.gen == 0 {
        return Err(ch);
    }
    Ok(std::mem::replace(entry, Some((c.gen, ch))))
}

/// Selftest control `rawemit` (IRON_MULTIWIN_CONTROL): also send on Tauri's event bus, as round 1 did.
#[cfg(feature = "selftest")]
pub static RAW_EMIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Send an event to exactly the window `c` names: only while that build is still open, on the channel
/// its own chrome gave. Nothing if the slot was closed or rebuilt since `c` was read.
pub fn emit_caller<R: Runtime, S: serde::Serialize>(app: &AppHandle<R>, c: Caller, event: &str, payload: S) {
    #[derive(serde::Serialize)]
    struct Msg<'a, S> {
        event: &'a str,
        payload: S,
    }
    #[cfg(feature = "selftest")]
    if RAW_EMIT.load(Ordering::SeqCst) && current(c) {
        use tauri::Emitter;
        let _ = app.emit_to(chrome_label(c.slot).as_str(), event, &payload);
    }
    let _ = app;
    if c.gen == 0 || !(1..=MAX_WINDOWS).contains(&c.slot) {
        return;
    }
    let ch = CHANNELS.lock().unwrap_or_else(|e| e.into_inner())[c.slot as usize].as_ref().filter(|(g, _)| *g == c.gen).map(|(_, ch)| ch.clone());
    let Some(ch) = ch.filter(|_| current(c)) else { return };
    // Serialized straight to one string (no extra copy of the payload as a JSON value).
    if let Ok(json) = serde_json::to_string(&Msg { event, payload }) {
        let _ = ch.send(InvokeResponseBody::Json(json));
    }
}

/// The generation of the window open in `slot` (0: none).
pub fn gen_of(slot: u8) -> u32 {
    if (1..=MAX_WINDOWS).contains(&slot) {
        gens()[slot as usize]
    } else {
        0
    }
}

/// A window as a command saw it: its slot and the generation of its build at that moment.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Caller {
    pub slot: u8,
    pub gen: u32,
}

/// Rust's own callers (menus, links, a window just built) name a slot: its current build.
impl From<u8> for Caller {
    fn from(slot: u8) -> Self {
        Caller { slot, gen: gen_of(slot) }
    }
}

/// Is `c` still the window open in its slot? (Not closed, not rebuilt since.)
pub fn current(c: Caller) -> bool {
    c.gen != 0 && gen_of(c.slot) == c.gen
}

/// The slots whose chrome is built and open, lowest first.
pub fn slots() -> Vec<u8> {
    let b = built();
    (1..=MAX_WINDOWS).filter(|&s| b[s as usize]).collect()
}

pub fn is_built(slot: u8) -> bool {
    (1..=MAX_WINDOWS).contains(&slot) && built()[slot as usize]
}

/// The pure rule: the slot of `label` if it is an exact chrome label whose slot is in `built`.
fn admitted(label: &str, built: &[bool]) -> Option<u8> {
    chrome_slot_of(label).filter(|&s| built.get(s as usize).copied().unwrap_or(false))
}

/// What the caller is to the guard: CHROME for a registered chrome, OVERLAY for the popover, else nothing.
fn role(label: &str, built: &[bool]) -> Option<&'static str> {
    if admitted(label, built).is_some() {
        Some(CHROME)
    } else if label == OVERLAY {
        Some(OVERLAY)
    } else {
        None
    }
}

/// Call this first in every command. Fails closed if the URL cannot be read.
pub fn guard<R: Runtime>(w: &Webview<R>) -> Result<(), String> {
    guard_in(w, &[CHROME])
}

/// For the few commands the popovers also use (the chrome or the popover webview).
pub fn guard_ui<R: Runtime>(w: &Webview<R>) -> Result<(), String> {
    guard_in(w, &[CHROME, OVERLAY])
}

/// For the popover webview's own commands (overlay.rs).
pub fn guard_overlay<R: Runtime>(w: &Webview<R>) -> Result<(), String> {
    guard_in(w, &[OVERLAY])
}

/// The window a command acts on: the caller's own. A registered chrome's slot comes from its label; the
/// popover's from the window it sits in. Never from an argument. Call after the guard.
/// Returns the slot with the generation of its build, so a later step can check it is still that window.
pub fn caller_slot<R: Runtime>(w: &Webview<R>) -> Result<Caller, String> {
    let label = w.label();
    let slot = admitted(label, &built()).or_else(|| (label == OVERLAY).then(|| crate::wins::slot_of_window(w.window().label())).flatten());
    match slot.map(Caller::from) {
        Some(c) if c.gen != 0 => Ok(c),
        _ => Err("no window".into()),
    }
}

/// Send an event to one window's chrome (if it is open).
pub fn emit_win<R: Runtime, S: serde::Serialize + Clone>(app: &AppHandle<R>, slot: u8, event: &str, payload: S) {
    emit_caller(app, Caller::from(slot), event, payload);
}

/// Send an event to every open chrome (app-wide news: bookmarks, settings, downloads, sync).
pub fn emit_chromes<R: Runtime, S: serde::Serialize + Clone>(app: &AppHandle<R>, event: &str, payload: S) {
    for s in slots() {
        emit_win(app, s, event, payload.clone());
    }
}

/// Send an event to the front window's chrome (menu items: "show X", focus the address bar).
pub fn emit_key<R: Runtime, S: serde::Serialize + Clone>(app: &AppHandle<R>, event: &str, payload: S) {
    emit_win(app, crate::wins::key(), event, payload);
}

/// Send an event to every open chrome and the popover.
pub fn emit_ui<R: Runtime, S: serde::Serialize + Clone>(app: &AppHandle<R>, event: &str, payload: S) {
    use tauri::Emitter;
    emit_chromes(app, event, payload.clone());
    let _ = app.emit_to(OVERLAY, event, payload);
}

fn guard_in<R: Runtime>(w: &Webview<R>, allowed: &[&str]) -> Result<(), String> {
    let r = match (role(w.label(), &built()), w.url()) {
        (Some(role), Ok(url)) => check_in(allowed, role, &url, &app_origins(w.app_handle())),
        _ => Err("not allowed".into()),
    };
    match &r {
        Ok(()) => PASSED.fetch_add(1, Ordering::SeqCst),
        Err(_) => {
            // Logged privately on stderr. The caller only sees "not allowed".
            eprintln!("ipc_guard: refused call from webview {:?}", w.label());
            DENIED.fetch_add(1, Ordering::SeqCst)
        }
    };
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origins() -> Vec<Url> {
        vec![Url::parse("tauri://localhost").unwrap(), Url::parse("http://127.0.0.1:1420").unwrap()]
    }
    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn chrome_on_app_origin_passes() {
        assert!(check(CHROME, &u("tauri://localhost/index.html"), &origins()).is_ok());
        assert!(check(CHROME, &u("tauri://localhost"), &origins()).is_ok());
        assert!(check(CHROME, &u("http://127.0.0.1:1420/"), &origins()).is_ok());
    }

    /// A stale chrome_events (its window closed and slot 2 rebuilt since the caller was read) does not
    /// replace the rebuilt chrome's channel. Control: the same call while its window is open replaces.
    #[test]
    fn stale_channel_does_not_replace() {
        let mut entry = Some((7u32, "new chrome"));
        let stale = Caller { slot: 2, gen: 5 };
        assert_eq!(install(&mut entry, stale, false, "old chrome"), Err("old chrome"));
        assert_eq!(entry, Some((7, "new chrome")));
        assert_eq!(install(&mut entry, Caller { slot: 2, gen: 0 }, true, "x"), Err("x"), "no window");
        // Control: a live caller replaces (so the refusal above is the generation check, not a no-op).
        assert_eq!(install(&mut entry, Caller { slot: 2, gen: 8 }, true, "reloaded"), Ok(Some((7, "new chrome"))));
        assert_eq!(entry, Some((8, "reloaded")));
    }

    /// A chrome must not be able to listen on Tauri's event bus: a listener names its own target there, so
    /// it would hear every other chrome's events. Chromes get theirs on their own Channel (`emit_caller`).
    #[test]
    fn chromes_cannot_listen_on_the_bus() {
        let cap: serde_json::Value = serde_json::from_str(include_str!("../capabilities/chrome.json")).unwrap();
        let perms = cap["permissions"].as_array().unwrap();
        assert!(perms.iter().all(|p| !p.as_str().unwrap_or("").starts_with("core:event:")), "{perms:?}");
        assert!(perms.iter().any(|p| p == "allow-chrome-events"));
    }

    #[test]
    fn other_labels_fail() {
        for label in ["tab-1", "Chrome", "chrome ", "", "main", "chrome-1"] {
            assert!(check(label, &u("tauri://localhost/index.html"), &origins()).is_err(), "{label}");
        }
    }

    // Multi-window P1: a chrome label is admitted only if it is an exact label of a built, open slot.
    #[test]
    fn chrome_labels_need_the_registry() {
        let mut b = [false; MAX_WINDOWS as usize + 1];
        b[1] = true;
        b[2] = true;
        assert_eq!(admitted("chrome", &b), Some(1));
        assert_eq!(admitted("chrome-2", &b), Some(2), "chrome-2 while registered");
        for label in ["chrome-1", "chrome-9", "chrome-02", "chrome-2 ", " chrome-2", "Chrome-2", "chrome-22", "chrome-3", "chrome-0", "chrome-", "chrome-+2", "chrome-2\0", "win-2", "main", "overlay", "tab-2", ""] {
            assert_eq!(admitted(label, &b), None, "{label:?}");
            assert_ne!(role(label, &b), Some(CHROME), "{label:?}");
        }
        // chrome-3 once built, and chrome-2 once its window closed.
        b[3] = true;
        b[2] = false;
        assert_eq!(admitted("chrome-3", &b), Some(3));
        assert_eq!(admitted("chrome-2", &b), None, "chrome-2 after its window closed");
        // Slot 1 can close too: then "chrome" itself is refused.
        b[1] = false;
        assert_eq!(admitted("chrome", &b), None);
        assert_eq!(role("chrome", &b), None);
        // The popover is its own role, never the chrome's.
        assert_eq!(role(OVERLAY, &b), Some(OVERLAY));
        // Every label Iron can build maps back to its slot, and nothing else does.
        for s in 1..=MAX_WINDOWS {
            assert_eq!(chrome_slot_of(&chrome_label(s)), Some(s));
        }
        assert_eq!(chrome_slot_of("chrome-9"), None);
    }

    #[test]
    fn registry_keeps_slots_in_range() {
        // register/unregister ignore slots outside 1..=8 (no index past the array).
        register(0);
        register(9);
        register(255);
        unregister(0);
        unregister(200);
        assert!(!is_built(0) && !is_built(9) && !is_built(255));
    }

    // Slot reuse: a window rebuilt in the same slot is a new generation, so a caller that saw the old
    // build is no longer current. Slot 8 only (no other test registers it).
    #[test]
    fn a_rebuilt_slot_is_a_new_window() {
        let g1 = register(8);
        let old = Caller::from(8);
        assert!(g1 != 0 && old.gen == g1 && current(old));
        unregister(8);
        assert!(!current(old), "closed");
        let g2 = register(8);
        assert!(g2 != g1 && !current(old) && current(Caller::from(8)), "rebuilt");
        assert!(!current(Caller { slot: 8, gen: 0 }) && !current(Caller::from(0)));
        unregister(8);
    }

    #[test]
    fn chrome_on_remote_origin_fails() {
        for url in [
            "https://example.com/",
            "http://localhost/",
            "http://127.0.0.1:1421/",
            "http://127.0.0.1/",
            "https://127.0.0.1:1420/",
            "tauri://localhost.evil.com/",
            "tauri://evil/",
            "http://tauri.localhost.evil.com/",
            "file:///index.html",
            "about:blank",
            "data:text/html,hi",
        ] {
            assert!(check(CHROME, &u(url), &origins()).is_err(), "{url}");
        }
    }

    #[test]
    fn overlay_passes_only_the_shared_and_its_own_guards() {
        let url = u("tauri://localhost/index.html");
        assert!(check(OVERLAY, &url, &origins()).is_err()); // chrome-only commands refuse it
        assert!(check_in(&[CHROME, OVERLAY], OVERLAY, &url, &origins()).is_ok());
        assert!(check_in(&[CHROME, OVERLAY], CHROME, &url, &origins()).is_ok());
        assert!(check_in(&[OVERLAY], CHROME, &url, &origins()).is_err()); // the popover's own commands refuse the chrome
        assert!(check_in(&[CHROME, OVERLAY], "tab-1", &url, &origins()).is_err());
        assert!(check_in(&[CHROME, OVERLAY], OVERLAY, &u("https://example.com/"), &origins()).is_err());
    }

    #[test]
    fn no_origins_means_nothing_passes() {
        assert!(check(CHROME, &u("tauri://localhost/"), &[]).is_err());
    }
}
