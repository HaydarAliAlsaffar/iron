// Spike 18: can a child webview be WebKit's own popup (opener, name, POST kept) with the
// patched tauri-runtime-wry in vendor/? And does window.close() reach us? See README.md.
// SPIKE_UCC=offered keeps the offered controller (default: a fresh one on the offered config).
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{sel, MainThreadMarker};
use objc2_web_kit::WKUserContentController;
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};
use tauri::webview::{NewWindowFeatures, NewWindowResponse, WebviewBuilder};
use tauri::window::WindowBuilder;
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Url, WebviewUrl, Wry};

static CREATES: AtomicUsize = AtomicUsize::new(0);
static NEXT: AtomicUsize = AtomicUsize::new(0);
static DENY: AtomicBool = AtomicBool::new(false);
static STRAY_CLOSE: AtomicUsize = AtomicUsize::new(0);
static POPS: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());
static CLOSED: Mutex<Vec<String>> = Mutex::new(Vec::new());
static APP: OnceLock<AppHandle> = OnceLock::new();

#[derive(Default)]
struct Fx {
    port: u16,
    reports: Mutex<Vec<Value>>,
    reqs: Mutex<Vec<(String, String, String)>>, // method, path, body
}

const CHILD_JS: &str = r#"const r = { case: C, opener: !!window.opener, name: window.name, init: window.__iron_init === 1 };
try { r.title = window.opener.document.title } catch (e) { r.title = "ERR" }
navigator.sendBeacon("/report", JSON.stringify(r));
if (C.endsWith("close")) setTimeout(() => window.close(), 300);"#;

fn page(path: &str) -> String {
    let case: String = path.split("case=").nth(1).unwrap_or("").chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let form = |target: &str, pre: &str| {
        format!(r#"<form id=f method=post action="/echo?case={case}" target="{target}"><input name=secret value=s3cret></form><script>onload = () => {{ {pre} document.getElementById("f").submit(); }}</script>"#)
    };
    let body = if path.starts_with("/opener") {
        match case.as_str() {
            "open" | "deny" => format!(r#"<script>onload = () => {{ const w = window.open(location.origin + "/child?case={case}", "ironpop"); navigator.sendBeacon("/report", JSON.stringify({{ case: "opener-{case}", got: w !== null }})); }}</script>"#),
            "close" => r#"<script>onload = () => window.open(location.origin + "/child?case=close", "ironclose")</script>"#.into(),
            "selfclose" => r#"<script>onload = () => setTimeout(() => window.close(), 300)</script>"#.into(),
            "post-blank" => form("_blank", ""),
            "post-named" => form("named1", ""),
            "post-reuse" => form("named2", r#"window.open("", "named2");"#),
            _ => String::new(),
        }
    } else {
        // /child and /echo pages report what they see.
        let c = if path.starts_with("/echo") { format!("echo-{case}") } else { case };
        format!("<script>const C = {:?};\n{CHILD_JS}</script>", c)
    };
    format!("<!doctype html><title>opener-page</title>{body}")
}

fn serve(mut s: TcpStream, fx: &Fx) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        let n = s.read(&mut chunk)?;
        if n == 0 || buf.len() > 65536 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..end]).to_string();
    let len = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0).min(65536);
    while buf.len() < end + len {
        let n = s.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = String::from_utf8_lossy(&buf[end..]).to_string();
    let mut first = head.lines().next().unwrap_or("").split(' ');
    let (method, path) = (first.next().unwrap_or("").to_string(), first.next().unwrap_or("").to_string());
    let out = if path == "/report" {
        if let Ok(v) = serde_json::from_str(&body) {
            fx.reports.lock().unwrap().push(v);
        }
        String::new()
    } else {
        fx.reqs.lock().unwrap().push((method, path.clone(), body));
        page(&path)
    };
    write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len())
}

fn fixture() -> Arc<Fx> {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let fx = Arc::new(Fx { port: l.local_addr().unwrap().port(), ..Default::default() });
    let f2 = fx.clone();
    thread::spawn(move || {
        for s in l.incoming().flatten() {
            let f = f2.clone();
            thread::spawn(move || {
                let _ = serve(s, &f);
            });
        }
    });
    fx
}

// The popup: a child webview built on WebKit's offered configuration, handed back by label.
fn handler(app: AppHandle) -> Box<dyn Fn(Url, NewWindowFeatures) -> NewWindowResponse<Wry> + Send> {
    Box::new(move |url, features| {
        CREATES.fetch_add(1, SeqCst);
        println!("INFO new window request for {url}");
        if DENY.load(SeqCst) {
            return NewWindowResponse::Deny;
        }
        let label = format!("pop-{}", NEXT.fetch_add(1, SeqCst));
        let cfg = features.opener().target_configuration.clone();
        if std::env::var("SPIKE_UCC").as_deref() != Ok("offered") {
            let mtm = MainThreadMarker::new().expect("main thread");
            unsafe { cfg.setUserContentController(&WKUserContentController::new(mtm)) };
        }
        let b = WebviewBuilder::new(&label, WebviewUrl::External("about:blank".parse().unwrap()))
            .initialization_script("window.__iron_init = 1")
            .with_webview_configuration(cfg)
            .on_new_window(handler(app.clone()));
        let win = app.get_window("main").unwrap();
        match win.add_child(b, LogicalPosition::new(450.0, 0.0), LogicalSize::new(450.0, 600.0)) {
            Ok(wv) => {
                let l2 = label.clone();
                let _ = wv.with_webview(move |p| POPS.lock().unwrap().push((p.inner() as usize, l2)));
                let inline = POPS.lock().unwrap().iter().any(|(_, l)| *l == label);
                println!("INFO built {label}; with_webview ran inline: {inline}");
                tauri_runtime_wry::use_popup_webview(&label);
            }
            Err(e) => println!("INFO build failed: {e}"),
        }
        NewWindowResponse::Deny
    })
}

// webViewDidClose: is not in wry's UI delegate. Added (not replaced) after the class exists.
// Identity is the live webview behind the callback, found at call time (a closed view's address
// can be reused by a new one). Only a popup closes: WebKit also calls this for a page with one
// history entry (the HTML "script-closable" rule).
extern "C-unwind" fn did_close(_this: &AnyObject, _sel: Sel, wv: *mut AnyObject) {
    let (app, wv) = (APP.get().unwrap().clone(), wv as usize);
    let label = app.webviews().into_iter().find_map(|(l, w)| {
        let hit = Arc::new(AtomicBool::new(false));
        let h2 = hit.clone();
        let _ = w.with_webview(move |p| h2.store(p.inner() as usize == wv, SeqCst));
        hit.load(SeqCst).then_some(l)
    });
    let Some(label) = label.filter(|l| l.starts_with("pop-")) else {
        STRAY_CLOSE.fetch_add(1, SeqCst);
        return;
    };
    CLOSED.lock().unwrap().push(label.clone());
    thread::spawn(move || {
        if let Some(w) = app.get_webview(&label) {
            let _ = w.close();
        }
    });
}

// The class comes from a live webview's delegate (wry's class name carries its module path and
// version), and its name is checked, so a wry change fails closed (window.close stays a no-op).
fn install_did_close(wk: usize) -> bool {
    let d: *mut AnyObject = unsafe { objc2::msg_send![wk as *mut AnyObject, UIDelegate] };
    let Some(cls) = (unsafe { d.as_ref() }).map(|d| d.class()) else { return false };
    if !cls.name().to_str().is_ok_and(|n| n.starts_with("wry::wkwebview::class::wry_web_view_ui_delegate::WryWebViewUIDelegate")) {
        return false;
    }
    let imp: Imp = unsafe { std::mem::transmute(did_close as extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject)) };
    unsafe { objc2::ffi::class_addMethod(cls as *const AnyClass as *mut AnyClass, sel!(webViewDidClose:), imp, c"v@:@".as_ptr()).as_bool() }
}

fn on_main<T: Send + 'static>(app: &AppHandle, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(f());
    })
    .unwrap();
    rx.recv_timeout(Duration::from_secs(10)).expect("main thread stuck")
}

fn wait(mut f: impl FnMut() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(6) {
        if f() {
            return true;
        }
        sleep(Duration::from_millis(50));
    }
    false
}

fn report(fx: &Fx, case: &str) -> Option<Value> {
    fx.reports.lock().unwrap().iter().find(|v| v["case"] == case).cloned()
}

fn reqs(fx: &Fx, path: &str) -> Vec<(String, String, String)> {
    fx.reqs.lock().unwrap().iter().filter(|r| r.1 == path).cloned().collect()
}

fn opener(app: &AppHandle, fx: &Fx, case: &str) -> String {
    let label = format!("op-{case}");
    let url = format!("http://127.0.0.1:{}/opener?case={case}", fx.port);
    let b = WebviewBuilder::new(&label, WebviewUrl::External(url.parse().unwrap())).initialization_script("window.__iron_init = 1").on_new_window(handler(app.clone()));
    app.get_window("main").unwrap().add_child(b, LogicalPosition::new(0.0, 0.0), LogicalSize::new(450.0, 600.0)).unwrap();
    label
}

fn close_all(app: &AppHandle) {
    for (l, w) in app.webviews() {
        if l != "boot" {
            let _ = w.close();
        }
    }
    sleep(Duration::from_millis(300));
}

fn checks(app: &AppHandle, fx: &Fx) -> Vec<(&'static str, Result<String, String>)> {
    let mut out = Vec::new();
    let child = |c: &str| -> Result<Value, String> { report(fx, c).ok_or(format!("no report from {c}")) };

    // 1. window.open: a real window object, opener and name kept, one GET, one webview.
    let n0 = CREATES.load(SeqCst);
    opener(app, fx, "open");
    wait(|| report(fx, "open").is_some() && report(fx, "opener-open").is_some());
    out.push(("window.open keeps opener and name", (|| {
        let (o, c) = (report(fx, "opener-open").ok_or("no opener report")?, child("open")?);
        let gets = reqs(fx, "/child?case=open");
        let ok = o["got"] == true && c["opener"] == true && c["name"] == "ironpop" && c["title"] == "opener-page" && c["init"] == true && gets.len() == 1 && CREATES.load(SeqCst) - n0 == 1;
        let msg = format!("got={} opener={} name={} title={} init={} requests={} creates={}", o["got"], c["opener"], c["name"], c["title"], c["init"], gets.len(), CREATES.load(SeqCst) - n0);
        if ok { Ok(msg) } else { Err(msg) }
    })()));
    close_all(app);

    // 2-4. Form POSTs: the body arrives in the popup, once.
    for (case, name, title) in [("post-blank", "", "POST target=_blank keeps the body"), ("post-named", "named1", "POST target=named keeps the body"), ("post-reuse", "named2", "window.open('', name) then POST to it")] {
        let before = app.webviews().len();
        let n0 = CREATES.load(SeqCst);
        opener(app, fx, case);
        let echo = format!("echo-{case}");
        wait(|| report(fx, &echo).is_some());
        let r = (|| {
            let c = child(&echo)?;
            let hits = reqs(fx, &format!("/echo?case={case}"));
            let post = hits.len() == 1 && hits[0].0 == "POST" && hits[0].2 == "secret=s3cret";
            let created = CREATES.load(SeqCst) - n0;
            let views = app.webviews().len() - before;
            let ok = post && created == 1 && views == 2 && (name.is_empty() || (c["name"] == name && c["opener"] == true));
            let msg = format!("hits={:?} name={} opener={} creates={created} new views={views}", hits.iter().map(|h| (&h.0, &h.2)).collect::<Vec<_>>(), c["name"], c["opener"]);
            if ok { Ok(msg) } else { Err(msg) }
        })();
        out.push((title, r));
        close_all(app);
    }

    // 5. window.close() from the popup closes its webview by identity; the opener stays.
    let op = opener(app, fx, "close");
    wait(|| report(fx, "close").is_some());
    let gone = wait(|| !CLOSED.lock().unwrap().is_empty() && app.webviews().len() == 2);
    out.push(("window.close() in the popup closes it", {
        let msg = format!("closed={:?} opener alive={} views={:?}", CLOSED.lock().unwrap(), app.get_webview(&op).is_some(), app.webviews().keys().collect::<Vec<_>>());
        if gone && app.get_webview(&op).is_some() { Ok(msg) } else { Err(msg) }
    }));
    close_all(app);

    // 6. Control: a page Iron opened (not by script) calling window.close() stays open.
    let n_closed = CLOSED.lock().unwrap().len();
    let op = opener(app, fx, "selfclose");
    sleep(Duration::from_millis(1500));
    out.push(("control: window.close() in a non-popup does nothing", {
        let msg = format!("alive={} new closes={} stray={}", app.get_webview(&op).is_some(), CLOSED.lock().unwrap().len() - n_closed, STRAY_CLOSE.load(SeqCst));
        if app.get_webview(&op).is_some() && CLOSED.lock().unwrap().len() == n_closed { Ok(msg) } else { Err(msg) }
    }));
    close_all(app);

    // 7. Control: Deny with no named webview gives the page null and no request.
    DENY.store(true, SeqCst);
    let before = app.webviews().len();
    opener(app, fx, "deny");
    wait(|| report(fx, "opener-deny").is_some());
    sleep(Duration::from_millis(500));
    out.push(("control: denied popup returns null", {
        let got = report(fx, "opener-deny").map(|v| v["got"].clone());
        let msg = format!("got={got:?} child requests={} new views={}", reqs(fx, "/child?case=deny").len(), app.webviews().len() - before);
        if got == Some(Value::Bool(false)) && reqs(fx, "/child?case=deny").is_empty() && app.webviews().len() - before == 1 { Ok(msg) } else { Err(msg) }
    }));
    DENY.store(false, SeqCst);
    close_all(app);
    out
}

fn main() {
    let fx = fixture();
    // No hang: the whole run must end in 90 s.
    thread::spawn(|| {
        sleep(Duration::from_secs(90));
        println!("FAIL watchdog: run did not finish in 90 s");
        std::process::exit(3);
    });
    tauri::Builder::default()
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let win = WindowBuilder::new(app, "main").title("Spike 18").inner_size(900.0, 600.0).visible(false).focused(false).build()?;
            win.add_child(WebviewBuilder::new("boot", WebviewUrl::External("about:blank".parse().unwrap())), LogicalPosition::new(0.0, 0.0), LogicalSize::new(1.0, 1.0))?;
            let app = app.handle().clone();
            APP.set(app.clone()).ok();
            thread::spawn(move || {
                let boot = app.get_webview("boot").unwrap();
                let added = on_main(&app, move || {
                    let ptr = Arc::new(Mutex::new(0usize));
                    let p2 = ptr.clone();
                    let _ = boot.with_webview(move |p| *p2.lock().unwrap() = p.inner() as usize);
                    let wk = *ptr.lock().unwrap();
                    wk != 0 && install_did_close(wk)
                });
                println!("INFO webViewDidClose added: {added}; controller mode: {}", std::env::var("SPIKE_UCC").unwrap_or("fresh".into()));
                let results = checks(&app, &fx);
                let mut all = added;
                for (name, r) in &results {
                    match r {
                        Ok(m) => println!("PASS {name}: {m}"),
                        Err(m) => println!("FAIL {name}: {m}"),
                    }
                    all &= r.is_ok();
                }
                println!("{}", if all { "ALL PASS" } else { "SOME FAILED" });
                app.exit(if all { 0 } else { 1 });
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running the app");
}
