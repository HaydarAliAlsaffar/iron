// Claude's clicks and keys (Phase 3 step 5), as native AppKit events sent straight to one tab's
// WKWebView. Proven in spike 09: such events are `isTrusted` with user activation, even in a hidden
// tab or a window that was never shown.
//
// Rules:
// - The events go to the tab's own view (mouseDown/mouseUp, keyDown/keyUp, insertText), never
//   through NSWindow or NSApplication `sendEvent`, so hit testing can never route one to the chrome
//   or another tab.
// - Every event's timestamp is remembered (`is_ours`). The gesture monitor in mac.rs skips those, so
//   a key the page does not use, which WebKit hands back up to NSApplication, is never counted as
//   Ali's click or key press (downloads, popups, the confirm bar's Allow).
// - Main thread only (AppKit). Nothing here makes the view first responder: Ali's focus stays where
//   it is.
use objc2::rc::Retained;
use objc2::{msg_send, sel, MainThreadMarker};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
use objc2_foundation::{NSPoint, NSProcessInfo, NSString};
use objc2_web_kit::WKWebView;
use std::collections::VecDeque;
use std::sync::Mutex;

/// How many synthetic timestamps are remembered. WebKit hands an unused key back within moments.
const KEEP: usize = 256;
static OURS: Mutex<VecDeque<u64>> = Mutex::new(VecDeque::new());

fn tag(ts: f64) {
    let mut q = OURS.lock().unwrap_or_else(|e| e.into_inner());
    if q.len() >= KEEP {
        q.pop_front();
    }
    q.push_back(ts.to_bits());
}

/// Selftest only: mark a timestamp as Claude's (an event the selftest makes as if Claude made it).
#[cfg(feature = "selftest")]
pub fn test_tag(ts: f64) {
    tag(ts);
}

/// Did Iron make the event with this timestamp (its bits)? The gesture monitor asks.
pub fn is_ours(ts_bits: u64) -> bool {
    OURS.lock().unwrap_or_else(|e| e.into_inner()).contains(&ts_bits)
}

fn now() -> f64 {
    NSProcessInfo::processInfo().systemUptime()
}

/// The gap above the page inside the view, in view points: a window that was never shown lays the
/// page out shorter than the view, with the missing height at the top (spike 09). `vw` and `vh` are
/// the page's innerWidth and innerHeight; the page zoom is the view's width over innerWidth.
/// While the view is being resized (the confirm bar comes or goes) the page still has its old size
/// for a moment, so this is only right when two looks agree (agent_tools.rs checks that).
pub fn gap(v: &WKWebView, vw: f64, vh: f64) -> Option<f64> {
    let b = v.bounds();
    if !(vw >= 1.0 && vh >= 1.0 && b.size.width >= 1.0 && b.size.height >= 1.0) {
        return None;
    }
    Some((b.size.height - vh * b.size.width / vw).max(0.0)).filter(|g| g.is_finite())
}

/// A point in the page (CSS pixels from the top left of the viewport) as a point in the window.
fn window_point(v: &WKWebView, x: f64, y: f64, vw: f64, top: f64) -> Option<NSPoint> {
    let b = v.bounds();
    if !(vw >= 1.0 && b.size.width >= 1.0 && b.size.height >= 1.0 && top.is_finite()) {
        return None;
    }
    let s = b.size.width / vw;
    let (px, py) = (x * s, top + y * s);
    if !(px.is_finite() && py.is_finite() && px >= 0.0 && py >= 0.0 && px <= b.size.width && py <= b.size.height) {
        return None;
    }
    let py = if v.isFlipped() { py } else { b.size.height - py };
    Some(v.convertPoint_toView(NSPoint::new(px, py), None))
}

fn window_number(v: &WKWebView) -> Option<isize> {
    v.window().map(|w| w.windowNumber())
}

/// A left click (press and release) at page point (x, y), with the page `top` points down in the
/// view (`gap`). Err if the point is not inside the view.
pub fn click(v: &WKWebView, x: f64, y: f64, vw: f64, top: f64) -> Result<(), &'static str> {
    MainThreadMarker::new().ok_or("not on the main thread")?;
    let p = window_point(v, x, y, vw, top).ok_or("the point is outside the page")?;
    let wn = window_number(v).ok_or("the tab has no window")?;
    for (ty, pressure) in [(NSEventType::LeftMouseDown, 1.0), (NSEventType::LeftMouseUp, 0.0)] {
        let ts = now();
        tag(ts);
        let e = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(ty, p, NSEventModifierFlags::empty(), ts, wn, None, 0, 1, pressure)
            .ok_or("could not make the mouse event")?;
        if ty == NSEventType::LeftMouseDown {
            v.mouseDown(&e);
        } else {
            v.mouseUp(&e);
        }
    }
    Ok(())
}

/// One key press and release: `ch` is the character, `code` the Mac virtual key code.
pub fn key(v: &WKWebView, ch: &str, code: u16) -> Result<(), &'static str> {
    MainThreadMarker::new().ok_or("not on the main thread")?;
    let wn = window_number(v).ok_or("the tab has no window")?;
    let s = NSString::from_str(ch);
    for down in [true, false] {
        let ts = now();
        tag(ts);
        let ty = if down { NSEventType::KeyDown } else { NSEventType::KeyUp };
        let e = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(ty, NSPoint::new(0.0, 0.0), NSEventModifierFlags::empty(), ts, wn, None, &s, &s, false, code)
            .ok_or("could not make the key event")?;
        if down {
            v.keyDown(&e);
        } else {
            v.keyUp(&e);
        }
    }
    Ok(())
}

/// Return (the Enter key, key code 36).
pub fn enter(v: &WKWebView) -> Result<(), &'static str> {
    key(v, "\r", 36)
}

/// Type `text` at the page's cursor (the focused field). WebKit's `insertText:` makes trusted input
/// events, the same path as the keyboard's text input, so Arabic and emoji go in as they are.
pub fn insert_text(v: &WKWebView, text: &str) -> Result<(), &'static str> {
    MainThreadMarker::new().ok_or("not on the main thread")?;
    // SAFETY: a plain question to the view about a selector.
    let can: bool = unsafe { msg_send![v, respondsToSelector: sel!(insertText:)] };
    if !can {
        return Err("the view does not take text");
    }
    let s: Retained<NSString> = NSString::from_str(text);
    // SAFETY: main thread; WKWebView implements NSResponder's insertText: with an NSString.
    let () = unsafe { msg_send![v, insertText: &*s] };
    Ok(())
}
