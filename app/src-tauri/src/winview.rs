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
    /// The window the page sits in (a real click or key press inside it is a gesture).
    host: isize,
    /// Commits seen (agent answers from an older page are dropped).
    commits: u64,
    /// The view's controller (shows a background tab for a moment for the agent's picture).
    controller: ICoreWebView2Controller,
    /// Iron's private script world on the current page (a DevTools context id). Cleared at each commit.
    world: Option<i64>,
    /// The Dark Pages script's id, and a count bumped at each change (as `script` and `gen`).
    dark: Option<String>,
    dark_gen: u64,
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
            let mut host = windows::Win32::Foundation::HWND::default();
            let _ = controller.ParentWindow(&mut host);
            TABS.with(|t| {
                t.borrow_mut().insert(label.clone(), Tab { view, map: BTreeMap::new(), script: None, gen: 0, pending: None, host: host.0 as isize, world: None, controller: controller.clone(), commits: 0, dark: None, dark_gen: 0 });
                if let Some(t) = t.borrow_mut().get_mut(&label) {
                    install_dark(&label, t);
                }
            });
            crate::winpw::attach(&label);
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
    let _ = view.add_NavigationCompleted(
        &webview2_com::NavigationCompletedEventHandler::create(Box::new(move |_, _| {
            set_loading(&l, false);
            Ok(())
        })),
        &mut token,
    );
    let l = label.to_string();
    let _ = view.add_NavigationStarting(
        &NavigationStartingEventHandler::create(Box::new(move |_, args| {
            set_loading(&l, true);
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
/// A mark on the document (one per entry) lets it run at most once per document, so `rebuild` can
/// also run it on the page that is already loading.
fn page_script(map: &BTreeMap<String, String>) -> String {
    let entries: Vec<String> = map.iter().map(|(k, body)| format!("{}:function(){{{body}\n}}", serde_json::to_string(k).unwrap_or_default())).collect();
    format!(
        "(function(){{var m={{{}}};var t=location.hostname;if(window!==window.top){{var a=location.ancestorOrigins;if(!a||!a.length)return;try{{t=new URL(a[a.length-1]).hostname}}catch(e){{return}}}}var k=location.hostname+\"|\"+t,f=m[k];if(!f)return;var s=Symbol.for('iron-shield'),d=document[s];if(!d){{d={{}};try{{Object.defineProperty(document,s,{{value:d}})}}catch(e){{return}}}}if(d[k])return;d[k]=1;f();}})();",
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
        let js_now = js.clone();
        let l = label.to_string();
        let view = t.view.clone();
        let _ = t.view.AddScriptToExecuteOnDocumentCreated(
            &js,
            &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |r, id| {
                if r.is_err() {
                    return Ok(());
                }
                let stale = TABS.with(|m| match m.try_borrow_mut().ok().as_mut().and_then(|m| m.get_mut(&l)) {
                    Some(t) if t.gen == gen => {
                        t.script = Some(id.clone());
                        false
                    }
                    _ => true,
                });
                if stale {
                    let _ = view.RemoveScriptToExecuteOnDocumentCreated(&HSTRING::from(id));
                } else {
                    // The add is only ready once this handler runs, so the page that started loading
                    // meanwhile (the first YouTube page after another site) did not get it. Run it
                    // there now; the per-document mark keeps a page from running an entry twice.
                    let _ = view.ExecuteScript(&js_now, None);
                }
                Ok(())
            })),
        );
    }
}

thread_local! {
    /// Dark Pages' script (dark.rs), None when off. Main thread.
    static DARK: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Dark Pages on or off for every tab (dark.rs `apply`), as on the Mac: top frame only, at document
/// start, so open pages change at their next load. Main thread.
pub fn set_dark(js: Option<String>) {
    // Top frame only, and once per document: a new tab's first page can start before the script is
    // registered, so `install_dark` also runs it once on that page (the mark stops a second run).
    DARK.with(|d| {
        *d.borrow_mut() = js.map(|j| {
            format!("(function(){{if(window!==window.top)return;var k=Symbol.for('iron-dark');if(document[k])return;Object.defineProperty(document,k,{{value:1}});\n{j}\n}})();")
        })
    });
    TABS.with(|m| {
        for (l, t) in m.borrow_mut().iter_mut() {
            install_dark(l, t);
        }
    });
}

fn install_dark(label: &str, t: &mut Tab) {
    t.dark_gen += 1;
    let gen = t.dark_gen;
    // SAFETY: main thread; the view is alive while it is in TABS.
    unsafe {
        if let Some(old) = t.dark.take() {
            let _ = t.view.RemoveScriptToExecuteOnDocumentCreated(&HSTRING::from(old));
        }
        let Some(js) = DARK.with(|d| d.borrow().clone()) else { return };
        let (l, view, first) = (label.to_string(), t.view.clone(), gen == 1);
        let _ = t.view.AddScriptToExecuteOnDocumentCreated(
            &HSTRING::from(js.clone()),
            &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |r, id| {
                if r.is_err() {
                    return Ok(());
                }
                let stale = TABS.with(|m| match m.try_borrow_mut().ok().as_mut().and_then(|m| m.get_mut(&l)) {
                    Some(t) if t.dark_gen == gen => {
                        t.dark = Some(id.clone());
                        false
                    }
                    _ => true,
                });
                if stale {
                    let _ = view.RemoveScriptToExecuteOnDocumentCreated(&HSTRING::from(id));
                } else if first {
                    // The tab's first page may have been made before the script was registered.
                    let _ = view.ExecuteScript(&HSTRING::from(js.as_str()), None);
                }
                Ok(())
            })),
        );
    }
}

/// Sleep Background Tabs on Windows: WebView2 suspends a hidden view's page (scripts and timers
/// stop, memory is trimmed) and wakes it by itself when the tab is shown again, with its page, scroll
/// and form state kept. Not a view that is shown, already asleep or playing sound. `done` gets true if
/// it went to sleep. Main thread.
pub fn try_suspend(label: &str, done: impl FnOnce(bool) + 'static) {
    let Some((view, controller)) = TABS.with(|m| m.borrow().get(label).map(|t| (t.view.clone(), t.controller.clone()))) else {
        return done(false);
    };
    // SAFETY: main thread COM calls on a live view.
    unsafe {
        let mut shown = windows::core::BOOL::default();
        if controller.IsVisible(&mut shown).is_err() || shown.as_bool() {
            return done(false);
        }
        let Ok(v3) = view.cast::<ICoreWebView2_3>() else { return done(false) };
        let mut asleep = windows::core::BOOL::default();
        if v3.IsSuspended(&mut asleep).is_err() || asleep.as_bool() {
            return done(false);
        }
        if let Ok(v8) = view.cast::<ICoreWebView2_8>() {
            let mut sound = windows::core::BOOL::default();
            if v8.IsDocumentPlayingAudio(&mut sound).is_err() || sound.as_bool() {
                return done(false);
            }
        }
        let done = std::cell::Cell::new(Some(done));
        let r = v3.TrySuspend(&webview2_com::TrySuspendCompletedHandler::create(Box::new(move |hr, ok| {
            if let Some(d) = done.take() {
                d(hr.is_ok() && ok);
            }
            Ok(())
        })));
        if let Err(e) = r {
            crate::crumbs::note("sleep", &format!("suspend refused: {e}"));
        }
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
            t.world = None;
            t.commits += 1;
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
    set_loading(label, false);
    if let Some(id) = label.strip_prefix("tab-").and_then(|n| n.parse::<u32>().ok()) {
        crate::winpw::forget(id);
    }
    crate::wincap::gone(label);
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

// ---- page actions (the Windows side of mac.rs's WKWebView calls) ----

/// Run `f` with the tab's WebView2 on the main thread.
pub fn core(w: &tauri::Webview, f: impl FnOnce(ICoreWebView2) + Send + 'static) -> Result<(), String> {
    w.with_webview(move |pw| {
        // SAFETY: COM call on the view's own thread.
        if let Ok(v) = unsafe { pw.controller().CoreWebView2() } {
            f(v);
        }
    })
    .map_err(|e| e.to_string())
}

/// Stop the load in flight.
pub fn stop(w: &tauri::Webview) {
    let _ = core(w, |v| unsafe {
        let _ = v.Stop();
    });
}

/// Back or forward in the tab's own history.
pub fn history(w: &tauri::Webview, forward: bool) -> Result<(), String> {
    core(w, move |v| unsafe {
        let _ = if forward { v.GoForward() } else { v.GoBack() };
    })
}

/// The browser's print dialog for the page.
pub fn print(w: &tauri::Webview) -> Result<(), String> {
    core(w, |v| unsafe {
        if let Ok(v16) = v.cast::<ICoreWebView2_16>() {
            let _ = v16.ShowPrintUI(COREWEBVIEW2_PRINT_DIALOG_KIND_BROWSER);
        }
    })
}

/// The full address the tab's view shows now (Source follows pushState, as WKWebView's URL does).
/// Main thread (None elsewhere, or for a tab not hooked).
pub fn view_url(label: &str) -> Option<String> {
    let view = TABS.with(|m| m.try_borrow().ok()?.get(label).map(|t| t.view.clone()))?;
    let mut p = PWSTR::null();
    // SAFETY: main thread; a plain property read on a live view.
    unsafe { view.Source(&mut p) }.ok()?;
    Some(take(p))
}

/// Tabs whose page is loading (NavigationStarting until NavigationCompleted), for tabs.rs's load watch.
static LOADING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Is the tab's page loading? None: not known (no such tab hooked).
pub fn loading(label: &str) -> Option<bool> {
    Some(LOADING.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|l| l == label))
}

fn set_loading(label: &str, on: bool) {
    let mut g = LOADING.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|l| l != label);
    if on {
        g.push(label.to_string());
    }
}

/// Find state per tab: (term, 1-based current match, total).
thread_local! {
    static FIND: RefCell<HashMap<String, (String, u32, u32)>> = RefCell::new(HashMap::new());
}

/// Find `text` in the page (WebView2's own find, its box hidden). Empty text ends the find. The
/// same text again moves to the next (or, `backwards`, the previous) match. `done(found, index, total)`.
pub fn find(w: &tauri::Webview, text: String, backwards: bool, done: impl FnOnce(bool, u32, u32) + Send + 'static) -> Result<(), String> {
    let label = w.label().to_string();
    core(w, move |v| unsafe {
        let f = match v.cast::<ICoreWebView2_28>().and_then(|v| v.Find()) {
            Ok(f) => f,
            // Older WebView2 runtimes have no Find API: find with a page script.
            Err(_) => return script_find(&v, label, text, backwards, done),
        };
        if text.is_empty() {
            let _ = f.Stop();
            FIND.with(|m| m.borrow_mut().remove(&label));
            done(false, 0, 0);
            return;
        }
        let again = FIND.with(|m| m.borrow().get(&label).filter(|s| s.0 == text && s.2 > 0).cloned());
        if let Some((t, i, n)) = again {
            let _ = if backwards { f.FindPrevious() } else { f.FindNext() };
            let i = if backwards { if i <= 1 { n } else { i - 1 } } else if i >= n { 1 } else { i + 1 };
            FIND.with(|m| m.borrow_mut().insert(label.clone(), (t, i, n)));
            done(true, i, n);
            return;
        }
        let Ok(env) = v.cast::<ICoreWebView2_2>().and_then(|v| v.Environment()).and_then(|e| e.cast::<ICoreWebView2Environment15>()) else {
            crate::crumbs::note("find", "no WebView2 environment 15");
            done(false, 0, 0);
            return;
        };
        let opts = match env.CreateFindOptions() {
            Ok(o) => o,
            Err(e) => {
                crate::crumbs::note("find", &format!("no find options: {e}"));
                done(false, 0, 0);
                return;
            }
        };
        let _ = opts.SetFindTerm(&HSTRING::from(text.as_str()));
        let _ = opts.SetSuppressDefaultFindDialog(true);
        let _ = opts.SetShouldHighlightAllMatches(true);
        let f2 = f.clone();
        let _ = f.Start(
            &opts,
            &webview2_com::FindStartCompletedHandler::create(Box::new(move |r| {
                if let Err(e) = &r {
                    crate::crumbs::note("find", &format!("start failed: {e}"));
                }
                let mut n = 0i32;
                let mut i = -1i32;
                let _ = f2.MatchCount(&mut n);
                let _ = f2.ActiveMatchIndex(&mut i);
                let (n, i) = (n.max(0) as u32, if i < 0 { 1 } else { i as u32 + 1 });
                FIND.with(|m| m.borrow_mut().insert(label, (text, i.min(n.max(1)), n)));
                done(n > 0, if n > 0 { i } else { 0 }, n);
                Ok(())
            })),
        );
    })
}

/// The selected text of the page, through a script in the page.
pub fn selection(w: &tauri::Webview, done: impl FnOnce(String) + Send + 'static) -> Result<(), String> {
    core(w, move |v| unsafe {
        let _ = v.ExecuteScript(
            &HSTRING::from("String(window.getSelection ? window.getSelection() : '')"),
            &webview2_com::ExecuteScriptCompletedHandler::create(Box::new(move |_, json| {
                done(serde_json::from_str::<String>(&json).unwrap_or_default());
                Ok(())
            })),
        );
    })
}

/// The find's match count and current match now (WebView2 counts after Start answers). Updates the
/// tab's find state. `done(found, index, total)`.
pub fn find_status(w: &tauri::Webview, done: impl FnOnce(bool, u32, u32) + Send + 'static) -> Result<(), String> {
    let label = w.label().to_string();
    core(w, move |v| unsafe {
        let Ok(f) = v.cast::<ICoreWebView2_28>().and_then(|v| v.Find()) else {
            // Script find: its count is known at once.
            let (i, n) = FIND.with(|m| m.borrow().get(&label).map(|s| (s.1, s.2))).unwrap_or((0, 0));
            done(n > 0, if n > 0 { i } else { 0 }, n);
            return;
        };
        let (mut n, mut i) = (0i32, -1i32);
        let _ = f.MatchCount(&mut n);
        let _ = f.ActiveMatchIndex(&mut i);
        let n = n.max(0) as u32;
        let i = if n == 0 { 0 } else if i < 0 { 1 } else { (i as u32 + 1).min(n) };
        FIND.with(|m| {
            if let Some(s) = m.borrow_mut().get_mut(&label) {
                (s.1, s.2) = (i.max(1), n);
            }
        });
        done(n > 0, i, n);
    })
}

/// The find script. It marks matches with the CSS Custom Highlight API, so it does not change the
/// page's text nodes. Returns [current (1-based), total]. TERM and WANT are filled in.
const FIND_JS: &str = r#"(()=>{const t=TERM.toLowerCase(),want=WANT,H=window.CSS&&CSS.highlights;
if(H){H.delete('iron-find');H.delete('iron-find-cur')}
if(!t||!H||!window.Highlight)return[0,0];
if(!document.getElementById('iron-find-style')){const st=document.createElement('style');st.id='iron-find-style';
st.textContent='::highlight(iron-find){background:#ffe36e;color:#000}::highlight(iron-find-cur){background:#ff9632;color:#000}';
(document.head||document.documentElement).appendChild(st)}
const w=document.createTreeWalker(document.body||document.documentElement,NodeFilter.SHOW_TEXT,{acceptNode:n=>{const p=n.parentElement;
return !p||/^(SCRIPT|STYLE|NOSCRIPT|TEXTAREA|TEMPLATE)$/.test(p.tagName)?2:1}});
const rs=[];let n;while((n=w.nextNode())&&rs.length<5000){const s=n.data.toLowerCase();let i=s.indexOf(t);
while(i>=0&&rs.length<5000){const r=new Range();r.setStart(n,i);r.setEnd(n,i+t.length);if(r.getClientRects().length)rs.push(r);i=s.indexOf(t,i+t.length)}}
const N=rs.length;if(!N)return[0,0];const k=((want-1)%N+N)%N;
H.set('iron-find',new Highlight(...rs));const c=new Highlight(rs[k]);c.priority=1;H.set('iron-find-cur',c);
const b=rs[k].getBoundingClientRect(),e=rs[k].startContainer.parentElement;
if(b.top<0||b.bottom>innerHeight||b.left<0||b.right>innerWidth)e&&e.scrollIntoView({block:'center',inline:'nearest'});
return[k+1,N]})()"#;

/// Find with a page script, for runtimes without WebView2's Find API. Same contract as `find`.
fn script_find(v: &ICoreWebView2, label: String, text: String, backwards: bool, done: impl FnOnce(bool, u32, u32) + Send + 'static) {
    let prev = FIND.with(|m| m.borrow().get(&label).filter(|s| s.0 == text && s.2 > 0).map(|s| s.1));
    let want: i64 = match prev {
        Some(i) if backwards => i as i64 - 1,
        Some(i) => i as i64 + 1,
        None => 1,
    };
    let term = serde_json::to_string(&text).unwrap_or_else(|_| "\"\"".into());
    let js = FIND_JS.replacen("TERM", &term, 1).replacen("WANT", &want.to_string(), 1);
    unsafe {
        let _ = v.ExecuteScript(
            &HSTRING::from(js),
            &webview2_com::ExecuteScriptCompletedHandler::create(Box::new(move |_, json| {
                let (i, n) = serde_json::from_str::<(u32, u32)>(&json).unwrap_or((0, 0));
                FIND.with(|m| {
                    let mut m = m.borrow_mut();
                    if text.is_empty() {
                        m.remove(&label);
                    } else {
                        m.insert(label, (text, i, n));
                    }
                });
                done(n > 0, i, n);
                Ok(())
            })),
        );
    }
}

// ---- Real input (the Windows side of mac.rs's event monitor) ----
// Low-level mouse and key hooks on their own thread see real input before it reaches a window. Page
// script cannot make these events. Only button releases and first key downs (no repeats) count, and
// only when Iron's window is in front; the main thread then checks the event was aimed at the active
// page. Key codes are never kept.

static INPUT_APP: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();
static INPUT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Iron's app handle, once the input watch started (winpw.rs uses it from view events).
pub fn app() -> Option<AppHandle> {
    INPUT_APP.get().cloned()
}

/// Start watching real clicks and key presses. Once, at start.
pub fn watch_input(app: &AppHandle) {
    use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, SetWindowsHookExW, MSG, WH_KEYBOARD_LL, WH_MOUSE_LL};
    if INPUT_APP.set(app.clone()).is_err() {
        return;
    }
    std::thread::Builder::new()
        .name("iron-input".into())
        .spawn(|| unsafe {
            // SAFETY: the hooks belong to this thread, which pumps messages for them until Iron exits.
            let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), None, 0);
            let k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_hook), None, 0);
            if m.is_err() || k.is_err() {
                crate::crumbs::note("input", "a Windows input hook failed; downloads need Iron's own menu");
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
        })
        .ok();
}

/// Iron's own window is in front.
fn ours_in_front() -> Option<windows::Win32::Foundation::HWND> {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: plain window queries.
    unsafe {
        let fg = GetForegroundWindow();
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        (pid == std::process::id()).then_some(fg)
    }
}

unsafe extern "system" fn mouse_hook(code: i32, w: windows::Win32::Foundation::WPARAM, l: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{CallNextHookEx, WindowFromPoint, MSLLHOOKSTRUCT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_RBUTTONDOWN};
    let m = w.0 as u32;
    let up = m == WM_LBUTTONUP || m == WM_MBUTTONUP;
    let down = m == WM_LBUTTONDOWN || m == WM_MBUTTONDOWN || m == WM_RBUTTONDOWN;
    if code >= 0 && (up || down) && ours_in_front().is_some() {
        // SAFETY: for mouse messages lParam points to an MSLLHOOKSTRUCT.
        let pt = (*(l.0 as *const MSLLHOOKSTRUCT)).pt;
        let hit = WindowFromPoint(pt);
        if m == WM_LBUTTONDOWN || m == WM_LBUTTONUP {
            chrome_mouse(m == WM_LBUTTONDOWN, hit.0 as isize, (pt.x, pt.y));
        }
        if up {
            gesture_at(hit.0 as isize);
        } else {
            pressed_at(hit.0 as isize);
        }
    }
    CallNextHookEx(None, code, w, l)
}

unsafe extern "system" fn key_hook(code: i32, w: windows::Win32::Foundation::WPARAM, l: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{CallNextHookEx, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO, KBDLLHOOKSTRUCT, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP};
    thread_local! { static DOWN: std::cell::RefCell<std::collections::HashSet<u32>> = Default::default(); }
    if code >= 0 {
        // SAFETY: for key messages lParam points to a KBDLLHOOKSTRUCT.
        let vk = (*(l.0 as *const KBDLLHOOKSTRUCT)).vkCode;
        let m = w.0 as u32;
        if m == WM_KEYUP || m == WM_SYSKEYUP {
            DOWN.with(|d| d.borrow_mut().remove(&vk));
        } else if (m == WM_KEYDOWN || m == WM_SYSKEYDOWN) && DOWN.with(|d| d.borrow_mut().insert(vk)) {
            if let Some(fg) = ours_in_front() {
                // The focused window of the front thread (the page's input window lives in another process).
                let tid = GetWindowThreadProcessId(fg, None);
                let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
                let focus = if GetGUIThreadInfo(tid, &mut gi).is_ok() { gi.hwndFocus } else { Default::default() };
                gesture_at(focus.0 as isize);
            }
        }
    }
    CallNextHookEx(None, code, w, l)
}

/// Hook thread: hand the event to the main thread. Must return fast (Windows drops slow hooks).
fn gesture_at(hit: isize) {
    let Some(app) = INPUT_APP.get() else { return };
    let event = INPUT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let a = app.clone();
    let _ = app.run_on_main_thread(move || {
        if aimed_at_page(&a, hit) {
            crate::downloads::record_gesture(&a, event, crate::wins::key());
            if let Some(id) = crate::tabs::active_id(&a) {
                crate::winpw::mark(id);
            }
        }
    });
}

/// Hook thread: a left press or release, for the agent's question bar (confirm.rs `mouse`), which
/// takes only a real click on its buttons. The point goes in the front window's CSS pixels (the
/// chrome view fills the window); a click on the page is not on the chrome.
fn chrome_mouse(down: bool, hit: isize, (x, y): (i32, i32)) {
    let Some(app) = INPUT_APP.get() else { return };
    let a = app.clone();
    let _ = app.run_on_main_thread(move || {
        let slot = crate::wins::key();
        let at = (!aimed_at_page(&a, hit)).then(|| crate::wins::window(&a, slot)).flatten().and_then(|w| {
            let o = w.inner_position().ok()?;
            let f = w.scale_factor().ok()?;
            Some((slot, ((f64::from(x) - f64::from(o.x)) / f, (f64::from(y) - f64::from(o.y)) / f)))
        });
        crate::confirm::mouse(down, at);
    });
}

/// Hook thread: a press went down; a press on the page closes an open popover (as on the Mac).
fn pressed_at(hit: isize) {
    let Some(app) = INPUT_APP.get() else { return };
    let a = app.clone();
    let _ = app.run_on_main_thread(move || {
        if aimed_at_page(&a, hit) {
            if let Some(id) = crate::tabs::active_id(&a) {
                crate::winpw::mark(id);
            }
            let gen = crate::overlay::generation();
            std::thread::spawn(move || crate::overlay::page_pressed(&a, gen));
        }
    });
}

/// Main thread: `hit` is the active page's window or inside it.
fn aimed_at_page(app: &AppHandle, hit: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::IsChild;
    if hit == 0 {
        return false;
    }
    let Some(id) = crate::tabs::active_id(app) else { return false };
    let Some(host) = TABS.with(|t| t.borrow().get(&format!("tab-{id}")).map(|t| t.host)) else { return false };
    // SAFETY: plain window query.
    host != 0 && (host == hit || unsafe { IsChild(HWND(host as *mut _), HWND(hit as *mut _)) }.as_bool())
}

// ---- Agent scripts in a private world (the Windows side of mac/channel.rs `agent_run`) ----
// WebView2's ExecuteScript runs in the page's own world, where the page could see and change Iron's
// state. So agent.js runs through the DevTools protocol in an isolated world, "iron-bridge", that the
// page cannot reach, as on the Mac. One world per page, made on first use.

/// The agent script, shared with the Mac.
const AGENT_JS: &str = include_str!("mac/agent.js");
/// Longest answer taken from agent.js (as on the Mac).
const MAX_AGENT: usize = 262_144;

/// One DevTools call on the view. `done` gets the JSON answer or an error.
fn devtools(v: &ICoreWebView2, method: &str, params: &serde_json::Value, done: impl FnOnce(Result<serde_json::Value, String>) + 'static) {
    let p = params.to_string();
    // SAFETY: main thread (callers run there); the strings live across the call.
    unsafe {
        let r = v.CallDevToolsProtocolMethod(
            &HSTRING::from(method),
            &HSTRING::from(p),
            &webview2_com::CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, json| {
                done(match hr {
                    Ok(()) => serde_json::from_str(&json).map_err(|e| e.to_string()),
                    Err(e) => Err(e.message().to_string()),
                });
                Ok(())
            })),
        );
        if let Err(e) = r {
            crate::crumbs::note("agent", &format!("devtools call refused: {e}"));
        }
    }
}

/// javascript_tool: run `body` as an async function body in the PAGE's own world (main frame), with
/// no user gesture, as mac/channel.rs `page_call`. Ok(Err) is the page's error text. A commit while
/// it runs makes the answer stale. Main thread.
pub fn page_call(label: &str, body: &str, run: bool, reply: std::sync::mpsc::Sender<Result<Result<String, String>, String>>) {
    let Some((view, commits)) = TABS.with(|m| m.borrow().get(label).map(|t| (t.view.clone(), t.commits))) else {
        let _ = reply.send(Err("no view".into()));
        return;
    };
    if run {
        crate::wincap::mark_scripted(label);
    }
    let l = label.to_string();
    // No contextId: the main frame's own page world.
    let params = serde_json::json!({ "expression": format!("(async () => {{\n{body}\n}})()"), "returnByValue": true, "awaitPromise": true, "userGesture": false });
    devtools(&view, "Runtime.evaluate", &params, move |r| {
        let answer = r.map(|a| {
            if let Some(e) = a.get("exceptionDetails") {
                let text = e.pointer("/exception/description").and_then(|d| d.as_str()).or_else(|| e.get("text").and_then(|d| d.as_str())).unwrap_or("script error");
                return Err(text.chars().take(2000).collect::<String>());
            }
            match a.pointer("/result/value") {
                Some(serde_json::Value::String(s)) => Ok(s.clone()),
                _ => Ok(String::new()),
            }
        });
        let answer = match answer {
            Ok(Ok(s)) if s.len() > MAX_AGENT => Err("too long".to_string()),
            a => a,
        };
        let now = TABS.with(|m| m.try_borrow().ok().and_then(|m| m.get(&l).map(|t| t.commits)));
        let _ = reply.send(if now == Some(commits) { answer } else { Err("stale".into()) });
    });
}

/// The tab's view, for wincap.rs. Main thread.
pub fn view_of(label: &str) -> Option<ICoreWebView2> {
    TABS.with(|m| m.borrow().get(label).map(|t| t.view.clone()))
}

/// One DevTools call on a view (wincap.rs).
pub fn devtools_view(v: &ICoreWebView2, method: &str, params: &serde_json::Value, done: impl FnOnce(Result<serde_json::Value, String>) + 'static) {
    devtools(v, method, params, done);
}

/// Stop: a tab whose page ran a Claude script loads again, so nothing it left running outlives the
/// task (as mac/channel.rs `end_scripts`). Main thread.
pub fn end_scripts(label: &str) {
    if !crate::wincap::is_scripted(label) {
        return;
    }
    if let Some(v) = view_of(label) {
        // SAFETY: main thread COM call.
        let _ = unsafe { v.Reload() };
    }
}

/// Run `js` (an expression) in tab `label`'s private world on its current page. Main thread.
/// `done` gets the string the script returns.
pub fn agent_eval(label: &str, js: String, done: impl FnOnce(Result<String, String>) + 'static) {
    let Some((view, world)) = TABS.with(|m| m.borrow().get(label).map(|t| (t.view.clone(), t.world))) else {
        return done(Err("no view".into()));
    };
    let label = label.to_string();
    let run = move |v: ICoreWebView2, ctx: i64, done: Box<dyn FnOnce(Result<String, String>)>| {
        let params = serde_json::json!({ "expression": js, "contextId": ctx, "returnByValue": true, "awaitPromise": true, "userGesture": false });
        devtools(&v, "Runtime.evaluate", &params, move |r| {
            done(r.and_then(|a| {
                if let Some(e) = a.get("exceptionDetails") {
                    return Err(e.get("exception").and_then(|x| x.get("description")).and_then(|d| d.as_str()).unwrap_or("script error").chars().take(300).collect());
                }
                match a.pointer("/result/value") {
                    Some(serde_json::Value::String(s)) if s.len() > MAX_AGENT => Err("too long".into()),
                    Some(serde_json::Value::String(s)) => Ok(s.clone()),
                    _ => Ok(String::new()),
                }
            }))
        });
    };
    if let Some(ctx) = world {
        return run(view, ctx, Box::new(done));
    }
    // A new page: make its world. The top frame's id comes from the frame tree.
    let v2 = view.clone();
    devtools(&view, "Page.getFrameTree", &serde_json::json!({}), move |r| {
        let frame = match r.ok().and_then(|t| t.pointer("/frameTree/frame/id").and_then(|i| i.as_str()).map(str::to_string)) {
            Some(f) => f,
            None => return done(Err("no page frame".into())),
        };
        let v3 = v2.clone();
        devtools(&v2, "Page.createIsolatedWorld", &serde_json::json!({ "frameId": frame, "worldName": "iron-bridge", "grantUniveralAccess": false }), move |r| {
            let Some(ctx) = r.ok().and_then(|a| a.get("executionContextId").and_then(|c| c.as_i64())) else {
                return done(Err("no private world".into()));
            };
            TABS.with(|m| {
                if let Some(t) = m.borrow_mut().get_mut(&label) {
                    t.world = Some(ctx);
                }
            });
            run(v3, ctx, Box::new(done));
        });
    });
}

/// agent.js `op` with `args` on page `nav` of tab `label`. Main thread. Same answer shape as the Mac's.
pub fn agent_run(label: &str, nav: u32, op: &str, args: &serde_json::Value, done: impl FnOnce(Result<(u64, String), String>) + 'static) {
    let js = agent_script(nav, op, args);
    agent_eval(label, js, move |r| done(r.map(|t| (nav as u64, t))));
}

/// The page text walk (mac/channel.js "text"), in the private world. Main thread.
pub fn page_text(label: &str, done: impl FnOnce(Result<String, String>) + 'static) {
    const JS: &str = include_str!("mac/channel.js");
    agent_eval(label, format!("{JS}(0,\"text\")"), done);
}

/// agent.js called with page `nav`, `op` and `args`.
pub fn agent_script(nav: u32, op: &str, args: &serde_json::Value) -> String {
    format!("{AGENT_JS}({nav},{},{args})", serde_json::to_string(op).unwrap_or_default())
}

/// A DevTools call on tab `label`'s view. Main thread.
pub fn devtools_on(label: &str, method: &str, params: &serde_json::Value, done: impl FnOnce(Result<serde_json::Value, String>) + 'static) {
    match TABS.with(|m| m.borrow().get(label).map(|t| t.view.clone())) {
        Some(v) => devtools(&v, method, params, done),
        None => done(Err("no view".into())),
    }
}

/// Standard base64 to bytes (DevTools sends pictures this way). None if it is not base64.
pub fn unbase64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let b = s.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(b.len() * 3 / 4);
    for chunk in b.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= val(c)? << (18 - 6 * i);
        }
        let bytes = n.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    Some(out)
}

/// Show a background tab's view for a moment, below every other view (so Ali never sees it), so
/// WebView2 draws a frame for the agent's picture. Returns true if it was hidden (then `hide_again`
/// must run after the picture). Main thread.
pub fn show_for_picture(label: &str) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, SetWindowPos, HWND_BOTTOM, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW};
    TABS.with(|m| {
        let m = m.borrow();
        let Some(t) = m.get(label) else { return false };
        let host = HWND(t.host as *mut _);
        // SAFETY: plain window and controller calls on the main thread.
        unsafe {
            if t.host == 0 || IsWindowVisible(host).as_bool() {
                return false;
            }
            let _ = SetWindowPos(host, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = t.controller.SetIsVisible(true);
        }
        true
    })
}

/// Hide the view `show_for_picture` showed. Main thread.
pub fn hide_again(label: &str) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    // Ali switched to this tab meanwhile: it stays shown.
    if INPUT_APP.get().and_then(crate::tabs::active_id).is_some_and(|id| format!("tab-{id}") == label) {
        return;
    }
    TABS.with(|m| {
        if let Some(t) = m.borrow().get(label) {
            // SAFETY: plain window and controller calls on the main thread.
            unsafe {
                let _ = t.controller.SetIsVisible(false);
                let _ = ShowWindow(HWND(t.host as *mut _), SW_HIDE);
            }
        }
    });
}

// ---- The agent's view of a tab (agent_tools.rs `PageView` on Windows) ----

thread_local! {
    /// Background tabs shown for the agent's input: label to a count that each input bumps.
    static INPUT_SHOWN: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
}

/// WebView2 drops input to a hidden view, so a background tab is shown below everything while the
/// agent acts on it, and hidden again 3 seconds after its last input. Main thread.
fn shown_for_input(label: &str) {
    let fresh = show_for_picture(label);
    let n = INPUT_SHOWN.with(|m| {
        let mut m = m.borrow_mut();
        if !fresh && !m.contains_key(label) {
            return None;
        }
        let e = m.entry(label.to_string()).or_insert(0);
        *e += 1;
        Some(*e)
    });
    let (Some(n), Some(app)) = (n, INPUT_APP.get().cloned()) else { return };
    let l = label.to_string();
    let _ = std::thread::Builder::new().name("iron-input-hide".into()).spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(3));
        let _ = app.run_on_main_thread(move || {
            let last = INPUT_SHOWN.with(|m| {
                let mut m = m.borrow_mut();
                if m.get(&l) == Some(&n) {
                    m.remove(&l);
                    true
                } else {
                    false
                }
            });
            if last {
                hide_again(&l);
            }
        });
    });
}

/// A tab's view as the agent's input and checks see it. Made on the main thread for one call.
pub struct PageView {
    view: ICoreWebView2,
    label: String,
}

impl PageView {
    /// One DevTools call whose answer nobody waits for (input events: they run in order).
    pub fn send(&self, method: &str, params: serde_json::Value) {
        if method.starts_with("Input.") {
            shown_for_input(&self.label);
        }
        devtools(&self.view, method, &params, |r| {
            if let Err(e) = r {
                crate::crumbs::note("agent", &format!("input call failed: {e}"));
            }
        });
    }

    /// Is the tab loading a page now?
    pub fn is_loading(&self) -> bool {
        loading(&self.label).unwrap_or(false)
    }
}

/// agent.js `op` on page `nav` of tab `label`, then `then` with the view, right away in the answer's
/// own main-thread turn (as mac/channel.rs `agent_run_then`). A commit in between makes it stale.
pub fn agent_run_then(label: &str, nav: u32, op: &str, args: &serde_json::Value, want_nav: Option<u64>, reply: std::sync::mpsc::Sender<Result<(u64, String), String>>, then: impl FnOnce(&PageView, u64, String) -> Result<(u64, String), String> + 'static) {
    if want_nav.is_some_and(|w| w != u64::from(nav)) {
        let _ = reply.send(Err("stale".into()));
        return;
    }
    let Some((view, commits)) = TABS.with(|m| m.borrow().get(label).map(|t| (t.view.clone(), t.commits))) else {
        let _ = reply.send(Err("no view".into()));
        return;
    };
    let l = label.to_string();
    agent_eval(label, agent_script(nav, op, args), move |r| {
        let now = TABS.with(|m| m.try_borrow().ok().and_then(|m| m.get(&l).map(|t| t.commits)));
        let answer = match r {
            Ok(text) if now == Some(commits) => then(&PageView { view, label: l }, u64::from(nav), text),
            Ok(_) => Err("stale".into()),
            Err(e) => Err(e),
        };
        let _ = reply.send(answer);
    });
}

/// agent.js "fire" on page `nav` (a right click's events or a list's option). Not waited for.
pub fn agent_fire(v: &PageView, nav: u64, args: &serde_json::Value) {
    let nav = u32::try_from(nav).unwrap_or(0);
    agent_eval(&v.label, agent_script(nav, "fire", args), |_| {});
}
