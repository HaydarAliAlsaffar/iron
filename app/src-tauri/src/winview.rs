//! Windows: what Iron hooks into each tab's WebView2 (the Windows side of mac/blocker.rs and the
//! WebKit hooks). Main (UI) thread only: WebView2 calls back on the thread that made the view.
//!
//! - Network blocking: every request a tab makes passes `shield::win_blocks` (adblock-rust, the
//!   same lists as on the Mac). A blocked request gets an empty 403 and never leaves the PC. The
//!   top page itself is never blocked.
//! - Page scripts: the shield's hide rules and scriptlets for each site go in one dispatcher script
//!   per tab, added with AddScriptToExecuteOnDocumentCreated (all frames, before the page's own
//!   scripts). It is replaced whenever its table changes, like the Mac's user script.
//! - A crashed page process shows Iron's "This page stopped" (tabs::crashed).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

use tauri::{AppHandle, Manager};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{AddScriptToExecuteOnDocumentCreatedCompletedHandler, NavigationStartingEventHandler, ProcessFailedEventHandler, WebResourceRequestedEventHandler};
use windows::core::{Interface, HSTRING, PWSTR};

/// Most site entries one tab keeps (the oldest goes first), as on the Mac.
const MAX_HOSTS: usize = 64;

struct Tab {
    view: ICoreWebView2,
    /// "frame host|top host" -> the code that frame runs.
    map: BTreeMap<String, String>,
    /// The id WebView2 gave the current dispatcher script.
    script: Option<String>,
    /// Bumped at each rebuild, so a late completion of an older add removes its own script.
    gen: u64,
    /// The address the top frame is navigating to (NavigationStarting), so its own request is never blocked.
    pending: Option<String>,
}

thread_local! {
    static TABS: RefCell<HashMap<String, Tab>> = RefCell::new(HashMap::new());
}

fn take(p: PWSTR) -> String {
    webview2_com::take_pwstr(p)
}

/// adblock-rust's request type for a WebView2 resource context.
fn kind_of(c: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> &'static str {
    match c {
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT => "sub_frame",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET => "stylesheet",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => "image",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA => "media",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT => "font",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => "script",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH => "xmlhttprequest",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET => "websocket",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING => "ping",
        _ => "other",
    }
}

/// Hook a newly built tab's WebView2. Call on the main thread right after the tab is built.
pub fn attach(app: &AppHandle, label: &str) {
    keys(app, label);
    let Some(w) = app.get_webview(label) else { return };
    let (app, label) = (app.clone(), label.to_string());
    let _ = w.with_webview(move |pw| {
        let controller = pw.controller();
        // SAFETY: COM calls on the view's own thread (with_webview runs there).
        unsafe {
            let Ok(view) = controller.CoreWebView2() else { return };
            let Ok(env) = pw.environment().cast::<ICoreWebView2Environment>() else { return };
            hook(&app, &label, &view, env);
            TABS.with(|t| {
                t.borrow_mut().insert(label.clone(), Tab { view, map: BTreeMap::new(), script: None, gen: 0, pending: None });
            });
        }
    });
}

unsafe fn hook(app: &AppHandle, label: &str, view: &ICoreWebView2, env: ICoreWebView2Environment) {
    let mut token = Default::default();
    // Every request of every kind passes the shield.
    let _ = view.AddWebResourceRequestedFilter(&HSTRING::from("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL);
    let (a, l) = (app.clone(), label.to_string());
    let _ = view.add_WebResourceRequested(
        &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            let req = args.Request()?;
            let mut p = PWSTR::null();
            req.Uri(&mut p)?;
            let uri = take(p);
            if !(uri.starts_with("http://") || uri.starts_with("https://") || uri.starts_with("ws")) {
                return Ok(());
            }
            let mut ctx = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
            args.ResourceContext(&mut ctx)?;
            // The top frame's own navigation is never blocked.
            if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT && TABS.with(|t| t.borrow().get(&l).and_then(|t| t.pending.clone())).as_deref() == Some(uri.as_str()) {
                return Ok(());
            }
            if crate::shield::win_blocks(&a, &l, &uri, kind_of(ctx)) {
                let resp = env.CreateWebResourceResponse(None, 403, &HSTRING::from("Blocked"), &HSTRING::new())?;
                args.SetResponse(&resp)?;
            }
            Ok(())
        })),
        &mut token,
    );
    let l = label.to_string();
    let _ = view.add_NavigationStarting(
        &NavigationStartingEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let mut p = PWSTR::null();
                args.Uri(&mut p)?;
                let uri = take(p);
                TABS.with(|t| {
                    if let Some(t) = t.borrow_mut().get_mut(&l) {
                        t.pending = Some(uri);
                    }
                });
            }
            Ok(())
        })),
        &mut token,
    );
    let (a, l) = (app.clone(), label.to_string());
    let _ = view.add_ProcessFailed(
        &ProcessFailedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
            args.ProcessFailedKind(&mut kind)?;
            if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED {
                crate::tabs::crashed(&a, &l);
            }
            Ok(())
        })),
        &mut token,
    );
}

/// The dispatcher: the frame runs the entry for "its host|its top host" (the same script as the Mac's).
fn page_script(map: &BTreeMap<String, String>) -> String {
    let entries: Vec<String> = map.iter().map(|(k, body)| format!("{}:function(){{{body}\n}}", serde_json::to_string(k).unwrap_or_default())).collect();
    format!(
        "(function(){{var m={{{}}};var t=location.hostname;if(window!==window.top){{var a=location.ancestorOrigins;if(!a||!a.length)return;try{{t=new URL(a[a.length-1]).hostname}}catch(e){{return}}}}var f=m[location.hostname+\"|\"+t];if(f)f();}})();",
        entries.join(",")
    )
}

fn rebuild(label: &str, t: &mut Tab) {
    t.gen += 1;
    let gen = t.gen;
    // SAFETY: main thread; the view is alive while it is in TABS.
    unsafe {
        if let Some(old) = t.script.take() {
            let _ = t.view.RemoveScriptToExecuteOnDocumentCreated(&HSTRING::from(old));
        }
        if t.map.is_empty() {
            return;
        }
        let js = HSTRING::from(page_script(&t.map));
        let l = label.to_string();
        let view = t.view.clone();
        let _ = t.view.AddScriptToExecuteOnDocumentCreated(
            &js,
            &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |r, id| {
                if r.is_err() {
                    return Ok(());
                }
                let stale = TABS.with(|m| match m.borrow_mut().get_mut(&l) {
                    Some(t) if t.gen == gen => {
                        t.script = Some(id.clone());
                        false
                    }
                    _ => true,
                });
                if stale {
                    let _ = view.RemoveScriptToExecuteOnDocumentCreated(&HSTRING::from(id));
                }
                Ok(())
            })),
        );
    }
}

/// Add site entries to a tab's dispatcher (shield::on_navigation). Main thread.
pub fn add_entries(label: &str, items: Vec<(String, String)>) {
    TABS.with(|m| {
        let mut m = m.borrow_mut();
        let Some(t) = m.get_mut(label) else { return };
        let mut changed = false;
        for (key, body) in items {
            if t.map.get(&key) == Some(&body) {
                continue;
            }
            if t.map.len() >= MAX_HOSTS && !t.map.contains_key(&key) {
                t.map.pop_first();
            }
            t.map.insert(key, body);
            changed = true;
        }
        if changed {
            rebuild(label, t);
        }
    });
}

/// A new page committed (ContentLoading, which comes before the page's document scripts run): the
/// entries made for other top sites go. Entries for this top host stay, or the page that is loading
/// now would lose its own scripts.
pub fn committed(label: &str, top: Option<&str>) {
    TABS.with(|m| {
        if let Some(t) = m.borrow_mut().get_mut(label) {
            t.pending = None;
            let before = t.map.len();
            match top {
                Some(h) => {
                    let end = format!("|{h}");
                    t.map.retain(|k, _| k.ends_with(&end));
                }
                None => t.map.clear(),
            }
            if t.map.len() != before {
                rebuild(label, t);
            }
        }
    });
}

/// Every tab drops its entries (the lists or the site modes changed).
pub fn clear_all() {
    TABS.with(|m| {
        for (l, t) in m.borrow_mut().iter_mut() {
            if !t.map.is_empty() {
                t.map.clear();
                rebuild(l, t);
            }
        }
    });
}

/// The tab is gone.
pub fn forget(label: &str) {
    TABS.with(|m| {
        m.borrow_mut().remove(label);
    });
}

// ---- keyboard shortcuts ----
//
// Windows: a focused WebView2 takes every key press, so menu shortcuts never reach the window's
// menu. Each view (tabs and chromes) reports its key presses here first (AcceleratorKeyPressed);
// a press that is one of Iron's shortcuts runs that menu item and the page never sees it.

/// (ctrl, shift, alt, virtual key) for an accelerator like "CmdOrCtrl+Shift+R". None if unknown.
fn parse_accel(a: &str) -> Option<(bool, bool, bool, u32)> {
    let (mut ctrl, mut shift, mut alt, mut key) = (false, false, false, None);
    for part in a.split('+') {
        match part {
            "CmdOrCtrl" | "Ctrl" | "Cmd" | "Control" => ctrl = true,
            "Shift" => shift = true,
            "Alt" | "Option" => alt = true,
            k => key = vk_of(k),
        }
    }
    key.map(|k| (ctrl, shift, alt, k))
}

fn vk_of(k: &str) -> Option<u32> {
    let one = k.chars().next().filter(|_| k.chars().count() == 1);
    Some(match (k, one) {
        (_, Some(c)) if c.is_ascii_alphabetic() => c.to_ascii_uppercase() as u32,
        (_, Some(c)) if c.is_ascii_digit() => c as u32,
        ("[", _) => 0xDB,
        ("]", _) => 0xDD,
        ("=", _) | ("Plus", _) => 0xBB,
        ("-", _) => 0xBD,
        (".", _) => 0xBE,
        (",", _) => 0xBC,
        ("Left", _) => 0x25,
        ("Up", _) => 0x26,
        ("Right", _) => 0x27,
        ("Down", _) => 0x28,
        ("Tab", _) => 0x09,
        ("PageUp", _) => 0x21,
        ("PageDown", _) => 0x22,
        ("Backspace", _) => 0x08,
        ("Delete", _) => 0x2E,
        ("Home", _) => 0x24,
        ("Escape", _) => 0x1B,
        (f, _) if f.len() >= 2 && f.starts_with('F') => 0x6F + f[1..].parse::<u32>().ok().filter(|n| (1..=24).contains(n))?,
        _ => return None,
    })
}

/// Iron's shortcuts on Windows: the menu's own, then the usual Windows browser keys.
fn shortcut_table() -> &'static Vec<((bool, bool, bool, u32), &'static str)> {
    static T: std::sync::OnceLock<Vec<((bool, bool, bool, u32), &'static str)>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut v: Vec<((bool, bool, bool, u32), &'static str)> = vec![];
        // Windows browser keys first, so they win over a Mac key that means something else here.
        for (accel, id) in [
            ("F5", "reload"),
            ("Ctrl+F5", "reload_hard"),
            ("Shift+F5", "reload_hard"),
            ("Alt+Left", "back"),
            ("Alt+Right", "forward"),
            ("F6", "focus_address"),
            ("Alt+D", "focus_address"),
            ("Ctrl+F4", "close_tab"),
            ("Ctrl+H", "history"),
            ("Ctrl+J", "downloads"),
            ("Ctrl+Shift+Delete", "clear_data"),
            ("F3", "find_next"),
            ("Shift+F3", "find_prev"),
            ("Ctrl+Shift+B", crate::menu::BMBAR),
            ("Ctrl+,", "settings"),
        ] {
            if let Some(k) = parse_accel(accel) {
                v.push((k, id));
            }
        }
        for (id, _, accel, _) in crate::menu::SHORTCUTS {
            if let Some(k) = parse_accel(accel) {
                if !v.iter().any(|(x, _)| *x == k) {
                    v.push((k, id));
                }
            }
        }
        v
    })
}

fn down(vk: i32) -> bool {
    // SAFETY: a plain query of the key state for this thread's message queue.
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(vk) as u16 & 0x8000 != 0 }
}

/// Send the views' key presses through Iron's shortcut table. Any webview (a tab or a chrome).
pub fn keys(app: &AppHandle, label: &str) {
    let Some(w) = app.get_webview(label) else { return };
    let app = app.clone();
    let _ = w.with_webview(move |pw| {
        let controller = pw.controller();
        let mut token = Default::default();
        // SAFETY: COM calls on the view's own thread.
        unsafe {
            let _ = controller.add_AcceleratorKeyPressed(
                &webview2_com::AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut kind = COREWEBVIEW2_KEY_EVENT_KIND_KEY_UP;
                    args.KeyEventKind(&mut kind)?;
                    if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN {
                        return Ok(());
                    }
                    let mut vk = 0u32;
                    args.VirtualKey(&mut vk)?;
                    let now = (down(0x11), down(0x10), down(0x12), vk);
                    let Some((_, id)) = shortcut_table().iter().find(|(k, _)| *k == now) else { return Ok(()) };
                    args.SetHandled(true)?;
                    // Key repeat (a held key) runs it again, as a menu shortcut does.
                    crate::menu::on_event(&app, tauri::menu::MenuEvent { id: tauri::menu::MenuId::new(*id) });
                    Ok(())
                })),
                &mut token,
            );
        }
    });
}
