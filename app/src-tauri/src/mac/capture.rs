//! End camera and microphone capture on a tab's view (Site Permissions: Block or Reset). WKWebView's
//! public `setCameraCaptureState:completionHandler:` and `setMicrophoneCaptureState:...` (macOS 12 and
//! later) with WKMediaCaptureStateNone. Main thread, from a `with_webview` closure.
use block2::RcBlock;
use objc2::msg_send;
use objc2::runtime::{AnyObject, Bool};
use objc2::sel;
use std::ffi::c_void;

/// WKMediaCaptureStateNone.
const NONE: isize = 0;

/// Stop camera and microphone capture on `view`. True if either one was capturing (or muted but held).
/// A WebKit without these calls does nothing and says false (the caller still reloads a tab that was
/// asked, which drops the grant).
pub fn stop(view: *mut c_void) -> bool {
    if view.is_null() {
        return false;
    }
    let v = view.cast::<AnyObject>();
    // SAFETY: respondsToSelector: on a live view; the calls below happen only if all four exist, with
    // the types Apple documents (an NSInteger state, a void completion block).
    unsafe {
        let all = [sel!(cameraCaptureState), sel!(microphoneCaptureState), sel!(setCameraCaptureState:completionHandler:), sel!(setMicrophoneCaptureState:completionHandler:)].into_iter().all(|s| {
            let b: Bool = msg_send![v, respondsToSelector: s];
            b.as_bool()
        });
        if !all {
            return false;
        }
        let cam: isize = msg_send![v, cameraCaptureState];
        let mic: isize = msg_send![v, microphoneCaptureState];
        let done = RcBlock::new(|| {});
        let _: () = msg_send![v, setCameraCaptureState: NONE, completionHandler: &*done];
        let _: () = msg_send![v, setMicrophoneCaptureState: NONE, completionHandler: &*done];
        cam != NONE || mic != NONE
    }
}
