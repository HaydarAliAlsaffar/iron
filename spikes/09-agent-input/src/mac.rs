// All the Objective-C (unsafe) code of spike 09. Everything runs on the main thread: call it from a
// `with_webview` closure or `run_on_main_thread`.
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSBitmapImageRep, NSBitmapImageFileType, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSImage};
use objc2_foundation::{NSDictionary, NSError, NSPoint, NSProcessInfo, NSString, NSURL};
use objc2_web_kit::{WKContentRuleList, WKContentRuleListStore, WKContentWorld, WKSnapshotConfiguration, WKUserContentController, WKWebView};
use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Mutex;

/// Mouse-up and key-down events the app's local monitor (like mac.rs watch_gestures) has seen.
pub static GESTURES: AtomicUsize = AtomicUsize::new(0);
/// The same, but skipping events Rust made itself (tagged by timestamp): the proposed fix.
pub static UNTAGGED: AtomicUsize = AtomicUsize::new(0);
/// Timestamps (bits) of the events we synthesized, and a log of the types the monitor counted.
pub static OURS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
pub static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
pub static COMPILED: AtomicUsize = AtomicUsize::new(0);
pub static COMPILE_ERRORS: Mutex<Vec<String>> = Mutex::new(Vec::new());

thread_local! {
    static LIST: RefCell<Option<Retained<WKContentRuleList>>> = const { RefCell::new(None) };
    static WORLD: RefCell<Option<Retained<WKContentWorld>>> = const { RefCell::new(None) };
    static STORE: RefCell<Option<Retained<WKContentRuleListStore>>> = const { RefCell::new(None) };
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().expect("main thread")
}

/// SAFETY (all callers): `ptr` is the WKWebView pointer Tauri hands a `with_webview` closure; it
/// lives for that call and we only borrow it.
pub fn view<'a>(ptr: *mut c_void) -> &'a WKWebView {
    unsafe { &*ptr.cast::<WKWebView>() }
}

/// Count real-looking gestures the way the app's monitor does: it only sees events that go through
/// NSApplication.sendEvent. Call once.
pub fn watch_gestures() {
    let block = RcBlock::new(move |ev: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit passes a live event for the length of this call.
        let t = unsafe { ev.as_ref() }.r#type();
        if matches!(t, NSEventType::LeftMouseUp | NSEventType::OtherMouseUp | NSEventType::KeyDown) {
            GESTURES.fetch_add(1, Ordering::SeqCst);
            let ours = OURS.lock().unwrap().contains(&unsafe { ev.as_ref() }.timestamp().to_bits());
            SEEN.lock().unwrap().push(format!("{t:?}{}", if ours { " (ours)" } else { "" }));
            if !ours {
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

fn now() -> f64 {
    NSProcessInfo::processInfo().systemUptime()
}

/// What the window looks like to AppKit (for the report).
pub fn win_info(v: &WKWebView) -> String {
    match v.window() {
        None => "no window".into(),
        Some(w) => format!("windowNumber={} visible={} key={} viewHidden={}", w.windowNumber(), w.isVisible(), w.isKeyWindow(), v.isHidden()),
    }
}

fn win_number(v: &WKWebView) -> Result<isize, String> {
    v.window().map(|w| w.windowNumber()).ok_or_else(|| "view has no window".to_string())
}

/// A trusted-looking mouse button event at (x, y) in the view's own (top-left) coordinates, passed
/// straight to the WKWebView. `via_app` = through NSApplication.sendEvent instead (the control).
pub fn mouse(v: &WKWebView, x: f64, y: f64, down: bool, via_app: bool) -> Result<(), String> {
    let wn = win_number(v)?;
    let ts = now();
    if !via_app {
        OURS.lock().unwrap().push(ts.to_bits());
    }
    let p = v.convertPoint_toView(NSPoint::new(x, y), None);
    let ty = if down { NSEventType::LeftMouseDown } else { NSEventType::LeftMouseUp };
    // Plain event construction on the main thread; no graphics context is needed.
    let e = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(ty, p, NSEventModifierFlags::empty(), ts, wn, None, 0, 1, if down { 1.0 } else { 0.0 })
        .ok_or("could not build the mouse event")?;
    if via_app {
        NSApplication::sharedApplication(mtm()).sendEvent(&e);
    } else if down {
        v.mouseDown(&e);
    } else {
        v.mouseUp(&e);
    }
    Ok(())
}

/// A key press straight to the view. `ch` is the character, `code` the Mac virtual key code.
pub fn key(v: &WKWebView, ch: &str, code: u16, down: bool) -> Result<(), String> {
    let wn = win_number(v)?;
    let ty = if down { NSEventType::KeyDown } else { NSEventType::KeyUp };
    let ts = now();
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

/// Make the view the window's first responder (a variant to try if keys do not arrive).
pub fn focus_view(v: &WKWebView) -> bool {
    v.window().is_some_and(|w| w.makeFirstResponder(Some(v)))
}

/// Run `js` in the private world "spike09-bridge" (main frame). `done` gets the string result.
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
    // SAFETY: main thread; strings, world and block live for the call; WebKit copies the block. A null frame is the main frame.
    // The world object is kept for the life of the app: if it is released between calls, its page state goes with it.
    unsafe {
        let world = WORLD.with(|w| w.borrow_mut().get_or_insert_with(|| WKContentWorld::worldWithName(&ns("spike09-bridge"), mtm())).clone());
        v.evaluateJavaScript_inFrame_inContentWorld_completionHandler(&ns(js), None, &world, Some(&block));
    }
}

/// What a snapshot looked like.
pub struct Snap {
    pub w: usize,
    pub h: usize,
    pub red: usize,
    pub blue: usize,
    pub total: usize,
    pub jpeg_bytes: usize,
    pub jpeg_magic: bool,
}

/// Snapshot the view, count red and blue pixels, and make a JPEG (what the screenshot tool would send).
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
    let (mut red, mut blue) = (0, 0);
    for y in 0..h {
        for x in 0..w {
            let o = y * bpr + x * spp;
            let (r, g, b) = (px[o] as i32, px[o + 1] as i32, px[o + 2] as i32);
            if r > 170 && g < 60 && b < 70 {
                red += 1;
            } else if b > 150 && r < 40 && g < 110 {
                blue += 1;
            }
        }
    }
    // SAFETY: an empty property dictionary is valid for JPEG.
    let jpeg = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::JPEG, &NSDictionary::new()) }.map(|d| d.to_vec()).unwrap_or_default();
    Ok(Snap { w, h, red, blue, total: w * h, jpeg_bytes: jpeg.len(), jpeg_magic: jpeg.starts_with(&[0xFF, 0xD8, 0xFF]) })
}

/// Compile one rule list (result arrives later on the main thread, which needs the run loop).
pub fn compile_list(json: String) {
    let dir = std::env::temp_dir().join(format!("spike09-store-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    // SAFETY: main thread; a store at a path we own.
    let store = unsafe { WKContentRuleListStore::storeWithURL(Some(&NSURL::fileURLWithPath(&ns(&dir.to_string_lossy()))), mtm()) }.expect("rule list store");
    let block = RcBlock::new(move |list: *mut WKContentRuleList, err: *mut NSError| {
        // SAFETY: WebKit passes either a live list or a live error (or null) on the main thread.
        unsafe {
            match Retained::retain(list) {
                Some(l) => LIST.with(|c| *c.borrow_mut() = Some(l)),
                None => COMPILE_ERRORS.lock().unwrap().push(Retained::retain(err).map(|e| format!("{e:?}")).unwrap_or_default()),
            }
        }
        COMPILED.fetch_add(1, Ordering::SeqCst);
    });
    // SAFETY: strings and block live for the call; WebKit copies the block.
    unsafe { store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(Some(&ns("agent")), Some(&ns(&json)), Some(&block)) };
    STORE.with(|s| *s.borrow_mut() = Some(store));
}

/// Attach the compiled list to a tab's controller (`PlatformWebview::controller()`). False if not compiled.
pub fn attach_list(ucc: *mut c_void) -> bool {
    // SAFETY: Tauri hands us a live WKUserContentController owned by the WKWebView.
    let Some(ucc) = (unsafe { Retained::<WKUserContentController>::retain(ucc.cast()) }) else { return false };
    LIST.with(|l| match l.borrow().as_ref() {
        Some(list) => {
            // SAFETY: main thread.
            unsafe { ucc.addContentRuleList(list) };
            true
        }
        None => false,
    })
}
