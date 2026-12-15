// Several windows (multi-window P1, plan 2026-12-03-multi-window). Each window is a slot, 1..=8.
// Slot 1 is window "main" with chrome "chrome" (so the old code and the selftest keep working); slots
// 2..8 are window "win-N" with chrome "chrome-N". Tabs carry their slot (tabs.rs `Tab::win`); tab ids
// stay global, so the agent, Claude, downloads and history still name tabs by id.
// KEY is the front window. It is the only meaning of "front": menus, links, `tabs::active_id` and every
// security gate read it. It moves on Focused(true) of a window and is never cleared on Focused(false), so
// a sheet or an Open panel leaves it on its parent window.
// ipc_guard.rs keeps the registry of built chromes: a label is admitted only while its window is open.
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use tauri::webview::{NewWindowResponse, PageLoadEvent, PermissionResponse, WebviewBuilder};
use tauri::window::WindowBuilder;
#[cfg(target_os = "macos")]
use tauri::TitleBarStyle;
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, WebviewUrl, Webview, Window};

use crate::ipc_guard::{self, MAX_WINDOWS};

/// The front window's slot. 1 until a window says otherwise. Moving it (Focused, a close) and the open
/// check happen under this one lock, so a close can never leave KEY on a window that just went. A leaf
/// lock apart from ipc_guard's registry (also a leaf), which is read and written under it.
static KEY: Mutex<u8> = Mutex::new(1);

fn key_lock() -> std::sync::MutexGuard<'static, u8> {
    KEY.lock().unwrap_or_else(|e| e.into_inner())
}

/// The window label of a slot: "main" for 1, "win-N" for the rest.
pub fn window_label(slot: u8) -> String {
    if slot == 1 {
        "main".to_string()
    } else {
        format!("win-{slot}")
    }
}

/// The slot of an exact window label (compared with every label Iron can build; no parsing).
pub fn slot_of_window(label: &str) -> Option<u8> {
    (1..=MAX_WINDOWS).find(|&s| window_label(s) == label)
}

/// The front window's slot.
pub fn key() -> u8 {
    *key_lock()
}

/// Make `slot` the front window, if it is open. True if KEY moved.
pub fn set_key(app: &AppHandle, slot: u8) -> bool {
    let moved = {
        let mut k = key_lock();
        if !ipc_guard::is_built(slot) {
            return false;
        }
        std::mem::replace(&mut *k, slot) != slot
    };
    if moved {
        front_moved(app);
    }
    moved
}

/// The front window changed. A new front window is a tab switch for every gate that reads the active
/// tab (the names menu, the save bar, menu items): push the tab list so they look again. The bars about
/// the old front tab (password picker, save bar, pairing code bar) are cancelled, never moved: Iron no
/// longer holds the picker's names to send again, and a cancel is the safe way (DECISIONS 03/12/26).
fn front_moved(app: &AppHandle) {
    crate::tabs::changed(app);
    #[cfg(target_os = "macos")]
    {
        let app = app.clone();
        std::thread::spawn(move || {
            crate::mac::fill::pick_cancel_open();
            crate::mac::save::dismiss_shown(&app);
            crate::confirm::pair_cancel_open();
        });
    }
}

/// Can a menu-bar fill (Fill Password, AutoFill Address) act on the front window's tab? The front window
/// must be open, not minimized and not hidden by a close; and where AppKit can say which Iron window is in
/// front (main thread: NSApp.mainWindow, or the key window's sheet parent) it must be that one. Off the
/// main thread, or with no AppKit answer, Iron's own KEY decides.
/// Ok: the tab this check passed for (that window's active tab). The fill is bound to it: it never looks at
/// KEY again, so a window that closes or loses the front before the fill starts gives a refusal, not a
/// fill in whichever window is in front by then (fill_spot also wants that exact tab in front).
pub fn front_ok(app: &AppHandle) -> Result<u32, &'static str> {
    const NOT_FRONT: &str = "Bring the window with the page to the front first.";
    let k = key();
    let w = window(app, k).ok_or(NOT_FRONT)?;
    let tab = crate::tabs::active_in(app, k).ok_or(NOT_FRONT)?;
    #[cfg(target_os = "macos")]
    if crate::mac::window::HIDDEN.load(Ordering::SeqCst) {
        return Err(NOT_FRONT);
    }
    if w.is_minimized().unwrap_or(true) {
        return Err(NOT_FRONT);
    }
    #[cfg(target_os = "macos")]
    if let Some(s) = appkit_front_any(app) {
        if s != k {
            return Err(NOT_FRONT);
        }
    }
    Ok(tab)
}

/// `appkit_front` from any thread: asked on the main thread (1 s at most; no answer means none).
#[cfg(target_os = "macos")]
fn appkit_front_any(app: &AppHandle) -> Option<u8> {
    if objc2::MainThreadMarker::new().is_some() {
        return appkit_front(app);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let a = app.clone();
    app.run_on_main_thread(move || {
        let _ = tx.send(appkit_front(&a));
    })
    .ok()?;
    rx.recv_timeout(std::time::Duration::from_secs(1)).ok().flatten()
}

/// Main thread only: the slot of the Iron window AppKit has in front (its main window, else the key
/// window or the window a key sheet hangs from). None off the main thread or when AppKit names none.
#[cfg(target_os = "macos")]
pub fn appkit_front(app: &AppHandle) -> Option<u8> {
    let mtm = objc2::MainThreadMarker::new()?;
    let ns = objc2_app_kit::NSApplication::sharedApplication(mtm);
    let w = ns.mainWindow().or_else(|| ns.keyWindow().map(|k| k.sheetParent().unwrap_or(k)))?;
    let want = &*w as *const objc2_app_kit::NSWindow as usize;
    (1..=MAX_WINDOWS).find(|&s| window(app, s).and_then(|x| x.ns_window().ok()).is_some_and(|p| p as usize == want))
}

/// WindowEvent::Focused(true) on window `label` (main thread, lock free apart from the leaf registry).
/// Focused(false) never moves KEY: a sheet or panel on a window leaves it there.
pub fn focused(app: &AppHandle, label: &str) {
    if let Some(s) = slot_of_window(label) {
        set_key(app, s);
    }
}

/// The open window of a slot.
pub fn window(app: &AppHandle, slot: u8) -> Option<Window> {
    app.get_window(&window_label(slot))
}

/// The front window (the KEY slot's).
pub fn key_window(app: &AppHandle) -> Option<Window> {
    window(app, key())
}

/// A slot's chrome webview, only while it is registered.
pub fn chrome(app: &AppHandle, slot: u8) -> Option<Webview> {
    ipc_guard::is_built(slot).then(|| app.get_webview(&ipc_guard::chrome_label(slot))).flatten()
}

/// The front window's chrome.
pub fn key_chrome(app: &AppHandle) -> Option<Webview> {
    chrome(app, key())
}

/// The slot of the window a webview sits in.
pub fn slot_of(w: &Webview) -> Option<u8> {
    slot_of_window(w.window().label())
}

/// Is Iron in a test run (hidden windows, never focused)? Set once at start (main.rs).
static TEST_RUN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_test_run(on: bool) {
    TEST_RUN.store(on, Ordering::SeqCst);
}

/// Build a window and its chrome in `slot`, register the chrome and give the slot its tab state.
/// `visible` and `focus` are for the window. `frame`: a logical (position, size) to use. Not on the
/// main thread for slots 2..8 (window creation waits for it); slot 1 is built in setup.
pub fn build(app: &AppHandle, slot: u8, visible: bool, focus: bool, frame: Option<((f64, f64), (f64, f64))>) -> Result<Window, String> {
    if !(1..=MAX_WINDOWS).contains(&slot) {
        return Err("no such window".into());
    }
    let mut wb = WindowBuilder::new(app, window_label(slot))
        .title("Iron")
        .inner_size(1280.0, 800.0)
        .min_inner_size(640.0, 400.0)
        .visible(visible)
        .focused(focus);
    // macOS: the traffic lights over the chrome. Windows keeps its own title bar for now.
    #[cfg(target_os = "macos")]
    {
        wb = wb.title_bar_style(TitleBarStyle::Overlay).hidden_title(true);
    }
    // Windows: no system title bar. The tab strip is the title bar (drag, double-click), with
    // Iron's own minimize, maximize and close buttons, as in Brave and Chrome. The shadow keeps the
    // system's resize edges and snap.
    #[cfg(windows)]
    {
        wb = wb.decorations(false).shadow(true);
    }
    if let Some(((x, y), (w, h))) = frame {
        wb = wb.position(x, y).inner_size(w, h);
    }
    let win = wb.build().map_err(|e| e.to_string())?;
    // The tab state first, so the chrome's first list_tabs finds its window.
    crate::tabs::add_win(app, slot);
    let origins = ipc_guard::app_origins(app);
    // The chrome may only ever show our own files. A remote page here would get IPC.
    let chrome = WebviewBuilder::new(ipc_guard::chrome_label(slot), WebviewUrl::App("index.html".into()))
        .on_navigation(move |url| {
            let ok = ipc_guard::is_app_origin(url, &origins);
            if !ok {
                crate::CHROME_NAV_REFUSED.fetch_add(1, Ordering::SeqCst);
            }
            ok
        })
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_permission_request(|_, _| PermissionResponse::Deny)
        .on_page_load(|_, p| {
            if matches!(p.event(), PageLoadEvent::Finished) {
                crate::CHROME_LOADED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
    // Registered before it loads: its first calls come as soon as the page runs.
    ipc_guard::register(slot);
    let size = win.inner_size().ok().zip(win.scale_factor().ok()).map(|(s, k)| s.to_logical::<f64>(k)).unwrap_or(LogicalSize::new(1280.0, 800.0));
    let view = match win.add_child(chrome, LogicalPosition::new(0.0, 0.0), size) {
        Ok(v) => v,
        Err(e) => {
            ipc_guard::unregister(slot);
            crate::tabs::remove_win(app, slot);
            let _ = win.destroy();
            return Err(e.to_string());
        }
    };
    #[cfg(target_os = "macos")]
    {
        // wry turns the Web Inspector on in a debug build; Iron's own UI is never inspectable (mac/devtools.rs).
        // And clicks on this chrome are Iron's own UI, never a click in a page (mac.rs).
        // Selftest negative control `nochromeset` (IRON_MULTIWIN_CONTROL): windows 2..8 never record their
        // chrome view, so a click on their chrome looks like a page click (the MULTIWIN click line fails).
        #[cfg(feature = "selftest")]
        let record = slot == 1 || !std::env::var("IRON_MULTIWIN_CONTROL").is_ok_and(|v| v.split(',').any(|x| x == "nochromeset"));
        #[cfg(not(feature = "selftest"))]
        let record = true;
        let _ = view.with_webview(move |pw| {
            crate::mac::devtools::set_inspectable(pw.inner(), false);
            if record {
                crate::mac::set_chrome_view(slot, pw.inner());
            }
        });
    }
    // Windows: no menu bar (the toolbar's menu button shows it); the shortcuts go through winview.
    #[cfg(windows)]
    {
        let _ = win.hide_menu();
        crate::winview::keys(app, view.label());
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = view;
    Ok(win)
}

/// A free slot: no chrome registered and no window left with its label (a destroyed one can linger a moment).
fn free_slot(app: &AppHandle) -> Option<u8> {
    (2..=MAX_WINDOWS).chain(std::iter::once(1)).find(|&s| !ipc_guard::is_built(s) && window(app, s).is_none())
}

/// Selftest: new windows are hidden and never focused, and the new window does not take KEY unless asked.
#[cfg(feature = "selftest")]
pub fn open_for_test(app: &AppHandle) -> Result<u8, String> {
    open_in(app, false)
}

/// File > New Window (Cmd+N): a new window with one Home tab, in front. If every window is hidden by a
/// close, the hidden one comes back instead (DECISIONS 177). Not on the main thread (the menu worker).
pub fn open_new(app: &AppHandle) -> Result<u8, String> {
    #[cfg(target_os = "macos")]
    if crate::mac::window::HIDDEN.load(Ordering::SeqCst) {
        crate::mac::window::show(app)?;
        return Ok(key());
    }
    let real = !TEST_RUN.load(Ordering::SeqCst);
    open_in(app, real)
}

fn open_in(app: &AppHandle, real: bool) -> Result<u8, String> {
    let slot = new_window(app, real)?;
    if let Err(e) = crate::tabs::open_home_in(app, slot) {
        close(app, slot);
        return Err(e);
    }
    let _ = crate::tabs::layout_slot(app, slot);
    if real {
        set_key(app, slot);
    }
    Ok(slot)
}

/// Is this a real run (windows shown and focused), not a hidden selftest?
pub fn real_run() -> bool {
    !TEST_RUN.load(Ordering::SeqCst)
}

/// A new window with its chrome and no tab yet (Move Tab to New Window puts one in). Shown and focused
/// only when `real`. Not on the main thread. The caller closes it again if it cannot fill it.
pub fn new_window(app: &AppHandle, real: bool) -> Result<u8, String> {
    let slot = free_slot(app).ok_or("Iron has 8 windows open, which is the most.")?;
    // A new window sits a little down and right of the front one, like other Mac apps.
    let frame = key_window(app).and_then(|w| {
        let k = w.scale_factor().ok()?;
        let p = w.outer_position().ok()?.to_logical::<f64>(k);
        let s = w.inner_size().ok()?.to_logical::<f64>(k);
        Some(((p.x + 24.0, p.y + 24.0), (s.width, s.height)))
    });
    build(app, slot, real, real, frame)?;
    Ok(slot)
}

/// Close window `slot` for good (another window stays). Order: its chrome is refused at once; then, on a
/// worker under the tab op lock, its tabs close the normal way (Claude jobs end, closed stack); then on the
/// main thread its chrome view is forgotten, the popover moves out, its confirm bar ends, and the window
/// is destroyed. Any thread.
pub fn close(app: &AppHandle, slot: u8) {
    // Where KEY goes if this was the front window: a visible, not minimized window first. Asked before
    // the lock (window state calls), then chosen under it with the registry change.
    let mut order: Vec<(bool, u8)> = ipc_guard::slots().into_iter().filter(|&s| s != slot).map(|s| (window(app, s).is_some_and(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(true)), s)).collect();
    order.sort_by_key(|&(shown, s)| (!shown, s));
    let moved = {
        let mut k = key_lock();
        ipc_guard::unregister(slot);
        let to = order.iter().map(|&(_, s)| s).find(|&s| ipc_guard::is_built(s));
        match (*k == slot, to) {
            (true, Some(t)) => {
                *k = t;
                true
            }
            _ => false,
        }
    };
    ipc_guard::drop_channel(slot);
    if moved {
        front_moved(app);
    }
    let a = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = window(&a, slot) {
            let _ = w.hide();
        }
    });
    let app = app.clone();
    std::thread::spawn(move || {
        crate::tabs::close_win(&app, slot);
        crate::confirm::slot_closed(&app, slot);
        let a = app.clone();
        let _ = app.run_on_main_thread(move || {
            #[cfg(target_os = "macos")]
            crate::mac::set_chrome_view(slot, std::ptr::null_mut());
            crate::overlay::window_closing(&a, slot);
            if let Some(w) = window(&a, slot) {
                let _ = w.destroy();
            }
        });
        crate::tabs::changed(&app);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_labels_are_exact() {
        assert_eq!(window_label(1), "main");
        assert_eq!(window_label(2), "win-2");
        for s in 1..=MAX_WINDOWS {
            assert_eq!(slot_of_window(&window_label(s)), Some(s));
        }
        for l in ["win-1", "win-9", "win-02", "Win-2", "win-2 ", "win-22", "", "chrome", "overlay"] {
            assert_eq!(slot_of_window(l), None, "{l:?}");
        }
    }
}
