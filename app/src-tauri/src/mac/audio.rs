// Tab audio (02/12/26): which tab makes sound, and the page mute. Both are WebKit private calls, so
// each is checked first (the same way `_clearBackForwardCache` is): if WebKit lacks one, `supported()`
// is false and Iron shows no speaker and no menu item at all (fail safe). No page script is involved.
// - `_isPlayingAudio` is watched with KVO (key value observing: WebKit calls us when it changes), so a
//   quiet tab costs nothing: no timer, no polling. One observer per visible tab view.
// - `_setPageMuted:` mutes the whole page (every frame, every element) inside WebKit.
// KVO rule: an observed object must not be freed while it has an observer. Every close of a tab view
// goes through tabs.rs `close_view`, which calls `detach` first. Main thread only.
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use tauri::AppHandle;

const KEY: &str = "_isPlayingAudio";

// One watched view: the observer (holding it here keeps it alive) and a weak handle to the view, so an
// entry whose view died without a `detach` can be told from a live one (a new view may reuse the address).
struct Entry {
    obs: Retained<Observer>,
    view: objc2::rc::Weak<AnyObject>,
}

thread_local! {
    // View address -> its entry.
    static OBS: RefCell<HashMap<usize, Entry>> = RefCell::new(HashMap::new());
}

/// Selftest: act as if closing a tab view failed (the view stays; the tab must stay watched).
#[cfg(feature = "selftest")]
pub static CLOSE_FAIL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Selftest: act as if WebKit had none of these calls (the fail-safe line).
#[cfg(feature = "selftest")]
pub static FORCE_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Does this WebKit have all three calls, with the types we use? Checked once.
pub fn supported() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ok = *OK.get_or_init(|| {
        let Some(cls) = objc2::runtime::AnyClass::get(c"WKWebView") else { return false };
        let has = |s: objc2::runtime::Sel, args: usize, ret: &[u8]| cls.instance_method(s).is_some_and(|m| m.arguments_count() == args && m.return_type().to_bytes() == ret);
        // `_setPageMuted:` takes WebKit's mute mask, an NSUInteger ('Q'); self and _cmd are arguments 0 and 1.
        let arg_ok = cls.instance_method(sel!(_setPageMuted:)).is_some_and(|m| m.argument_type(2).is_some_and(|t| t.to_bytes() == b"Q"));
        arg_ok && has(sel!(_setPageMuted:), 3, b"v") && has(sel!(_isPlayingAudio), 2, b"B") && has(sel!(_mediaMutedState), 2, b"Q")
    });
    #[cfg(feature = "selftest")]
    let ok = ok && !FORCE_OFF.load(std::sync::atomic::Ordering::SeqCst);
    ok
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; the ivars (a handle and a tab id) are plain
    // Rust values that objc2 drops.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "IronAudioObserver"]
    #[ivars = (AppHandle, u32)]
    struct Observer;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Observer {}

    impl Observer {
        // SAFETY: the method name and types are NSKeyValueObserving's (key path, object, change, context).
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe(&self, _key: Option<&NSString>, object: Option<&AnyObject>, _change: Option<&AnyObject>, _ctx: *mut c_void) {
            let Some(view) = object else { return };
            // SAFETY: the object is the WKWebView we observe, and `supported()` was true when we attached.
            let on: bool = unsafe { msg_send![view, _isPlayingAudio] };
            let (app, id) = self.ivars();
            crate::tabs::set_audible(app, *id, on);
        }
    }
);

/// Start watching a tab view's sound. Does nothing if WebKit lacks the calls. Main thread.
pub fn attach(app: &AppHandle, id: u32, view: *mut c_void, mtm: MainThreadMarker) {
    if !supported() || view.is_null() {
        return;
    }
    let addr = view as usize;
    // Entries whose view is gone (closed without a detach) are dropped without touching the dead view,
    // so a new view at the same address is watched.
    let live = OBS.with(|m| {
        let mut m = m.borrow_mut();
        m.retain(|_, e| e.view.load().is_some());
        m.contains_key(&addr)
    });
    if live {
        return;
    }
    let this = mtm.alloc::<Observer>().set_ivars((app.clone(), id));
    // SAFETY: NSObject's init on a freshly allocated object.
    let obs: Retained<Observer> = unsafe { msg_send![super(this), init] };
    let key = NSString::from_str(KEY);
    let view = view.cast::<AnyObject>();
    // SAFETY: main thread; `view` is a live WKWebView (the caller got it from `with_webview`). Options
    // 3 is New | Initial (Initial reports the current answer at once, so a rebuilt view never leaves a stale speaker). The catch keeps an Objective-C exception from reaching Rust.
    let ok = unsafe {
        objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
            let () = msg_send![&*view, addObserver: &*obs, forKeyPath: &*key, options: 3usize, context: std::ptr::null_mut::<c_void>()];
        }))
    };
    // SAFETY: `view` is a live object (above); retain gives a strong handle only to build the weak one.
    let weak = unsafe { Retained::retain(view) }.map(|v| objc2::rc::Weak::new(&*v));
    if let (Ok(()), Some(view)) = (ok, weak) {
        OBS.with(|m| m.borrow_mut().insert(addr, Entry { obs, view }));
    }
}

/// Stop watching a view that is about to close. Safe to call for a view that was never watched. Main thread.
pub fn detach(view: *mut c_void) {
    let Some(Entry { obs, .. }) = OBS.with(|m| m.borrow_mut().remove(&(view as usize))) else { return };
    let key = NSString::from_str(KEY);
    let view = view.cast::<AnyObject>();
    // SAFETY: the observer was added to this view with this key and not removed since.
    let _ = unsafe {
        objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
            let () = msg_send![&*view, removeObserver: &*obs, forKeyPath: &*key];
        }))
    };
}

/// Quit and profile switch (RunEvent::Exit, main thread): take every observer off its view before the
/// views are torn down. A view whose weak handle is already dead is skipped (nothing left to detach from).
pub fn detach_all() {
    let all: Vec<Entry> = OBS.with(|m| m.borrow_mut().drain().map(|(_, e)| e).collect());
    let key = NSString::from_str(KEY);
    for e in all {
        let Some(view) = e.view.load() else { continue };
        // SAFETY: the observer was added to this view with this key and not removed since.
        let _ = unsafe {
            objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
                let () = msg_send![&*view, removeObserver: &*e.obs, forKeyPath: &*key];
            }))
        };
    }
}

#[cfg(feature = "selftest")]
/// How many views have an observer now (selftest: it must go back to 0 when the tabs close).
pub fn watched() -> usize {
    OBS.with(|m| m.borrow().len())
}

/// Mute or unmute the whole page. False if WebKit has no such call. Main thread.
pub fn set_muted(view: *mut c_void, on: bool) -> bool {
    if !supported() || view.is_null() {
        return false;
    }
    // SAFETY: `supported()` checked the selector and its types; the argument is the mask (1 = audio muted).
    unsafe {
        let () = msg_send![view.cast::<AnyObject>(), _setPageMuted: usize::from(on)];
    }
    true
}

/// What WebKit says now: is the page muted? (Selftest.) Main thread.
#[cfg(feature = "selftest")]
pub fn is_muted(view: *mut c_void) -> bool {
    if !supported() || view.is_null() {
        return false;
    }
    // SAFETY: `supported()` checked the selector and its types.
    let m: usize = unsafe { msg_send![view.cast::<AnyObject>(), _mediaMutedState] };
    m & 1 != 0
}
