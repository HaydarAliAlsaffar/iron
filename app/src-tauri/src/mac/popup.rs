// window.close() for popups (spike 18). WebKit asks the view's UI delegate `webViewDidClose:`;
// wry's delegate class does not have that method, so it is added once (an addition, never a
// replacement of wry's own methods). WebKit asks for it on any page it lets script close, which
// includes a tab with one history entry, so tabs.rs `popup_closed` closes only tabs Iron opened as
// popups, found by the live view (a closed view's address can be reused by a new one).
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::sel;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;
use tauri::AppHandle;

// wry 0.57.3 names its class after the module path and version. A different name means a wry
// change: no method is added and window.close() stays a no-op (as before popups).
const CLASS_PREFIX: &str = "wry::wkwebview::class::wry_web_view_ui_delegate::WryWebViewUIDelegate";

// 0 not tried, 1 added, 2 refused.
static STATE: AtomicU8 = AtomicU8::new(0);
static APP: OnceLock<AppHandle> = OnceLock::new();

extern "C-unwind" fn did_close(_this: &AnyObject, _sel: Sel, view: *mut AnyObject) {
    // Never unwind into WebKit.
    let view = view as usize;
    let _ = std::panic::catch_unwind(|| {
        if let Some(app) = APP.get() {
            crate::tabs::popup_closed(app, view);
        }
    });
}

/// Before the first popup view is built (WebKit reads the delegate's methods when the view gets
/// it): add `webViewDidClose:` to the class of `opener`'s UI delegate. `opener` is a live WKWebView
/// that wry built. True once it is in. Main thread.
pub fn ensure_close_hook(app: &AppHandle, opener: *mut AnyObject) -> bool {
    match STATE.load(Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    APP.get_or_init(|| app.clone());
    let ok = (|| {
        // SAFETY: main thread (the caller is WebKit's new-window call); `opener` is live for the call.
        let delegate: *mut AnyObject = unsafe { objc2::msg_send![opener, UIDelegate] };
        let cls: &AnyClass = unsafe { delegate.as_ref() }?.class();
        if !cls.name().to_str().is_ok_and(|n| n.starts_with(CLASS_PREFIX)) {
            return None;
        }
        let imp: Imp = unsafe { std::mem::transmute(did_close as extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject)) };
        // SAFETY: "v@:@" is void (self, _cmd, WKWebView *), matching `did_close`. class_addMethod
        // refuses (NO) if the class already has the method, so wry's own methods are never replaced.
        let added = unsafe { objc2::ffi::class_addMethod(cls as *const AnyClass as *mut AnyClass, sel!(webViewDidClose:), imp, c"v@:@".as_ptr()) };
        added.as_bool().then_some(())
    })()
    .is_some();
    if !ok {
        eprintln!("popup: webViewDidClose: not added; window.close() will not close popups");
    }
    STATE.store(if ok { 1 } else { 2 }, Ordering::SeqCst);
    ok
}
