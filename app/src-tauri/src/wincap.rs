// Windows: the console and request recorder behind read_console_messages and
// read_network_requests (mac/channel.rs `cap_read` on the Mac). The Mac puts a hook script in the
// page; here WebView2's own DevTools events give the same facts, and no script goes in the page:
// - Runtime.consoleAPICalled and Runtime.exceptionThrown become console entries.
// - Network.requestWillBeSent, responseReceived, loadingFinished and loadingFailed become one
//   request entry each, when the request ends.
// The events are hooked on a tab's first read and stay until the tab goes. They are kept only while
// the tool is on for that kind (agent_dev.rs `CapStore` does the bounds, the site rule and clears).
// Also here: which tabs ran a Claude script on their current page, so Stop can load them again.
use crate::agent_dev::{Batch, CapStore, Con, Net};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;
use windows::core::{HSTRING, PWSTR};

/// Requests still running that one tab keeps track of (the oldest is dropped past it).
const MAX_PENDING: usize = 500;

/// What one read gives agent_tools.rs (as mac/channel.rs `CapRead`).
#[derive(Default, Debug)]
pub struct CapRead {
    /// The tool's first call on this tab: recording starts now, nothing older is listed.
    pub started: bool,
    pub console: Vec<Con>,
    pub net: Vec<Net>,
    /// Entries dropped since recording started (or since the last clear) because a bound was full.
    pub dropped: u64,
}

/// A request seen starting: method, address, kind, start time (s), status once known.
struct Pending {
    m: String,
    u: String,
    k: String,
    t: f64,
    s: u64,
}

#[derive(Default)]
struct Rec {
    store: Option<CapStore>,
    hooked: bool,
    pending: HashMap<String, Pending>,
    order: std::collections::VecDeque<String>,
}

thread_local! {
    static RECS: RefCell<HashMap<String, Rec>> = RefCell::new(HashMap::new());
    static SCRIPTED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

/// A page committed in tab `label` (main thread): another site clears what was kept, and the page
/// no longer counts as scripted.
pub fn commit(label: &str, url: &str) {
    SCRIPTED.with(|s| s.borrow_mut().remove(label));
    RECS.with(|m| {
        if let Ok(mut m) = m.try_borrow_mut() {
            if let Some(r) = m.get_mut(label) {
                if let Some(c) = r.store.as_mut() {
                    c.commit(url);
                }
                r.pending.clear();
                r.order.clear();
            }
        }
    });
}

/// The tab went (main thread).
pub fn gone(label: &str) {
    SCRIPTED.with(|s| s.borrow_mut().remove(label));
    RECS.with(|m| m.borrow_mut().remove(label));
}

/// A Claude script ran on this tab's current page.
pub fn mark_scripted(label: &str) {
    SCRIPTED.with(|s| s.borrow_mut().insert(label.to_string()));
}

/// Did a Claude script run on this tab's current page?
pub fn is_scripted(label: &str) -> bool {
    SCRIPTED.with(|s| s.borrow().contains(label))
}

/// Stop recording in this tab: what was kept goes. The events stay hooked but keep nothing.
pub fn stop(label: &str) {
    RECS.with(|m| {
        if let Ok(mut m) = m.try_borrow_mut() {
            if let Some(r) = m.get_mut(label) {
                r.store = None;
                r.pending.clear();
                r.order.clear();
            }
        }
    });
}

/// One text of a console argument: a string as it is, else DevTools' own short description.
fn arg_text(a: &serde_json::Value) -> String {
    match a.get("value") {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(v) if !v.is_null() => v.to_string(),
        _ => a.get("description").and_then(|d| d.as_str()).or_else(|| a.get("type").and_then(|d| d.as_str())).unwrap_or("").to_string(),
    }
}

fn first_frame(p: &serde_json::Value, at: &str) -> (String, u64) {
    let f = p.pointer(at);
    let url = f.and_then(|f| f.get("url")).and_then(|u| u.as_str()).unwrap_or("").to_string();
    let line = f.and_then(|f| f.get("lineNumber")).and_then(|n| n.as_u64()).map(|n| n + 1).unwrap_or(0);
    (url, line)
}

/// One DevTools event for tab `label`. Main thread.
fn event(label: &str, name: &str, p: serde_json::Value) {
    RECS.with(|m| {
        let Ok(mut m) = m.try_borrow_mut() else { return };
        let Some(r) = m.get_mut(label) else { return };
        let Some(store) = r.store.as_mut() else { return };
        let s = |k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        match name {
            "Runtime.consoleAPICalled" if store.console => {
                let level = match s("type").as_str() {
                    "warning" => "warn".to_string(),
                    "assert" => "error".to_string(),
                    t => t.to_string(),
                };
                let text = p.get("args").and_then(|a| a.as_array()).map(|a| a.iter().map(arg_text).collect::<Vec<_>>().join(" ")).unwrap_or_default();
                let (src, n) = first_frame(&p, "/stackTrace/callFrames/0");
                store.merge(Batch { c: vec![Con { l: level, t: text, s: src, n }], ..Batch::default() });
            }
            "Runtime.exceptionThrown" if store.console => {
                let d = p.get("exceptionDetails").cloned().unwrap_or_default();
                let text = d.pointer("/exception/description").and_then(|v| v.as_str()).or_else(|| d.get("text").and_then(|v| v.as_str())).unwrap_or("").to_string();
                let src = d.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let n = d.get("lineNumber").and_then(|v| v.as_u64()).map(|n| n + 1).unwrap_or(0);
                store.merge(Batch { c: vec![Con { l: "exception".into(), t: text, s: src, n }], ..Batch::default() });
            }
            "Network.requestWillBeSent" if store.net => {
                let id = s("requestId");
                let req = |k: &str| p.pointer(&format!("/request/{k}")).and_then(|v| v.as_str()).unwrap_or("").to_string();
                let t = p.get("timestamp").and_then(|v| v.as_f64()).unwrap_or(0.0);
                // A redirect reuses the id: the earlier hop ends here, as its own entry.
                if let Some(old) = r.pending.remove(&id) {
                    let status = p.pointer("/redirectResponse/status").and_then(|v| v.as_u64()).unwrap_or(old.s);
                    store.merge(Batch { n: vec![Net { m: old.m, u: old.u, s: status, k: old.k, d: (t - old.t) * 1000.0, z: 0 }], ..Batch::default() });
                }
                let entry = Pending { m: req("method"), u: req("url"), k: s("type").to_ascii_lowercase(), t, s: 0 };
                r.pending.insert(id.clone(), entry);
                r.order.push_back(id);
                while r.order.len() > MAX_PENDING {
                    if let Some(o) = r.order.pop_front() {
                        r.pending.remove(&o);
                    }
                }
            }
            "Network.responseReceived" => {
                if let Some(e) = r.pending.get_mut(&s("requestId")) {
                    e.s = p.pointer("/response/status").and_then(|v| v.as_u64()).unwrap_or(0);
                }
            }
            "Network.loadingFinished" | "Network.loadingFailed" => {
                let id = s("requestId");
                if let Some(e) = r.pending.remove(&id) {
                    r.order.retain(|o| o != &id);
                    if store.net {
                        let t = p.get("timestamp").and_then(|v| v.as_f64()).unwrap_or(e.t);
                        let z = p.get("encodedDataLength").and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0) as u64;
                        let status = if name == "Network.loadingFailed" { 0 } else { e.s };
                        store.merge(Batch { n: vec![Net { m: e.m, u: e.u, s: status, k: e.k, d: (t - e.t) * 1000.0, z }], ..Batch::default() });
                    }
                }
            }
            _ => {}
        }
    });
}

const EVENTS: [&str; 6] = ["Runtime.consoleAPICalled", "Runtime.exceptionThrown", "Network.requestWillBeSent", "Network.responseReceived", "Network.loadingFinished", "Network.loadingFailed"];

/// Hook the DevTools events on this view, and turn the two domains on. Main thread.
fn hook(label: &str, view: &ICoreWebView2) {
    for name in EVENTS {
        let l = label.to_string();
        // SAFETY: COM calls on the view's own (main) thread; the handler lives as long as the view.
        unsafe {
            let Ok(rx) = view.GetDevToolsProtocolEventReceiver(&HSTRING::from(name)) else { continue };
            let mut token = 0i64;
            let _ = rx.add_DevToolsProtocolEventReceived(
                &webview2_com::DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                    if let Some(a) = args {
                        let mut p = PWSTR::null();
                        if a.ParameterObjectAsJson(&mut p).is_ok() {
                            let json = webview2_com::take_pwstr(p);
                            if let Ok(v) = serde_json::from_str(&json) {
                                event(&l, name, v);
                            }
                        }
                    }
                    Ok(())
                })),
                &mut token,
            );
        }
    }
    crate::winview::devtools_view(view, "Runtime.enable", &serde_json::json!({}), |_| {});
    crate::winview::devtools_view(view, "Network.enable", &serde_json::json!({ "maxTotalBufferSize": 0, "maxResourceBufferSize": 0 }), |_| {});
}

/// read_console_messages (`kind` 0) and read_network_requests (1) on tab `label` (page `url`). The
/// first call of a kind starts recording and lists nothing; a later call lists what is kept,
/// clearing it if `clear`. Main thread; `reply` gets exactly one answer.
pub fn cap_read(label: &str, url: &str, kind: usize, clear: bool, reply: Sender<Result<CapRead, String>>) {
    let Some(view) = crate::winview::view_of(label) else {
        let _ = reply.send(Err("no view".into()));
        return;
    };
    let need_hook = RECS.with(|m| {
        let mut m = m.borrow_mut();
        let r = m.entry(label.to_string()).or_default();
        let first = !r.hooked;
        r.hooked = true;
        first
    });
    if need_hook {
        hook(label, &view);
    }
    let answer = RECS.with(|m| {
        let mut m = m.borrow_mut();
        let r = m.get_mut(label).ok_or("no view")?;
        let c = r.store.get_or_insert_with(|| CapStore::new(url));
        let on = if kind == 0 { c.console } else { c.net };
        if !on {
            if kind == 0 {
                c.console = true;
            } else {
                c.net = true;
            }
            c.clear(kind);
            return Ok(CapRead { started: true, ..CapRead::default() });
        }
        let out = CapRead { started: false, console: if kind == 0 { c.console_list() } else { Vec::new() }, net: if kind == 1 { c.net_list() } else { Vec::new() }, dropped: c.dropped[kind] };
        if clear {
            c.clear(kind);
        }
        Ok(out)
    });
    let _ = reply.send(answer.map_err(|e: &str| e.to_string()));
}
