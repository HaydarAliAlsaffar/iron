// The address field's right-click menu: Cut, Copy, Paste, Select All and "Paste and Go".
// Native (a Tauri popup menu, like the key button's), so it floats over the page. The Paste and Go
// item id carries the menu's number, so a click queued from an older menu never runs.
// Paste and Go reads the clipboard text here in Rust and goes the way typing would (keywords too).
use crate::ipc_guard::Caller;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::AppHandle;

const PREFIX: &str = "pgo:";
static SEQ: AtomicU64 = AtomicU64::new(0);
/// The latest menu that has not been used: its number and the window (that build of it) it opened in.
/// Paste and Go goes there, never to whichever window is in front when the click is handled.
static LATEST: Mutex<Option<(u64, Caller)>> = Mutex::new(None);

fn set_latest(n: u64, c: Caller) {
    *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = Some((n, c));
}

/// A "pgo:<n>" item id.
pub fn claims(id: &str) -> bool {
    id.starts_with(PREFIX)
}

/// The latest menu's window, once, for that menu's number.
fn take(id: &str) -> Option<Caller> {
    let n = id.strip_prefix(PREFIX).and_then(|n| n.parse::<u64>().ok())?;
    let mut l = LATEST.lock().unwrap_or_else(|e| e.into_inner());
    if n == 0 || l.is_none_or(|(m, _)| m != n) {
        return None;
    }
    l.take().map(|(_, c)| c)
}

/// Selftest: act as if the menu was just opened (the real one is a native popup that waits for a click).
#[cfg(feature = "selftest")]
pub fn arm() -> u64 {
    let n = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    set_latest(n, Caller::from(1));
    n
}

/// Pop up the menu at (x, y) logical px in the main window.
#[cfg(target_os = "macos")]
pub fn popup(app: &AppHandle, c: crate::ipc_guard::Caller, x: f64, y: f64) -> Result<(), String> {
    use tauri::menu::{ContextMenu, Menu, MenuItem, PredefinedMenuItem};
    use tauri::LogicalPosition;
    if !x.is_finite() || !y.is_finite() {
        return Err("bad position".into());
    }
    // The calling chrome's own window, still the build it saw.
    let win = crate::ipc_guard::current(c).then(|| crate::wins::window(app, c.slot)).flatten().ok_or("no window")?;
    let size = win.inner_size().map_err(|e| e.to_string())?.to_logical::<f64>(win.scale_factor().map_err(|e| e.to_string())?);
    let n = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    set_latest(n, c);
    let e = |e: tauri::Error| e.to_string();
    let go = MenuItem::with_id(app, format!("{PREFIX}{n}"), "Paste and Go", true, None::<&str>).map_err(e)?;
    let sep = PredefinedMenuItem::separator(app).map_err(e)?;
    let menu = Menu::with_items(
        app,
        &[
            &PredefinedMenuItem::cut(app, None).map_err(e)?,
            &PredefinedMenuItem::copy(app, None).map_err(e)?,
            &PredefinedMenuItem::paste(app, None).map_err(e)?,
            &go,
            &sep,
            &PredefinedMenuItem::select_all(app, None).map_err(e)?,
        ],
    )
    .map_err(e)?;
    menu.popup_at(win, LogicalPosition::new(x.clamp(0.0, size.width), y.clamp(0.0, size.height))).map_err(e)
}

/// A menu item click. Only the latest menu's Paste and Go does anything, and only once.
pub fn run(app: &AppHandle, id: &str) -> Result<(), String> {
    let Some(c) = take(id) else { return Ok(()) };
    #[cfg(target_os = "macos")]
    if let Some(text) = clipboard_text() {
        return go(app, c, &text);
    }
    let _ = c;
    let _ = app;
    Ok(())
}

/// The clipboard's plain text, if any.
#[cfg(target_os = "macos")]
fn clipboard_text() -> Option<String> {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;
    let cls = AnyClass::get(c"NSPasteboard")?;
    // SAFETY: public NSPasteboard calls with live objects; nil results are None.
    unsafe {
        let pb: Option<Retained<AnyObject>> = msg_send![cls, generalPasteboard];
        let kind = NSString::from_str("public.utf8-plain-text");
        let s: Option<Retained<NSString>> = msg_send![&*pb?, stringForType: &*kind];
        s.map(|s| s.to_string())
    }
}

/// Clipboard text to one line: control characters become spaces, then trimmed. None if empty or too long.
fn clean(text: &str) -> Option<String> {
    let line: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let line = line.trim();
    (!line.is_empty() && line.len() <= crate::nav::MAX_INPUT).then(|| line.to_string())
}

/// Load `text` in the active tab of the menu's window (or a new tab there if none), the way typing it and
/// pressing Enter would. Nothing if that window closed (or a new one took its slot) since the menu opened.
#[cfg(target_os = "macos")]
fn go(app: &AppHandle, c: Caller, text: &str) -> Result<(), String> {
    let Some(text) = clean(text) else { return Ok(()) };
    if !crate::ipc_guard::current(c) {
        return Ok(());
    }
    crate::applinks::real_input();
    match crate::tabs::active_of(app, c) {
        Some(id) => match crate::applinks::typed(app, id, &text) {
            Some(r) => r,
            None => crate::tabs::navigate(app, id, crate::keywords::parse(app, &text)?),
        },
        None => crate::tabs::open_in(app, crate::keywords::parse(app, &text)?, c).map(|_| ()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_clean_text() {
        assert!(claims("pgo:3") && !claims("pw:3:fill"));
        let w2 = Caller { slot: 2, gen: 9 };
        set_latest(5, w2);
        assert!(take("pgo:4").is_none(), "an older menu");
        assert!(take("pgo:x").is_none() && take("pgo:0").is_none() && take("pgo:").is_none());
        // The menu's own window comes back, whatever window is in front now.
        assert_eq!(take("pgo:5"), Some(w2));
        assert!(take("pgo:5").is_none(), "only once");
        // Control: a newer menu in window 1 replaces it, and its number gives window 1.
        set_latest(6, w2);
        set_latest(7, Caller { slot: 1, gen: 3 });
        assert!(take("pgo:6").is_none());
        assert_eq!(take("pgo:7"), Some(Caller { slot: 1, gen: 3 }));
        assert_eq!(clean(" a\nb\u{7}c ").as_deref(), Some("a b c"));
        assert_eq!(clean("  \n "), None);
        assert_eq!(clean(&"a".repeat(5000)), None);
    }
}
