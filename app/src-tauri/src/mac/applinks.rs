//! App links, the Mac side (applinks.rs): which app opens a link, the question as a sheet on the
//! tab's window, and the hand-off through NSWorkspace (never a shell).

use objc2::rc::Retained;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSString, NSURL};
#[cfg(not(feature = "selftest"))]
use tauri::AppHandle;
use tauri::Url;

fn ns_url(url: &Url) -> Option<Retained<NSURL>> {
    NSURL::URLWithString(&NSString::from_str(url.as_str()))
}

/// The app macOS would open `url` with: its name ("Discord" for Discord.app), its path and bundle
/// id. None when no app does, or when it is Iron itself. A Launch Services lookup only.
pub fn handler(url: &Url) -> Option<crate::applinks::Handler> {
    let app = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&*ns_url(url)?)?;
    let path = app.path()?.to_string();
    // Iron's own bundle (the .app folder around this program).
    let me = std::env::current_exe().ok().and_then(|e| e.ancestors().find(|a| a.extension().is_some_and(|x| x == "app")).map(|a| a.to_path_buf()));
    if me.is_some_and(|m| std::path::Path::new(&path) == m) {
        return None;
    }
    let name = std::path::Path::new(&path).file_stem()?.to_string_lossy().to_string();
    Some(crate::applinks::Handler { name, path, bundle: bundle_id(&app) })
}

/// The bundle id of the app at `app` (NSBundle, called by name: no extra crate feature).
fn bundle_id(app: &NSURL) -> Option<String> {
    use objc2::runtime::{AnyClass, AnyObject};
    let cls = AnyClass::get(c"NSBundle")?;
    // SAFETY: +[NSBundle bundleWithURL:] takes an NSURL and returns an NSBundle or nil;
    // -bundleIdentifier returns an NSString or nil.
    let b: Option<Retained<AnyObject>> = unsafe { objc2::msg_send![cls, bundleWithURL: app] };
    let id: Option<Retained<NSString>> = unsafe { objc2::msg_send![&*b?, bundleIdentifier] };
    id.map(|s| s.to_string()).filter(|s| !s.is_empty())
}

// The sheets up now, by view label, with a number so a late answer never removes a newer sheet.
// Main thread only (AppKit objects).
#[cfg(not(feature = "selftest"))]
thread_local! {
    static SHEETS: std::cell::RefCell<std::collections::HashMap<String, (u64, Retained<objc2_app_kit::NSAlert>)>> = Default::default();
}
#[cfg(not(feature = "selftest"))]
static SHEET_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Ask on the window of view `label`, as a sheet (Ali can still use other windows). `check`: the
/// Always allow checkbox's words, or no checkbox. Cancel is the default button (Return); Open has no
/// key, so only a click opens. Some((Open pressed, checkbox on)); None if it could not be shown.
/// Ended early (`end`) it answers Cancel. Call off the main thread. Never in a selftest build.
#[cfg(not(feature = "selftest"))]
pub fn ask(app: &AppHandle, label: &str, title: &str, text: &str, check: Option<&str>) -> Option<(bool, bool)> {
    use objc2_app_kit::{NSAlert, NSWindow};
    use objc2_foundation::MainThreadMarker;
    use std::sync::mpsc::channel;
    use tauri::Manager;
    let (label, title, text, check) = (label.to_string(), title.to_string(), text.to_string(), check.map(str::to_string));
    let (tx, rx) = channel::<(bool, bool)>();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let Some(view) = handle.get_webview(&label) else { return };
        let Ok(p) = view.window().ns_window() else { return };
        // SAFETY: the pointer is the live NSWindow of this view's window, and we are on the main thread.
        let window = unsafe { &*(p as *const NSWindow) };
        let a = NSAlert::new(mtm);
        a.setMessageText(&NSString::from_str(&title));
        a.setInformativeText(&NSString::from_str(&text));
        // Open stays the first button (NSAlertFirstButtonReturn); only the keys move to Cancel.
        let open = a.addButtonWithTitle(&NSString::from_str("Open"));
        open.setKeyEquivalent(&NSString::from_str(""));
        let cancel = a.addButtonWithTitle(&NSString::from_str("Cancel"));
        cancel.setKeyEquivalent(&NSString::from_str("\r"));
        if let Some(c) = &check {
            a.setShowsSuppressionButton(true);
            if let Some(b) = a.suppressionButton() {
                b.setTitle(&NSString::from_str(c));
            }
        }
        // The checkbox, not the alert: the alert keeps this block, so holding it here would be a cycle.
        let boxed = check.as_ref().and_then(|_| a.suppressionButton());
        let n = SHEET_N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let key = label.clone();
        let done = block2::RcBlock::new(move |r: objc2_app_kit::NSModalResponse| {
            SHEETS.with(|m| {
                let mut m = m.borrow_mut();
                if m.get(&key).is_some_and(|(k, _)| *k == n) {
                    m.remove(&key);
                }
            });
            let always = boxed.as_ref().is_some_and(|b| {
                // SAFETY: NSButton's `state` is an NSInteger (NSControlStateValueOn is 1).
                let on: isize = unsafe { objc2::msg_send![&*b, state] };
                on == 1
            });
            let _ = tx.send((r == objc2_app_kit::NSAlertFirstButtonReturn, always));
        });
        a.beginSheetModalForWindow_completionHandler(window, Some(&done));
        SHEETS.with(|m| m.borrow_mut().insert(label.clone(), (n, a.clone())));
    })
    .ok()?;
    rx.recv().ok()
}

/// End the sheet on view `label`'s window, if one is up: it answers Cancel. Any thread.
#[cfg(not(feature = "selftest"))]
pub fn end(app: &AppHandle, label: &str) {
    let label = label.to_string();
    let _ = app.run_on_main_thread(move || {
        // Taken out first: ending runs the answer, which looks at SHEETS too.
        let Some((_, a)) = SHEETS.with(|m| m.borrow_mut().remove(&label)) else { return };
        let sheet = a.window();
        if let Some(parent) = sheet.sheetParent() {
            parent.endSheet_returnCode(&sheet, objc2_app_kit::NSModalResponseCancel);
        }
    });
}

/// Open `url` with exactly the app at `app_path` (the one the question showed), not whatever owns the
/// kind by now. Main thread (applinks.rs `hand_checked`). Never in a selftest build.
#[cfg(not(feature = "selftest"))]
pub fn open_with(url: &Url, app_path: &str) {
    use objc2_app_kit::NSWorkspaceOpenConfiguration;
    use objc2_foundation::NSArray;
    let Some(u) = ns_url(url) else { return };
    let app = NSURL::fileURLWithPath(&NSString::from_str(app_path));
    let config = NSWorkspaceOpenConfiguration::configuration();
    NSWorkspace::sharedWorkspace().openURLs_withApplicationAtURL_configuration_completionHandler(&NSArray::from_slice(&[&*u]), &app, &config, None);
}
