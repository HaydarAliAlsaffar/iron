// Popovers that float over the page (passwords, the rule log, downloads), like Safari's.
// Tab pages are child webviews drawn above the chrome, so a popover drawn in the chrome would hide
// under the page. This is one small transparent webview of Iron's own UI (the same bundle as the
// chrome, which mounts Overlay.svelte when its label is "overlay"). It is made on first use, kept,
// and parked off-screen when no popover is open (so the next open costs no page load). On open it
// is moved to the popover's place and raised above the tabs.
// The chrome decides what to show and where (overlay_show). The popover webview only draws it, tells
// Rust its height, and asks to close. It may call only the commands in capabilities/overlay.json.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::webview::{NewWindowResponse, PermissionResponse, WebviewBuilder};
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewUrl};

use crate::ipc_guard::{self, OVERLAY};

/// The popover's width in the page (Popover.svelte uses the same numbers).
pub const W: f64 = 300.0;
/// The view is the panel and nothing else, so a press next to it reaches the page: no shadow margin.
/// Only the arrow's 6 px sit above the panel, and that strip is over the toolbar, not the page.
const ABOVE: f64 = 6.0;
const MAX_H: f64 = 600.0;
/// Where the view waits. Same trick as hidden tabs: out of the window, never `hide()`n, so the page
/// keeps laying out (a hidden view stops, and then it could not report its height).
const PARKED: f64 = -20_000.0;

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Pair,
    Pick,
    /// Phase 6 step 2: "Save login for <host>?" (mac/save.rs). Like the picker, an answer waits.
    Save,
    Note,
    Rulelog,
    Downloads,
    /// The site info panel (E4): what this site may use, and the list of all sites.
    Siteinfo,
    /// The QR code of the page address (E11).
    Qr,
    /// The bookmark card (B9): rename or remove the page's bookmark.
    Bookmark,
}

impl Kind {
    /// The pairing code only closes through its own Cancel. The picker ignores the page and the window
    /// losing focus (an answer is waiting). The rest close on a click on the page too.
    fn closes_on_page_click(self) -> bool {
        matches!(self, Kind::Note | Kind::Rulelog | Kind::Downloads | Kind::Siteinfo | Kind::Qr | Kind::Bookmark)
    }
    /// Ali's own popovers take the keyboard; the ones Rust opens never pull it from the page.
    fn takes_focus(self) -> bool {
        matches!(self, Kind::Rulelog | Kind::Downloads | Kind::Siteinfo | Kind::Qr | Kind::Bookmark)
    }
}

/// What the chrome asks for. `left` and `top` are the popover's corner in the window (CSS pixels of
/// the chrome, which fills the window), `arrow` the arrow's offset inside it. `pair`, `pick`, `save`
/// and `note` are the words and ids Rust gave the chrome; they only pass through.
#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Spec {
    pub kind: Kind,
    pub left: f64,
    pub top: f64,
    pub arrow: f64,
    pub tab: Option<u32>,
    pub pair: Option<Value>,
    pub pick: Option<Value>,
    /// The save bar's id, host, wording and name (mac/save.rs); missing for every other kind.
    #[serde(default)]
    pub save: Option<Value>,
    pub note: Option<String>,
}

/// Which opening this is: every new popover (or a different kind) gets the next number. A press on
/// a page or a close notice carries the one it saw, and one that is not the current one is ignored,
/// so a late press from before can never close a popover opened since.
static GEN: AtomicU64 = AtomicU64::new(0);

pub fn generation() -> u64 {
    GEN.load(Ordering::SeqCst)
}

fn check(s: &Spec) -> Result<(), String> {
    let ok = |v: f64, max: f64| v.is_finite() && (0.0..=max).contains(&v);
    let size = serde_json::to_string(s).map(|j| j.len()).unwrap_or(usize::MAX);
    if ok(s.left, 20_000.0) && ok(s.top, 20_000.0) && ok(s.arrow, W) && size <= 16_000 {
        Ok(())
    } else {
        Err("bad popover".into())
    }
}

/// Where the view goes for a popover at (left, top).
fn origin(s: &Spec) -> (f64, f64) {
    (s.left, s.top - ABOVE)
}

struct St {
    spec: Option<Value>,
    kind: Option<Kind>,
    pos: (f64, f64),
    focus: bool,
    page_closes: bool,
    /// The chrome wants it shown (waiting for the height, or showing).
    want: bool,
    /// Moved into the window.
    on: bool,
    /// The window it is for (multi-window): it opens there, and its close goes to that window's chrome.
    slot: u8,
}

static ST: Mutex<St> = Mutex::new(St { spec: None, kind: None, pos: (0.0, 0.0), focus: false, page_closes: false, want: false, on: false, slot: 1 });
static BUILD: Mutex<()> = Mutex::new(());

fn st() -> std::sync::MutexGuard<'static, St> {
    ST.lock().unwrap_or_else(|e| e.into_inner())
}

/// Make the view if it does not exist yet. It loads Iron's own files only.
fn ensure(app: &AppHandle, slot: u8) -> Result<(), String> {
    let _one = BUILD.lock().unwrap_or_else(|e| e.into_inner());
    if app.get_webview(OVERLAY).is_some() {
        return Ok(());
    }
    let win = crate::wins::window(app, slot).ok_or("no window")?;
    let origins = ipc_guard::app_origins(app);
    let b = WebviewBuilder::new(OVERLAY, WebviewUrl::App("index.html".into()))
        .transparent(true)
        .focused(false)
        .on_navigation(move |url| ipc_guard::is_app_origin(url, &origins))
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_permission_request(|_, _| PermissionResponse::Deny);
    let v = win.add_child(b, LogicalPosition::new(PARKED, 0.0), LogicalSize::new(W, 100.0)).map_err(|e| e.to_string())?;
    // Clicks and keys in it are Iron's own UI, never a click in a page (mac.rs).
    #[cfg(target_os = "macos")]
    let _ = v.with_webview(|pw| {
        crate::mac::set_overlay_view(pw.inner());
        // wry turns the Web Inspector on in a debug build; Iron's own UI is never inspectable.
        crate::mac::devtools::set_inspectable(pw.inner(), false);
    });
    let _ = v;
    Ok(())
}

/// The tab the open site info panel is about (tabs.rs tells it when that tab commits or finishes loading).
pub fn siteinfo_tab() -> Option<u32> {
    let s = st();
    if !(s.want && s.kind == Some(Kind::Siteinfo)) {
        return None;
    }
    s.spec.as_ref()?.get("tab")?.as_u64().and_then(|t| u32::try_from(t).ok())
}

/// Open or update the popover in window `slot` (the asking chrome's, or the tab's for Rust's own). It
/// moves into the window once the page has laid out and sent its height (`size`), so it never shows at
/// the wrong size.
/// `win` carries the build generation the caller saw: a slot reused by a new window is refused.
pub fn show(app: &AppHandle, spec: Spec, win: impl Into<ipc_guard::Caller>) -> Result<u64, String> {
    check(&spec)?;
    let c = win.into();
    if !ipc_guard::current(c) {
        return Err("no window".into());
    }
    let slot = c.slot;
    ensure(app, slot)?;
    let mut json = serde_json::to_value(&spec).map_err(|e| e.to_string())?;
    let (x, y) = origin(&spec);
    let (on, moved, gen) = {
        let mut s = st();
        // Checked again under the popover's lock: the window may have closed since.
        if !ipc_guard::current(c) {
            return Err("no window".into());
        }
        // Another window, or a different kind, is a new opening.
        if !s.want || s.kind != Some(spec.kind) || s.slot != slot {
            GEN.fetch_add(1, Ordering::SeqCst);
        }
        let moved = s.slot != slot;
        s.slot = slot;
        let gen = generation();
        json["gen"] = gen.into();
        s.kind = Some(spec.kind);
        s.spec = Some(json.clone());
        s.pos = (x, y);
        s.focus = spec.kind.takes_focus();
        s.page_closes = spec.kind.closes_on_page_click();
        s.want = true;
        (s.on, moved, gen)
    };
    let _ = app.emit_to(OVERLAY, "overlay-state", json);
    if on {
        if let Some(v) = app.get_webview(OVERLAY) {
            let _ = v.set_position(LogicalPosition::new(x, y));
        }
        if moved {
            raise(app);
        }
    }
    Ok(gen)
}

/// The popover page's height. Fits the view to it; the first one after `show` brings it on screen.
pub fn size(app: &AppHandle, h: f64) -> Result<(), String> {
    if !h.is_finite() {
        return Err("bad height".into());
    }
    let v = app.get_webview(OVERLAY).ok_or("no popover view")?;
    v.set_size(LogicalSize::new(W, h.clamp(1.0, MAX_H) + ABOVE)).map_err(|e| e.to_string())?;
    let go = {
        let mut s = st();
        let go = s.want && !s.on;
        if go {
            s.on = true;
        }
        go.then(|| (s.pos, s.focus))
    };
    if let Some(((x, y), focus)) = go {
        v.set_position(LogicalPosition::new(x, y)).map_err(|e| e.to_string())?;
        raise(app);
        if focus {
            let _ = v.set_focus();
        }
    }
    Ok(())
}

/// Above every tab. Tabs made later sit on top of it, so `tabs.rs` calls this after each one.
/// Putting the view back into its own window moves it to the front (wry adds it as the last subview).
/// Multi-window: it goes into the window it is for (St.slot), which may differ from where it was.
pub fn raise(app: &AppHandle) {
    let slot = {
        let s = st();
        if !s.on {
            return;
        }
        s.slot
    };
    if let (Some(v), Some(w)) = (app.get_webview(OVERLAY), crate::wins::window(app, slot)) {
        let _ = v.reparent(&w);
    }
}

/// Window `slot` is about to be destroyed (wins::close, main thread). If the popover is for it, it
/// closes; and if its view sits in that window, it moves (parked) into another open window, so it is
/// not destroyed with it.
pub fn window_closing(app: &AppHandle, slot: u8) {
    let mine = {
        let s = st();
        s.slot == slot && s.want
    };
    if mine {
        hide(app); // its chrome is gone already, so no overlay-close goes out
    }
    let Some(v) = app.get_webview(OVERLAY) else { return };
    if crate::wins::slot_of(&v) != Some(slot) {
        return;
    }
    let to = {
        // Only a popover that was for the closing window changes window. One for another open window
        // keeps it, and the view goes there.
        let mut s = st();
        let to = if s.slot != slot && ipc_guard::is_built(s.slot) { Some(s.slot) } else { ipc_guard::slots().into_iter().find(|&x| x != slot) };
        if let (Some(t), true) = (to, s.slot == slot) {
            s.slot = t;
        }
        to
    };
    let Some(to) = to else { return };
    if let Some(w) = crate::wins::window(app, to) {
        let _ = v.set_position(LogicalPosition::new(PARKED, 0.0));
        let _ = v.reparent(&w);
    }
}

/// A chrome puts its popover away: only if the popover is for that chrome's window (another window's
/// chrome must not close a popover it did not open).
pub fn hide_for(app: &AppHandle, c: crate::ipc_guard::Caller) {
    if crate::ipc_guard::current(c) && st().slot == c.slot {
        hide(app);
    }
}

/// Put it away. If the keyboard is still in it (Ali did not click the page), the chrome gets it back.
pub fn hide(app: &AppHandle) {
    let slot = {
        let mut s = st();
        s.want = false;
        s.on = false;
        s.spec = None;
        s.kind = None;
        s.slot
    };
    let Some(v) = app.get_webview(OVERLAY) else { return };
    #[cfg(target_os = "macos")]
    {
        let handle = app.clone();
        let _ = v.with_webview(move |pw| {
            if crate::mac::holds_focus(pw.inner()) {
                if let Some(c) = crate::wins::chrome(&handle, slot) {
                    let _ = c.set_focus();
                }
            }
        });
    }
    let _ = v.set_position(LogicalPosition::new(PARKED, 0.0));
    let _ = app.emit_to(OVERLAY, "overlay-state", Value::Null);
}

/// The popover closed itself: put it away and tell the chrome (which owns what is open). `gen` is the
/// opening the closer saw; if a newer popover is open by now, nothing happens.
pub fn close(app: &AppHandle, refocus: bool, gen: u64) {
    let slot = {
        // Decided and put away under one lock, so a newer `show` cannot slip in between.
        let mut s = st();
        if gen != generation() || !s.want {
            return;
        }
        s.want = false;
        s.slot
    };
    hide(app);
    ipc_guard::emit_win(app, slot, "overlay-close", serde_json::json!({ "refocus": refocus, "gen": gen }));
}

/// Keep popover `gen` on screen through clicks on the page (fullscreen.rs: its notice must stay its
/// full time). Only Rust closes it then. A newer popover is not touched.
pub fn pin(gen: u64) {
    let mut s = st();
    if gen == generation() && s.want {
        s.page_closes = false;
    }
}

/// What the popover page shows now (it asks once when it loads, in case it missed the event).
pub fn state() -> Option<Value> {
    st().spec.clone()
}

/// Ali pressed the mouse on a page (mac.rs watch). The popovers that close on a click there close.
pub fn page_pressed(app: &AppHandle, gen: u64) {
    let closes = {
        let s = st();
        s.on && s.page_closes
    };
    if closes {
        close(app, false, gen);
    }
}

/// The window the popover is for (selftest).
#[cfg(feature = "selftest")]
pub fn slot_for_test() -> u8 {
    st().slot
}

/// Selftest seam: say the popover is for window `slot` without moving its view (the state a show for
/// another window is in before the page reports its height).
#[cfg(feature = "selftest")]
pub fn set_slot_for_test(slot: u8) {
    st().slot = slot;
}

/// Is a popover on screen? (selftest)
#[cfg(feature = "selftest")]
pub fn is_on() -> bool {
    st().on
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec { kind: Kind::Rulelog, left: 700.0, top: 79.0, arrow: 150.0, tab: Some(1), pair: None, pick: None, save: None, note: None }
    }

    #[test]
    fn a_normal_spec_passes() {
        assert!(check(&spec()).is_ok());
        assert_eq!(origin(&spec()), (700.0, 73.0));
    }

    #[test]
    fn bad_numbers_and_sizes_fail() {
        for f in [f64::NAN, f64::INFINITY, -1.0, 50_000.0] {
            let mut s = spec();
            s.left = f;
            assert!(check(&s).is_err(), "left {f}");
            let mut s = spec();
            s.top = f;
            assert!(check(&s).is_err(), "top {f}");
        }
        let mut s = spec();
        s.arrow = W + 1.0;
        assert!(check(&s).is_err());
        let mut s = spec();
        s.note = Some("x".repeat(20_000));
        assert!(check(&s).is_err());
    }

    #[test]
    fn only_the_nine_kinds_parse() {
        let ok = |k: &str| serde_json::from_str::<Spec>(&format!(r#"{{"kind":"{k}","left":1,"top":1,"arrow":1,"tab":null,"pair":null,"pick":null,"note":null}}"#)).is_ok();
        for k in ["pair", "pick", "save", "note", "rulelog", "downloads", "siteinfo", "qr", "bookmark"] {
            assert!(ok(k), "{k}");
        }
        for k in ["", "Pair", "menu", "../x"] {
            assert!(!ok(k), "{k}");
        }
    }

    #[test]
    fn who_closes_on_a_page_click() {
        assert!(!Kind::Pair.closes_on_page_click());
        assert!(!Kind::Pick.closes_on_page_click());
        assert!(!Kind::Save.closes_on_page_click() && !Kind::Save.takes_focus());
        assert!(Kind::Note.closes_on_page_click() && Kind::Rulelog.closes_on_page_click() && Kind::Downloads.closes_on_page_click());
        assert!(Kind::Siteinfo.closes_on_page_click() && Kind::Siteinfo.takes_focus() && Kind::Qr.closes_on_page_click() && Kind::Qr.takes_focus());
    }
}
