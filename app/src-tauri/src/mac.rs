// All the Objective-C (unsafe) code lives here. Callers reach a tab's WKWebView through
// Tauri's `with_webview`, which runs the closure on the main thread, as AppKit requires.
pub mod applinks;
// Edit > AutoFill Address (plan 2026-12-03-autofill): the preview and the address fill.
pub mod autofill;
pub mod audio;
pub mod auth;
pub mod apw;
pub mod blocker;
pub mod capture;
pub mod channel;
pub mod cookies;
// The Contacts "Me" card for Settings > Import My Card (autofill.rs). Test builds use a fake.
#[cfg_attr(any(test, feature = "selftest"), allow(dead_code))]
pub mod contacts;
// The password fill (Phase 5 step 4): Ali's click, Touch ID, the helper, the seal.
pub mod fill;
// gif_creator's encoder (CiC round 5), on the system's ImageIO.
pub mod gif;
// shortcut: `Verified::describe` and `Unpacked::files` are used only by the selftest; drop the allow when they get a normal caller.
#[allow(dead_code)]
pub mod crx;
pub mod devtools;
pub mod dlctl;
// The selftest never starts a native drag (downloads.rs `drag_out` counts instead).
#[cfg_attr(feature = "selftest", allow(dead_code))]
pub mod dragout;
pub mod dlpanel;
pub mod input;
// The address store's Keychain item (autofill.rs). Test builds use a fake instead.
#[cfg_attr(any(test, feature = "selftest"), allow(dead_code))]
pub mod keychain;
// Names at the login field (Phase 6 step 1): a real click on a login field, the native menu.
pub mod names;
pub mod pagefs;
// File > Sign In with Passkey: a visible Chrome for the passkey, then that site's cookies only.
pub mod passkey;
pub mod pagemenu;
pub mod pinch;
pub mod pagetools;
pub mod popup;
pub mod qr;
// Save and update logins (Phase 6 step 2): a real Enter or submit press, then Iron's Save bar.
pub mod save;
pub mod shot;
pub mod sitedata;
pub mod stores;
pub mod syncfs;
pub mod trust;
// Standard window behaviour: title-bar double-click and the saved frame (Phase 8 window item).
pub mod window;

use objc2_web_kit::WKWebView;
use std::ffi::c_void;

// SAFETY (every function): `ptr` is the WKWebView pointer Tauri passes to a
// `with_webview` closure. Tauri keeps that view alive for the whole call, and we only
// borrow it, never retain or free it. We are on the main thread.

/// Native back or forward. Does nothing if there is no page in that direction.
pub fn history(ptr: *mut c_void, forward: bool) {
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return };
    unsafe {
        if forward {
            wk.goForward();
        } else {
            wk.goBack();
        }
    }
}

/// The user's own temp folder (/var/folders/.../T), from Foundation. claude.rs checks it is private.
pub fn user_temp_dir() -> Option<std::path::PathBuf> {
    let s = objc2_foundation::NSTemporaryDirectory().to_string();
    (!s.is_empty()).then(|| s.into())
}

/// Is the view still loading a page? (False once a load has failed or finished.)
pub fn is_loading(ptr: *mut c_void) -> bool {
    match unsafe { ptr.cast::<WKWebView>().as_ref() } {
        Some(wk) => unsafe { wk.isLoading() },
        None => false,
    }
}

/// Find `text` in the page with WebKit's own search. `done(found, index, total)` runs on the main
/// thread when WebKit answers. With `count`, a hit also runs `COUNT_JS` once in Iron's private world to
/// give "index of total" (0, 0 if it could not count). Nothing runs in the page when idle: the count is
/// only asked for after a find. Empty text clears the highlight. Main thread.
pub fn find(ptr: *mut c_void, text: &str, backwards: bool, count: bool, done: impl Fn(bool, u32, u32) + 'static) {
    use objc2::MainThreadMarker;
    use objc2_foundation::NSString;
    use objc2_web_kit::{WKFindConfiguration, WKFindResult};
    use std::ptr::NonNull;
    let (Some(wk), Some(mtm)) = (unsafe { ptr.cast::<WKWebView>().as_ref() }, MainThreadMarker::new()) else { return done(false, 0, 0) };
    let done = std::rc::Rc::new(done);
    // The needle goes in as a JSON string literal: no text of the page or of Ali's typing is ever code.
    let js = (count && !text.is_empty()).then(|| format!("{COUNT_JS}({})", serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into())));
    // SAFETY: `ptr` is the live view `with_webview` gave us (see the note above); this keeps it alive until WebKit answers.
    let view = unsafe { objc2::rc::Retained::retain(ptr.cast::<WKWebView>()) };
    // SAFETY: main thread; the configuration is ours and WebKit hands the result to the block once.
    unsafe {
        let cfg = WKFindConfiguration::new(mtm);
        cfg.setBackwards(backwards);
        cfg.setCaseSensitive(false);
        cfg.setWraps(true);
        let block = block2::RcBlock::new(move |r: NonNull<WKFindResult>| {
            let found = r.as_ref().matchFound();
            let (Some(js), Some(view), true) = (js.as_deref(), view.as_ref(), found) else { return done(found, 0, 0) };
            let d = done.clone();
            channel::eval(view, js, 64, move |res| {
                let (i, n) = res.map_or((0, 0), |s| parse_count(&s));
                d(found, i, n)
            });
        });
        wk.findString_withConfiguration_completionHandler(&NSString::from_str(text), Some(&cfg), &block);
    }
}

/// Counts the visible text matches of the needle (case blind, not overlapping) in the page's own text
/// nodes and finds which one the page's selection (where WebKit puts the match it found) starts at.
/// Answers "index,total". shortcut: a match split across tags, in a field, a frame or a shadow root is
/// not counted (WebKit finds those), so the total can be low; capped at 9999.
const COUNT_JS: &str = "(function(q){q=q.toLowerCase();if(!q)return '0,0';\
var s=getSelection(),r=s&&s.rangeCount?s.getRangeAt(0):null,n=0,c=0;\
var w=document.createTreeWalker(document.body||document.documentElement,4);\
for(var t;n<9999&&(t=w.nextNode());){var p=t.parentElement;\
if(!p||/^(SCRIPT|STYLE|NOSCRIPT|TEXTAREA|TITLE)$/.test(p.tagName))continue;\
var d=t.data.toLowerCase(),i=d.indexOf(q);if(i<0)continue;\
if(!p.getClientRects().length||getComputedStyle(p).visibility==='hidden')continue;\
for(;i>=0&&n<9999;i=d.indexOf(q,i+q.length)){n++;if(r&&r.startContainer===t&&r.startOffset===i)c=n;}}\
return c+','+n})";

/// "index,total" from `COUNT_JS`; (0, 0) for anything else. The index is 0 if no match is selected.
pub fn parse_count(s: &str) -> (u32, u32) {
    s.split_once(',').and_then(|(i, n)| Some((i.parse().ok()?, n.parse().ok()?))).filter(|(i, n)| i <= n).unwrap_or((0, 0))
}

/// The page's selected text, for Use Selection for Find. `done` gets it (empty if nothing is selected)
/// on the main thread. Main thread.
pub fn selection(ptr: *mut c_void, done: impl Fn(String) + 'static) {
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return done(String::new()) };
    channel::eval(wk, "String(getSelection()).slice(0,400)", 1000, move |r| done(r.unwrap_or_default()));
}

/// The print operation for the page, its view framed to the page size (WebKit prints blank pages
/// from a zero-size view). None if the view has no window or no size. Main thread.
pub fn print_op(ptr: *mut c_void) -> Option<objc2::rc::Retained<objc2_app_kit::NSPrintOperation>> {
    use objc2_app_kit::NSPrintInfo;
    let wk = unsafe { ptr.cast::<WKWebView>().as_ref() }?;
    wk.window()?;
    let size = wk.bounds().size;
    if size.width < 1.0 || size.height < 1.0 {
        return None;
    }
    // SAFETY: main thread; the operation is new and ours.
    let op = unsafe { wk.printOperationWithPrintInfo(&NSPrintInfo::sharedPrintInfo()) };
    op.view()?.setFrame(objc2_foundation::NSRect::new(objc2_foundation::NSPoint::new(0.0, 0.0), size));
    Some(op)
}

/// Show the print sheet for the page (Save as PDF is in it). Main thread.
pub fn print(ptr: *mut c_void) {
    let (Some(wk), Some(op)) = (unsafe { ptr.cast::<WKWebView>().as_ref() }, print_op(ptr)) else { return };
    let Some(win) = wk.window() else { return };
    // SAFETY: a live window, no delegate and no selector: the sheet runs and ends on its own.
    unsafe { op.runOperationModalForWindow_delegate_didRunSelector_contextInfo(&win, None, None, std::ptr::null_mut()) };
}

/// The page's back and forward list and place, as WebKit's own saved bytes (`interactionState`, a
/// small property list: addresses, titles, scroll). None if WebKit gives none. Main thread. Spike 16.
pub fn take_state(ptr: *mut c_void) -> Option<Vec<u8>> {
    use objc2_foundation::NSData;
    let wk = unsafe { ptr.cast::<WKWebView>().as_ref() }?;
    // SAFETY: a plain property read on the main thread; the answer is checked to be NSData.
    let state = unsafe { wk.interactionState() }?;
    state.downcast_ref::<NSData>().map(|d| d.to_vec()).filter(|v| !v.is_empty())
}

/// Give a view that has only loaded about:blank the saved list from `take_state`. WebKit then loads
/// the saved current page once and keeps the whole list. Main thread.
pub fn put_state(ptr: *mut c_void, bytes: &[u8]) {
    use objc2_foundation::NSData;
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return };
    let data = NSData::with_bytes(bytes);
    // SAFETY: the bytes came from `take_state` in this run (never from disk or a page); WebKit
    // refuses what it cannot read.
    unsafe { wk.setInteractionState(Some(&data)) };
}

/// Is a page doing something that sleeping would break: media playing, camera or microphone on?
/// `done(true)` runs on the main thread when WebKit answers. Main thread.
pub fn busy(ptr: *mut c_void, done: impl Fn(bool) + 'static) {
    use objc2_web_kit::{WKMediaCaptureState, WKMediaPlaybackState};
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return done(true) };
    // SAFETY: main thread; WebKit hands the state to the block once.
    unsafe {
        if wk.cameraCaptureState() != WKMediaCaptureState::None || wk.microphoneCaptureState() != WKMediaCaptureState::None {
            return done(true);
        }
        let block = block2::RcBlock::new(move |s: WKMediaPlaybackState| done(s == WKMediaPlaybackState::Playing));
        wk.requestMediaPlaybackStateWithCompletionHandler(&block);
    }
}

/// The address the view shows right now (what a restored list ends on). Main thread.
pub fn current_url(ptr: *mut c_void) -> Option<String> {
    let wk = unsafe { ptr.cast::<WKWebView>().as_ref() }?;
    // SAFETY: a plain property read on the main thread.
    unsafe { wk.URL() }?.absoluteString().map(|s| s.to_string())
}

/// Right before a sleep: no camera or microphone in use, and no load under way (a navigation that is
/// turning into a download looks like a load). Main thread.
pub fn quiet(ptr: *mut c_void) -> bool {
    use objc2_web_kit::WKMediaCaptureState;
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return false };
    // SAFETY: plain property reads on the main thread.
    unsafe { wk.cameraCaptureState() == WKMediaCaptureState::None && wk.microphoneCaptureState() == WKMediaCaptureState::None && !wk.isLoading() }
}

/// Is macOS under memory pressure (warning or critical)? One sysctl read, no process started.
pub fn memory_pressure() -> bool {
    let mut level: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    // SAFETY: a fixed name, and a buffer of exactly the size we pass.
    let r = unsafe { libc::sysctlbyname(c"kern.memorystatus_vm_pressure_level".as_ptr(), (&mut level as *mut libc::c_int).cast(), &mut len, std::ptr::null_mut(), 0) };
    r == 0 && level >= 2
}

/// Stop the view's load (the page stays as far as it got). Main thread.
pub fn stop_loading(ptr: *mut c_void) {
    if let Some(wk) = unsafe { ptr.cast::<WKWebView>().as_ref() } {
        unsafe { wk.stopLoading() };
    }
}

/// Reload and skip the cache (Cmd+Shift+R). Main thread.
pub fn reload_from_origin(ptr: *mut c_void) {
    if let Some(wk) = unsafe { ptr.cast::<WKWebView>().as_ref() } {
        unsafe { wk.reloadFromOrigin() };
    }
}

/// Two-finger swipe back and forward on the view (A1). The swipe goes through WebKit's own back and
/// forward, so every navigation check in tabs.rs `on_navigation` sees it like the Back button. Main thread.
pub fn allow_gestures(ptr: *mut c_void) {
    if let Some(wk) = unsafe { ptr.cast::<WKWebView>().as_ref() } {
        unsafe { wk.setAllowsBackForwardNavigationGestures(true) };
    }
}

/// Is the swipe on? (Selftest.) Main thread.
pub fn gestures_allowed(ptr: *mut c_void) -> bool {
    unsafe { ptr.cast::<WKWebView>().as_ref() }.is_some_and(|wk| unsafe { wk.allowsBackForwardNavigationGestures() })
}

/// Load a local page with WebKit read access to `access` (tabs.rs passes the file's folder; WebKit
/// widens a single file to its folder anyway). Not loadRequest, which sets no read scope. Main thread.
pub fn load_file(ptr: *mut c_void, file: &std::path::Path, access: &std::path::Path) {
    use objc2_foundation::{NSString, NSURL};
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return };
    let url = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
    let read = NSURL::fileURLWithPath(&NSString::from_str(&access.to_string_lossy()));
    // SAFETY: a live WKWebView on the main thread and two file URLs.
    unsafe { wk.loadFileURL_allowingReadAccessToURL(&url, &read) };
}

/// Is the view hidden? Used by the selftest to count visible tabs.
#[cfg(feature = "selftest")]
pub fn is_hidden(ptr: *mut c_void) -> bool {
    match unsafe { ptr.cast::<WKWebView>().as_ref() } {
        Some(wk) => wk.isHidden(),
        None => true,
    }
}

/// The view's left edge in its window, in points. Used by the selftest to see hidden pages sit off-screen.
#[cfg(feature = "selftest")]
pub fn frame_x(ptr: *mut c_void) -> Option<f64> {
    unsafe { ptr.cast::<WKWebView>().as_ref() }.map(|wk| wk.frame().origin.x)
}

/// Selftest only: force the app's look (Some(true) dark, Some(false) light, None the system's). Main thread.
#[cfg(feature = "selftest")]
pub fn set_appearance(dark: Option<bool>) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication};
    let Some(mtm) = MainThreadMarker::new() else { return };
    // SAFETY: main thread; the two names are AppKit's own constants.
    let look = dark.and_then(|d| unsafe { NSAppearance::appearanceNamed(if d { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua }) });
    NSApplication::sharedApplication(mtm).setAppearance(look.as_deref());
}

/// --probe only: save a snapshot of the view as a TIFF at `path` (the caller converts it). Main thread.
#[cfg(feature = "selftest")]
pub fn snapshot_tiff(ptr: *mut c_void, path: String) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSImage;
    use objc2_foundation::NSError;
    let (Some(wk), Some(mtm)) = (unsafe { ptr.cast::<WKWebView>().as_ref() }, MainThreadMarker::new()) else { return };
    let cfg = unsafe { objc2_web_kit::WKSnapshotConfiguration::new(mtm) };
    let done = block2::RcBlock::new(move |img: *mut NSImage, _e: *mut NSError| {
        // SAFETY: WebKit passes a live image or null.
        if let Some(data) = unsafe { img.as_ref() }.and_then(|i| i.TIFFRepresentation()) {
            let _ = std::fs::write(&path, data.to_vec());
        }
    });
    unsafe { wk.takeSnapshotWithConfiguration_completionHandler(Some(&cfg), &done) };
}

/// Make sure a downloaded file carries `com.apple.quarantine`, so macOS checks it (Gatekeeper)
/// before it first opens. If WebKit already set it, it is left as is and this returns true.
pub fn ensure_quarantine(path: &std::path::Path) -> Result<bool, String> {
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSDictionary, NSString, NSURLQuarantinePropertiesKey, NSURL};
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let key = unsafe { NSURLQuarantinePropertiesKey };
    let mut current: Option<objc2::rc::Retained<AnyObject>> = None;
    // SAFETY: a file URL and a resource key from Foundation; `current` is an out value.
    if unsafe { url.getResourceValue_forKey_error(&mut current, key) }.is_ok() && current.is_some() {
        return Ok(true);
    }
    // The values of kLSQuarantineAgentNameKey, kLSQuarantineTypeKey and kLSQuarantineTypeWebDownload.
    let keys = [NSString::from_str("LSQuarantineAgentName"), NSString::from_str("LSQuarantineType")];
    let values = [NSString::from_str("Iron"), NSString::from_str("LSQuarantineTypeWebDownload")];
    let dict = NSDictionary::<NSString, NSString>::from_slices(&[&*keys[0], &*keys[1]], &[&*values[0], &*values[1]]);
    let value: &AnyObject = &dict;
    // SAFETY: NSURLQuarantinePropertiesKey takes a dictionary of strings.
    unsafe { url.setResourceValue_forKey_error(Some(value), key) }.map(|()| false).map_err(|e| e.localizedDescription().to_string())
}

/// Does the open file carry `com.apple.quarantine`? A read only; any error says no.
pub fn has_quarantine(file: &std::fs::File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: a live fd and a NUL-terminated name; a null buffer of size 0 only asks for the length.
    unsafe { libc::fgetxattr(file.as_raw_fd(), c"com.apple.quarantine".as_ptr(), std::ptr::null_mut(), 0, 0, 0) > 0 }
}

/// Open a file with its default app, the way Finder does (Gatekeeper checks a quarantined file first).
/// Call on the main thread.
#[cfg(not(feature = "selftest"))]
pub fn open_file(path: &std::path::Path) {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSWorkspace::sharedWorkspace().openURL(&url);
}

/// Open `path` in exactly the app at `app_path` (an auto-open uses a fixed Apple app, not Ali's default).
/// Call on the main thread.
#[cfg(not(feature = "selftest"))]
pub fn open_file_with(path: &std::path::Path, app_path: &str) {
    use objc2_app_kit::{NSWorkspace, NSWorkspaceOpenConfiguration};
    use objc2_foundation::{NSArray, NSString, NSURL};
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let app = NSURL::fileURLWithPath(&NSString::from_str(app_path));
    let config = NSWorkspaceOpenConfiguration::configuration();
    NSWorkspace::sharedWorkspace().openURLs_withApplicationAtURL_configuration_completionHandler(&NSArray::from_slice(&[&*url]), &app, &config, None);
}

/// Move a file to the Trash (recoverable; never an unlink).
#[cfg(not(feature = "selftest"))]
pub fn trash(path: &std::path::Path) -> Result<(), String> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error(&url, None).map_err(|_| "could not move the file to the Trash".to_string())
}

/// Open a Finder window with the file selected. Call on the main thread.
#[cfg(not(feature = "selftest"))]
pub fn reveal(path: &std::path::Path) {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSArray, NSString, NSURL};
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_slice(&[&*url]));
}

/// Events the monitor counted as Ali's, and Claude's own events it skipped (read by the selftest).
pub static GESTURES_COUNTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub static TAGGED_SKIPPED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

// Each window's chrome WKWebView, by window slot (index 0 unused), set once it exists and cleared on the
// main thread before its window is destroyed. 0: no chrome there.
const CHROME_SLOTS: usize = crate::ipc_guard::MAX_WINDOWS as usize + 1;
static CHROME_VIEW: [std::sync::atomic::AtomicUsize; CHROME_SLOTS] = [const { std::sync::atomic::AtomicUsize::new(0) }; CHROME_SLOTS];

// The popover webview's view (overlay.rs), set once it exists. It is Iron's own UI like the chrome.
static OVERLAY_VIEW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Remember the popover webview's view, so a click or key in it never counts as one in a page.
pub fn set_overlay_view(ptr: *mut c_void) {
    OVERLAY_VIEW.store(ptr as usize, std::sync::atomic::Ordering::SeqCst);
}

/// The chrome view of window `slot`, if set. Main thread only (it is cleared there before the window goes).
fn chrome_of(slot: usize) -> Option<&'static objc2_app_kit::NSView> {
    let p = CHROME_VIEW.get(slot)?.load(std::sync::atomic::Ordering::SeqCst) as *const objc2_app_kit::NSView;
    // SAFETY: a chrome WKWebView lives until its window is destroyed, and its entry is cleared on the main
    // thread before that; read on the main thread only.
    unsafe { p.as_ref() }
}

/// The window slot of the chrome `v` is in (0: none).
fn chrome_slot_of(v: &objc2_app_kit::NSView) -> usize {
    (1..CHROME_SLOTS).find(|&s| chrome_of(s).is_some_and(|c| v.isDescendantOf(c))).unwrap_or(0)
}

/// The window slot of the chrome in the event's window (0: not one of Iron's windows with a chrome).
fn event_slot(e: &objc2_app_kit::NSEvent) -> u8 {
    let Some(win) = objc2_foundation::MainThreadMarker::new().and_then(|mtm| e.window(mtm)) else { return 0 };
    (1..CHROME_SLOTS).find(|&s| chrome_of(s).and_then(|c| c.window()).is_some_and(|w| std::ptr::eq(&*w, &*win))).unwrap_or(0) as u8
}

/// Is `v` inside our own UI: any window's chrome, or the popover view?
fn is_ui(v: &objc2_app_kit::NSView) -> bool {
    let o = OVERLAY_VIEW.load(std::sync::atomic::Ordering::SeqCst) as *const objc2_app_kit::NSView;
    // SAFETY: the popover WKWebView lives as long as the app once made; read on the main thread only.
    chrome_slot_of(v) != 0 || unsafe { o.as_ref() }.is_some_and(|o| v.isDescendantOf(o))
}

/// Does the popover view still hold the keyboard (it is, or contains, the window's first responder)?
/// Main thread.
pub fn holds_focus(ptr: *mut c_void) -> bool {
    use objc2_app_kit::NSView;
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return false };
    let Some(win) = wk.window() else { return false };
    win.firstResponder().is_some_and(|r| r.downcast_ref::<NSView>().is_some_and(|v| v.isDescendantOf(wk)))
}

/// Is this view the last (front-most) subview of its parent? The selftest checks the popover is above every tab.
#[cfg(feature = "selftest")]
pub fn is_frontmost(ptr: *mut c_void) -> bool {
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return false };
    let Some(parent) = (unsafe { wk.superview() }) else { return false };
    parent.subviews().lastObject().is_some_and(|l| std::ptr::eq(&*l as *const _ as *const c_void, ptr as *const c_void))
}

/// Remember window `slot`'s chrome view (the pointer from its `with_webview`), so events aimed at our
/// own UI never count as a click in a page. Null forgets it (main thread, before the window goes).
pub fn set_chrome_view(slot: u8, ptr: *mut c_void) {
    if let Some(c) = CHROME_VIEW.get(slot as usize) {
        c.store(ptr as usize, std::sync::atomic::Ordering::SeqCst);
    }
}

// Is this event aimed at a page (a tab), not at our own UI? Mouse: the view under the pointer
// must not be the chrome view or inside it. Keys: the focused view must not be inside the
// chrome, and Cmd shortcuts (menu items) never count. Anything unknown does not count.
fn aimed_at_page(e: &objc2_app_kit::NSEvent, key: bool) -> bool {
    use objc2_app_kit::{NSEventModifierFlags, NSView};
    let Some(mtm) = objc2_foundation::MainThreadMarker::new() else { return false };
    let Some(win) = e.window(mtm) else { return false };
    if key {
        if e.modifierFlags().contains(NSEventModifierFlags::Command) {
            return false;
        }
        let Some(responder) = win.firstResponder() else { return false };
        return responder.downcast_ref::<NSView>().is_some_and(|v| !is_ui(v));
    }
    page_hit(e).is_some()
}

// The view under a mouse event if it is a page (not our own UI), as an address to compare with.
fn page_hit(e: &objc2_app_kit::NSEvent) -> Option<usize> {
    let win = e.window(objc2_foundation::MainThreadMarker::new()?)?;
    // hitTest takes a point in the content view's superview, which uses window coordinates.
    let hit = win.contentView()?.hitTest(e.locationInWindow())?;
    (!is_ui(&hit)).then(|| &*hit as *const objc2_app_kit::NSView as usize)
}

// The page view the left button went down on (0: it went down on our own UI, or nowhere known).
static PRESS_ON: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A click is a page gesture only if the press and the release were on the same page view.
/// A press on the popover or the chrome (0) never makes one, whatever is under the pointer later.
pub fn same_page_click(press: usize, release: Option<usize>) -> bool {
    press != 0 && release == Some(press)
}

/// Is the front-most view at the window point (x, y), top-left origin in points, inside this view?
/// Main thread. The selftest uses it to show a press next to the popover reaches the page.
#[cfg(feature = "selftest")]
pub fn hit_is_inside(ptr: *mut c_void, x: f64, y: f64) -> bool {
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return false };
    let Some(content) = wk.window().and_then(|w| w.contentView()) else { return false };
    let p = objc2_foundation::NSPoint::new(x, if content.isFlipped() { y } else { content.bounds().size.height - y });
    content.hitTest(p).is_some_and(|v| v.isDescendantOf(wk))
}

// Where a left click on our own UI landed: the window slot of the chrome under the pointer, and the
// point in that chrome's CSS pixels (top left origin). None if the view under the pointer is no chrome.
// A chrome webview fills its window at zoom 1, so a point in its own coordinates is a CSS pixel. Flipped
// or not, the result is top-down.
fn chrome_point(e: &objc2_app_kit::NSEvent) -> Option<(u8, (f64, f64))> {
    let mtm = objc2_foundation::MainThreadMarker::new()?;
    let win = e.window(mtm)?;
    let loc = e.locationInWindow();
    let hit = win.contentView()?.hitTest(loc)?;
    let slot = chrome_slot_of(&hit);
    let chrome = chrome_of(slot)?;
    let p = chrome.convertPoint_fromView(loc, None);
    let y = if chrome.isFlipped() { p.y } else { chrome.bounds().size.height - p.y };
    Some((slot as u8, (p.x, y)))
}

// The latest real mouse press on a page: when, which tab view (the WKWebView's address) and how it was
// made: 0 plain, 1 with Cmd, 2 with Cmd and Shift, 3 the middle button. tabs.rs reads it when a link
// click starts a navigation, to open the link in a new tab like Chrome does. Claude's own events never
// get here (the monitor skips them first). Overwritten by every press, so it is never older than the click.
static PAGE_PRESS: std::sync::Mutex<Option<(std::time::Instant, usize, u8)>> = std::sync::Mutex::new(None);
/// How long after the press the link navigation may still use it.
const PRESS_LIFE: std::time::Duration = std::time::Duration::from_millis(1500);

fn note_press(e: &objc2_app_kit::NSEvent, middle: bool) {
    use objc2_app_kit::NSEventModifierFlags as F;
    let Some(view) = page_hit(e).and_then(|h| {
        // SAFETY: the view the hit test just returned, on the main thread.
        save::web_view_of(unsafe { &*(h as *const objc2_app_kit::NSView) })
    }) else {
        return;
    };
    let f = e.modifierFlags();
    let kind = if middle { 3 } else if f.contains(F::Command) && f.contains(F::Shift) { 2 } else if f.contains(F::Command) { 1 } else { 0 };
    *PAGE_PRESS.lock().unwrap_or_else(|e| e.into_inner()) = Some((std::time::Instant::now(), view, kind));
}

/// Did Ali himself press in view `view` after `since` and in the last PRESS_LIFE (the event
/// monitor; Claude's events never reach it)? If so the press is spent: it lets one navigation go.
/// Main thread.
pub fn take_press_since(view: usize, since: std::time::Instant) -> bool {
    let mut held = PAGE_PRESS.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_some_and(|h| h.1 == view && h.0 > since && h.0.elapsed() <= PRESS_LIFE) {
        *held = None;
        return true;
    }
    false
}

/// The press a link click in the view `view` came from, once: `Some(background)` for a Cmd click or a
/// middle click (a tab behind the page), `Some(false)` for Cmd+Shift (a tab in front), `None` for a plain
/// click, an old press or another view's. Main thread.
pub fn modified_click(view: usize) -> Option<bool> {
    let mut held = PAGE_PRESS.lock().unwrap_or_else(|e| e.into_inner());
    // The view is checked before the record is taken: a navigation in another tab must not spend this press.
    if held.is_none_or(|h| h.1 != view) {
        return None;
    }
    let taken = held.take()?;
    (taken.0.elapsed() <= PRESS_LIFE).then_some(())?;
    match taken.2 {
        1 | 3 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// Watch real mouse clicks and key presses with an AppKit local event monitor, which sees
/// every event before it is delivered to a window. Page script cannot make these events.
/// Counted: left and other mouse button releases (a click finishes on release, so a click is
/// one gesture) and key presses that are not auto-repeats, and only when aimed at a page (not
/// at our own UI, see `aimed_at_page`). `on_event` gets an event id: the event's timestamp
/// bits, because AppKit allows `eventNumber` on mouse events only.
/// `on_event` also gets the window slot of the event's window (0: none known): a gesture counts only for
/// the front window (downloads.rs `record_gesture`).
/// Every left button press and release also goes to `on_chrome` (true for a press), with the window
/// slot of the chrome and the point if it was on one of Iron's chromes, else None (the confirm bar's Allow
/// needs both on its button in the same window, see confirm.rs). A press is never a page gesture, and neither is a release on our own UI.
/// Claude's own events (mac/input.rs tags their timestamps) are skipped before anything else: they
/// are never Ali's gesture and never his click on the confirm bar.
/// `on_page_press` runs when the left button goes down on a page (not on our own UI): the popovers
/// that close on a click there use it (overlay.rs).
/// Call once, on the main thread.
pub fn watch_gestures(on_event: impl Fn(u64, u8) + 'static, on_chrome: impl Fn(bool, Option<(u8, (f64, f64))>) + 'static, on_page_press: impl Fn() + 'static) {
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventType, NSView};
    use std::ptr::NonNull;
    let block = block2::RcBlock::new(move |ev: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit passes a live event for the length of this call.
        let e = unsafe { ev.as_ref() };
        // No chrome view known yet in any window (start up): nothing counts.
        if (1..CHROME_SLOTS).all(|s| chrome_of(s).is_none()) {
            return ev.as_ptr();
        }
        // Swallowed: a key WebKit hands back would reach the key window's first responder (the
        // address bar or another tab). Claude's events only ever go to its own tab's view.
        if input::is_ours(e.timestamp().to_bits()) {
            TAGGED_SKIPPED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return std::ptr::null_mut();
        }
        // Any key at all (repeats and keys for Iron's own UI too) means no names menu for a click
        // made before it.
        if e.r#type() == NSEventType::KeyDown {
            names::key();
            // Marks a real Enter for the save snapshot (one responder walk, nothing else).
            save::key(e);
            // Fix N1: any key Ali aims at a page (Command ones too: Cmd+V pastes) goes to the
            // scripted-page check, before the page gets it. Nothing runs when no tab is scripted.
            let view = objc2_foundation::MainThreadMarker::new().and_then(|mtm| e.window(mtm)).and_then(|w| w.firstResponder()).and_then(|r| r.downcast::<NSView>().ok());
            if let Some(v) = view.filter(|v| !is_ui(v)).and_then(|v| save::web_view_of(&v)) {
                channel::key(v);
            }
        }
        let real = match e.r#type() {
            // Presses only feed the confirm bar's click (press and release must both be on its button).
            NSEventType::LeftMouseDown => {
                on_chrome(true, chrome_point(e));
                let on = page_hit(e);
                PRESS_ON.store(on.unwrap_or(0), std::sync::atomic::Ordering::SeqCst);
                note_press(e, false);
                if on.is_some() {
                    names::pressed(e);
                    save::pressed(e);
                    on_page_press();
                } else {
                    names::pressed_elsewhere();
                }
                false
            }
            NSEventType::LeftMouseUp => {
                let p = chrome_point(e);
                on_chrome(false, p);
                let press = PRESS_ON.swap(0, std::sync::atomic::Ordering::SeqCst);
                let click = p.is_none() && same_page_click(press, page_hit(e));
                if click {
                    // Stores two numbers; the field lookup runs after the monitor returns.
                    names::released(e);
                }
                click
            }
            NSEventType::OtherMouseDown => {
                note_press(e, true);
                false
            }
            NSEventType::OtherMouseUp => aimed_at_page(e, false),
            // isARepeat is valid for key events only, which this arm is.
            NSEventType::KeyDown => {
                // Esc always leaves page full screen (fullscreen.rs).
                if e.keyCode() == 53 && crate::fullscreen::esc() {
                    return std::ptr::null_mut(); // swallowed: not delivered, not a click credit
                }
                // Esc in a reader view (keyboard in the page, not the address bar) goes back to the page (tabs.rs reader_leave).
                if e.keyCode() == 53 && !e.isARepeat() && aimed_at_page(e, true) && crate::reader::esc() {
                    return std::ptr::null_mut();
                }
                !e.isARepeat() && aimed_at_page(e, true)
            }
            _ => false,
        };
        if real {
            GESTURES_COUNTED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            on_event(e.timestamp().to_bits(), event_slot(e));
        }
        ev.as_ptr() // pass the event on unchanged
    });
    #[cfg(feature = "selftest")]
    MONITOR.with(|m| *m.borrow_mut() = Some(block.clone()));
    let mask = NSEventMask::LeftMouseDown | NSEventMask::LeftMouseUp | NSEventMask::OtherMouseDown | NSEventMask::OtherMouseUp | NSEventMask::KeyDown;
    // SAFETY: the block returns the event it was given, a valid pointer.
    if let Some(monitor) = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) } {
        // The monitor runs for the life of the app; never removed.
        std::mem::forget(monitor);
    }
}

#[cfg(feature = "selftest")]
type MonitorBlock = block2::RcBlock<dyn Fn(std::ptr::NonNull<objc2_app_kit::NSEvent>) -> *mut objc2_app_kit::NSEvent>;

#[cfg(feature = "selftest")]
thread_local! {
    // The monitor's own block, so the selftest can hand it an event the way AppKit does.
    static MONITOR: std::cell::RefCell<Option<MonitorBlock>> = const { std::cell::RefCell::new(None) };
}

/// Selftest only, main thread: run Iron's real event monitor on `e`. True if it passed the event
/// on (false: it swallowed it, or there is no monitor yet).
#[cfg(feature = "selftest")]
pub fn test_monitor(e: &objc2_app_kit::NSEvent) -> bool {
    MONITOR.with(|m| m.borrow().as_ref().is_some_and(|b| !b.call((std::ptr::NonNull::from(e),)).is_null()))
}

#[cfg(test)]
mod click_tests {
    use super::same_page_click;

    #[test]
    fn a_modified_press_is_used_once_for_its_own_view_and_only_while_fresh() {
        use super::{modified_click, PAGE_PRESS};
        use std::time::{Duration, Instant};
        let put = |age: u64, view: usize, kind: u8| *PAGE_PRESS.lock().unwrap() = Some((Instant::now() - Duration::from_millis(age), view, kind));
        for (kind, want) in [(0, None), (1, Some(true)), (2, Some(false)), (3, Some(true))] {
            put(0, 7, kind);
            assert_eq!(modified_click(7), want, "kind {kind}");
            assert_eq!(modified_click(7), None, "used once");
        }
        put(0, 7, 1);
        assert_eq!(modified_click(8), None, "another view");
        assert_eq!(modified_click(7), Some(true), "another view's ask does not spend it");
        put(2000, 7, 1);
        assert_eq!(modified_click(7), None, "too old");
    }

    #[test]
    fn a_click_needs_press_and_release_on_the_same_page_view() {
        assert!(same_page_click(7, Some(7)));
        assert!(!same_page_click(0, Some(7))); // pressed on the popover or the chrome
        assert!(!same_page_click(7, Some(8))); // released on another view
        assert!(!same_page_click(7, None)); // released on our own UI
        assert!(!same_page_click(0, None));
    }
}

#[cfg(test)]
mod count_tests {
    #[test]
    fn parse_count_takes_only_index_comma_total() {
        assert_eq!(super::parse_count("3,12"), (3, 12));
        assert_eq!(super::parse_count("0,0"), (0, 0));
        for bad in ["", "3", "a,b", "5,2", "-1,2", "1,2,3", "1, 2"] {
            assert_eq!(super::parse_count(bad), (0, 0), "{bad}");
        }
    }
}
