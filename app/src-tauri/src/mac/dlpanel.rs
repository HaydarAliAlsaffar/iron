// The Save panel for a download ("Ask where to save each file"): one NSSavePanel, shown as a sheet
// on the Iron window (or on its own if the window is hidden). Main thread only. The answer goes
// back through `done`: the chosen file path, or None for Cancel.
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSSavePanel, NSWindow};
use objc2_foundation::{NSString, NSURL};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

thread_local! {
    /// The panel on screen (main thread only), so a failed download can close it.
    static OPEN: std::cell::RefCell<Option<(i64, objc2::rc::Retained<NSSavePanel>)>> = const { std::cell::RefCell::new(None) };
}

/// Close the panel of download `id`, if that one is on screen, as if Cancel was pressed. Main thread.
/// Another download's panel is never touched. False: no panel of `id` is open.
pub fn cancel_for(id: i64) -> bool {
    let Some(p) = OPEN.with(|o| o.borrow().as_ref().filter(|(i, _)| *i == id).map(|(_, p)| p.clone())) else { return false };
    // SAFETY: cancel: takes an optional sender; nil is fine, and we are on the main thread.
    unsafe { p.cancel(None) };
    true
}

pub fn ask(app: &AppHandle, id: i64, name: &str, start: &Path, done: impl FnOnce(Option<PathBuf>) + 'static) {
    let Some(mtm) = MainThreadMarker::new() else {
        done(None);
        return;
    };
    let panel = NSSavePanel::savePanel(mtm);
    panel.setNameFieldStringValue(&NSString::from_str(name));
    panel.setCanCreateDirectories(true);
    if let Some(s) = start.to_str() {
        panel.setDirectoryURL(Some(&NSURL::fileURLWithPath_isDirectory(&NSString::from_str(s), true)));
    }
    let done = std::cell::RefCell::new(Some(done));
    // The block holds the panel, so it lives until AppKit lets the block go.
    let held = panel.clone();
    OPEN.with(|o| *o.borrow_mut() = Some((id, panel.clone())));
    let block = RcBlock::new(move |r: NSModalResponse| {
        // Only clear our own entry: a cancelled panel's handler may run after the next panel opened.
        OPEN.with(|o| {
            let mut o = o.borrow_mut();
            if o.as_ref().is_some_and(|(_, p)| *p == held) {
                *o = None;
            }
        });
        let path = if r == NSModalResponseOK { held.URL().and_then(|u| u.path()).map(|p| PathBuf::from(p.to_string())) } else { None };
        if let Some(d) = done.borrow_mut().take() {
            d(path);
        }
    });
    let window = app.get_window("main").filter(|w| w.is_visible().unwrap_or(false)).and_then(|w| w.ns_window().ok());
    // SAFETY: the pointer is the live NSWindow of the main window, and we are on the main thread.
    // AppKit copies the block and calls it once, on the main thread.
    match window {
        Some(p) => {
            let w: &NSWindow = unsafe { &*(p as *const NSWindow) };
            panel.beginSheetModalForWindow_completionHandler(w, &block);
        }
        None => panel.beginWithCompletionHandler(&block),
    }
}
