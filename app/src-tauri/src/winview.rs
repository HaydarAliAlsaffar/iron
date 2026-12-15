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
