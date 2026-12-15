// The agent's clicks and typing on Windows (the side of mac/input.rs), through WebView2's DevTools
// input calls (Input.dispatchMouseEvent, Input.dispatchKeyEvent, Input.insertText). The page gets
// trusted events, as from a real mouse and keyboard, but nothing moves Ali's own pointer. Points are
// CSS pixels from the top left of the page's viewport. The calls go out in order on the view's own
// thread (main thread). Same function names as mac/input.rs, so agent_tools.rs uses either.
use crate::winview::PageView;
use serde_json::json;

/// No gap above the page in WebView2: the view is the viewport. None if the page has no size.
pub fn gap(_: &PageView, vw: f64, vh: f64) -> Option<f64> {
    (vw >= 1.0 && vh >= 1.0).then_some(0.0)
}

/// Modifier keys from agent_tools.rs's bits (shift 1, control 2, option 4, command 8) to DevTools
/// bits (Alt 1, Ctrl 2, Meta 4, Shift 8). Command means Ctrl on Windows.
pub fn flags(mods: u8) -> u8 {
    let mut f = 0;
    if mods & 1 != 0 {
        f |= 8;
    }
    if mods & (2 | 8) != 0 {
        f |= 2;
    }
    if mods & 4 != 0 {
        f |= 1;
    }
    f
}

fn inside(x: f64, y: f64, vw: f64) -> Result<(), &'static str> {
    if x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0 && vw >= 1.0 && x <= vw {
        Ok(())
    } else {
        Err("the point is outside the page")
    }
}

fn mouse(v: &PageView, ty: &str, x: f64, y: f64, button: &str, buttons: u8, count: isize, mods: u8) {
    v.send("Input.dispatchMouseEvent", json!({"type": ty, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": count, "modifiers": flags(mods)}));
}

/// A left click (press and release) at page point (x, y), the `count`th of a double or triple click.
pub fn click_n(v: &PageView, x: f64, y: f64, vw: f64, _top: f64, count: isize, mods: u8) -> Result<(), &'static str> {
    inside(x, y, vw)?;
    mouse(v, "mouseMoved", x, y, "none", 0, 0, mods);
    mouse(v, "mousePressed", x, y, "left", 1, count, mods);
    mouse(v, "mouseReleased", x, y, "left", 0, count, mods);
    Ok(())
}

/// The pointer moves onto page point (x, y), no button pressed.
pub fn hover(v: &PageView, x: f64, y: f64, vw: f64, _top: f64) -> Result<(), &'static str> {
    inside(x, y, vw)?;
    mouse(v, "mouseMoved", x, y, "none", 0, 0, 0);
    Ok(())
}

/// Press at `from`, move with the button down in 10 steps, release at `to`.
pub fn drag(v: &PageView, from: (f64, f64), to: (f64, f64), vw: f64, _top: f64) -> Result<(), &'static str> {
    inside(from.0, from.1, vw)?;
    inside(to.0, to.1, vw)?;
    mouse(v, "mouseMoved", from.0, from.1, "none", 0, 0, 0);
    mouse(v, "mousePressed", from.0, from.1, "left", 1, 1, 0);
    for i in 1..=10 {
        let k = f64::from(i) / 10.0;
        mouse(v, "mouseMoved", from.0 + (to.0 - from.0) * k, from.1 + (to.1 - from.1) * k, "left", 1, 0, 0);
    }
    mouse(v, "mouseReleased", to.0, to.1, "left", 0, 1, 0);
    Ok(())
}

/// One key press and release. `key` and `code` are DOM names, `vk` the Windows virtual key, `text`
/// what the key types (empty for none), `mods` agent_tools.rs's bits.
pub fn press(v: &PageView, key: &str, code: &str, vk: u16, text: &str, mods: u8) -> Result<(), &'static str> {
    let m = flags(mods);
    // Text is typed only without Ctrl or Alt (as a real keyboard).
    let typed = if m & 3 == 0 { text } else { "" };
    let down = if typed.is_empty() { "rawKeyDown" } else { "keyDown" };
    v.send("Input.dispatchKeyEvent", json!({"type": down, "key": key, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk, "text": typed, "unmodifiedText": typed, "modifiers": m}));
    v.send("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk, "modifiers": m}));
    Ok(())
}

/// Select everything in the focused field or page (Ctrl+A, with Chromium's selectAll command,
/// because a made-up key event runs no editing command by itself).
pub fn select_all(v: &PageView) -> Result<(), &'static str> {
    v.send("Input.dispatchKeyEvent", json!({"type": "rawKeyDown", "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65, "modifiers": 2, "commands": ["selectAll"]}));
    v.send("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65, "modifiers": 2}));
    Ok(())
}

/// Return (the Enter key).
pub fn enter(v: &PageView) -> Result<(), &'static str> {
    press(v, "Enter", "Enter", 13, "\r", 0)
}

/// Type `text` at the page's cursor (the focused field), as an input method would: trusted input
/// events, so Arabic and emoji go in as they are.
pub fn insert_text(v: &PageView, text: &str) -> Result<(), &'static str> {
    v.send("Input.insertText", json!({"text": text}));
    Ok(())
}
