// Checks c to i (web view) plus a, b, j (mcp.rs, run at the same time). One PASS or FAIL line each.
use crate::fixture::Fixture;
use crate::mac;
use crate::mcp::{self, Res};
use serde_json::Value;
use std::sync::atomic::Ordering;
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::thread::{self, sleep};
use std::time::{Duration, Instant};
use tauri::webview::WebviewBuilder;
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, WebviewUrl};

const T: Duration = Duration::from_secs(10);

struct Ctx {
    app: AppHandle,
    fx: Arc<Fixture>,
}

pub fn spawn(app: AppHandle, fx: Arc<Fixture>) {
    thread::spawn(move || {
        let web_only = std::env::args().any(|a| a == "--web");
        let mcp = thread::spawn(move || {
            if web_only {
                return vec![];
            }
            let mut v = mcp::check_ab();
            v.push(('j', mcp::check_j()));
            v
        });
        let ctx = Ctx { app, fx };
        let start = Instant::now();
        while mac::COMPILED.load(Ordering::SeqCst) < 1 && start.elapsed() < T {
            sleep(Duration::from_millis(50));
        }
        for e in mac::COMPILE_ERRORS.lock().unwrap().iter() {
            println!("INFO rule list compile error: {e}");
        }
        let mut results: Vec<Res> = vec![];
        let (c, d, e) = check_cde(&ctx);
        results.push(('c', c));
        results.push(('d', d));
        results.push(('e', e));
        results.push(('f', check_f(&ctx)));
        results.push(('g', check_g(&ctx)));
        results.push(('h', check_h(&ctx)));
        results.push(('i', check_i(&ctx)));
        println!("INFO web view checks done, waiting for the claude runs (a, b)");
        results.extend(mcp.join().unwrap_or_else(|_| vec![('a', Err("mcp thread panicked".into()))]));
        results.sort_by_key(|r| r.0);
        println!("----");
        let mut ok = true;
        for (k, r) in &results {
            match r {
                Ok(m) => println!("PASS ({k}) {m}"),
                Err(m) => {
                    ok = false;
                    println!("FAIL ({k}) {m}");
                }
            }
        }
        println!("{}", if ok { "ALL PASS" } else { "SOME FAILED" });
        ctx.app.exit(if ok { 0 } else { 1 });
    });
}

// ---- helpers ----

fn open(ctx: &Ctx, win: &str, label: &str, hide: bool, list: bool) -> Result<tauri::Webview, String> {
    let b = WebviewBuilder::new(label, WebviewUrl::External("about:blank".parse().unwrap()));
    let w = ctx.app.get_window(win).ok_or("no window")?;
    let wv = w.add_child(b, LogicalPosition::new(0.0, 0.0), LogicalSize::new(800.0, 500.0)).map_err(|e| e.to_string())?;
    if hide {
        wv.hide().map_err(|e| e.to_string())?;
    }
    if list {
        let ok = main_call(&wv, |pw| mac::attach_list(pw.controller()))?;
        if !ok {
            return Err("rule list not compiled".into());
        }
    }
    Ok(wv)
}

/// Run `f` on the main thread with the tab's WKWebView and get its answer.
fn native<R: Send + 'static>(wv: &tauri::Webview, f: impl FnOnce(&objc2_web_kit::WKWebView) -> R + Send + 'static) -> Result<R, String> {
    main_call(wv, move |pw| f(mac::view(pw.inner())))
}

fn main_call<R: Send + 'static>(wv: &tauri::Webview, f: impl FnOnce(tauri::webview::PlatformWebview) -> R + Send + 'static) -> Result<R, String> {
    let (tx, rx) = channel();
    wv.with_webview(move |pw| {
        let _ = tx.send(f(pw));
    })
    .map_err(|e| e.to_string())?;
    rx.recv_timeout(T).map_err(|_| "main thread did not answer".to_string())
}

fn go(wv: &tauri::Webview, url: &str) -> Result<(), String> {
    wv.navigate(url.parse().map_err(|_| "bad url")?).map_err(|e| e.to_string())
}

/// Evaluate a JS expression that returns a string (usually JSON.stringify(...)) in the page world.
fn page_eval(wv: &tauri::Webview, js: &str) -> Result<String, String> {
    let (tx, rx) = channel();
    wv.eval_with_callback(js.to_string(), move |s| {
        let _ = tx.send(s);
    })
    .map_err(|e| e.to_string())?;
    let raw = rx.recv_timeout(Duration::from_secs(3)).map_err(|_| "eval timed out".to_string())?;
    Ok(serde_json::from_str::<String>(&raw).unwrap_or(raw))
}

fn wait_ready(wv: &tauri::Webview) -> Result<(), String> {
    let start = Instant::now();
    while start.elapsed() < T {
        if page_eval(wv, "String(window.__ready === true)").is_ok_and(|s| s == "true") {
            return Ok(());
        }
        sleep(Duration::from_millis(50));
    }
    Err("page never became ready".into())
}

fn world(wv: &tauri::Webview, js: &str) -> Result<String, String> {
    let (tx, rx) = channel();
    let js = format!("(function(){{ try {{ return {js}; }} catch (e) {{ return 'JSERR ' + e + ' ' + e.stack; }} }})()");
    native(wv, move |v| mac::eval_world(v, &js, tx))?;
    rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "private-world eval timed out".to_string())?
}

fn json(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or(Value::Null)
}

fn center(r: &Value) -> (f64, f64) {
    (r["x"].as_f64().unwrap_or(0.0) + r["width"].as_f64().unwrap_or(0.0) / 2.0, r["y"].as_f64().unwrap_or(0.0) + r["height"].as_f64().unwrap_or(0.0) / 2.0)
}

// ---- c, d, e: native click and keys ----

struct Probe {
    name: String,
    info: String,
    clicked: bool,
    typed: String,
    events: Vec<Value>,
    gesture_delta: usize,
    untagged: usize,
    inner_h: f64,
}

impl Probe {
    fn trusted(&self) -> bool {
        !self.events.is_empty() && self.events.iter().all(|e| e["trusted"] == true)
    }
    fn click_active(&self) -> bool {
        self.events.iter().find(|e| e["t"] == "click").is_some_and(|e| e["active"] == true && e["been"] == true)
    }
    fn summary(&self) -> String {
        let mut m: std::collections::BTreeMap<String, usize> = Default::default();
        for e in &self.events {
            *m.entry(format!("{}@{}", e["t"].as_str().unwrap_or("?"), e["target"].as_str().unwrap_or("?"))).or_default() += 1;
        }
        format!("{m:?}")
    }
    fn works(&self) -> bool {
        self.clicked && self.typed == "hi"
    }
    fn line(&self) -> String {
        format!("[{}: {}; click arrived={} typed={:?} trusted={} activation_at_click={} gestures_counted={} events={:?}]", self.name, self.info, self.clicked, self.typed, self.trusted(), self.click_active(), self.gesture_delta, self.summary())
    }
}

fn probe(ctx: &Ctx, name: &str, win: &str, hide: bool, focus_first: bool, dy: f64) -> Result<Probe, String> {
    let label: String = format!("p-{name}").chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect();
    let wv = open(ctx, win, &label, hide, false)?;
    go(&wv, &format!("http://127.0.0.1:{}/input", ctx.fx.port))?;
    wait_ready(&wv)?;
    let rects = json(&page_eval(&wv, "JSON.stringify({b: document.getElementById('b').getBoundingClientRect(), t: document.getElementById('t').getBoundingClientRect()})")?);
    let (b, t) = (center(&rects["b"]), center(&rects["t"]));
    let (b, t) = ((b.0, b.1 + dy), (t.0, t.1 + dy));
    let g0 = mac::GESTURES.load(Ordering::SeqCst);
    let u0 = mac::UNTAGGED.load(Ordering::SeqCst);
    let info = native(&wv, |v| mac::win_info(v))?;
    let press = move |x: f64, y: f64| native_click(x, y);
    native(&wv, move |v| press(b.0, b.1)(v))??;
    sleep(Duration::from_millis(200));
    native(&wv, move |v| press(t.0, t.1)(v))??;
    sleep(Duration::from_millis(200));
    if focus_first {
        native(&wv, |v| mac::focus_view(v))?;
    }
    for (ch, code) in [("h", 4u16), ("i", 34)] {
        native(&wv, move |v| mac::key(v, ch, code, true).and_then(|()| mac::key(v, ch, code, false)))??;
        sleep(Duration::from_millis(100));
    }
    sleep(Duration::from_millis(400));
    let r = json(&page_eval(&wv, "JSON.stringify({ev: window.__ev, val: document.getElementById('t').value, w: innerWidth, h: innerHeight})")?);
    println!("INFO c {name}: wanted button at {b:?} field at {t:?}, page {}x{}, mouse events landed at {:?}", r["w"], r["h"], r["ev"].as_array().map(|a| a.iter().filter(|e| e["t"] == "mousedown").map(|e| (e["x"].clone(), e["y"].clone(), e["target"].clone())).collect::<Vec<_>>()));
    let inner_h = r["h"].as_f64().unwrap_or(0.0);
    let events: Vec<Value> = r["ev"].as_array().cloned().unwrap_or_default();
    let clicked = events.iter().any(|e| e["t"] == "click" && e["target"] == "b");
    let p = Probe { name: name.into(), info, clicked, typed: r["val"].as_str().unwrap_or("").into(), events, gesture_delta: mac::GESTURES.load(Ordering::SeqCst) - g0, untagged: mac::UNTAGGED.load(Ordering::SeqCst) - u0, inner_h };
    let _ = wv.close();
    Ok(p)
}

fn native_click(x: f64, y: f64) -> impl FnOnce(&objc2_web_kit::WKWebView) -> Result<(), String> {
    move |v| mac::mouse(v, x, y, true, false).and_then(|()| mac::mouse(v, x, y, false, false))
}

fn check_cde(ctx: &Ctx) -> (Result<String, String>, Result<String, String>, Result<String, String>) {
    let mut probes: Vec<Probe> = vec![];
    let mut errs: Vec<String> = vec![];
    for (name, win, hide) in [("active-tab-offscreen-window", "off", false), ("hidden-tab-offscreen-window", "off", true), ("active-tab-hidden-window", "hid", false), ("hidden-tab-hidden-window", "hid", true)] {
        match probe(ctx, name, win, hide, false, 0.0) {
            Ok(p) => {
                println!("INFO c {}", p.line());
                // Clicks landed in the wrong place (a never-shown window lays the page out 32 px shorter): shift by the missing height.
                if !p.clicked && p.inner_h > 0.0 && p.inner_h < 500.0 {
                    match probe(ctx, &format!("{name}+dy{}", 500.0 - p.inner_h), win, hide, false, 500.0 - p.inner_h) {
                        Ok(p2) => {
                            println!("INFO c {}", p2.line());
                            probes.push(p2);
                        }
                        Err(e) => errs.push(format!("{name}+dy: {e}")),
                    }
                }
                // If keys did not arrive, try again with the view as first responder.
                if p.clicked && p.typed != "hi" {
                    match probe(ctx, &format!("{name}+first-responder"), win, hide, true, 0.0) {
                        Ok(p2) => {
                            println!("INFO c {}", p2.line());
                            probes.push(p2);
                        }
                        Err(e) => errs.push(format!("{name}+first-responder: {e}")),
                    }
                }
                probes.push(p);
            }
            Err(e) => errs.push(format!("{name}: {e}")),
        }
    }
    // Control for e: the same click through NSApplication.sendEvent must be counted by the monitor.
    let control = (|| -> Result<usize, String> {
        let wv = open(ctx, "off", "p-control", false, false)?;
        go(&wv, &format!("http://127.0.0.1:{}/input", ctx.fx.port))?;
        wait_ready(&wv)?;
        let g0 = mac::GESTURES.load(Ordering::SeqCst);
        native(&wv, |v| mac::mouse(v, 60.0, 60.0, true, true).and_then(|()| mac::mouse(v, 60.0, 60.0, false, true)))??;
        sleep(Duration::from_millis(300));
        let d = mac::GESTURES.load(Ordering::SeqCst) - g0;
        let _ = wv.close();
        Ok(d)
    })();

    // A key the page does not use (nothing focused): does WebKit hand it back to NSApplication, where the monitor would count it?
    let stray_u0 = mac::UNTAGGED.load(Ordering::SeqCst);
    let stray = (|| -> Result<usize, String> {
        let wv = open(ctx, "off", "p-stray", false, false)?;
        go(&wv, &format!("http://127.0.0.1:{}/input", ctx.fx.port))?;
        wait_ready(&wv)?;
        let g0 = mac::GESTURES.load(Ordering::SeqCst);
        mac::SEEN.lock().unwrap().clear();
        native(&wv, |v| mac::mouse(v, 600.0, 400.0, true, false).and_then(|()| mac::mouse(v, 600.0, 400.0, false, false)))??;
        for (ch, code) in [("q", 12u16), ("\t", 48)] {
            native(&wv, move |v| mac::key(v, ch, code, true).and_then(|()| mac::key(v, ch, code, false)))??;
        }
        sleep(Duration::from_millis(400));
        let d = mac::GESTURES.load(Ordering::SeqCst) - g0;
        let _ = wv.close();
        Ok(d)
    })();
    let stray_untagged = mac::UNTAGGED.load(Ordering::SeqCst) - stray_u0;
    println!("INFO e stray keys and a click on empty page, offscreen window: monitor counted {stray:?}: {:?}", mac::SEEN.lock().unwrap());

    // A scenario passes if the plain run or its shifted rerun works.
    let find = |n: &str| probes.iter().find(|p| p.name.starts_with(n) && p.works()).or_else(|| probes.iter().find(|p| p.name == n));
    let ok_names = ["active-tab-offscreen-window", "hidden-tab-offscreen-window", "active-tab-hidden-window", "hidden-tab-hidden-window"];
    let all_lines = probes.iter().map(Probe::line).collect::<Vec<_>>().join(" ");
    let missing: Vec<&str> = ok_names.iter().copied().filter(|n| !find(n).is_some_and(|p| p.works())).collect();
    let shifted: Vec<&str> = probes.iter().filter(|p| p.works() && p.name.contains("+dy")).map(|p| p.name.as_str()).collect();
    let c = if missing.is_empty() && errs.is_empty() {
        Ok(format!("native click and typing 'hi' reach the page in an active tab, a hidden tab and the hidden window. Needed a y shift in the never-shown window: {shifted:?}. {all_lines}"))
    } else {
        Err(format!("did not work: {missing:?} errors: {errs:?}. Needed a shift: {shifted:?}. {all_lines}. Fallbacks: JS events for background tabs, or bring the agent tab to the front while it acts"))
    };
    let d = match find("active-tab-offscreen-window") {
        Some(p) if p.trusted() && p.click_active() => Ok(format!("events are isTrusted=true and the click saw userActivation.isActive and hasBeenActive; also for the other scenarios: {}", probes.iter().map(|p| format!("{}={}/{}", p.name, p.trusted(), p.click_active())).collect::<Vec<_>>().join(", "))),
        Some(p) => Err(format!("{} (isTrusted or activation missing). Fallback: JS events (isTrusted false, no activation), or bring the tab to front", p.line())),
        None => Err("no events recorded in the active tab. Fallback: JS events, or bring the tab to front".into()),
    };
    // Only runs where the input worked count; in the hidden window WebKit drops the events and hands the keys back to NSApplication.
    let deltas: Vec<usize> = probes.iter().filter(|p| p.works()).map(|p| p.gesture_delta).collect();
    let untagged: Vec<usize> = probes.iter().map(|p| p.untagged).collect();
    let all_deltas: Vec<usize> = probes.iter().map(|p| p.gesture_delta).collect();
    let e = match control {
        Ok(cd) if cd >= 1 && deltas.iter().all(|d| *d == 0) && !deltas.is_empty() && stray == Ok(0) => Ok(format!("monitor counted 0 gestures across {} working native runs ({:?}), also for stray keys and a click on empty page; control through NSApplication.sendEvent counted {cd}. (All runs incl. failed hidden-window ones: {all_deltas:?})", deltas.len(), deltas)),
        Ok(cd) => {
            let fix_ok = untagged.iter().all(|u| *u == 0) && stray_untagged == 0 && cd >= 1;
            Err(format!("the monitor counted events from our own native input: working runs {deltas:?}, stray key and empty-page click {stray:?} (see the INFO line for which event). Control through NSApplication.sendEvent counted {cd}. All runs {all_deltas:?}. Fallback {}: skip events whose timestamp we recorded when we made them (untagged counts per run {untagged:?}, stray run {stray_untagged}; all 0 means the tag works); the control event is not tagged and still counts", if fix_ok { "VERIFIED" } else { "not verified" }))
        }
        Err(er) => Err(format!("control failed: {er}")),
    };
    (c, d, e)
}

// ---- f: screenshot of a hidden tab ----

fn snap_of(ctx: &Ctx, win: &str, hide: bool) -> Result<mac::Snap, String> {
    let wv = open(ctx, win, &format!("s-{win}-{hide}"), hide, false)?;
    go(&wv, &format!("http://127.0.0.1:{}/red", ctx.fx.port))?;
    wait_ready(&wv)?;
    sleep(Duration::from_millis(500)); // let it paint
    let (tx, rx) = channel();
    native(&wv, move |v| mac::snapshot(v, tx))?;
    let r = rx.recv_timeout(Duration::from_secs(8)).map_err(|_| "snapshot never finished".to_string())?;
    let _ = wv.close();
    r
}

fn check_f(ctx: &Ctx) -> Result<String, String> {
    let mut lines = vec![];
    let mut real_case = Err("not run".to_string());
    for (name, win, hide) in [("hidden tab, offscreen window", "off", true), ("hidden tab, hidden window", "hid", true), ("active tab, hidden window", "hid", false), ("active tab, offscreen window", "off", false)] {
        let r = snap_of(ctx, win, hide);
        let good = r.as_ref().is_ok_and(|s| s.total > 0 && s.red * 100 / s.total > 30 && s.blue > 0 && s.jpeg_magic && s.jpeg_bytes > 1000);
        lines.push(match &r {
            Ok(s) => format!("{name}: {}x{} red {} blue {} jpeg {} bytes -> {}", s.w, s.h, s.red, s.blue, s.jpeg_bytes, if good { "not blank" } else { "BLANK" }),
            Err(e) => format!("{name}: error {e}"),
        });
        if name == "hidden tab, offscreen window" {
            real_case = if good { Ok(()) } else { Err(lines.last().cloned().unwrap_or_default()) };
        }
    }
    match real_case {
        Ok(()) => Ok(lines.join("; ")),
        Err(_) => Err(format!("{}. Fallback: bring the tab to the front for the shot, or keep agent tabs shown but behind or offscreen", lines.join("; "))),
    }
}

// ---- g: ids that live in a private world ----

const IDS_SETUP: &str = "(function(){ if(!globalThis.__ids){globalThis.__ids=new WeakMap();globalThis.__n=0;globalThis.__idOf=function(el){let v=__ids.get(el);if(v===undefined){v='e'+(++__n);__ids.set(el,v);}return v;};} return JSON.stringify(['b1','b2','b3','v'].map(i=>__idOf(document.getElementById(i)))); })()";
const IDS_AGAIN: &str = "(function(){ return JSON.stringify(['b0','b1','b3','v','b2'].map(i=>__idOf(document.getElementById(i)))); })()";
const PAGE_PEEK: &str = "JSON.stringify([typeof __ids, typeof __idOf, typeof __n, Object.getOwnPropertyNames(document.getElementById('b1')).length, Object.getOwnPropertySymbols(document.getElementById('b1')).length])";
const PAGE_ATTACK: &str = "(function(){ WeakMap.prototype.get=function(){return 'EVIL'}; WeakMap.prototype.set=function(){}; const nb=document.createElement('button'); nb.id='b0'; document.body.insertBefore(nb, document.body.firstChild); const b2=document.getElementById('b2'); b2.remove(); document.body.appendChild(b2); window.__ids={}; window.__idOf=function(){return 'FAKE'}; history.pushState({}, '', '/ids2'); return 'ok'; })()";

fn check_g(ctx: &Ctx) -> Result<String, String> {
    let wv = open(ctx, "hid", "g", false, false)?;
    go(&wv, &format!("http://127.0.0.1:{}/ids", ctx.fx.port))?;
    wait_ready(&wv)?;
    let first = world(&wv, IDS_SETUP)?;
    println!("INFO g after setup: typeof __idOf = {:?}", world(&wv, "String(typeof __idOf)"));
    let peek = page_eval(&wv, PAGE_PEEK)?;
    println!("INFO g after page peek: typeof __idOf = {:?}", world(&wv, "String(typeof __idOf)"));
    page_eval(&wv, PAGE_ATTACK)?;
    println!("INFO g after page attack: typeof __idOf = {:?}", world(&wv, "String(typeof __idOf)"));
    let second = world(&wv, IDS_AGAIN)?;
    let still_there = world(&wv, "String(typeof __idOf)")?;
    let _ = wv.close();
    let mut bad = vec![];
    if first != r#"["e1","e2","e3","e4"]"# {
        bad.push(format!("first ids {first}"));
    }
    if peek != r#"["undefined","undefined","undefined",0,0]"# {
        bad.push(format!("page can see something: {peek}"));
    }
    // b0 is new (e5), b1 b3 v keep their ids, b2 was removed and re-added and keeps e2. The page broke WeakMap and set fake globals.
    if second != r#"["e5","e1","e3","e4","e2"]"# {
        bad.push(format!("ids after DOM change, page tampering and pushState: {second}"));
    }
    if still_there != "function" {
        bad.push(format!("world state lost: {still_there}"));
    }
    if bad.is_empty() {
        Ok("ids stay the same across separate calls, DOM moves, a page that breaks WeakMap.prototype and plants fake globals, and pushState; the page sees no ids, globals or element properties".into())
    } else {
        Err(format!("{}. Fallback: an id attribute written to the DOM (visible to the page) with a per-call random salt, or ids kept in Rust", bad.join("; ")))
    }
}

// ---- h: checkVisibility ----

const VIS: &str = "(function(){ const o={checkOpacity:true,checkVisibilityCSS:true,opacityProperty:true,visibilityProperty:true}; const g=i=>document.getElementById(i); return JSON.stringify({has: typeof Element.prototype.checkVisibility, v: g('v').checkVisibility(), dn: g('dn').checkVisibility(), inh: g('inh').checkVisibility(), vh: g('vh').checkVisibility(o), op: g('op').checkVisibility(o)}); })()";

fn check_h(ctx: &Ctx) -> Result<String, String> {
    let wv = open(ctx, "hid", "h", false, false)?;
    go(&wv, &format!("http://127.0.0.1:{}/ids", ctx.fx.port))?;
    wait_ready(&wv)?;
    let r = world(&wv, VIS);
    let _ = wv.close();
    let r = r?;
    let v = json(&r);
    if v["has"] == "function" && v["v"] == true && v["dn"] == false && v["inh"] == false && v["vh"] == false && v["op"] == false {
        Ok(format!("checkVisibility exists in the private world and answers right: {r}"))
    } else {
        Err(format!("{r}. Fallback: walk getComputedStyle (display, visibility, opacity) up the ancestors"))
    }
}

// ---- i: a per-tab block list ----

fn localhost_hits(ctx: &Ctx) -> Vec<String> {
    ctx.fx.hits.lock().unwrap().iter().filter(|(h, t)| h.starts_with("localhost") && !t.starts_with("/favicon")).map(|(_, t)| t.clone()).collect()
}

fn leak_run(ctx: &Ctx, label: &str, list: bool) -> Result<(Value, Vec<String>, bool), String> {
    ctx.fx.hits.lock().unwrap().clear();
    let wv = open(ctx, "hid", label, false, list)?;
    let p = ctx.fx.port;
    go(&wv, &format!("http://127.0.0.1:{p}/leak"))?;
    wait_ready(&wv)?;
    let page = json(&page_eval(&wv, "JSON.stringify(window.__r)")?);
    // A main-frame redirect to the ungranted host, then a direct visit.
    go(&wv, &format!("http://127.0.0.1:{p}/redir?h=localhost&k=top"))?;
    sleep(Duration::from_millis(1000));
    go(&wv, &format!("http://localhost:{p}/hit?k=direct"))?;
    sleep(Duration::from_millis(1000));
    let ctl = ctx.fx.hits.lock().unwrap().iter().any(|(h, t)| h.starts_with("127.0.0.1") && t.contains("k=ctl"));
    let hits = localhost_hits(ctx);
    let _ = wv.close();
    Ok((page, hits, ctl))
}

fn check_i(ctx: &Ctx) -> Result<String, String> {
    if mac::COMPILED.load(Ordering::SeqCst) < 1 || !mac::COMPILE_ERRORS.lock().unwrap().is_empty() {
        return Err(format!("the block list did not compile: {:?}", mac::COMPILE_ERRORS.lock().unwrap()));
    }
    let (_, control_hits, _) = leak_run(ctx, "i-control", false)?;
    let (page, hits, ctl) = leak_run(ctx, "i-list", true)?;
    let want = ["k=fetch", "k=img", "k=redir", "k=top", "k=direct"];
    let control_ok = want.iter().all(|w| control_hits.iter().any(|h| h.contains(w)));
    if !control_ok {
        return Err(format!("control tab (no list) did not reach localhost with all 5 requests: {control_hits:?}"));
    }
    if hits.is_empty() && ctl {
        Ok(format!("with the list, 0 requests reached the ungranted host (fetch, image, fetch redirect, main-frame redirect, direct visit all stopped; page saw {page}); the granted host still loaded and answered. Control tab without the list reached it with all 5. Not covered: DNS prefetch, WebRTC (as the plan says)"))
    } else {
        Err(format!("requests reached the ungranted host with the list on: {hits:?}; granted host answered={ctl}; page saw {page}. Fallback: no strict list (plain limit, as the plan says), or confirm the request in on_navigation for main-frame loads only"))
    }
}
