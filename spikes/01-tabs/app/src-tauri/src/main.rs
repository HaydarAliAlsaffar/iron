// Spike 01: one window, one chrome webview (tab list + address bar), N child webviews (tabs).
mod selftest;

use serde::Serialize;
use std::sync::Mutex;
use tauri::webview::{PageLoadEvent, WebviewBuilder};
use tauri::window::WindowBuilder;
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Url, WebviewUrl, WindowEvent};

const SIDEBAR: f64 = 220.0;
const TOPBAR: f64 = 44.0;

#[derive(Clone, Serialize)]
pub struct Tab {
    pub id: u32,
    pub title: String,
    pub url: String,
    pub loaded: bool,
}

#[derive(Default)]
pub struct Inner {
    pub tabs: Vec<Tab>,
    pub active: Option<u32>,
    next: u32,
}

// Shared app state. Read from many threads, so it sits behind a Mutex.
pub struct Shared {
    pub inner: Mutex<Inner>,
    inject: Option<String>,
    // Main frame only (spike 03): a password script must not reach iframes.
    main_frame_only: bool,
    profile: Option<[u8; 16]>,
}

#[derive(Clone, Serialize)]
struct Snapshot {
    tabs: Vec<Tab>,
    active: Option<u32>,
}

// Run f with the state locked. Keeps the State temporary alive for the whole call.
pub fn with_state<T>(app: &AppHandle, f: impl FnOnce(&mut Inner) -> T) -> T {
    f(&mut app.state::<Shared>().inner.lock().unwrap())
}

fn snapshot(app: &AppHandle) -> Snapshot {
    with_state(app, |i| Snapshot { tabs: i.tabs.clone(), active: i.active })
}

// Tell the chrome webview the tab list changed.
fn push(app: &AppHandle) {
    let _ = app.emit_to("chrome", "tabs-changed", snapshot(app));
}

fn update_tab(app: &AppHandle, label: &str, f: impl FnOnce(&mut Tab)) {
    if let Some(id) = label.strip_prefix("tab-").and_then(|s| s.parse::<u32>().ok()) {
        with_state(app, |i| i.tabs.iter_mut().find(|t| t.id == id).map(f));
    }
    push(app);
}

// Only http and https. The address bar is untrusted input.
fn parse_url(raw: &str) -> Result<Url, String> {
    let raw = raw.trim();
    let url = Url::parse(raw)
        .or_else(|_| Url::parse(&format!("https://{raw}")))
        .map_err(|e| e.to_string())?;
    match url.scheme() {
        "http" | "https" => Ok(url),
        s => Err(format!("scheme not allowed: {s}")),
    }
}

// Place the chrome webview over the whole window and each tab in the content area.
fn layout(app: &AppHandle) -> tauri::Result<()> {
    let Some(win) = app.get_window("main") else { return Ok(()) };
    let size = win.inner_size()?.to_logical::<f64>(win.scale_factor()?);
    if let Some(c) = app.get_webview("chrome") {
        c.set_position(LogicalPosition::new(0.0, 0.0))?;
        c.set_size(size)?;
    }
    let content = LogicalSize::new((size.width - SIDEBAR).max(1.0), (size.height - TOPBAR).max(1.0));
    for t in snapshot(app).tabs {
        if let Some(w) = app.get_webview(&format!("tab-{}", t.id)) {
            w.set_position(LogicalPosition::new(SIDEBAR, TOPBAR))?;
            w.set_size(content)?;
        }
    }
    Ok(())
}

pub fn open_tab(app: &AppHandle, url: &str) -> Result<u32, String> {
    let url = parse_url(url)?;
    let st = app.state::<Shared>();
    let id = {
        let mut i = st.inner.lock().unwrap();
        i.next += 1;
        let id = i.next;
        i.tabs.push(Tab { id, title: String::new(), url: url.to_string(), loaded: false });
        id
    };
    let label = format!("tab-{id}");
    let mut b = WebviewBuilder::new(&label, WebviewUrl::External(url))
        .on_page_load(|wv, p| {
            let (url, done) = (p.url().to_string(), matches!(p.event(), PageLoadEvent::Finished));
            update_tab(wv.app_handle(), wv.label(), |t| {
                t.url = url;
                t.loaded = done;
            });
        })
        .on_document_title_changed(|wv, title| {
            update_tab(wv.app_handle(), wv.label(), |t| t.title = title);
        });
    if let Some(js) = &st.inject {
        // Document start, every frame unless --main-frame-only.
        b = if st.main_frame_only {
            b.initialization_script(js.clone())
        } else {
            b.initialization_script_for_all_frames(js.clone())
        };
    }
    if let Some(ds) = st.profile {
        b = b.data_store_identifier(ds);
    }
    let win = app.get_window("main").ok_or("no main window")?;
    let size = win.inner_size().map_err(|e| e.to_string())?;
    let size = size.to_logical::<f64>(win.scale_factor().map_err(|e| e.to_string())?);
    let r = win.add_child(
        b,
        LogicalPosition::new(SIDEBAR, TOPBAR),
        LogicalSize::new((size.width - SIDEBAR).max(1.0), (size.height - TOPBAR).max(1.0)),
    );
    if let Err(e) = r {
        st.inner.lock().unwrap().tabs.retain(|t| t.id != id);
        return Err(e.to_string());
    }
    switch(app, id)?;
    Ok(id)
}

pub fn switch(app: &AppHandle, id: u32) -> Result<(), String> {
    let tabs = snapshot(app).tabs;
    if !tabs.iter().any(|t| t.id == id) {
        return Err("no such tab".into());
    }
    for t in tabs {
        if let Some(w) = app.get_webview(&format!("tab-{}", t.id)) {
            let r = if t.id == id { w.show() } else { w.hide() };
            r.map_err(|e| e.to_string())?;
        }
    }
    app.state::<Shared>().inner.lock().unwrap().active = Some(id);
    push(app);
    Ok(())
}

pub fn close(app: &AppHandle, id: u32) -> Result<(), String> {
    let next = with_state(app, |i| {
        i.tabs.retain(|t| t.id != id);
        if i.active == Some(id) {
            i.active = None;
        }
        i.active.or(i.tabs.last().map(|t| t.id))
    });
    if let Some(w) = app.get_webview(&format!("tab-{id}")) {
        w.close().map_err(|e| e.to_string())?;
    }
    match next {
        Some(n) => switch(app, n)?,
        None => push(app),
    }
    Ok(())
}

fn active_webview(app: &AppHandle) -> Result<tauri::Webview, String> {
    let id = snapshot(app).active.ok_or("no active tab")?;
    app.get_webview(&format!("tab-{id}")).ok_or_else(|| "tab webview missing".into())
}

// Commands are async so they run off the main thread. add_child waits for the main thread.
#[tauri::command]
async fn list_tabs(app: AppHandle) -> Snapshot {
    snapshot(&app)
}

#[tauri::command]
async fn new_tab(app: AppHandle, url: String) -> Result<u32, String> {
    open_tab(&app, &url)
}

#[tauri::command]
async fn switch_tab(app: AppHandle, id: u32) -> Result<(), String> {
    switch(&app, id)
}

#[tauri::command]
async fn close_tab(app: AppHandle, id: u32) -> Result<(), String> {
    close(&app, id)
}

#[tauri::command]
async fn navigate(app: AppHandle, url: String) -> Result<(), String> {
    active_webview(&app)?.navigate(parse_url(&url)?).map_err(|e| e.to_string())
}

#[tauri::command]
async fn go(app: AppHandle, action: String) -> Result<(), String> {
    let w = active_webview(&app)?;
    match action.as_str() {
        "back" => w.eval("history.back()"),
        "fwd" => w.eval("history.forward()"),
        "reload" => w.reload(),
        _ => return Err("unknown action".into()),
    }
    .map_err(|e| e.to_string())
}

// Stable 16 bytes from a profile name (two FNV-1a runs). Not crypto, just an id.
fn profile_id(name: &str) -> [u8; 16] {
    let fnv = |seed: u64| name.bytes().fold(seed, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&fnv(0xcbf29ce484222325).to_be_bytes());
    out[8..].copy_from_slice(&fnv(0x84222325cbf29ce4).to_be_bytes());
    out
}

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let selftest = args.iter().any(|a| a == "--selftest");
    // Remember WebKit processes that already exist so the RAM sum skips other apps' ones.
    let baseline = selftest::webkit_pids();
    // `--inject -` reads the script from stdin, so a caller can pass secrets
    // (spike 03 password fill) without writing them to disk.
    let inject = arg_value(&args, "--inject").map(|p| {
        if p == "-" {
            let mut s = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut s).expect("cannot read --inject from stdin");
            s
        } else {
            std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read --inject file {p}: {e}"))
        }
    });
    let main_frame_only = args.iter().any(|a| a == "--main-frame-only");
    let start_url = arg_value(&args, "--url").unwrap_or_else(|| "https://example.com".into());
    let profile = arg_value(&args, "--profile").map(|n| profile_id(&n));

    tauri::Builder::default()
        .manage(Shared { inner: Mutex::default(), inject, main_frame_only, profile })
        .invoke_handler(tauri::generate_handler![list_tabs, new_tab, switch_tab, close_tab, navigate, go])
        .on_window_event(|w, e| {
            if matches!(e, WindowEvent::Resized(_)) {
                let _ = layout(w.app_handle());
            }
        })
        .setup(move |app| {
            let win = WindowBuilder::new(app, "main").title("Tabs spike").inner_size(1280.0, 800.0).build()?;
            // The only webview with a capability (see capabilities/chrome.json).
            win.add_child(
                WebviewBuilder::new("chrome", WebviewUrl::App("index.html".into())),
                LogicalPosition::new(0.0, 0.0),
                LogicalSize::new(1280.0, 800.0),
            )?;
            layout(app.handle())?;
            if selftest {
                selftest::spawn(app.handle().clone(), baseline);
            } else {
                open_tab(app.handle(), &start_url)?;
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running the app");
}
