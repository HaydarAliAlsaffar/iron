// Trackpad pinch (E13). A pinch over a page changes the zoom through the same steps and the same
// per-site store as Cmd+plus and Cmd+minus (tabs::zoom_in, zoom_out, sitezoom.rs). It is NOT WebKit's
// magnification (`allowsMagnification` stays off): that would scale the page without the zoom store
// knowing, and the Zoom pill and the site's saved level would disagree.
//
// WebKit's own pinch handling is NOT replaced: Iron hooks the private "gesture was not handled by the page"
// callback (see `SELECTORS`), so maps, Figma and PDF viewers keep their own pinch. Like mac/pagemenu.rs, the
// override is added at run time to wry's view class (once, from `pagemenu::ensure_hook`). It runs only while
// fingers are pinching, so it costs nothing at rest. Settings > Pinch to zoom pages turns it off. Each STEP of pinch amount is one zoom step; the leftover carries on inside one
// gesture and is dropped when the next gesture begins. Smart magnify (two-finger double tap) is not
// handled: it would have to fight the zoom store too.
use objc2::msg_send;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use tauri::AppHandle;

const MARKER: &str = "pinch-off";
static ON: AtomicBool = AtomicBool::new(true);

/// Settings > Pinch to zoom pages. On unless a marker file says off (a choice that cannot be read leaves it on).
pub fn is_on() -> bool {
    ON.load(Ordering::SeqCst)
}

/// Read the saved choice at start.
pub fn start(dir: &std::path::Path) {
    ON.store(!dir.join(MARKER).is_file(), Ordering::SeqCst);
}

/// Settings box. The marker is written (or removed) first; the switch follows only if that worked.
pub fn set(app: &AppHandle, on: bool) -> Result<(), String> {
    use tauri::Manager;
    let marker = app.state::<crate::db::DataDir>().0.join(MARKER);
    if on {
        if marker.exists() {
            std::fs::remove_file(&marker).map_err(|e| e.to_string())?;
        }
    } else {
        std::fs::write(&marker, b"off").map_err(|e| e.to_string())?;
    }
    ON.store(on, Ordering::SeqCst);
    Ok(())
}

/// Pinch amount (NSEvent.magnification, 1.0 is the hand span doubling) that makes one zoom step.
const STEP: f64 = 0.2;
/// At most this many steps from one event, so a glitchy huge value cannot run through every level.
const MAX_STEPS: i32 = 3;

static LEFT: Mutex<f64> = Mutex::new(0.0);

/// Add `delta` to the pool `left`; return the whole steps that came out (positive zooms in) and keep the rest.
fn take_steps(left: &mut f64, delta: f64) -> i32 {
    if !delta.is_finite() {
        return 0;
    }
    *left = (*left + delta).clamp(-1.0, 1.0);
    let n = ((*left / STEP + 1e-9_f64.copysign(*left)).trunc() as i32).clamp(-MAX_STEPS, MAX_STEPS);
    *left -= f64::from(n) * STEP;
    n
}

/// A pinch of `delta` over tab `tab` (`began`: the gesture just started). Zooms only the tab being shown.
/// Returns the steps taken. Main thread.
pub fn feed(app: &AppHandle, tab: u32, delta: f64, began: bool) -> i32 {
    if !is_on() || crate::tabs::active_id(app) != Some(tab) {
        return 0;
    }
    let n = {
        let mut left = LEFT.lock().unwrap_or_else(|e| e.into_inner());
        if began {
            *left = 0.0;
        }
        take_steps(&mut left, delta)
    };
    for _ in 0..n.abs() {
        let _ = if n > 0 { crate::tabs::zoom_in(app, tab) } else { crate::tabs::zoom_out(app, tab) };
    }
    n
}

/// WebKit calls one of these on the view when a gesture reached the page and the page did NOT handle it (a map, a
/// canvas, a PDF viewer that uses the pinch itself never gets here). They are private selectors, so each is probed
/// with `responds_to` first; whichever the class has gets Iron's override, which calls WebKit's own method first.
/// `magnifyWithEvent:` is left alone. If a macOS update removes both, nothing is added and a pinch does what WebKit
/// does (nothing, since magnification is off).
const SELECTORS: [&str; 2] = ["_gestureEventWasNotHandledByWebCore:", "_gestureEventWasNotHandledByWebCoreFromViewOnly:"];
const NS_EVENT_TYPE_MAGNIFY: usize = 30;

static ORIGINAL: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
/// The last event handled (address and timestamp bits), so WebKit calling both selectors for one event zooms once.
static LAST: Mutex<(usize, u64)> = Mutex::new((0, 0));

fn not_handled(slot: usize, this: *mut AnyObject, cmd: Sel, event: *mut AnyObject) {
    type Orig = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
    let orig = ORIGINAL[slot].load(Ordering::SeqCst);
    if orig != 0 {
        // SAFETY: the address of the superclass's implementation of this very selector (void, self, _cmd, NSEvent *).
        let orig: Orig = unsafe { std::mem::transmute(orig) };
        orig(this, cmd, event);
    }
    let (view, event) = (this as usize, event as usize);
    // Never unwind into AppKit.
    let _ = std::panic::catch_unwind(|| {
        let (Some(app), Some(ev)) = (crate::mac::pagemenu::app(), unsafe { (event as *const AnyObject).as_ref() }) else { return };
        // SAFETY: NSEvent's public getters on the live event AppKit gave us.
        let ty: usize = unsafe { msg_send![ev, type] };
        if ty != NS_EVENT_TYPE_MAGNIFY {
            return;
        }
        let (delta, phase, at): (f64, usize, f64) = unsafe { (msg_send![ev, magnification], msg_send![ev, phase], msg_send![ev, timestamp]) };
        {
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if *last == (event, at.to_bits()) {
                return;
            }
            *last = (event, at.to_bits());
        }
        let Some(tab) = crate::tabs::menu_tab(app, view) else { return };
        feed(app, tab, delta, phase & 1 != 0); // NSEventPhaseBegan
    });
}
extern "C-unwind" fn not_handled_0(this: *mut AnyObject, cmd: Sel, event: *mut AnyObject) {
    not_handled(0, this, cmd, event)
}
extern "C-unwind" fn not_handled_1(this: *mut AnyObject, cmd: Sel, event: *mut AnyObject) {
    not_handled(1, this, cmd, event)
}

/// Put the overrides on wry's view class (it comes from `pagemenu::ensure_hook`). Returns how many were added.
pub fn add_method(cls: &AnyClass) -> usize {
    let imps: [extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject); 2] = [not_handled_0, not_handled_1];
    let mut added = 0;
    for (slot, name) in SELECTORS.iter().enumerate() {
        let sel = Sel::register(&std::ffi::CString::new(*name).expect("no nul"));
        let Some(sup) = cls.superclass() else { continue };
        let Some(orig) = sup.instance_method(sel) else { continue };
        ORIGINAL[slot].store(orig.implementation() as usize, Ordering::SeqCst);
        let imp: Imp = unsafe { std::mem::transmute(imps[slot]) };
        // SAFETY: "v@:@" is void (self, _cmd, NSEvent *). class_addMethod says NO when the class has the method itself.
        if unsafe { objc2::ffi::class_addMethod(cls as *const AnyClass as *mut AnyClass, sel, imp, c"v@:@".as_ptr()).as_bool() } {
            added += 1;
        }
    }
    added
}

/// Selftest: the selectors the view's class answers with Iron's method.
#[cfg(feature = "selftest")]
pub fn installed(view: *mut AnyObject) -> Vec<&'static str> {
    // SAFETY: a live view wry built, asked on the main thread.
    let Some(v) = (unsafe { view.as_ref() }) else { return vec![] };
    let ours = [not_handled_0 as *const () as usize, not_handled_1 as *const () as usize];
    SELECTORS.iter().enumerate().filter(|(i, n)| {
        let sel = Sel::register(&std::ffi::CString::new(**n).expect("no nul"));
        v.class().instance_method(sel).is_some_and(|m| m.implementation() as usize == ours[*i])
    }).map(|(_, n)| *n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_come_out_whole_and_the_rest_stays() {
        let mut left = 0.0;
        assert_eq!(take_steps(&mut left, 0.15), 0);
        assert_eq!(take_steps(&mut left, 0.15), 1);
        assert!((left - 0.1).abs() < 1e-9);
        assert_eq!(take_steps(&mut left, -0.7), -3);
        assert_eq!(take_steps(&mut left, f64::NAN), 0);
        assert_eq!(take_steps(&mut left, f64::INFINITY), 0);
        let mut big = 0.0;
        assert_eq!(take_steps(&mut big, 50.0), MAX_STEPS);
    }
}
