// All the Objective-C (unsafe) code of spike 10. Main thread only, unless a function says otherwise.
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{NSBitmapImageRep, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSImage};
use objc2_foundation::{NSObjectNSKeyValueCoding, NSArray, NSDate, NSDictionary, NSError, NSHTTPCookie, NSObject, NSObjectProtocol, NSPoint, NSProcessInfo, NSString, NSURL};
use objc2_web_kit::{
    WKContentRuleList, WKContentRuleListStore, WKContentWorld, WKInactiveSchedulingPolicy, WKScriptMessage, WKScriptMessageHandler, WKSnapshotConfiguration, WKUserContentController, WKUserScript,
    WKUserScriptInjectionTime, WKWebView, WKWebViewConfiguration, WKWebsiteDataStore,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Mutex;
use tauri::AppHandle;

/// "label|body|isMainFrame" of every message the bridge handler got.
pub static BRIDGE: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Mouse-up and key-down events the monitor saw, and how many were not made by us (tagged by timestamp).
pub static GESTURES: AtomicUsize = AtomicUsize::new(0);
pub static UNTAGGED: AtomicUsize = AtomicUsize::new(0);
static OURS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
pub static COMPILED: AtomicUsize = AtomicUsize::new(0);
pub static COMPILE_ERRORS: Mutex<Vec<String>> = Mutex::new(Vec::new());

thread_local! {
    static LISTS: RefCell<HashMap<&'static str, Retained<WKContentRuleList>>> = RefCell::new(HashMap::new());
    static RSTORE: RefCell<Option<Retained<WKContentRuleListStore>>> = const { RefCell::new(None) };
    static WORLD: RefCell<Option<Retained<WKContentWorld>>> = const { RefCell::new(None) };
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

/// A WebKit object that may be held on any thread but is only ever released on the main thread (like Iron's TabConfig).
pub struct Own<T: Message + 'static>(Option<Retained<T>>, AppHandle);

// SAFETY: the object is only messaged on the main thread (callers go through run_on_main_thread) and
// is released there (Drop). Cloning the Retained off-thread is an atomic retain.
unsafe impl<T: Message + 'static> Send for Own<T> {}
unsafe impl<T: Message + 'static> Sync for Own<T> {}

impl<T: Message + 'static> Own<T> {
    pub fn new(app: &AppHandle, o: Retained<T>) -> Self {
        Own(Some(o), app.clone())
    }
    pub fn get(&self) -> &Retained<T> {
        self.0.as_ref().expect("taken in Drop")
    }
}

impl<T: Message + 'static> Drop for Own<T> {
    fn drop(&mut self) {
        let Some(o) = self.0.take() else { return };
        if MainThreadMarker::new().is_some() {
            return;
        }
        struct Hand<T: Message>(Retained<T>);
        // SAFETY: only travels to the main thread to be dropped there.
        unsafe impl<T: Message> Send for Hand<T> {}
        let h = Hand(o);
        let _ = self.1.run_on_main_thread(move || drop(h));
    }
}

pub type Store = WKWebsiteDataStore;
pub type Config = WKWebViewConfiguration;

pub fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().expect("main thread")
}

/// SAFETY (all callers): `ptr` is the WKWebView pointer Tauri hands a `with_webview` closure; we only borrow it.
pub fn view<'a>(ptr: *mut std::ffi::c_void) -> &'a WKWebView {
    unsafe { &*ptr.cast::<WKWebView>() }
}

pub fn non_persistent() -> Retained<Store> {
    // SAFETY: main thread.
    unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm()) }
}

pub fn default_store() -> Retained<Store> {
    // SAFETY: main thread.
    unsafe { WKWebsiteDataStore::defaultDataStore(mtm()) }
}

pub fn is_persistent(v: &WKWebView) -> bool {
    // SAFETY: main thread.
    unsafe { v.configuration().websiteDataStore().isPersistent() }
}

pub fn same_store(v: &WKWebView, s: &Store) -> bool {
    // SAFETY: main thread.
    unsafe { Retained::as_ptr(&v.configuration().websiteDataStore()) == s as *const Store }
}

pub fn policy_of(v: &WKWebView) -> isize {
    // SAFETY: main thread.
    unsafe { v.configuration().preferences().inactiveSchedulingPolicy().0 }
}

// ---- bridge (the private-world handler, like Iron's mac/channel.rs) ----

define_class!(
    // SAFETY: NSObject has no subclassing requirements; the ivar is a plain String.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "Spike10BridgeHandler"]
    #[ivars = String]
    struct Handler;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Handler {}

    // SAFETY: the name and signature are WKScriptMessageHandler's.
    unsafe impl WKScriptMessageHandler for Handler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _ucc: &WKUserContentController, msg: &WKScriptMessage) {
            // SAFETY: WebKit passes a live message on the main thread.
            let (body, main) = unsafe { (msg.body(), msg.frameInfo().isMainFrame()) };
            let s = body.downcast_ref::<NSString>().map(|s| s.to_string()).unwrap_or_default();
            BRIDGE.lock().unwrap().push(format!("{}|{}|{}", self.ivars(), s, main));
        }
    }
);

impl Handler {
    fn new(mtm: MainThreadMarker, label: String) -> Retained<Handler> {
        let this = mtm.alloc::<Handler>().set_ivars(label);
        // SAFETY: NSObject's init on a freshly allocated object with its ivars set.
        unsafe { msg_send![super(this), init] }
    }
}

/// The private world. One object for the life of the app (a released world loses its page state).
fn world(mtm: MainThreadMarker) -> Retained<WKContentWorld> {
    // SAFETY: main thread; a plain class method.
    WORLD.with(|w| w.borrow_mut().get_or_insert_with(|| unsafe { WKContentWorld::worldWithName(&ns("spike10-bridge"), mtm) }).clone())
}

/// Run `js` in the private world (main frame). `done` gets the string result.
pub fn eval_world(v: &WKWebView, js: &str, done: Sender<Result<String, String>>) {
    let block = RcBlock::new(move |res: *mut AnyObject, err: *mut NSError| {
        // SAFETY: WebKit passes a live result or null, and a live error or null, on the main thread.
        let r = unsafe {
            match Retained::retain(err) {
                Some(e) => Err(e.localizedDescription().to_string()),
                None => Ok(res.as_ref().and_then(|o| o.downcast_ref::<NSString>()).map(|s| s.to_string()).unwrap_or_default()),
            }
        };
        let _ = done.send(r);
    });
    // SAFETY: main thread; WebKit copies the block; a null frame is the main frame.
    unsafe { v.evaluateJavaScript_inFrame_inContentWorld_completionHandler(&ns(js), None, &world(mtm()), Some(&block)) };
}

// ---- rule lists ----

pub fn compile_list(id: &'static str, json: &str) {
    let dir = std::env::temp_dir().join(format!("spike10-rules-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    // SAFETY: main thread; a store at a path we own.
    let store = RSTORE
        .with(|s| s.borrow().clone())
        .unwrap_or_else(|| unsafe { WKContentRuleListStore::storeWithURL(Some(&NSURL::fileURLWithPath(&ns(&dir.to_string_lossy()))), mtm()) }.expect("rule list store"));
    let block = RcBlock::new(move |list: *mut WKContentRuleList, err: *mut NSError| {
        // SAFETY: WebKit passes either a live list or a live error (or null) on the main thread.
        unsafe {
            match Retained::retain(list) {
                Some(l) => LISTS.with(|c| {
                    c.borrow_mut().insert(id, l);
                }),
                None => COMPILE_ERRORS.lock().unwrap().push(Retained::retain(err).map(|e| format!("{e:?}")).unwrap_or_default()),
            }
        }
        COMPILED.fetch_add(1, Ordering::SeqCst);
    });
    // SAFETY: strings and block live for the call; WebKit copies the block.
    unsafe { store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(Some(&ns(id)), Some(&ns(json)), Some(&block)) };
    RSTORE.with(|s| *s.borrow_mut() = Some(store));
}

// ---- the config, built the way Iron's mac/blocker.rs new_config builds it ----

pub struct Opts {
    pub lists: Vec<&'static str>,
    /// A document-start user script (stands in for Iron's dark-mode script).
    pub script: bool,
    /// inactiveSchedulingPolicy = none (the hidden-page setting).
    pub none: bool,
    /// Approach 2 for check f: also turn off the private pageVisibilityBasedProcessSuppression switch (SPI, by key).
    pub spi: bool,
}

/// Iron's new_config: a fresh configuration, rule lists on its controller, a user script, the private-world
/// handler, plus (new in the plan) the data store and the scheduling policy.
pub fn new_config(label: &str, store: Option<&Store>, o: &Opts) -> Option<Retained<Config>> {
    let mtm = MainThreadMarker::new()?;
    // SAFETY: main thread; plain object creation and reads. The catch is a guard so an exception cannot unwind into Rust.
    unsafe {
        let config = WKWebViewConfiguration::new(mtm);
        let ucc = config.userContentController();
        LISTS.with(|l| {
            for id in &o.lists {
                if let Some(x) = l.borrow().get(id) {
                    ucc.addContentRuleList(x);
                }
            }
        });
        if o.script {
            let s = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(WKUserScript::alloc(mtm), &ns("window.__s10=1;"), WKUserScriptInjectionTime::AtDocumentStart, true);
            ucc.addUserScript(&s);
        }
        let handler = Handler::new(mtm, label.to_string());
        let added = objc2::exception::catch(std::panic::AssertUnwindSafe(|| ucc.addScriptMessageHandler_contentWorld_name(ProtocolObject::from_ref(&*handler), &world(mtm), &ns("s10"))));
        if added.is_err() {
            return None;
        }
        if let Some(st) = store {
            config.setWebsiteDataStore(st);
        }
        if o.none {
            config.preferences().setInactiveSchedulingPolicy(WKInactiveSchedulingPolicy::None);
        }
        if o.spi {
            let prefs = config.preferences();
            for key in ["pageVisibilityBasedProcessSuppressionEnabled", "_pageVisibilityBasedProcessSuppressionEnabled"] {
                let _ = objc2::exception::catch(std::panic::AssertUnwindSafe(|| prefs.setValue_forKey(Some(&objc2_foundation::NSNumber::numberWithBool(false)), &ns(key))));
            }
        }
        Some(config)
    }
}

// ---- cookies ----

#[derive(Clone, Debug)]
pub struct Ck {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub http_only: bool,
    pub secure: bool,
    /// "", "lax" or "strict".
    pub same_site: String,
    pub expires: Option<f64>,
}

fn ns_cookie(c: &Ck) -> Option<Retained<NSHTTPCookie>> {
    use objc2_foundation::{NSHTTPCookieDiscard, NSHTTPCookieDomain, NSHTTPCookieExpires, NSHTTPCookieName, NSHTTPCookiePath, NSHTTPCookieValue};
    let s = |v: &str| NSString::from_str(v);
    let (name, value, domain, path) = (s(&c.name), s(&c.value), s(&c.domain), s(&c.path));
    let yes = s("TRUE");
    // SAFETY: Foundation's own key constants.
    let mut keys: Vec<&NSString> = unsafe { vec![NSHTTPCookieName, NSHTTPCookieValue, NSHTTPCookieDomain, NSHTTPCookiePath] };
    let mut vals: Vec<&AnyObject> = vec![&name, &value, &domain, &path];
    let date = c.expires.map(NSDate::dateWithTimeIntervalSince1970);
    match &date {
        Some(d) => {
            keys.push(unsafe { NSHTTPCookieExpires });
            vals.push(d);
        }
        None => {
            keys.push(unsafe { NSHTTPCookieDiscard });
            vals.push(&yes);
        }
    }
    let http_only = s("HttpOnly");
    if c.http_only {
        keys.push(&http_only);
        vals.push(&yes);
    }
    if c.secure {
        keys.push(unsafe { objc2_foundation::NSHTTPCookieSecure });
        vals.push(&yes);
    }
    // SAFETY: Foundation's own constants.
    match c.same_site.as_str() {
        "lax" => unsafe {
            keys.push(objc2_foundation::NSHTTPCookieSameSitePolicy);
            vals.push(objc2_foundation::NSHTTPCookieSameSiteLax);
        },
        "strict" => unsafe {
            keys.push(objc2_foundation::NSHTTPCookieSameSitePolicy);
            vals.push(objc2_foundation::NSHTTPCookieSameSiteStrict);
        },
        _ => {}
    }
    let props = NSDictionary::<NSString, AnyObject>::from_slices(&keys, &vals);
    // SAFETY: documented property keys with NSString or NSDate values.
    unsafe { NSHTTPCookie::cookieWithProperties(&props) }
}

/// Set every cookie; `tx` gets the number that failed once ALL completion handlers have run.
pub fn set_cookies(store: &Store, cs: &[Ck], tx: Sender<usize>) {
    let made: Vec<_> = cs.iter().filter_map(ns_cookie).collect();
    let bad = cs.len() - made.len();
    if made.is_empty() {
        let _ = tx.send(bad);
        return;
    }
    let left = std::rc::Rc::new(std::cell::Cell::new(made.len()));
    // SAFETY: main thread; the store copies the cookie and calls back on the main thread.
    let jar = unsafe { store.httpCookieStore() };
    for k in &made {
        let (left, tx) = (left.clone(), tx.clone());
        let done = RcBlock::new(move || {
            left.set(left.get() - 1);
            if left.get() == 0 {
                let _ = tx.send(bad);
            }
        });
        unsafe { jar.setCookie_completionHandler(k, Some(&done)) };
    }
}

fn same_site(c: &NSHTTPCookie) -> String {
    // SAFETY: main thread; reads a property.
    match c.sameSitePolicy() {
        Some(p) => p.to_string().to_lowercase(),
        None => String::new(),
    }
}

pub fn list_cookies(store: &Store, tx: Sender<Vec<Ck>>) {
    let done = RcBlock::new(move |all: NonNull<NSArray<NSHTTPCookie>>| {
        // SAFETY: WebKit passes a valid array for the duration of the call.
        let all = unsafe { all.as_ref() };
        let v = all
            .iter()
            .map(|c| Ck { name: c.name().to_string(), value: c.value().to_string(), domain: c.domain().to_string(), path: c.path().to_string(), http_only: c.isHTTPOnly(), secure: c.isSecure(), same_site: same_site(&c), expires: c.expiresDate().map(|d| d.timeIntervalSince1970()) })
            .collect();
        let _ = tx.send(v);
    });
    // SAFETY: main thread.
    unsafe { store.httpCookieStore().getAllCookies(&done) };
}

/// Delete every cookie whose name starts with `prefix`; `tx` gets the count after the last delete finished.
pub fn delete_cookies(store: &Store, prefix: String, tx: Sender<usize>) {
    // SAFETY: main thread.
    let jar = unsafe { store.httpCookieStore() };
    let jar2 = jar.clone();
    let done = RcBlock::new(move |all: NonNull<NSArray<NSHTTPCookie>>| {
        // SAFETY: as in list_cookies.
        let all = unsafe { all.as_ref() };
        let mine: Vec<_> = all.iter().filter(|c| c.name().to_string().starts_with(&prefix)).collect();
        if mine.is_empty() {
            let _ = tx.send(0);
            return;
        }
        let n = mine.len();
        let left = std::rc::Rc::new(std::cell::Cell::new(n));
        for c in mine {
            let (left, tx) = (left.clone(), tx.clone());
            let d = RcBlock::new(move || {
                left.set(left.get() - 1);
                if left.get() == 0 {
                    let _ = tx.send(n);
                }
            });
            unsafe { jar2.deleteCookie_completionHandler(&c, Some(&d)) };
        }
    });
    unsafe { jar.getAllCookies(&done) };
}

// ---- native input (the approach of spike 09) ----

fn win_number(v: &WKWebView) -> Result<isize, String> {
    v.window().map(|w| w.windowNumber()).ok_or_else(|| "view has no window".to_string())
}

pub fn mouse(v: &WKWebView, x: f64, y: f64, down: bool) -> Result<(), String> {
    let wn = win_number(v)?;
    let ts = NSProcessInfo::processInfo().systemUptime();
    OURS.lock().unwrap().push(ts.to_bits());
    let p = v.convertPoint_toView(NSPoint::new(x, y), None);
    let ty = if down { NSEventType::LeftMouseDown } else { NSEventType::LeftMouseUp };
    let e = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(ty, p, NSEventModifierFlags::empty(), ts, wn, None, 0, 1, if down { 1.0 } else { 0.0 })
        .ok_or("could not build the mouse event")?;
    if down {
        v.mouseDown(&e);
    } else {
        v.mouseUp(&e);
    }
    Ok(())
}

pub fn key(v: &WKWebView, ch: &str, code: u16, down: bool) -> Result<(), String> {
    let wn = win_number(v)?;
    let ty = if down { NSEventType::KeyDown } else { NSEventType::KeyUp };
    let ts = NSProcessInfo::processInfo().systemUptime();
    OURS.lock().unwrap().push(ts.to_bits());
    let e = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(ty, NSPoint::new(0.0, 0.0), NSEventModifierFlags::empty(), ts, wn, None, &ns(ch), &ns(ch), false, code)
        .ok_or("could not build the key event")?;
    if down {
        v.keyDown(&e);
    } else {
        v.keyUp(&e);
    }
    Ok(())
}

// ---- snapshot ----

pub struct Snap {
    pub w: usize,
    pub h: usize,
    pub mean: f64,
    pub var: f64,
}

pub fn snapshot(v: &WKWebView, done: Sender<Result<Snap, String>>) {
    // SAFETY: main thread.
    let cfg = unsafe { WKSnapshotConfiguration::new(mtm()) };
    let block = RcBlock::new(move |img: *mut NSImage, err: *mut NSError| {
        // SAFETY: WebKit passes a live image or null, and a live error or null.
        let r = unsafe {
            match (img.as_ref(), Retained::retain(err)) {
                (None, e) => Err(format!("no image: {}", e.map(|e| e.localizedDescription().to_string()).unwrap_or_default())),
                (Some(i), _) => analyse(i),
            }
        };
        let _ = done.send(r);
    });
    // SAFETY: main thread; WebKit copies the block.
    unsafe { v.takeSnapshotWithConfiguration_completionHandler(Some(&cfg), &block) };
}

/// Mean and variance of the luminance (0 to 255) over every pixel.
fn analyse(img: &NSImage) -> Result<Snap, String> {
    let tiff = img.TIFFRepresentation().ok_or("no TIFF data")?;
    let rep = NSBitmapImageRep::initWithData(mtm().alloc::<NSBitmapImageRep>(), &tiff).ok_or("no bitmap rep")?;
    let (w, h, spp, bpr) = (rep.pixelsWide() as usize, rep.pixelsHigh() as usize, rep.samplesPerPixel() as usize, rep.bytesPerRow() as usize);
    let p = rep.bitmapData();
    if p.is_null() || spp < 3 || rep.bitsPerSample() != 8 {
        return Err(format!("odd bitmap: spp={spp} bps={} null={}", rep.bitsPerSample(), p.is_null()));
    }
    // SAFETY: the rep owns bpr * h bytes at `bitmapData`, alive while `rep` is.
    let px = unsafe { std::slice::from_raw_parts(p, bpr * h) };
    let (mut s, mut s2) = (0.0f64, 0.0f64);
    for y in 0..h {
        for x in 0..w {
            let o = y * bpr + x * spp;
            let l = 0.299 * px[o] as f64 + 0.587 * px[o + 1] as f64 + 0.114 * px[o + 2] as f64;
            s += l;
            s2 += l * l;
        }
    }
    let n = (w * h) as f64;
    Ok(Snap { w, h, mean: s / n, var: s2 / n - (s / n) * (s / n) })
}

/// Count real-looking gestures the way the app's monitor does (events through NSApplication.sendEvent). Call once.
pub fn watch_gestures() {
    let block = RcBlock::new(move |ev: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit passes a live event for the length of this call.
        let e = unsafe { ev.as_ref() };
        if matches!(e.r#type(), NSEventType::LeftMouseUp | NSEventType::OtherMouseUp | NSEventType::KeyDown) {
            GESTURES.fetch_add(1, Ordering::SeqCst);
            if !OURS.lock().unwrap().contains(&e.timestamp().to_bits()) {
                UNTAGGED.fetch_add(1, Ordering::SeqCst);
            }
        }
        ev.as_ptr()
    });
    let mask = NSEventMask::LeftMouseUp | NSEventMask::OtherMouseUp | NSEventMask::KeyDown;
    // SAFETY: the block returns the event it was given.
    if let Some(m) = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) } {
        std::mem::forget(m);
    }
}
