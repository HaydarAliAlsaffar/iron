// The address field's right-click menu: Cut, Copy, Paste, Select All and "Paste and Go".
// Native (a Tauri popup menu, like the key button's), so it floats over the page. The Paste and Go
// item id carries the menu's number, so a click queued from an older menu never runs.
// Paste and Go reads the clipboard text here in Rust and goes the way typing would (keywords too).
use std::sync::atomic::{AtomicU64, Ordering};
use tauri::AppHandle;

const PREFIX: &str = "pgo:";
static SEQ: AtomicU64 = AtomicU64::new(0);
/// The number of the latest menu that has not been used. 0 = none.
static LATEST: AtomicU64 = AtomicU64::new(0);

/// A "pgo:<n>" item id.
pub fn claims(id: &str) -> bool {
    id.starts_with(PREFIX)
}

/// True once, for the latest menu's number.
fn take(id: &str) -> bool {
    let Some(n) = id.strip_prefix(PREFIX).and_then(|n| n.parse::<u64>().ok()) else { return false };
    n != 0 && LATEST.compare_exchange(n, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok()
}

/// Selftest: act as if the menu was just opened (the real one is a native popup that waits for a click).
#[cfg(feature = "selftest")]
pub fn arm() -> u64 {
    let n = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    LATEST.store(n, Ordering::SeqCst);
    n
}

/// Pop up the menu at (x, y) logical px in the main window.
#[cfg(target_os = "macos")]
pub fn popup(app: &AppHandle, x: f64, y: f64) -> Result<(), String> {
    use tauri::menu::{ContextMenu, Menu, MenuItem, PredefinedMenuItem};
    use tauri::{LogicalPosition, Manager};
    if !x.is_finite() || !y.is_finite() {
        return Err("bad position".into());
    }
    let win = app.get_window("main").ok_or("no window")?;
    let size = win.inner_size().map_err(|e| e.to_string())?.to_logical::<f64>(win.scale_factor().map_err(|e| e.to_string())?);
    let n = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    LATEST.store(n, Ordering::SeqCst);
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
    if !take(id) {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if let Some(text) = clipboard_text() {
        return go(app, &text);
    }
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

/// Load `text` in the active tab (or a new tab if none), the way typing it and pressing Enter would.
#[cfg(target_os = "macos")]
fn go(app: &AppHandle, text: &str) -> Result<(), String> {
    let Some(text) = clean(text) else { return Ok(()) };
    crate::applinks::real_input();
    match crate::tabs::snapshot(app).active {
        Some(id) => match crate::applinks::typed(app, id, &text) {
            Some(r) => r,
            None => crate::tabs::navigate(app, id, crate::keywords::parse(app, &text)?),
        },
        None => crate::tabs::open(app, crate::keywords::parse(app, &text)?).map(|_| ()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_clean_text() {
        assert!(claims("pgo:3") && !claims("pw:3:fill"));
        LATEST.store(5, Ordering::SeqCst);
        assert!(!take("pgo:4"), "an older menu");
        assert!(!take("pgo:x") && !take("pgo:0") && !take("pgo:"));
        assert!(take("pgo:5"));
        assert!(!take("pgo:5"), "only once");
        assert_eq!(clean(" a\nb\u{7}c ").as_deref(), Some("a b c"));
        assert_eq!(clean("  \n "), None);
        assert_eq!(clean(&"a".repeat(5000)), None);
    }
}
